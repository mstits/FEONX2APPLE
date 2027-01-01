//! Process diagnostics, recoverable publication and scratch volume decisions.
//! Keep the process-group context, interrupts and injected filesystem calls
//! in the caller. Neither the driver cwd nor its environment is changed here.
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Outcome {
        tool: String,
        log: String,
        status: Option<i32>,
        fatal: bool,
        tail: Vec<String>,
        stragglers: Vec<(Option<u32>, String)>,
        drain: String,
    },
    Publish {
        dst: PathBuf,
        old: PathBuf,
    },
    Recover {
        dst: PathBuf,
        old: PathBuf,
    },
    RecoveryError {
        dst: String,
        old: String,
        cause: String,
        back: String,
    },
    AtomicText {
        path: PathBuf,
        text: String,
    },
    Scratch {
        tmp: String,
        root: String,
        fs: String,
        system_fs: String,
        available: Option<f64>,
        required: u32,
    },
    Lease {
        path: PathBuf,
    },
    Obsolete {
        root: String,
        amount: Option<String>,
        error: Option<String>,
    },
}

// Group.finish may report a successful or allowed exit while descendants
// still have the output pipe open. In that case warn and return one even if
// the original exit code was in the caller's allow list.
fn outcome(
    tool: &str,
    log: &str,
    status: Option<i32>,
    fatal: bool,
    tail: Vec<String>,
    stragglers: Vec<(Option<u32>, String)>,
    drain: &str,
) -> Value {
    let why = if let Some(code) = status {
        format!("{tool} exit code {code}")
    } else {
        let names = stragglers
            .into_iter()
            .map(|(pid, name)| match pid {
                Some(pid) => format!("{name} (pid {pid})"),
                None => name,
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{tool} exited, but {names} still ran {drain} s later and was stopped: what it writes may be incomplete"
        )
    };
    let mut output = vec![format!(
        "---- last lines of {log} ----\n{}",
        tail.concat().trim_end_matches('\n')
    )];
    let failure = if fatal {
        Some(format!("{why} (full output: {log})"))
    } else {
        if status.is_none() {
            output.push(format!("[RED] {why}"));
        }
        None
    };
    json!([status.unwrap_or(1), output, failure])
}

// An old output may be a dangling symlink. A second check after a failed
// rename is necessary even when the failure was an asynchronous interrupt.
fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

// Pairs index the caller's (temporary, destination, backup) paths. A missing
// destination denotes removal. Only the middle sequence is recoverable, so
// an interrupted cleanup can never replace a successfully published result.
fn publication(here: bool, aside: bool) -> Value {
    const NEW: usize = 0;
    const OUT: usize = 1;
    const OLD: usize = 2;
    let prepare = match (here, aside) {
        (true, true) => json!([[OLD, null]]),
        (false, true) => json!([[OLD, OUT]]),
        (false, false) => json!([[NEW, OUT]]),
        (true, false) => json!([]),
    };
    if !here && !aside {
        return json!([prepare, [], []]);
    }
    json!([prepare, [[OUT, OLD], [NEW, OUT]], [[OLD, null]]])
}

// NamedTempFile removes its partial file on every failing path, including
// persist errors. Preserve errno for the Python OSError subclass and retain
// the random source pathname for rename diagnostics.
fn atomic_text(path: &Path, text: &str) -> Value {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let failure = |err: io::Error, file: &Path, dest: Option<&Path>| {
        let errno = err
            .raw_os_error()
            .unwrap_or(if err.kind() == io::ErrorKind::AlreadyExists {
                libc::EEXIST
            } else {
                libc::EIO
            });
        json!([errno, file, dest])
    };
    // Builder::tempfile_in wraps errors and loses their raw errno. Use its
    // exclusive-name generator with our own open to report the actual OS error.
    let mut failed_path = None;
    let file = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .rand_bytes(8)
        .make_in(dir, |candidate| {
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(candidate)
                .inspect_err(|_| failed_path = Some(candidate.to_owned()))
        });
    let mut file = match file {
        Ok(f) => f,
        Err(err) => return failure(err, failed_path.as_deref().unwrap_or(path), None),
    };
    if let Err(err) = file.write_all(text.as_bytes()) {
        return failure(err, file.path(), None);
    }
    if let Err(err) = file.into_temp_path().persist(path) {
        return failure(err.error, &err.path, Some(path));
    }
    Value::Null
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        Ok(match self {
            Self::Outcome {
                tool,
                log,
                status,
                fatal,
                tail,
                stragglers,
                drain,
            } => outcome(&tool, &log, status, fatal, tail, stragglers, &drain),
            Self::Publish { dst, old } => publication(present(&dst), present(&old)),
            Self::Recover { dst, old } => json!(present(&old) && !present(&dst)),
            Self::RecoveryError {
                dst,
                old,
                cause,
                back,
            } => json!(format!(
                "publishing {dst} failed ({cause}), and the old output could not be put back ({back}): it is kept in {old}"
            )),
            Self::AtomicText { path, text } => atomic_text(&path, &text),
            Self::Scratch {
                tmp,
                root,
                fs,
                system_fs,
                available,
                required,
            } => {
                // None means both volumes are slow. In that case the
                // caller has intentionally skipped the free-space probe.
                match available {
                    None => json!([
                        null,
                        format!(
                            "the build folder is on a {fs} drive and {root} is on {system_fs} too, keeping shader files in {tmp}"
                        )
                    ]),
                    Some(space) if space < f64::from(required) => json!([
                        null,
                        format!(
                            "{root} has less than {required} GB free, keeping shader files in {tmp}"
                        )
                    ]),
                    Some(_) => json!([root, null]),
                }
            }
            Self::Lease { path } => json!([
                format!("scratch folder (WORK): {}", path.display()),
                path.parent(),
                path.file_name().and_then(|s| s.to_str())
            ]),
            Self::Obsolete {
                root,
                amount,
                error,
            } => match (amount, error) {
                (_, Some(e)) => json!(format!("[RED] could not clean {root}: {e}")),
                (Some(n), _) => json!(format!(
                    "no longer used: {n} in {root}, removed after the next successful build (deleting the folder now costs nothing)"
                )),
                _ => Value::Null,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    const ROUNDS: usize = 240;

    fn plan(fields: Value) -> Result<Value> {
        serde_json::from_value::<Request>(fields)?.plan()
    }

    #[test]
    fn process_reports_keep_exit_precedence_and_final_lines() -> Result<()> {
        for i in 0..ROUNDS {
            let fatal = i % 2 == 1;
            let code = match i / 2 % 3 {
                0 => Some(-15),
                1 => Some((i % 255 + 1) as i32),
                _ => None,
            };
            let log = format!("work {i}/調査.log");
            let n = i % 41;
            let tail: Vec<_> = (0..n).map(|j| format!("{i} {j}\n")).collect();
            let drain = format!("{}.25", i % 13);
            let got = plan(json!({"op":"outcome","tool":"job","log":log,"status":code,
                "fatal":fatal,"tail":tail,"stragglers":[[i+1,"worker"],[null,"outside"]],"drain":drain}))?;
            let reason = match code {
                Some(n) => format!("job exit code {n}"),
                None => format!(
                    "job exited, but worker (pid {}), outside still ran {drain} s later and was stopped: what it writes may be incomplete",
                    i + 1
                ),
            };
            let lines = (0..n)
                .map(|j| format!("{i} {j}"))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(got[0], code.unwrap_or(1));
            assert_eq!(got[1][0], format!("---- last lines of {log} ----\n{lines}"));
            if fatal {
                assert_eq!(got[2], format!("{reason} (full output: {log})"));
                assert_eq!(got[1].as_array().unwrap().len(), 1);
            } else {
                assert!(got[2].is_null());
                if code.is_none() {
                    assert_eq!(got[1][1], format!("[RED] {reason}"));
                } else {
                    assert_eq!(got[1].as_array().unwrap().len(), 1);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn publication_recovers_from_each_rename_boundary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for i in 0..ROUNDS {
            let root = dir.path().join(format!("destination {i}"));
            fs::create_dir(&root)?;
            let tmp = root.join("partial");
            let dst = root.join("published");
            let old = root.join("published.old.partial");
            fs::write(&tmp, "fresh")?;
            for (mask, path, content) in [(1, &dst, "current"), (2, &old, "previous")] {
                if i & mask != 0 {
                    if i & 4 != 0 {
                        symlink(content, path)?;
                    } else {
                        fs::write(path, content)?;
                    }
                }
            }
            let paths = [&tmp, &dst, &old];
            let steps = plan(json!({"op":"publish","dst":dst,"old":old}))?;
            let apply = |op: &Value| -> io::Result<()> {
                let path = paths[op[0].as_u64().unwrap() as usize];
                match op[1].as_u64() {
                    Some(n) => fs::rename(path, paths[n as usize]),
                    None => fs::remove_file(path),
                }
            };
            for op in steps[0].as_array().unwrap() {
                apply(op)?;
            }
            let transaction = steps[1].as_array().unwrap();
            if i & 3 == 0 {
                assert!(transaction.is_empty());
            } else {
                assert_eq!(transaction.len(), 2);
                apply(&transaction[0])?;
                assert_eq!(plan(json!({"op":"recover","dst":dst,"old":old}))?, true);
                let failure = plan(json!({"op":"recovery_error","dst":dst,"old":old,
                    "cause":"KeyboardInterrupt()","back":"denied"}))?;
                assert_eq!(
                    failure,
                    format!(
                        "publishing {} failed (KeyboardInterrupt()), and the old output could not be put back (denied): it is kept in {}",
                        dst.display(),
                        old.display()
                    )
                );
                if i & 8 != 0 {
                    fs::rename(&old, &dst)?;
                    let expected = if i & 1 == 0 { "previous" } else { "current" };
                    if dst.is_symlink() {
                        assert_eq!(fs::read_link(&dst)?, Path::new(expected));
                    } else {
                        assert_eq!(fs::read_to_string(&dst)?, expected);
                    }
                    apply(&transaction[0])?;
                }
                apply(&transaction[1])?;
            }
            assert_eq!(plan(json!({"op":"recover","dst":dst,"old":old}))?, false);
            for op in steps[2].as_array().unwrap() {
                apply(op)?;
            }
            assert!(!present(&old) && !present(&tmp));
            assert_eq!(fs::read_to_string(dst)?, "fresh");
        }
        Ok(())
    }

    #[test]
    fn atomic_writes_never_follow_the_target_or_leave_temporary_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("untouched");
        fs::write(&target, "data")?;
        for i in 0..ROUNDS {
            let path = dir.path().join(format!("out-{i}"));
            let text = "new µ\0\r\n".repeat(i * 37 % 419);
            match i % 4 {
                0 => symlink(&target, &path)?,
                1 => fs::write(&path, "old")?,
                2 => fs::create_dir(&path)?,
                _ => (),
            }
            let report = plan(json!({"op":"atomic_text","path":path,"text":text}))?;
            if i % 4 == 2 {
                assert_eq!(report[0], libc::EISDIR);
                assert_eq!(report[2], json!(path));
                fs::remove_dir(path)?;
            } else {
                assert!(report.is_null());
                assert_eq!(fs::read_to_string(&path)?, text);
                assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
                assert!(!path.is_symlink());
                fs::remove_file(path)?;
            }
            let missing = dir.path().join("missing").join(format!("file-{i}"));
            let failure = plan(json!({"op":"atomic_text","path":missing,"text":text}))?;
            assert_eq!(failure[0], libc::ENOENT);
            assert!(failure[2].is_null());
            assert_eq!(fs::read_to_string(&target)?, "data");
            assert_eq!(dir.path().read_dir()?.count(), 1);
        }
        Ok(())
    }

    #[test]
    fn scratch_boundaries_and_retirement_messages() -> Result<()> {
        for i in 0..ROUNDS {
            let root = format!("/temp {i}");
            let available = [None, Some(3.999), Some(4.), Some(5.)][i % 4];
            let chosen = plan(json!({"op":"scratch","tmp":"build","root":root,"fs":"nfs",
                "system_fs":if available.is_none(){"exfat"}else{"apfs"},"available":available,"required":4}))?;
            match i % 4 {
                0 => assert_eq!(
                    chosen,
                    json!([
                        null,
                        format!(
                            "the build folder is on a nfs drive and {root} is on exfat too, keeping shader files in build"
                        )
                    ])
                ),
                1 => assert_eq!(
                    chosen,
                    json!([
                        null,
                        format!("{root} has less than 4 GB free, keeping shader files in build")
                    ])
                ),
                _ => assert_eq!(chosen, json!([root, null])),
            }
            let lease = plan(json!({"op":"lease","path":format!("{root}/work")}))?;
            assert_eq!(
                lease,
                json!([format!("scratch folder (WORK): {root}/work"), root, "work"])
            );
            let amount = format!("{i} KB");
            let error = (i % 3 == 0).then_some("busy");
            let note = plan(json!({"op":"obsolete","root":root,"amount":amount,"error":error}))?;
            if error.is_some() {
                assert_eq!(note, format!("[RED] could not clean {root}: busy"));
            } else {
                assert!(
                    note.as_str()
                        .unwrap()
                        .starts_with(&format!("no longer used: {amount} in {root},"))
                );
            }
        }
        Ok(())
    }
}
