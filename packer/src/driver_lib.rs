//! Shared Mac shader planning and compiler reports. Only the offline
//! progress counters persist across requests, scoped to one stage.
use crate::{image_index::Image, regular::regular};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub(crate) fn grouped(n: u64) -> String {
    let mut s = n.to_string();
    for i in (1..s.len()).rev().skip(2).step_by(3) {
        s.insert(i, ',');
    }
    s
}

pub(crate) fn bytes(n: u64) -> String {
    let (unit, divisor) = if n >= 1 << 30 {
        ("GB", 1 << 30)
    } else if n >= 1 << 20 {
        ("MB", 1 << 20)
    } else {
        ("KB", 1 << 10)
    };
    format!("{:.1} {unit}", n as f64 / f64::from(divisor))
}

pub(crate) fn reused(stamp: &Path, key: Option<&str>) -> Option<String> {
    let key = key.filter(|s| !s.is_empty())?;
    let mut text = String::new();
    regular(stamp).ok()?.read_to_string(&mut text).ok()?;
    let (first, note) = text.split_once(['\r', '\n']).unwrap_or((&text, ""));
    (key == first).then(|| note.trim().to_string())
}

// Prefer a completed folder. An unstamped folder beside an image can
// contain a stopped rebuild and cannot take precedence over the image.
fn base_count(folder: &Path, first_only: bool) -> Result<usize> {
    let packed = folder.with_added_extension("img");
    let mut count = 0;
    if packed.is_file() && !folder.join("inputs.tsv").is_file() {
        let image = Image::from_file(regular(&packed)?, &packed, u64::MAX)?;
        let root = image.entry(0);
        for i in root.start..root.start + root.size {
            let e = image.entry(i as usize);
            if e.name.ends_with(b"_b.metallib") && !e.directory {
                ensure!(
                    !e.damaged,
                    "Damaged Mac shader library in {}",
                    packed.display()
                );
                count += 1;
                if first_only {
                    break;
                }
            }
        }
    } else if folder.is_dir() {
        for file in folder.read_dir()? {
            let file = file?;
            if file
                .file_name()
                .as_encoded_bytes()
                .ends_with(b"_b.metallib")
                && file.file_type()?.is_file()
            {
                count += 1;
                if first_only {
                    break;
                }
            }
        }
    }
    Ok(count)
}

#[derive(Deserialize)]
struct Nvn {
    sh: PathBuf,
    chain: String,
    key: Option<String>,
    partial: bool,
    xlate: PathBuf,
    other_metal: bool,
}

impl Nvn {
    fn plan(&self) -> Result<Value> {
        let chain = &self.chain;
        ensure!(
            !chain.is_empty() && !chain.contains(['/', '\\', '\0']),
            "Invalid shader chain"
        );
        let cache = self.sh.join("cache");
        let out = if self.partial {
            self.sh.join("partial")
        } else {
            cache.clone()
        };
        let lib = out.join(format!("b-{chain}"));
        let stamp = if self.partial {
            out.join("key")
        } else {
            self.sh.join(format!("mac-b-{chain}.key"))
        };
        let note = reused(&stamp, self.key.as_deref());
        let present =
            self.key.is_some() && (!self.partial || note.is_some()) && base_count(&lib, true)? != 0;
        let mut env = json!({"XLATE":self.xlate, "DMSH_TARGETS":"mac", "DMSH_TABLE_MEMO":cache, "DMSH_PROGRESS":self.sh.join("progress.json")});
        if self.partial {
            env["DMSH_CAS"] = json!(cache);
        }
        if self.other_metal {
            env["DM_ALLOW_OTHER_METAL"] = json!("1");
        }
        // Only the compiler callback needs the environment. The other
        // fields form the initial NVN state, ready for its first advance.
        Ok(json!({
            "phase": "inspect", "partial": self.partial, "key": self.key,
            "out": out, "lib": lib, "stamp": stamp, "note": note,
            "present": present, "ready": false, "progress": env["DMSH_PROGRESS"],
            "env": env
        }))
    }
}

// Universal newlines and lossy UTF-8, like the compiler's text log reader.
// Scan incrementally: a failing translator can log a diagnostic per shader.
fn scan(log: &Path, mut observe: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let mut reader = BufReader::new(regular(log)?);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf)? != 0 {
        let text = String::from_utf8_lossy(&buf);
        for line in text.trim_end_matches('\n').split('\r') {
            observe(line)?;
        }
        buf.clear();
    }
    Ok(())
}

#[derive(Default)]
struct Summary {
    total: Option<(u64, u64)>,
    hit: Option<u64>,
    reused: u64,
    compiled: u64,
    compiler: Option<String>,
    lost: Option<String>,
}

impl Summary {
    fn line(&mut self, line: &str) -> Result<()> {
        static TOTAL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"shaders ([0-9]+): ok ([0-9]+)").unwrap());
        static HIT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"shader cache: hit ([0-9]+)").unwrap());
        static METAL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"([0-9]+) reused, ([0-9]+) compiled").unwrap());
        if self.total.is_none()
            && let Some(m) = TOTAL.captures(line)
        {
            self.total = Some((m[1].parse()?, m[2].parse()?));
        }
        if self.hit.is_none()
            && let Some(m) = HIT.captures(line)
        {
            self.hit = Some(m[1].parse()?);
        }
        if let Some(row) = line.strip_prefix("Metal cache: ") {
            for m in METAL.captures_iter(row) {
                self.reused = self
                    .reused
                    .checked_add(m[1].parse()?)
                    .context("Metal reuse count overflow")?;
                self.compiled = self
                    .compiled
                    .checked_add(m[2].parse()?)
                    .context("Metal build count overflow")?;
            }
        }
        if self.compiler.is_none() && line.starts_with("note: built with this Mac's compilers") {
            self.compiler = Some(line[6..].to_owned());
        }
        if self.lost.is_none() && line.starts_with("[RED] lost without failing: ") {
            self.lost = Some(line.to_owned());
        }
        Ok(())
    }

    fn cache(&self) -> String {
        let mut parts = Vec::new();
        if let Some(hit) = self.hit {
            parts.push(format!("{} from the cache", grouped(hit)));
        }
        if self.reused != 0 || self.compiled != 0 {
            parts.push(format!(
                "Metal libraries: {} reused, {} compiled",
                grouped(self.reused),
                grouped(self.compiled)
            ));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join("; "))
        }
    }

    fn finish(lib: &Path, log: &Path) -> Result<Value> {
        let n = base_count(lib, false)?;
        ensure!(n != 0, "no Mac shader libraries in {}", lib.display());
        let mut messages = vec![format!("{n} Mac shader libraries ({})", lib.display())];
        let mut stats = Self::default();
        scan(log, |s| stats.line(s))?;
        if let Some(compiler) = stats.compiler.take() {
            messages.push(compiler);
        }
        if let Some(lost) = stats.lost.take() {
            messages.push(format!("{lost}; each is named in {}, and the build goes on: a shader the game never reaches costs nothing",log.display()));
        }
        // The persisted note must not credit a future cache hit with work
        // performed by this run's Metal compiler.
        let (mut note, mut summary) = (String::new(), String::new());
        if let Some((total, ok)) = stats.total {
            let ready = format!("{} of {} shaders ready", grouped(ok), grouped(total));
            let failed = if ok < total {
                format!(
                    "; {} failed, reasons at the end of {}",
                    grouped(total - ok),
                    log.display()
                )
            } else {
                String::new()
            };
            note = format!("{ready}{failed}");
            summary = format!("{ready}{}{failed}", stats.cache());
        }
        Ok(json!([messages, note, summary]))
    }
}

#[derive(Deserialize)]
struct Layer {
    out: PathBuf,
    api: String,
    name: String,
    key: Option<String>,
    from_seed: bool,
    root: Option<PathBuf>,
    logs: PathBuf,
}

impl Layer {
    fn inspect(&self, finish: bool, schedule: bool) -> Result<Value> {
        let (api, name) = (&self.api, &self.name);
        ensure!(
            matches!(api.as_str(), "gl" | "vk"),
            "Unknown Mac shader API"
        );
        let folder = self.out.join(api);
        let stamp = self.out.join(format!("{api}.key"));
        let log = self.logs.join(format!("{api}_shaders.log"));
        let missing = ["metallib", "tsv"]
            .map(|ext| format!("{api}_shaders.{ext}"))
            .into_iter()
            .filter(|n| !folder.join(n).is_file())
            .collect::<Vec<_>>();
        if !finish {
            let seed_only = self.from_seed && !self.root.as_ref().is_some_and(|p| p.exists());
            ensure!(
                !seed_only || missing.is_empty(),
                "--from-seed has no Mac {name} shader library in {} and no local RomFS image to translate from (pass --romfs-from or an existing .app)",
                folder.display()
            );
            let note = if missing.is_empty() {
                reused(&stamp, self.key.as_deref())
                    .or_else(|| seed_only.then(|| "seeded".to_owned()))
            } else {
                None
            };
            // The command-line protocol also serves older clients which
            // ask only for paths and the reuse note.
            if !schedule {
                return Ok(json!([stamp, log, note]));
            }
            let job = note
                .is_none()
                .then(|| json!({"step": "translating", "clear": [stamp,folder], "log": log}));
            return Ok(json!([stamp, note, job]));
        }
        ensure!(
            missing.is_empty(),
            "no Mac {name} shader output ({}) in {}",
            missing.join(", "),
            folder.display()
        );
        let ready = Regex::new(r"macosx: ([0-9]+)")?;
        let failed = Regex::new(r"; ([0-9]+) failed\b")?;
        let mut result = None;
        scan(&log, |line| {
            if result.is_none()
                && let Some(m) = ready.captures(line)
            {
                let mut text = format!("{} shaders for the Mac", grouped(m[1].parse()?));
                if let Some(f) = failed.captures(&line[m.get(0).unwrap().end()..]) {
                    let n = f[1].parse()?;
                    if n != 0 {
                        text.push_str(&format!(
                            "; {} failed, reasons in {}",
                            grouped(n),
                            log.display()
                        ));
                    }
                }
                result = Some(text);
            }
            Ok(())
        })?;
        Ok(json!(result.unwrap_or_default()))
    }
}

fn gpu_list(gpus: &str) -> Result<bool> {
    if gpus == "none" {
        return Ok(false);
    }
    ensure!(
        gpus.is_empty()
            || gpus.split(',').all(|arch| {
                arch.strip_prefix("applegpu_")
                    .unwrap_or(arch)
                    .strip_prefix('g')
                    .is_some_and(|tail| {
                        !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_alphanumeric())
                    })
            }),
        "--gpu / PSO_GPUS takes GPU architectures such as g14s, or none: {gpus}"
    );
    Ok(true)
}

#[derive(Deserialize)]
struct Pso {
    gpus: String,
    here: Option<String>,
    game: String,
    work: PathBuf,
    lib: PathBuf,
    pairs: PathBuf,
    supplemental: PathBuf,
    host: Option<PathBuf>,
}

fn split_pairs(work: &Path, supplemental: &Path) -> Option<PathBuf> {
    let split = work.join("shader/pso_pairs.tsv");
    (!supplemental.is_file() && split.is_file()).then_some(split)
}

impl Pso {
    fn plan(self) -> Result<Value> {
        let gpus = self.gpus;
        let here = self.here.unwrap_or_default();
        let different = !gpus.is_empty()
            && !here.is_empty()
            && !gpus.split(',').any(|a| {
                if a.starts_with("applegpu_") {
                    a == here
                } else {
                    here.strip_prefix("applegpu_") == Some(a)
                }
            });
        let warning = different.then(||format!("pipeline archive: --gpu / PSO_GPUS ({gpus}) does not name this Mac's GPU ({here}): on this Mac the app builds its pipeline bases on its first start (empty = this Mac's GPU)"));
        let arch = if gpus.is_empty() { here } else { gpus };
        ensure!(!arch.is_empty(), "Missing Mac GPU architecture");
        let out = self.work.join("pso/mac");
        let mut args = vec![
            json!("--game"),
            json!(self.game),
            json!("--msl"),
            json!(self.lib),
            json!("--out"),
            json!(out),
            json!("--work"),
            json!(self.work.join("pso/mac-work")),
            json!("--gpu"),
            json!(arch),
            json!("--platform"),
            json!("macos"),
        ];
        if let Some(split) = split_pairs(&self.work, &self.supplemental) {
            args.extend([
                json!("--pairs"),
                json!(self.pairs),
                json!("--pairs"),
                json!(split),
            ]);
        }
        if let Some(host) = self.host {
            args.extend([json!("--prewarm-host"), json!(host)]);
        }
        Ok(json!([arch, out, args, warning]))
    }
}

fn archive(out: &Path) -> Result<Value> {
    let mut size: u64 = 0;
    let (mut found, mut stamped) = (false, false);
    if out.is_dir() {
        for entry in out.read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            let raw = name.as_encoded_bytes();
            if raw.starts_with(b"._") || !entry.file_type()?.is_file() {
                continue;
            }
            found |= raw.ends_with(b".mtl4a");
            stamped |= raw == b"prebuilt.tsv";
            size = size
                .checked_add(entry.metadata()?.len())
                .context("Pipeline archive too large")?;
        }
    }
    Ok(json!([found, (found && stamped).then(|| bytes(size))]))
}

fn watch(path: &Path) -> Option<Value> {
    let p: Value = serde_json::from_reader(BufReader::new(regular(path).ok()?)).ok()?;
    let step = p
        .get("step")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("compiling");
    let count = |k: &str| p[k].as_u64().unwrap_or(0);
    let mut out = json!({"step":step});
    if matches!(step, "cache check" | "compiling") {
        out["unit"] = json!("shaders");
        out["done"] = json!(count("done"));
        out["total"] = json!(count("total"));
        out["note"] = json!(if step == "cache check" {
            format!("{} cached", grouped(count("cached")))
        } else if count("misses") != 0 {
            format!("{} not cached", grouped(count("misses")))
        } else {
            String::new()
        });
    } else {
        for k in ["done", "total"] {
            if let Some(v) = p.get(k) {
                out[k] = v.clone();
            }
        }
        if p["unit"].as_str().is_some_and(|s| !s.is_empty()) {
            out["unit"] = p["unit"].clone();
        }
        if count("bytes") != 0 {
            out["note"] = json!(bytes(count("bytes")));
        } else if p["note"].as_str().is_some_and(|s| !s.is_empty()) {
            out["note"] = p["note"].clone();
        }
    }
    Some(out)
}

fn prebuild(line: &str) -> Value {
    static PAIRS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"pipeline prebuild: (?:([0-9]+) of )?([0-9]+) (shader pairs|pairs|prewarm lines)(?: of |,)").unwrap()
    });
    static DONE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"pipeline prebuild done: ([0-9]+) pairs,").unwrap());
    static WARM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"pipeline prebuild: the prewarm lists' ([0-9]+) lines in ").unwrap()
    });
    let (warm, done, total) = if let Some(m) = PAIRS.captures(line) {
        (
            &m[3] == "prewarm lines",
            m.get(1)
                .and_then(|m| m.as_str().parse::<u64>().ok())
                .unwrap_or(0),
            m[2].parse::<u64>().unwrap_or(0),
        )
    } else if let Some(m) = DONE.captures(line) {
        let n = m[1].parse().unwrap_or(0);
        (false, n, n)
    } else if let Some(m) = WARM.captures(line) {
        let n = m[1].parse().unwrap_or(0);
        (true, n, n)
    } else {
        return Value::Null;
    };
    if total == 0 {
        return Value::Null;
    }
    let (step, unit) = if warm {
        ("prewarming", "lines")
    } else {
        ("building", "pairs")
    };
    json!({"step":step,"done":done,"total":total,"unit":unit})
}

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct Session {
    ready: HashMap<String, u64>,
}

impl Session {
    fn pso_line(&mut self, line: &str) -> Value {
        static BATCH: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^pso_offline: (prewarm: )?(\w+): (?:(render|compute) )?batch [0-9]+/([0-9]+): (ready)?").unwrap()
        });
        static MERGE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^pso_offline: (\w+): merging ([0-9]+) batches").unwrap());
        if let Some(m) = BATCH.captures(line)
            && (m.get(1).is_none() || m.get(3).is_none())
        {
            let arch = &m[2];
            let step = if m.get(1).is_some() {
                format!("prewarm ({arch})")
            } else if let Some(kind) = m.get(3) {
                format!(
                    "{}: {}",
                    arch.strip_prefix("applegpu_").unwrap_or(arch),
                    kind.as_str()
                )
            } else {
                format!("{arch}: compiling")
            };
            let ready = m.get(5).is_some();
            if !ready && self.ready.contains_key(&step) {
                return json!({});
            }
            let Some(total) = m[4].parse::<u64>().ok() else {
                return Value::Null;
            };
            let done = self.ready.entry(step.clone()).or_default();
            *done = done.saturating_add(u64::from(ready));
            return json!({"step":step,"done":done,"total":total,"unit":"batches"});
        }
        if let Some(m) = MERGE.captures(line)
            && let Ok(n) = m[2].parse()
        {
            return json!({"step":format!("{}: merging {} batches (metal-pack)",&m[1],grouped(n))});
        }
        if line.starts_with("pso_offline: prewarm:") {
            return json!({"step":line["pso_offline: ".len()..].trim()});
        }
        Value::Null
    }

    pub(crate) fn request<A>(
        &mut self,
        job: Job<A>,
        split: impl FnOnce(A) -> Result<Value>,
    ) -> Result<Value> {
        match job.0 {
            Request::Split { action } => split(action),
            Request::Nvn(input) => input.plan(),
            Request::NvnResult { lib, log } => Summary::finish(&lib, &log),
            Request::CacheNote { log } => {
                let mut stats = Summary::default();
                for line in log.lines() {
                    stats.line(line)?;
                }
                Ok(json!(stats.cache()))
            }
            Request::Layer {
                input,
                finish,
                schedule,
            } => input.inspect(finish, schedule),
            Request::Gpus { gpus } => Ok(json!(gpu_list(&gpus)?)),
            Request::Pso(input) => input.plan(),
            Request::Archive { out } => archive(&out),
            Request::Watch { path } => Ok(json!(watch(&path))),
            Request::PsoLine { line } => Ok(self.pso_line(&line)),
            Request::PrebuildLine { line } => Ok(prebuild(&line)),
            Request::Prebuild {
                work,
                pairs,
                supplemental,
                zero,
            } => {
                if !pairs.is_file() {
                    return Ok(Value::Null);
                }
                let mut flags = json!({"DM_PSO_PREBUILD":"tool","DM_SAVE_SYNC":"0"});
                if zero {
                    flags["DM_PSO_PREBUILD_DEPTH"] = json!("zero");
                }
                Ok(json!([split_pairs(&work, &supplemental), flags]))
            }
        }
    }
}

// Keep split staging and its dependencies in the CLI. The in-process
// caller uses an uninhabited action type and accepts only library work.
#[derive(Deserialize)]
pub(crate) struct Job<A>(Request<A>);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request<A> {
    Split {
        action: A,
    },
    Nvn(Nvn),
    NvnResult {
        lib: PathBuf,
        log: PathBuf,
    },
    CacheNote {
        log: String,
    },
    Layer {
        input: Layer,
        finish: bool,
        #[serde(default)]
        schedule: bool,
    },
    Gpus {
        gpus: String,
    },
    Pso(Pso),
    Archive {
        out: PathBuf,
    },
    Watch {
        path: PathBuf,
    },
    PsoLine {
        line: String,
    },
    Prebuild {
        work: PathBuf,
        pairs: PathBuf,
        supplemental: PathBuf,
        zero: bool,
    },
    PrebuildLine {
        line: String,
    },
}
