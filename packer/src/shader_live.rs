//! Translate one NVN1 shader submitted by the Mac host. The Python entry
//! supplies the same pinned profile / chain snapshot as the offline builder.
//! Keep the compiler and all temporary files away from the original profile.
use crate::{image_index::Image, shader_keys::hex};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write as _,
    fs::{self, File},
    io::{Read, Seek, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

struct Shader {
    stage: &'static str,
    name: &'static str,
    code: Vec<u8>,
    control: Vec<u8>,
}

fn word(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..)?
        .first_chunk()
        .copied()
        .map(u32::from_le_bytes)
}

impl Shader {
    fn read(request: &Path, key: &str, skip: (usize, usize)) -> Result<Self> {
        let control = fs::read(request.join("control"))?;
        let code = fs::read(request.join("code"))?;
        let magic = word(&control, 0) == Some(0x9876_1234);
        let ampere = control.len() >= 0x48 && magic && word(&control, 4) == Some(0xc9);
        let unsupported = "the runtime compiler currently accepts NVN1 vertex and pixel shaders";
        ensure!(
            !ampere && word(&code, 0) == Some(0x1234_5678),
            "{unsupported}"
        );
        let sph = word(&code, 0x30).context(unsupported)?;
        let (stage, name) = match (sph >> 10) & 15 {
            0 if sph & 31 == 1 => ("vs", "vertex"),
            1 => ("vs", "vertex"),
            5 => ("ps", "pixel"),
            _ => bail!("{unsupported}"),
        };
        // shader_binary.ctl_len covers SDKs with shorter control sections.
        let size = match word(&control, 0x20) {
            Some(n @ 0x760..0x880) => n as usize,
            _ => 0x880,
        };
        ensure!(magic && control.len() >= size, "bad control section");
        ensure!(
            word(&control, 0x704).map(|n| n as usize) == Some(code.len()),
            "control +0x704 does not match the code area length"
        );
        let mut prefix = control[..size].to_vec();
        if let Some(end) = skip.0.checked_add(skip.1)
            && end <= size
        {
            prefix[skip.0..end].fill(0);
        }
        let digest = Sha256::new()
            .chain_update(prefix)
            .chain_update(&code)
            .finalize();
        ensure!(
            hex(&digest[..8]) == key,
            "shader bytes differ from the NVN program key"
        );
        Ok(Self {
            stage,
            name,
            code,
            control,
        })
    }

    fn stage(&self, work: &Path, profile: &Path, key: &str) -> Result<PathBuf> {
        let dest = work.join(profile.file_name().context("Missing profile name")?);
        fs::create_dir(&dest)?;
        for file in ["game.tsv", "shader_facts.tsv", "bf_want.tsv"] {
            let source = profile.join(file);
            if file == "game.tsv" || source.is_file() {
                let mut input = File::open(source)?;
                std::io::copy(&mut input, &mut File::create(dest.join(file))?)?;
            }
        }
        let file = format!("{}_live.bin", self.stage);
        fs::write(
            dest.join("shader_map.tsv"),
            format!("{file}\t0\t{}\t{key}\t/live\n", self.name),
        )?;
        File::create(dest.join("shader_pairs.tsv"))?;
        let mut header = [0; 0x38];
        header[..8].copy_from_slice(b"BTCDBTCD");
        for (i, slot) in header[8..16].iter_mut().enumerate() {
            *slot = u8::from_str_radix(&key[i * 2..i * 2 + 2], 16)?;
        }
        header[0x28..0x2c].copy_from_slice(&u32::try_from(self.control.len())?.to_le_bytes());
        header[0x2c..0x30].copy_from_slice(&u32::try_from(self.code.len())?.to_le_bytes());
        let mut out = File::create(work.join(file))?;
        out.write_all(&header)?;
        out.write_all(&self.code)?;
        out.write_all(&self.control)?;
        Ok(dest)
    }
}

struct Compile {
    status: ExitStatus,
    stdout: File,
    stderr: File,
}

fn compile(py: &Path, profile: &Path, work: &Path, key: &str, source: bool) -> Result<Compile> {
    let exe = env::current_exe()?;
    let builder = exe
        .parent()
        .and_then(Path::parent)
        .context("Missing dm directory")?
        .join("gfx/tools/dmsh_build.py");
    // Anonymous files avoid a pipe deadlock when the translator is verbose.
    let stdout = tempfile::tempfile_in(work)?;
    let stderr = tempfile::tempfile_in(work)?;
    let mut child = Command::new(py)
        .arg("-B")
        .arg(builder)
        .arg(work)
        .arg(work.join("libraries"))
        .arg(key)
        .env("DM_GAME", profile)
        .env("DMSH_TARGETS", "mac")
        .env("J", "1")
        .env("DMSH_PROCS", "0")
        .env("DMSH_SOURCE_ONLY", if source { "1" } else { "0" })
        .env_remove("IOSOUT")
        .env_remove("DMSH_CAS")
        .env_remove("DMSH_PREFILL")
        .env_remove("DMSH_PROGRESS")
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut delay = Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Compile {
                status,
                stdout,
                stderr,
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            child.wait()?;
            bail!("runtime translation timed out after 120 seconds");
        }
        thread::sleep(remaining.min(delay));
        delay = (delay * 2).min(Duration::from_millis(10));
    }
}

impl Compile {
    fn check(&mut self, data: Option<&Vec<u8>>) -> Result<()> {
        let report: Vec<Value> = data
            .map(|v| serde_json::from_slice(v))
            .transpose()?
            .unwrap_or_default();
        if self.status.success() && report.first().is_some_and(|row| row["st"] == "ok") {
            return Ok(());
        }
        let mut text = String::new();
        let reason = if let Some(row) = report.first() {
            row["err"].as_str().unwrap_or_default()
        } else {
            let file = if self.stderr.metadata()?.len() > 0 {
                &mut self.stderr
            } else {
                &mut self.stdout
            };
            file.rewind()?;
            file.read_to_string(&mut text)?;
            let trimmed = text.trim();
            let start = trimmed.char_indices().nth_back(799).map_or(0, |(i, _)| i);
            &trimmed[start..]
        };
        if reason.is_empty() {
            bail!("translation failed");
        }
        bail!("{reason}")
    }
}

// match shader_lib.view: a stamped directory supersedes a packed image.
fn collect(folder: &Path, key: &str, suffix: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let image = folder.with_extension("img");
    let prefix = format!("{key}_");
    let take = |s: &str| {
        s == "_b_build.json"
            || s.starts_with(&prefix) && (s.ends_with(".json") || s.ends_with(suffix))
    };
    let mut files = Vec::new();
    if image.is_file() && !folder.join("inputs.tsv").is_file() {
        let img = Image::from_file(File::open(&image)?, &image, u64::MAX)?;
        let root = img.entry(0);
        for i in root.start..root.start + root.size {
            let entry = img.entry(i as usize);
            let name = str::from_utf8(entry.name)?;
            if take(name) {
                ensure!(
                    !entry.damaged && !entry.directory,
                    "Invalid shader entry {name}"
                );
                let mut data = Vec::new();
                data.try_reserve_exact(entry.size as usize)?;
                data.resize(entry.size as usize, 0);
                img.file.read_exact_at(&mut data, entry.start)?;
                files.push((name.to_owned(), data));
            }
        }
    } else if folder.is_dir() {
        for item in fs::read_dir(folder)? {
            let item = item?;
            let name = item.file_name();
            let name = name.to_str().context("Invalid shader filename")?;
            if take(name) {
                files.push((name.to_owned(), fs::read(item.path())?));
            }
        }
    }
    Ok(files)
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().context("Invalid live shader argument")
}

fn tag(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn output(stage: &str, result: &Path) -> Result<String> {
    // Match json.dumps including the spaces and UTF-16 escapes of the request
    // file the host consumes. serde_json handles quotes and control codes.
    let mut path = String::new();
    for c in serde_json::to_string(text(result)?)?.chars() {
        if c < '\u{7f}' {
            path.push(c)
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(path, "\\u{unit:04x}")?;
            }
        }
    }
    Ok(format!("{{\"stage\": \"{stage}\", \"directory\": {path}}}"))
}

fn translate(args: &[PathBuf]) -> Result<String> {
    let [
        py,
        profile,
        cache,
        chain,
        current,
        inputs,
        request,
        key,
        offset,
        count,
    ] = args
    else {
        bail!("Invalid shader-live arguments");
    };
    let (chain, current, inputs, key) = (text(chain)?, text(current)?, text(inputs)?, text(key)?);
    ensure!(
        chain == current,
        "Mac host expects shader chain {chain}, compiler is {current}"
    );
    ensure!(tag(chain) && tag(inputs), "Invalid shader version");
    let shader = Shader::read(
        request,
        key,
        (text(offset)?.parse()?, text(count)?.parse()?),
    )?;
    let source = env::var_os("DM_NVN_RUNTIME_SOURCE").is_some_and(|flag| flag == "1");
    let dir = cache
        .join(if source { "source" } else { "library" })
        .join(chain)
        .join(inputs);
    fs::create_dir_all(&dir)?;
    let result = dir.join(key);
    let suffix = if source {
        ".runtime.metal"
    } else {
        ".metallib"
    };
    let product = format!("{key}_b{suffix}");
    let reflection = format!("{key}_b.json");
    let ready = |p: &Path| p.join(&reflection).is_file() && p.join(&product).is_file();
    if !ready(&result) {
        let tmp = tempfile::Builder::new().prefix("stage-").tempdir_in(dir)?;
        let work = tmp.path();
        let stage = shader.stage(work, profile, key)?;
        let mut run = compile(py, &stage, work, key, source)?;
        let folder = work.join("libraries").join(format!("b-{chain}"));
        let mut files = collect(&folder, key, suffix)?;
        let report = files
            .iter()
            .position(|(name, _)| name == "_b_build.json")
            .map(|i| files.swap_remove(i).1);
        run.check(report.as_ref())?;
        let staged = work.join("ready");
        fs::create_dir(&staged)?;
        for (name, data) in files {
            fs::write(staged.join(name), data)?;
        }
        ensure!(
            ready(&staged),
            "translation did not produce a library and reflection"
        );
        if let Err(error) = fs::rename(staged, &result)
            && !ready(&result)
        {
            return Err(error.into());
        }
    }
    output(shader.name, &result)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [mode, args @ ..] = args else {
        bail!("Missing shader-live output")
    };
    let host = mode == Path::new("host");
    ensure!(
        host || mode == Path::new("api"),
        "Invalid shader-live output"
    );
    let publish = || -> Result<()> {
        let result = translate(args)?;
        if host {
            fs::write(args[6].join("result.json"), result)?;
        } else {
            println!("{result}");
        }
        Ok(())
    };
    if let Err(error) = publish() {
        if host && let Some(key) = args.get(7) {
            eprint!("[RED] NVN runtime translation of {}: ", key.display());
        }
        eprintln!("{error}");
        std::process::exit(1);
    }
    Ok(())
}
