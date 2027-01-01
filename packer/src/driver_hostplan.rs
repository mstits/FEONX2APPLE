//! File staging and results between the Mac driver's external callbacks.
//! The Python runner still owns the process group and the live environment.
//! Derive cleanup targets from the build directory, never from tool output.
use crate::{driver_fingerprint, driver_lib, shader_keys};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Text {
        file: PathBuf,
    },
    FontKey {
        source: PathBuf,
    },
    PrepareFonts {
        work: PathBuf,
        key: String,
    },
    PublishFonts {
        work: PathBuf,
        key: String,
    },
    Play {
        capture: PathBuf,
    },
    Probe {
        pack: PathBuf,
    },
    ProbeError {
        message: String,
    },
    Disabled,
    Pipeline {
        python: PathBuf,
        repo: PathBuf,
        logs: PathBuf,
        task: (String, PathBuf, Vec<String>, Option<String>),
    },
    Archive {
        work: PathBuf,
        logs: PathBuf,
        arch: String,
        failed: bool,
        size: Option<String>,
    },
    Settings {
        work: PathBuf,
    },
    AppLine {
        line: String,
        reused: bool,
    },
    Published {
        out: PathBuf,
        exists: bool,
        size: Option<u64>,
    },
}

// Path.read_text(errors="replace") uses universal newlines. Keep the
// environment-file diagnostic, including Python's quoted filename.
pub(crate) fn env_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|error| {
        let mut name = String::new();
        shader_keys::quoted(&mut name, &path.to_string_lossy());
        let detail = error.to_string();
        let detail = if let Some(code) = error.raw_os_error() {
            let reason = detail
                .strip_suffix(&format!(" (os error {code})"))
                .unwrap_or(&detail);
            format!("[Errno {code}] {reason}: {name}")
        } else {
            detail
        };
        anyhow::anyhow!("cannot read the environment file (--env-file / DM_ENV_FILE): {detail}")
    })?;
    Ok(String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

// The bridge normally turns failures into BuildError. Staging operations
// originally raised OSError subclasses, so preserve the OS code and filename.
pub(super) fn file_result(result: Result<Value>) -> Result<Value> {
    match result {
        Err(error) if error.is::<io::Error>() => {
            let cause = error.downcast_ref::<io::Error>().unwrap();
            Ok(json!({"errno":cause.raw_os_error().unwrap_or(libc::EIO), "path":error.to_string()}))
        }
        other => other,
    }
}

pub(super) fn at(path: &Path, result: io::Result<()>) -> Result<()> {
    result.with_context(|| path.to_string_lossy().into_owned())
}

pub(crate) fn run_paths(work: &Path, game: &Path, partial: bool, jit: bool) -> Result<Value> {
    let cwd = work.join("run");
    for subdir in ["save", "temp"] {
        let dir = cwd.join(subdir);
        at(&dir, fs::create_dir_all(&dir))?;
    }
    if partial {
        let marker = cwd.join("pso_archive_partial/prebuilt.tsv");
        at(&marker, missing_ok(fs::remove_file(&marker)))?;
    }
    Ok(json!(jit.then(|| game.join("jit_capture"))))
}

fn missing_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn discard(path: &Path) -> io::Result<()> {
    missing_ok(match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    })
}

// A stamp alone cannot certify a completed font build. Drop it before
// clearing the old folder and recreate it only after successful execution.
fn prepare_fonts(work: PathBuf, key: String) -> Result<bool> {
    let stamp = work.join("font.key");
    let font = work.join("font");
    if font.join("korean.ttf").is_file() {
        let hit = driver_fingerprint::Request::Reused {
            path: stamp.clone(),
            key: Some(key),
        }
        .plan()?;
        if !hit.is_null() {
            return Ok(false);
        }
    }
    at(&stamp, discard(&stamp))?;
    at(&font, discard(&font))?;
    at(&font, fs::create_dir_all(&font))?;
    Ok(true)
}

fn font_key(source: PathBuf) -> Value {
    let stat = source.metadata().ok().filter(fs::Metadata::is_file);
    let size = stat.as_ref().map(fs::Metadata::len);
    // int(st_mtime) truncates Python's floating-point timestamp toward zero.
    let mtime = stat.map(|s| (s.mtime() as f64 + s.mtime_nsec() as f64 * 1e-9) as i64);
    json!(["font", source, size, mtime])
}

fn archive(
    work: PathBuf,
    logs: PathBuf,
    arch: String,
    failed: bool,
    size: Option<String>,
) -> Value {
    let out = work.join("pso/mac");
    if failed {
        // shutil.rmtree(ignore_errors=True) leaves a symlink in place.
        if out.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            let _ = fs::remove_dir_all(out);
        }
        let log = logs.join("pso_offline_mac.log");
        let warning = format!(
            "[RED] pipeline archive: pso_offline.py failed (see {}); the app is packed without one and builds its pipeline bases on its first start (--gpu none skips this step)",
            log.display()
        );
        return json!(["failed, the app is packed without one", {"warn":true}, warning, null]);
    }
    match size {
        Some(size) => json!([format!("{arch}, {size}"), {}, null, out]),
        None => json!([
            "no archive to bundle",
            {},
            "pipeline archive: none (no shader pair, compute shader, or prewarm pipeline to bundle): the app builds what it needs on its first start",
            null
        ]),
    }
}

fn app_line(line: &str, reused: bool) -> Value {
    let reused =
        reused || line.starts_with("app: ") && line.ends_with(", reused (inputs unchanged)");
    let step = line
        .strip_prefix("step: ")
        .map(|s| s.trim_matches(|ch: char| ch.is_whitespace() || ('\x1c'..='\x1f').contains(&ch)));
    json!([step, reused])
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        file_result(self.stage())
    }

    fn stage(self) -> Result<Value> {
        Ok(match self {
            Self::Text { file } => json!(env_text(&file)?),
            Self::FontKey { source } => font_key(source),
            Self::PrepareFonts { work, key } => json!(prepare_fonts(work, key)?),
            Self::PublishFonts { work, key } => {
                let stamp = work.join("font.key");
                at(&stamp, fs::write(&stamp, format!("{key}\n")))?;
                Value::Null
            }
            Self::Play { capture } => {
                let play = capture.join("play");
                at(&play, fs::create_dir_all(&play))?;
                json!(play)
            }
            Self::Probe { pack } => {
                let dm = pack
                    .ancestors()
                    .nth(2)
                    .context("Missing Mac tools folder")?;
                json!([dm.join("host/feo-compile"), "gpu-architecture"])
            }
            Self::ProbeError { message } => json!(format!(
                "Cannot determine GPU architecture ({message}). Use --gpu to name it or none to skip the pipeline archive"
            )),
            Self::Disabled => json!(
                "pipeline archive: none (--gpu none): the app builds the pipeline bases on its first start"
            ),
            Self::Pipeline {
                python,
                repo,
                logs,
                task: (arch, out, args, warning),
            } => {
                let mut command = vec![python, repo.join("dm/gfx/tools/pso_offline.py")];
                command.extend(args.into_iter().map(PathBuf::from));
                json!({
                    "command":command, "log":logs.join("pso_offline_mac.log"), "warning":warning,
                    "arch":arch, "out":out, "step":format!("{arch} (metal-tt, minutes when its inputs changed)")
                })
            }
            Self::Archive {
                work,
                logs,
                arch,
                failed,
                size,
            } => archive(work, logs, arch, failed, size),
            Self::Settings { work } => {
                let app = work.join("app");
                at(&app, fs::create_dir_all(&app))?;
                Value::Null
            }
            Self::AppLine { line, reused } => app_line(&line, reused),
            Self::Published { out, exists, size } => {
                ensure!(exists, "no app at {}", out.display());
                let name = out
                    .file_name()
                    .context("Missing app name")?
                    .to_string_lossy();
                let note = size
                    .map(driver_lib::bytes)
                    .unwrap_or_else(|| "reused (inputs unchanged)".into());
                json!(format!("{name}, {note}"))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        time::{Duration, UNIX_EPOCH},
    };

    fn ask(data: Value) -> Result<Value> {
        serde_json::from_value::<Request>(data)?.plan()
    }

    fn mac(data: Value) -> Result<Value> {
        serde_json::from_value::<crate::driver_app::Request>(data)?.plan()
    }

    #[test]
    fn font_cache_publication() -> Result<()> {
        let root = tempfile::tempdir()?;
        let work = root.path().join("w");
        let other = root.path().join("retained");
        fs::create_dir(&other)?;
        fs::create_dir(&work)?;
        let source = root.path().join("source");
        let stamp = work.join("font.key");
        let font = work.join("font");
        for n in 0..256u64 {
            let key = format!("font-{n}");
            let mtime = 1_000_000 + n;
            if n & 1 != 0 {
                fs::write(&source, vec![42; n as usize])?;
                fs::File::open(&source)?.set_modified(UNIX_EPOCH + Duration::new(mtime, 101))?;
            } else {
                missing_ok(fs::remove_file(&source))?;
            }
            assert_eq!(
                ask(json!({"op":"font_key","source":source}))?,
                json!([
                    "font",
                    source,
                    (n & 1 != 0).then_some(n),
                    (n & 1 != 0).then_some(mtime)
                ])
            );
            discard(&font)?;
            discard(&stamp)?;
            if n & 2 != 0 {
                symlink(&other, &font)?;
            } else {
                fs::create_dir(&font)?;
            }
            missing_ok(fs::remove_file(font.join("korean.ttf")))?;
            fs::write(other.join("kept"), "unchanged")?;
            if n & 4 != 0 {
                fs::write(font.join("korean.ttf"), "")?;
            }
            if n & 8 != 0 {
                fs::write(&stamp, format!("{key}\r\nnote\n"))?;
            } else if n & 16 != 0 {
                symlink(&other, &stamp)?;
            }
            let hit = n & 12 == 12;
            assert_eq!(
                ask(json!({"op":"prepare_fonts","work":work,"key":key}))?,
                !hit
            );
            assert!(font.is_dir());
            assert_eq!(stamp.exists(), hit);
            assert_eq!(font.is_symlink(), hit && n & 2 != 0);
            assert_eq!(fs::read_to_string(other.join("kept"))?, "unchanged");
            if !hit {
                // Failure in the command leaves no stamp. A retry must build again.
                assert!(prepare_fonts(work.clone(), key.clone())?);
                fs::write(font.join("korean.ttf"), "")?;
                ask(json!({"op":"publish_fonts","work":work,"key":key}))?;
                assert_eq!(fs::read_to_string(&stamp)?, format!("{key}\n"));
                assert!(!prepare_fonts(work.clone(), key)?);
            }
        }
        Ok(())
    }

    #[test]
    fn launch_paths_and_switches() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let work = dir.path();
        let marker = work.join("run/pso_archive_partial/prebuilt.tsv");
        fs::create_dir_all(marker.parent().unwrap())?;
        let missing = env_text(&work.join("missing file"))
            .unwrap_err()
            .to_string();
        assert!(missing.contains("[Errno 2]") && missing.ends_with("missing file'"));
        for i in 0..256 {
            let partial = i & 1 != 0;
            let jit = i & 2 != 0;
            let game = work.join(format!("Game {i}"));
            let error = mac(json!({"op":"environment","work":game}))?;
            assert_eq!(
                error,
                json!({"errno":libc::ENOENT,"path":game.join("build_env.txt")})
            );
            let collision = work.join(format!("collision {i}"));
            fs::create_dir(&collision)?;
            fs::write(collision.join("app"), "occupied")?;
            assert_eq!(
                ask(json!({"op":"settings","work":collision}))?,
                json!({"errno":libc::EEXIST,"path":collision.join("app")})
            );
            if i & 4 != 0 {
                fs::write(&marker, "old")?;
            } else {
                missing_ok(fs::remove_file(&marker))?;
            }
            let capture =
                mac(json!({"op":"run_paths","game":game,"work":work,"partial":partial,"jit":jit}))?;
            assert!(work.join("run/save").is_dir() && work.join("run/temp").is_dir());
            assert_eq!(marker.exists(), !partial && i & 4 != 0);
            assert_eq!(capture, json!(jit.then(|| game.join("jit_capture"))));
            if jit {
                let version = game.join("jit_capture/version");
                let play = ask(json!({"op":"play","capture":version}))?;
                assert_eq!(play, json!(version.join("play")));
                assert!(version.join("play").is_dir());
            }
            let file = work.join("options");
            let mut input = format!("X=old\rDM_MOTION=1\r\nX={i}\nY=").into_bytes();
            input.push(0xff);
            fs::write(&file, input)?;
            assert_eq!(env_text(&file)?, format!("X=old\nDM_MOTION=1\nX={i}\nY=�"));
            assert_eq!(
                mac(json!({"op":"environment","file":file}))?,
                json!([["X", i.to_string()], ["DM_MOTION", "1"], ["Y", "�"]])
            );
            let path = mac(json!({"op":"environment","work":work,"file":file}))?;
            assert_eq!(path, json!(work.join("build_env.txt")));
            assert_eq!(
                fs::read_to_string(path.as_str().unwrap())?,
                format!("X={i}\nDM_MOTION=0\nY=�\n")
            );
        }
        Ok(())
    }

    #[test]
    fn pipeline_and_app_reports() -> Result<()> {
        let root = tempfile::tempdir()?;
        let work = root.path();
        let out = work.join("pso/mac");
        let retained = work.join("retained");
        fs::create_dir_all(&retained)?;
        for i in 0..256 {
            let arch = format!("g{i}");
            let repo = work.join(format!("r {i}"));
            let pack = repo.join("dm/mac/feo-pack");
            let logs = work.join(format!("logs {i}"));
            assert_eq!(
                ask(json!({"op":"probe","pack":pack}))?,
                json!([repo.join("dm/host/feo-compile"), "gpu-architecture"])
            );
            let warning = (i & 1 != 0).then_some("warning");
            let status = ask(
                json!({"op":"pipeline","python":"py","repo":repo,"logs":logs,"task":[arch,out,["--gpu",arch],warning]}),
            )?;
            assert_eq!(status["warning"], json!(warning));
            assert_eq!(status["log"], json!(logs.join("pso_offline_mac.log")));
            assert_eq!(
                status["command"],
                json!([
                    "py",
                    repo.join("dm/gfx/tools/pso_offline.py"),
                    "--gpu",
                    arch
                ])
            );
            let failed = i & 2 != 0;
            let linked = i & 4 != 0;
            let size = (i & 8 != 0).then(|| format!("{i} KB"));
            fs::create_dir_all(work.join("pso"))?;
            discard(&out)?;
            if linked {
                symlink(&retained, &out)?;
            } else {
                fs::create_dir(&out)?;
            }
            fs::write(out.join("test"), "synthetic")?;
            let end = ask(
                json!({"op":"archive","work":work,"logs":logs,"arch":arch,"failed":failed,"size":size}),
            )?;
            assert_eq!(out.exists(), !failed || linked);
            assert!(retained.is_dir());
            assert_eq!(end[1]["warn"] == true, failed);
            assert_eq!(end[3], json!((!failed && size.is_some()).then_some(&out)));
            if failed {
                assert!(
                    end[2]
                        .as_str()
                        .unwrap()
                        .contains(status["log"].as_str().unwrap())
                );
            }
            let text = format!("step: \x1c  building {i}\u{2028}");
            assert_eq!(
                app_line(&text, false),
                json!([format!("building {i}"), false])
            );
            let reused = i & 16 != 0;
            let line = if reused {
                "app: fixture, reused (inputs unchanged)"
            } else {
                "info: reused (inputs unchanged)"
            };
            let report = app_line(line, false);
            assert_eq!(report, json!([null, reused]));
            assert_eq!(app_line("other", reused), report);
            ask(json!({"op":"settings","work":work}))?;
            assert!(work.join("app").is_dir());
            let exists = i & 32 != 0;
            let result = ask(
                json!({"op":"published","out":"Game.app","exists":exists,"size":(!reused).then_some(i*1024)}),
            );
            if exists {
                let note = if reused {
                    "reused (inputs unchanged)".into()
                } else {
                    format!("{i}.0 KB")
                };
                assert_eq!(result?, format!("Game.app, {note}"));
            } else {
                assert_eq!(result.unwrap_err().to_string(), "no app at Game.app");
            }
        }
        Ok(())
    }
}
