//! Whole-library conversion probe. ShaderTools uses its default queries here,
//! so a successful Metal compile is only a measure of convertibility.
use crate::shader_keys::{hex, quoted};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{LazyLock, Mutex},
    thread,
};

struct Job {
    key: String,
    name: String,
    code: Vec<u8>,
    stage: &'static str,
    error: String,
}

fn jobs(dir: &Path) -> Result<Vec<Job>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid package filename"))?;
        if name.ends_with(".bin") {
            names.push(name);
        }
    }
    names.sort_unstable();
    let mut seen = HashSet::new();
    let mut jobs = Vec::new();
    // Match non-overlapping records, skipping any prefix before the first one.
    let marker = regex::bytes::Regex::new("BTCDBTCD")?;
    for name in names {
        let bytes = fs::read(dir.join(&name))?;
        let mut starts = marker.find_iter(&bytes).map(|m| m.start()).peekable();
        while let Some(start) = starts.next() {
            let b = &bytes[start..starts.peek().copied().unwrap_or(bytes.len())];
            let size = u32::from_le_bytes(
                b.get(0x28..0x2c)
                    .with_context(|| format!("Short record in {name} at {start}"))?
                    .try_into()?,
            ) as usize;
            let body = b.get(0x38..).unwrap_or_default();
            let (code, control) = match body.windows(4).position(|w| w == [0x34, 0x12, 0x76, 0x98])
            {
                Some(pos) => (&body[..pos], &body[pos..(pos + size).min(body.len())]),
                // A missing control magic gave find() == -1 in the original.
                // Preserve both slices, including an oversized control length.
                None => (
                    b.get(0x38..b.len() - 1).unwrap_or_default(),
                    if size > b.len() {
                        &b[b.len() - 1..]
                    } else {
                        &[][..]
                    },
                ),
            };
            let hash: [u8; 8] = Sha256::digest(control)[..8].try_into()?;
            if seen.insert(hash) {
                let code = if name.starts_with("cs_") {
                    code
                } else {
                    code.get(0x30..).unwrap_or_default()
                };
                jobs.push(Job {
                    key: hex(&hash),
                    name: name.clone(),
                    code: code.to_vec(),
                    stage: "ok",
                    error: String::new(),
                });
            }
        }
    }
    Ok(jobs)
}

fn first_error(output: Output) -> Result<String> {
    static PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/[^ :]*/").unwrap());
    let mut text = String::from_utf8(output.stdout)?;
    text.push_str(str::from_utf8(&output.stderr)?);
    let space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let lines = [
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    for line in text.split(lines) {
        let lower = line.to_lowercase();
        if lower.contains("error") || lower.contains("exception") {
            return Ok(PATH
                .replace_all(line.trim_matches(space), "")
                .chars()
                .take(160)
                .collect());
        }
    }
    let last = text
        .trim_matches(space)
        .rsplit(lines)
        .next()
        .unwrap_or_default();
    Ok(if last.is_empty() {
        "(no output)".into()
    } else {
        last.chars().take(160).collect()
    })
}

struct Tools<'a> {
    shader: &'a Path,
    cross: PathBuf,
    minimum: String,
}

impl<'a> Tools<'a> {
    fn load(shader: &'a Path) -> Result<Self> {
        // feo-pack and min_os.mk are neighbours in the installed dm/mac.
        let exe = env::current_exe()?;
        let mac = exe.parent().context("Missing Mac tools directory")?;
        let gfx = mac
            .parent()
            .context("Missing dm directory")?
            .join("gfx/tools");
        let mk = fs::read_to_string(mac.join("min_os.mk"))?;
        let version = mk
            .split_once("MACOS_MIN := ")
            .and_then(|(_, v)| v.split_whitespace().next())
            .context("Missing MACOS_MIN")?;
        let cross = env::var_os("SPIRV_CROSS")
            .map(PathBuf::from)
            .unwrap_or_else(|| gfx.join("spirv_cross_bin/spirv-cross"));
        Ok(Self {
            shader,
            cross,
            minimum: format!("-mmacosx-version-min={version}"),
        })
    }

    fn convert(&self, job: &Job) -> Result<(&'static str, String)> {
        let work = tempfile::tempdir()?;
        let [bin, spv, msl, air] =
            ["c.bin", "c.spv", "c.metal", "c.air"].map(|n| work.path().join(n));
        fs::write(&bin, &job.code)?;
        let mut shader = Command::new(self.shader);
        shader.args(["--target-language", "Spirv", "--target-api", "Vulkan"]);
        if job.name.starts_with("cs_") {
            shader.arg("--compute");
        }
        let result = shader
            .args([&bin, &spv])
            .output()
            .context("Running ShaderTools")?;
        if !result.status.success() || !spv.exists() || spv.metadata()?.len() == 0 {
            return Ok(("spirv", first_error(result)?));
        }
        // CROSS_MSL from the installer's pinned dmsh_chain.py.
        let result = Command::new(&self.cross)
            .args([
                "--msl",
                "--msl-version",
                "30200",
                "--msl-argument-buffers",
                "--msl-texture-buffer-native",
            ])
            .arg(&spv)
            .arg("--output")
            .arg(&msl)
            .output()
            .context("Running spirv-cross")?;
        if !result.status.success() {
            return Ok(("msl", first_error(result)?));
        }
        let result = Command::new("xcrun")
            .args(["-sdk", "macosx", "metal", "-c"])
            .arg(&self.minimum)
            .arg(&msl)
            .arg("-o")
            .arg(&air)
            .output()
            .context("Running Metal compiler")?;
        if !result.status.success() {
            return Ok(("metal", first_error(result)?));
        }
        Ok(("ok", String::new()))
    }
}

fn convert(tools: Tools<'_>, jobs: &mut [Job], workers: usize) -> Result<()> {
    let count = workers.min(jobs.len());
    // Hand out unique mutable slots. No lock while compiling, and ties in
    // frequency tables still follow package order regardless of completion.
    let queue = Mutex::new(jobs.iter_mut());
    thread::scope(|scope| {
        let mut threads = Vec::new();
        for _ in 0..count {
            threads.push(
                thread::Builder::new().spawn_scoped(scope, || -> Result<()> {
                    loop {
                        let next = queue.lock().unwrap().next();
                        let Some(job) = next else { return Ok(()) };
                        (job.stage, job.error) = tools.convert(job)?;
                    }
                })?,
            );
        }
        for worker in threads {
            worker.join().expect("Shader worker panicked")?;
        }
        Ok(())
    })
}

fn common<'a>(values: impl Iterator<Item = &'a str>) -> Vec<(&'a str, usize)> {
    let mut indices = HashMap::new();
    let mut counts = Vec::new();
    for value in values {
        let i = *indices.entry(value).or_insert_with(|| {
            counts.push((value, 0));
            counts.len() - 1
        });
        counts[i].1 += 1;
    }
    counts.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    counts.truncate(12);
    counts
}

fn report(jobs: &[Job], out: &Path) -> Result<()> {
    let rows: Vec<_> = jobs
        .iter()
        .map(|j| [j.key.as_str(), &j.name, j.stage, &j.error])
        .collect();
    let mut file = BufWriter::new(fs::File::create(out.join("dryrun.json"))?);
    let indent = serde_json::ser::PrettyFormatter::with_indent(b"");
    rows.serialize(&mut serde_json::Serializer::with_formatter(
        &mut file, indent,
    ))?;
    file.flush()?;
    let total = jobs.len();
    ensure!(total != 0, "No distinct shaders");
    let [ok, spirv, msl, metal] = ["ok", "spirv", "msl", "metal"]
        .map(|stage| jobs.iter().filter(|j| j.stage == stage).count());
    let percent = (ok as f64 / total as f64) * 100.0;
    println!(
        "distinct shaders {total}: ok {ok} ({percent:.1}%), SPIR-V failed {spirv}, MSL failed {msl}, metal compile failed {metal}"
    );
    for stage in ["spirv", "msl", "metal"] {
        let failures = jobs.iter().filter(|j| j.stage == stage);
        for (error, count) in common(failures.clone().map(|j| j.error.as_str())) {
            println!("  [{stage}] {count:5}  {error}");
        }
        let names = common(failures.map(|j| j.name.as_str()));
        if !names.is_empty() {
            let mut by_file = Vec::new();
            for (name, count) in names {
                let mut repr = String::new();
                quoted(&mut repr, name);
                by_file.push(format!("{repr}: {count}"));
            }
            println!("  [{stage}] by file: {{{}}}", by_file.join(", "));
        }
    }
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [packages, shader, out, ..] = args else {
        bail!("usage: feo-pack shader-dryrun PACKAGES SHADERTOOLS OUT");
    };
    let tools = Tools::load(shader)?;
    fs::create_dir_all(out)?;
    let mut jobs = jobs(packages)?;
    let workers: usize = env::var("J")
        .unwrap_or_else(|_| "8".into())
        .trim()
        .parse()
        .context("Invalid J")?;
    ensure!(workers > 0, "J must be positive");
    convert(tools, &mut jobs, workers)?;
    report(&jobs, out)
}
