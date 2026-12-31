//! Build a single ordered rewrite queue for both module formats. Keep the
//! supervisor responsible for process groups, interruption and log lifetimes.
use crate::{regular::regular, rewrite_plan};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Request {
    job: rewrite_plan::Job,
    python: PathBuf,
    repo: PathBuf,
    logs: PathBuf,
    modules: Vec<String>,
    nros: usize,
    sources: Vec<PathBuf>,
    key: String,
    ready: bool,
}

#[derive(Serialize)]
struct Dispatch {
    tool: &'static str,
    parallel: usize,
    env: Option<(&'static str, String)>,
    step: String,
    status: String,
    staging: PathBuf,
    stamp: PathBuf,
    commands: Option<Vec<Command>>,
}

#[derive(Serialize)]
struct Command {
    name: String,
    argv: [PathBuf; 5],
    log: PathBuf,
}

// Only the first line identifies the inputs. Read one byte beyond it to
// reject prefix matches without allocating for a potentially large note.
fn matches_stamp(path: &Path, key: &str) -> bool {
    let Ok(file) = regular(path) else {
        return false;
    };
    let mut line = Vec::new();
    file.take(key.len() as u64 + 1)
        .read_to_end(&mut line)
        .is_ok()
        && line.split(|&b| matches!(b, b'\n' | b'\r')).next() == Some(key.as_bytes())
}

fn dispatch(request: Request) -> Result<Dispatch> {
    let Request {
        job,
        python,
        repo,
        logs,
        modules,
        nros,
        sources,
        key,
        ready,
    } = request;
    ensure!(
        job.folder.file_name().is_some(),
        "Missing module output name"
    );
    ensure!(
        !key.is_empty() && !key.contains(['\r', '\n']),
        "Invalid rewrite key"
    );
    ensure!(
        !job.arm32 || (!job.manifest && nros == 0),
        "Unexpected ARM32 registration"
    );
    ensure!(job.names.len() == sources.len(), "Missing module source");
    let mut unique = HashSet::with_capacity(job.names.len());
    for name in &job.names {
        ensure!(unique.insert(name), "Duplicate rewrite target");
    }
    let (parallel, workers, missing) = rewrite_plan::plan(&job)?;
    let stamp = job.folder.with_added_extension("key");
    let staging = job.folder.with_added_extension("partial");
    let mut step = modules.join(", ");
    let (tool, script, env) = if job.arm32 {
        step.push_str(" (arm32)");
        ("arm32_xlate", repo.join("dm/tools/arm32_thumb.py"), None)
    } else {
        if nros > 0 {
            step.push_str(&format!(" and {nros} NROs"));
        }
        (
            "patch_nso.py",
            repo.join("dm/tools/patch_nso.py"),
            Some(("DM_REWRITE_J", workers.to_string())),
        )
    };
    let reuse = ready && missing.is_empty() && matches_stamp(&stamp, &key);
    let status = if reuse {
        format!("{step}, reused (inputs unchanged)")
    } else {
        step.clone()
    };
    // A hit never schedules the compiler or a child. Keep an empty batch
    // distinct from a hit, as a manifest may be the only output.
    let commands = (!reuse).then(|| {
        job.names
            .into_iter()
            .zip(sources)
            .map(|(name, source)| {
                let argv = if job.arm32 {
                    [
                        python.clone(),
                        script.clone(),
                        job.folder.with_file_name(tool),
                        source,
                        staging.join(&name),
                    ]
                } else {
                    [
                        python.clone(),
                        script.clone(),
                        source,
                        staging.clone(),
                        PathBuf::from(&name),
                    ]
                };
                Command {
                    log: logs.join(format!("rewrite_{name}.log")),
                    name,
                    argv,
                }
            })
            .collect()
    });
    Ok(Dispatch {
        tool,
        parallel,
        env,
        step,
        status,
        staging,
        stamp,
        commands,
    })
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "driver-modules takes a JSON request on stdin"
    );
    let request = serde_json::from_reader(io::stdin().lock())?;
    serde_json::to_writer(io::stdout().lock(), &dispatch(request)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn reuse_requires_a_complete_first_line_in_a_regular_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stamp = dir.path().join("patched.key");
        for (text, hit) in [
            ("abc", true),
            ("abc\r\nnote", true),
            ("abc\n", true),
            ("abcd\n", false),
            ("ab\n", false),
            ("", false),
        ] {
            fs::write(&stamp, text)?;
            assert_eq!(matches_stamp(&stamp, "abc"), hit);
        }
        fs::write(&stamp, "abc")?;
        let link = dir.path().join("stale.key");
        symlink(&stamp, &link)?;
        assert!(!matches_stamp(&link, "abc"));
        assert!(!matches_stamp(dir.path(), "abc"));
        Ok(())
    }

    #[test]
    fn stale_products_and_links_cannot_skip_a_rewrite() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("patched");
        fs::create_dir(&folder)?;
        let mut request = json!({
            "job":{"folder":folder,"names":["main"],"arm32":false,"manifest":true,"cores":8},
            "python":"py", "repo":"repo", "logs":"logs", "modules":["main"], "nros":0,
            "sources":["fixture/main"],"key":"abc","ready":true,
        });
        let reusable = |input: &serde_json::Value| -> Result<bool> {
            Ok(dispatch(serde_json::from_value(input.clone())?)?
                .commands
                .is_none())
        };
        fs::write(folder.with_added_extension("key"), "abc\n")?;
        for name in [
            "main.fixups.tsv",
            "main.gates.tsv",
            "main.patched.bin",
            "nro.tsv",
        ] {
            fs::write(folder.join(name), b"")?;
        }
        let map = folder.join("main.changed.tsv");
        assert!(!reusable(&request)?);
        symlink("main.fixups.tsv", &map)?;
        assert!(!reusable(&request)?);
        fs::remove_file(&map)?;
        fs::write(&map, b"")?;
        assert!(reusable(&request)?);
        request["ready"] = json!(false);
        assert!(!reusable(&request)?);
        Ok(())
    }

    #[test]
    fn preserve_module_order_and_reject_ambiguous_jobs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("patched.4");
        let mut input = json!({
            "job":{"folder":folder,"names":["sdk","main"],"arm32":false,"manifest":false,"cores":16,"workers":5},
            "python":"py", "repo":"tools root", "logs":"logs", "modules":["sdk","main"],"nros":0,
            "sources":["folder/sdk","folder/main"],"key":"abc","ready":true,
        });
        let plan = dispatch(serde_json::from_value(input.clone())?)?;
        assert_eq!(plan.stamp, dir.path().join("patched.4.key"));
        assert_eq!(plan.staging, dir.path().join("patched.4.partial"));
        assert_eq!(plan.env, Some(("DM_REWRITE_J", "5".into())));
        let commands = plan.commands.unwrap();
        assert_eq!(commands[0].name, "sdk");
        assert_eq!(commands[1].log, Path::new("logs/rewrite_main.log"));
        for invalid in [
            json!(["a", "a"]),
            json!(["a"]),
            json!(["../a", "main"]),
            json!(["a", ""]),
        ] {
            input["job"]["names"] = invalid;
            assert!(dispatch(serde_json::from_value(input.clone())?).is_err());
        }
        Ok(())
    }
}
