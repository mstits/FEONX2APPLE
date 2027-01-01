// SPDX-License-Identifier: MIT
//! Offline Metal tool policy, including the distinction between an
//! isolatable compiler error and a full scratch volume. During compilation
//! share the active retry pipe, even when a group needs many trials.
use crate::{
    files::lines,
    pso_archive::validate_arch,
    pso_compiler::{Pipe, log_tail},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
};

const GIB: u64 = 1 << 30;

fn sdk(platform: &str) -> &'static str {
    if platform == "ios" {
        "iphoneos"
    } else {
        "macosx"
    }
}

fn unlink(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    }
}

fn temporary(name: &[u8]) -> bool {
    name.starts_with(b"translate-")
        || name.ends_with(b".airp")
        || ((name.starts_with(b"multiple-functions-input-") || name.starts_with(b"specialize-"))
            && name.ends_with(b".metallib"))
        || (name.starts_with(b"function-constants-specialization-") && name.ends_with(b".airc"))
        || (name.starts_with(b"applegpu-nt-") && name.ends_with(b".out"))
}

fn clear(folder: &Path) -> Result<()> {
    let entries = match folder.read_dir() {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if temporary(entry.file_name().as_encoded_bytes()) {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                unlink(&entry.path())?;
            }
        }
    }
    Ok(())
}

fn complete(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
}

#[derive(Deserialize)]
struct Trial {
    script: PathBuf,
    dst: PathBuf,
    work: PathBuf,
    arch: String,
    platform: String,
    osmin: String,
    count: u64,
}

#[derive(Deserialize)]
struct Pieces {
    paths: Vec<PathBuf>,
    dst: PathBuf,
    work: PathBuf,
    arch: String,
    platform: String,
}

enum TrialResult {
    Complete,
    Retry(String),
    Exit(String),
}

impl Trial {
    fn invoke(self, pipe: &mut Pipe<'_>) -> Result<TrialResult> {
        let Self {
            script,
            dst,
            work,
            arch,
            platform,
            osmin,
            count,
        } = self;
        validate_arch(&arch)?;
        unlink(&dst)?;
        clear(&work)?;
        let need = count
            .checked_mul(96 << 10)
            .context("Metal scratch size overflow")?
            .max(2 * GIB);
        let free: u64 = pipe.call(("tool", "free", &work))?;
        if free < need {
            return Ok(TrialResult::Exit(format!(
                "[RED] pso_offline: {:.1} GB free on the volume of {}, metal-tt needs about {:.0} GB for {count} bases: free some space and run again",
                free as f64 / GIB as f64,
                work.display(),
                need as f64 / GIB as f64
            )));
        }
        let log = work.join(format!("metal-tt.{arch}.log"));
        let cmd = json!([
            "xcrun",
            "-sdk",
            sdk(&platform),
            "metal-tt",
            "-arch",
            arch,
            format!("-{platform}-version-min"),
            osmin,
            script,
            "-o",
            dst
        ]);
        let status: i32 = pipe.call(("tool", "run", cmd, &log, &work, "w"))?;
        if status == 0 && complete(&dst) {
            return Ok(TrialResult::Complete);
        }
        // Check physical free space before removing failed compiler outputs.
        // APFS's reclaimable bytes are only useful for the initial estimate.
        let free: u64 = pipe.call(("tool", "raw", &work))?;
        clear(&work)?;
        unlink(&dst)?;
        let message = format!("[RED] pso_offline: metal-tt failed for {arch} (exit {status})");
        let tail = log_tail(&log)?;
        Ok(if free < GIB {
            TrialResult::Exit(format!(
                "{message} ({:.1} GB free on the volume of {} when it failed: likely out of disk space): {tail}",
                free as f64 / GIB as f64,
                work.display()
            ))
        } else {
            TrialResult::Retry(format!("{message}: {tail}"))
        })
    }
}

impl Pieces {
    fn merge(self, pipe: &mut Pipe<'_>) -> Result<Option<String>> {
        let Self {
            paths,
            dst,
            work,
            arch,
            platform,
        } = self;
        validate_arch(&arch)?;
        if let [only] = paths.as_slice() {
            fs::rename(only, dst)?;
            return Ok(None);
        }
        let log = work.join(format!("metal-pack.{arch}.log"));
        let mut cmd: Vec<PathBuf> = [
            "xcrun",
            "-sdk",
            sdk(&platform),
            "metal-pack",
            "-nthreads",
            "1",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        cmd.extend(paths);
        cmd.extend([PathBuf::from("-o"), dst.clone()]);
        let status: i32 = pipe.call(("tool", "run", cmd, &log, &work, "a"))?;
        if status == 0 && complete(&dst) {
            return Ok(None);
        }
        unlink(&dst)?;
        Ok(Some(format!(
            "[RED] pso_offline: metal-pack failed for {arch} (exit {status}): {}",
            log_tail(&log)?
        )))
    }
}

impl Pipe<'_> {
    pub(super) fn trial(&mut self, message: impl Serialize) -> Result<Option<String>> {
        let trial: Trial = self.call(message)?;
        match trial.invoke(self)? {
            TrialResult::Complete => Ok(None),
            TrialResult::Retry(why) => Ok(Some(why)),
            TrialResult::Exit(why) => {
                self.send(("tool", "exit", &why))?;
                bail!("{why}")
            }
        }
    }

    pub(super) fn pieces(&mut self, message: impl Serialize) -> Result<()> {
        let pieces: Pieces = self.call(message)?;
        if let Some(why) = pieces.merge(self)? {
            bail!("{why}");
        }
        Ok(())
    }

    // Keep rename and copyfile as injectable I/O. A failed cross-volume
    // copy must preserve both the original archive and the previous target.
    pub(super) fn publish(&mut self, src: &Path, dst: &Path) -> Result<()> {
        let parent = dst.parent().context("Missing Metal output folder")?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        fs::create_dir_all(parent)?;
        if self.call::<bool>(("tool", "replace", src, dst))? {
            return Ok(());
        }
        let stage = tempfile::NamedTempFile::new_in(parent)?;
        let failure: Option<String> = self.call(("tool", "copy", src, stage.path()))?;
        if let Some(why) = failure {
            bail!("{why}");
        }
        stage.persist(dst)?;
        unlink(src)
    }
}

#[derive(Deserialize)]
struct Space {
    roots: [String; 2],
    need: u64,
}

impl Space {
    fn choose(&self, pipe: &mut Pipe<'_>) -> Result<Option<PathBuf>> {
        for root in &self.roots {
            if !root.is_empty() && Path::new(root).is_dir() {
                let bytes: Option<u64> = pipe.call(("tool", "candidate", root))?;
                if bytes.is_some_and(|free| free >= self.need) {
                    return Ok(Some(root.into()));
                }
            }
        }
        Ok(None)
    }
}

#[derive(Deserialize)]
struct Lease {
    work: PathBuf,
    fs: String,
    name: String,
    space: Space,
}

#[derive(Default)]
struct Scratch {
    root: Option<tempfile::TempDir>,
    warned: bool,
}

impl Scratch {
    fn warn(&mut self, pipe: &mut Pipe<'_>, message: String) -> Result<()> {
        if !self.warned {
            self.warned = true;
            pipe.call::<()>(("tool", "say", format!("[RED] pso_offline: {message}")))?;
        }
        Ok(())
    }

    fn lease(&mut self, pipe: &mut Pipe<'_>, lease: Lease) -> Result<Option<PathBuf>> {
        let Lease {
            work,
            fs,
            name,
            space,
        } = lease;
        ensure!(
            Path::new(&name)
                .file_name()
                .is_some_and(|s| s == name.as_str()),
            "Invalid Metal scratch name"
        );
        let needed = space.need as f64 / GIB as f64;
        if let Some(root) = &self.root {
            let free: u64 = pipe.call(("tool", "free", root.path()))?;
            if free < space.need {
                self.warn(pipe, format!("local scratch ({}) has less than {needed:.1} GB free: {name} runs on {fs} ({}) and may hang on a network share",
                    root.path().display(), work.display()))?;
                return Ok(None);
            }
        } else {
            let Some(base) = space.choose(pipe)? else {
                self.warn(pipe, format!("{} is on {fs} and neither WORK nor {} has {needed:.1} GB free for local scratch: metal-tt works on {fs} and may hang on a network share",
                    work.display(), space.roots[1]))?;
                return Ok(None);
            };
            let root = tempfile::Builder::new()
                .prefix("pso_offline-")
                .tempdir_in(std::path::absolute(base)?)?;
            pipe.call::<()>((
                "tool",
                "say",
                format!(
                    "pso_offline: {} is on {fs}: compiler scratch runs locally ({})",
                    work.display(),
                    root.path().display()
                ),
            ))?;
            self.root = Some(root);
        }
        let root = self.root.as_ref().context("Missing Metal scratch folder")?;
        let path = root.path().join(name);
        if let Err(e) = fs::remove_dir_all(&path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        fs::create_dir(&path)?;
        Ok(Some(path))
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Version { platform: String },
    Minimum { platform: String },
    Compile(Trial),
    Pack(Pieces),
    Clear { work: PathBuf },
    Publish { src: PathBuf, dst: PathBuf },
    Root(Space),
    Lease(Lease),
}

fn execute(pipe: &mut Pipe<'_>, scratch: &mut Scratch, request: Request) -> Result<()> {
    match request {
        Request::Version { platform } => {
            let cmd = ["xcrun", "-sdk", sdk(&platform), "metal-tt", "-version"];
            let (code, out, err): (i32, String, String) = pipe.call(("tool", "version", cmd))?;
            if code != 0 {
                let why = if err.is_empty() { out } else { err };
                return pipe.send(("exit", format!("[RED] pso_offline: metal-tt is not available ({}); install the Metal toolchain: xcodebuild -downloadComponent MetalToolchain", why.trim())));
            }
            pipe.send(("done", lines(out.trim()).next()))
        }
        Request::Minimum { platform } => {
            let cmd = if platform == "macos" {
                vec!["sw_vers", "-productVersion"]
            } else {
                vec!["xcrun", "-sdk", sdk(&platform), "--show-sdk-version"]
            };
            let output: String = pipe.call(("tool", "minimum", cmd))?;
            let major = output.trim().split('.').next().unwrap_or_default();
            pipe.send(("done", format!("{major}.0")))
        }
        Request::Compile(trial) => match trial.invoke(pipe)? {
            TrialResult::Complete => pipe.send(("done", ())),
            TrialResult::Retry(why) => pipe.send(("compile_failed", why)),
            TrialResult::Exit(why) => pipe.send(("exit", why)),
        },
        Request::Pack(pieces) => match pieces.merge(pipe)? {
            None => pipe.send(("done", ())),
            Some(why) => pipe.send(("isolate_failed", why)),
        },
        Request::Clear { work } => {
            clear(&work)?;
            pipe.send(("done", ()))
        }
        Request::Publish { src, dst } => {
            pipe.publish(&src, &dst)?;
            pipe.send(("done", ()))
        }
        Request::Root(space) => {
            let path = space.choose(pipe)?;
            pipe.send(("done", path))
        }
        Request::Lease(lease) => {
            let path = scratch.lease(pipe, lease)?;
            pipe.send(("done", path))
        }
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-tools");
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut scratch = Scratch::default();
    while !input.fill_buf()?.is_empty() {
        let mut pipe = Pipe::new(&mut input, &mut output);
        let request = pipe.read()?;
        if let Err(e) = execute(&mut pipe, &mut scratch, request) {
            pipe.send(("error", e.to_string()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_space_ends_the_active_compiler_without_an_isolation_retry() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path();
        let plan = json!({
            "script": path.join("test.json"), "work": path, "dst": path.join("test.partial"),
            "arch":"applegpu_test", "platform":"macos", "osmin":"26.0", "count":32768,
        });
        let input = format!("{plan}\n0\n");
        let mut bytes = input.as_bytes();
        let mut messages = Vec::new();
        let error = Pipe::new(&mut bytes, &mut messages)
            .trial(("trial", 32768))
            .unwrap_err();
        assert!(error.to_string().contains("needs about 3 GB"));
        let trace = String::from_utf8(messages)?;
        assert!(trace.contains(r#"["tool","exit","#));
        assert!(!trace.contains(r#"["tool","run","#));
        Ok(())
    }

    #[test]
    fn incomplete_cross_volume_copy_preserves_both_archives() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let src = tmp.path().join("new");
        let dst = tmp.path().join("published");
        fs::write(&src, b"new data")?;
        fs::write(&dst, b"previous data")?;
        let mut input = b"false\nnul".as_slice();
        let mut output = Vec::new();
        assert!(
            Pipe::new(&mut input, &mut output)
                .publish(&src, &dst)
                .is_err()
        );
        assert_eq!(fs::read(src)?, b"new data");
        assert_eq!(fs::read(dst)?, b"previous data");
        assert_eq!(tmp.path().read_dir()?.count(), 2);
        Ok(())
    }

    #[test]
    fn cleanup_leaves_unrelated_directories_and_symlink_targets_alone() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let work = tmp.path().join("work");
        let keep = tmp.path().join("keep");
        fs::create_dir_all(work.join("unrelated"))?;
        fs::create_dir(&keep)?;
        fs::write(keep.join("data"), b"kept")?;
        std::os::unix::fs::symlink(&keep, work.join("translate-link"))?;
        clear(&work)?;
        assert_eq!(fs::read(keep.join("data"))?, b"kept");
        assert!(work.join("unrelated").is_dir());
        assert!(!work.join("translate-link").exists());
        Ok(())
    }
}
