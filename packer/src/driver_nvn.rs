//! Drive the Mac NVN build up to each observation owned by a live callback.
//! Full builds can publish only after table validation and regression checks.
//! Partial builds leave the full library, its reuse stamp and its caches alone.
use crate::{
    driver_layers,
    driver_lib::{bytes, grouped},
};
use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::CString,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Start {
        mac: bool,
        sh: PathBuf,
        repo: PathBuf,
        logs: PathBuf,
        keyed: bool,
    },
    Cache {
        sh: PathBuf,
        fold: bool,
    },
    Advance(Box<Step>),
    Stale {
        stale: (String, String, String, u64),
    },
    Sizes {
        sizes: (u64, u64),
    },
    Prune {
        sh: PathBuf,
        obsolete: String,
        report: Option<Box<Report>>,
        error: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Inspect,
    Seeded,
    Verified,
    Compiled,
    Publish,
}

#[derive(Deserialize)]
pub(crate) struct Step {
    phase: Phase,
    partial: bool,
    present: bool,
    key: Option<String>,
    note: Option<String>,
    ready: bool,
    summary: Option<String>,
    stamp: PathBuf,
    lib: PathBuf,
    out: PathBuf,
    progress: PathBuf,
}

// The seed hook may repair a missing note, then either of the two table
// generators can still disqualify reuse. A fresh translation rechecks both.
impl Step {
    fn advance(self) -> Result<Value> {
        let mut actions = Vec::new();
        match self.phase {
            Phase::Inspect if self.present && !self.partial => {
                Ok(json!(["seeded", [["seed", null]]]))
            }
            Phase::Seeded if self.note.is_some() => Ok(json!(["verified", [["tables", null]]])),
            Phase::Inspect if self.partial && self.present && self.note.is_some() => {
                self.finish(true)
            }
            Phase::Verified if self.ready => self.finish(true),
            Phase::Inspect | Phase::Seeded | Phase::Verified => {
                // Invalidate the stamp before any outputs, then clear the
                // old progress file before registering a watcher. A partial
                // build owns its own output and skips full-map diagnostics.
                let mut clear = vec![&self.stamp];
                if self.partial {
                    clear.push(&self.out);
                }
                clear.push(&self.progress);
                actions.push(json!(["compile", {
                    "clear": clear, "watch": self.progress,
                    "image": (!self.partial).then_some(&self.lib),
                }]));
                if !self.partial {
                    actions.push(json!(["tables", null]));
                }
                Ok(json!(["compiled", actions]))
            }
            Phase::Compiled => {
                ensure!(
                    self.partial || self.ready,
                    "no stamped Mac shader outputs in {} (inputs.tsv): dmsh_build.py did not finish a full build",
                    self.lib.display()
                );
                actions.push(json!(["report", null]));
                if !self.partial {
                    actions.push(json!(["regressions", "checking for regressions"]));
                }
                Ok(json!(["publish", actions]))
            }
            Phase::Publish => self.finish(false),
        }
    }

    fn finish(self, reused: bool) -> Result<Value> {
        let note = self.note.context("Missing Mac shader library note")?;
        let summary = if reused {
            None
        } else {
            Some(self.summary.context("Missing Mac shader build summary")?)
        };
        // Share the layer driver's best-effort missing stamp repair on
        // reuse, and mandatory publication for a newly completed build.
        let message = driver_layers::Request::Publish {
            key: self.key,
            stamp: self.stamp,
            note,
            reused,
        }
        .plan()?;
        let mut actions = Vec::new();
        if !self.partial {
            if !reused {
                actions.push(json!(["step", "pruning old libraries and cache entries"]));
            }
            actions.push(json!(["compact", null]));
            if !reused {
                actions.push(json!(["remove", self.out.with_file_name("partial")]));
            }
        }
        actions.push(json!(["end", summary.map_or(message, Value::String)]));
        Ok(json!([null, actions]))
    }
}

#[derive(Deserialize)]
pub(crate) struct Report {
    warnings: Vec<String>,
    libraries: Vec<String>,
    library_bytes: u64,
    kept: Vec<(u64, String, String)>,
    generations: Vec<String>,
    generation_bytes: u64,
    removed: u64,
    shader_bytes: u64,
}

impl Report {
    fn describe(self, obsolete: &str) -> Value {
        let mut lines: Vec<_> = self
            .warnings
            .into_iter()
            .map(|w| format!("[RED] {w}"))
            .collect();
        if !self.libraries.is_empty() {
            lines.push(format!(
                "removed old shader libraries {} ({}) to {obsolete}/",
                self.libraries.join(", "),
                bytes(self.library_bytes)
            ));
        }
        for (n, target, source) in self.kept {
            lines.push(format!("kept {} {target} Metal compiles of {source}: this build compiled none for {target}", grouped(n)));
        }
        if !self.generations.is_empty() {
            lines.push(format!(
                "removed old shader compile caches {} ({:.2} GB) to {obsolete}/",
                self.generations.join(", "),
                self.generation_bytes as f64 / 1e9
            ));
        }
        if self.removed > 0 {
            lines.push(format!(
                "removed old shader cache entries: {} ({})",
                grouped(self.removed),
                bytes(self.shader_bytes)
            ));
        }
        json!([lines, self.libraries, self.removed])
    }
}

#[derive(PartialEq, Eq)]
enum Recovery {
    None,
    Fold,
    Resume,
}

fn file_type(path: &Path) -> io::Result<Option<fs::FileType>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta.file_type())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// Older partial builds created a SQLite database at the directory path.
// Never open it for WAL folding if another store awaits recovery. Recheck
// after the close callback because another build may have made progress.
fn recovery(sh: &Path) -> Result<Recovery> {
    let cache = sh.join("cache");
    let pending = sh.join("partial-cache.db");
    let kind = file_type(&cache)?;
    ensure!(
        kind.is_none_or(|k| k.is_dir() || k.is_file()),
        "Invalid shader cache at {}",
        cache.display()
    );
    let fold = kind.is_some_and(|k| k.is_file());
    let Some(pending_kind) = file_type(&pending)? else {
        return Ok(if fold { Recovery::Fold } else { Recovery::None });
    };
    ensure!(
        pending_kind.is_file(),
        "Invalid shader cache at {}",
        pending.display()
    );
    let active = if fold { cache } else { cache.join("cas.db") };
    ensure!(
        !fold && file_type(&active)?.is_none(),
        "Conflicting shader caches at {} and {}. Both have been preserved",
        active.display(),
        pending.display()
    );
    Ok(Recovery::Resume)
}

fn move_db(src: &Path, dst: &Path) -> Result<()> {
    let from = CString::new(src.as_os_str().as_encoded_bytes())?;
    let to = CString::new(dst.as_os_str().as_encoded_bytes())?;
    // SAFETY: both NUL-terminated strings remain live. RENAME_EXCL keeps
    // a destination that appeared between the layout check and this move.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(anyhow!(
            "Cannot move shader cache {} to {}: {}",
            src.display(),
            dst.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Start {
                mac,
                sh,
                repo,
                logs,
                keyed,
            } => {
                ensure!(mac, "Only Mac shader output is supported");
                let cache = sh.join("cache");
                Ok(json!({
                    "stage":"Mac shaders", "cache":cache, "fold":recovery(&sh)? == Recovery::Fold,
                    "pkg":sh.join("pkg"), "compiler":repo.join("dm/gfx/tools/own_compilers.py"),
                    "log":logs.join("dmsh_build.log"), "check":keyed.then_some("checking the inputs"),
                    "options":["XLATE_DEBUG", "XLATE_REDUCED"],
                }))
            }
            Self::Cache { sh, fold } => {
                let state = recovery(&sh)?;
                ensure!(
                    fold == (state == Recovery::Fold),
                    "Shader cache layout changed during recovery"
                );
                let cache = sh.join("cache");
                let pending = sh.join("partial-cache.db");
                if fold {
                    move_db(&cache, &pending)?;
                }
                fs::create_dir_all(&cache)
                    .map_err(|e| anyhow!("Cannot create shader cache {}: {e}", cache.display()))?;
                if state != Recovery::None {
                    move_db(&pending, &cache.join("cas.db"))?;
                }
                Ok(json!(cache.join("cas")))
            }
            Self::Advance(step) => step.advance(),
            Self::Stale {
                stale: (reason, old, new, count),
            } => {
                let what = if reason == "chain" {
                    "the translation chain changed"
                } else {
                    "the game profile's shader inputs changed"
                };
                let line = format!(
                    "[NOTE] cached shader libraries cannot be reused ({old} -> {new}): {what}; {} base libraries scheduled (including cache restores; later builds reuse as before)",
                    grouped(count)
                );
                Ok(json!([{"reason":reason,"old":old,"new":new,"count":count},line]))
            }
            Self::Sizes {
                sizes: (total, listed),
            } => Ok(json!(format!(
                "building the whole shader map, {} shaders: hours for a large one the first time. --seen-shaders builds only the {} the profile's playtests used, in minutes; areas they do not cover then draw incomplete",
                grouped(total),
                grouped(listed)
            ))),
            Self::Prune {
                sh,
                obsolete,
                report,
                error,
            } => {
                if let Some(error) = error {
                    let warning = format!(
                        "[RED] could not clean the shader cache {}: {error}",
                        sh.display()
                    );
                    return Ok(json!([[warning], [], 0]));
                }
                Ok(report
                    .context("Missing shader cache report")?
                    .describe(&obsolete))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_can_resume_after_each_move() -> Result<()> {
        let temp = tempfile::tempdir()?;
        for stage in 0..4 {
            let sh = temp.path().join(stage.to_string());
            let cache = sh.join("cache");
            let pending = sh.join("partial-cache.db");
            let legacy = cache.join("cas.db");
            fs::create_dir(&sh)?;
            if stage >= 2 {
                fs::create_dir(&cache)?;
            }
            let location = match stage {
                0 => &cache,
                1 | 2 => &pending,
                _ => &legacy,
            };
            fs::write(location, b"closed store")?;
            let job = Request::Start {
                mac: true,
                sh: sh.clone(),
                repo: "source".into(),
                logs: "logs".into(),
                keyed: false,
            }
            .plan()?;
            assert_eq!(job["fold"], stage == 0);
            Request::Cache {
                sh,
                fold: stage == 0,
            }
            .plan()?;
            assert_eq!(fs::read(&legacy)?, b"closed store");
            assert!(!pending.exists());
        }
        Ok(())
    }

    #[test]
    fn recovery_never_replaces_another_database() -> Result<()> {
        let temp = tempfile::tempdir()?;
        for trial in 0..256_u32 {
            let sh = temp.path().join(format!("conflict {trial}"));
            let cache = sh.join("cache");
            let pending = sh.join("partial-cache.db");
            let fold = trial % 2 == 0;
            fs::create_dir(&sh)?;
            let active = if fold {
                cache
            } else {
                fs::create_dir(&cache)?;
                cache.join("cas.db")
            };
            fs::write(&active, trial.to_le_bytes())?;
            let job = Request::Start {
                mac: true,
                sh: sh.clone(),
                repo: "source".into(),
                logs: "logs".into(),
                keyed: false,
            };
            assert_eq!(job.plan()?["fold"], fold);
            // The conflicting file arrives after the initial inspection.
            fs::write(&pending, (!trial).to_le_bytes())?;
            let err = Request::Cache { sh, fold }.plan().unwrap_err();
            assert!(err.to_string().contains("Conflicting shader caches"));
            // Exercise the final atomic guard independently of the preflight.
            let (src, dst) = if fold {
                (&active, &pending)
            } else {
                (&pending, &active)
            };
            assert!(move_db(src, dst).is_err());
            assert_eq!(fs::read(active)?, trial.to_le_bytes());
            assert_eq!(fs::read(pending)?, (!trial).to_le_bytes());
        }
        Ok(())
    }

    #[test]
    fn regression_callback_precedes_fresh_stamp_and_pruning() -> Result<()> {
        let d = tempfile::tempdir()?;
        let out = d.path().join("cache");
        let stamp = d.path().join("fixture.key");
        let step = |phase, ready| Step {
            phase,
            ready,
            partial: false,
            present: true,
            key: Some("test".into()),
            note: Some("short".into()),
            summary: Some("detail".into()),
            stamp: stamp.clone(),
            lib: out.join("b-test"),
            out: out.clone(),
            progress: d.path().join("progress.json"),
        };
        assert!(step(Phase::Compiled, false).advance().is_err());
        assert!(!stamp.exists());
        let operations = step(Phase::Compiled, true).advance()?;
        assert_eq!(operations[0], "publish");
        assert_eq!(operations[1][0][0], "report");
        assert_eq!(operations[1][1][0], "regressions");
        assert!(!stamp.exists());
        let operations = step(Phase::Publish, true).advance()?;
        assert_eq!(fs::read_to_string(&stamp)?, "test\nshort\n");
        assert_eq!(operations[1][1][0], "compact");
        assert_eq!(
            operations[1][2],
            json!(["remove", d.path().join("partial")])
        );
        assert_eq!(operations[1][3], json!(["end", "detail"]));
        fs::write(&stamp, "existing")?;
        step(Phase::Verified, true).advance()?;
        assert_eq!(fs::read_to_string(stamp)?, "existing");
        Ok(())
    }
}
