//! Plan the provisional survey while the driver holds open packages,
//! profile objects and progress callbacks. Keep the manifest, log contents
//! and per-module symbol sets out of the JSON bridge.
use crate::driver_main::tree_size;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

type Package = (String, u64);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Versions {
        arch: Value,
        dirs: Vec<(String, PathBuf)>,
    },
    Package {
        path: PathBuf,
        dump: bool,
        existing: bool,
    },
    Start {
        app: u64,
        folder: PathBuf,
        home: Option<PathBuf>,
        nup: bool,
        existing: bool,
    },
    Labels {
        app: u64,
        name: String,
        fallback: String,
        display: String,
    },
    Tools {
        repo: PathBuf,
        work: PathBuf,
        modules: Vec<String>,
    },
    Modules {
        root: PathBuf,
        keep: String,
    },
    Report(Report),
}

fn package_size(path: PathBuf, dump: bool, existing: bool) -> Result<u64> {
    let size = |file: &Path| {
        fs::metadata(file)
            .map(|m| m.len())
            .with_context(|| format!("Cannot measure {}", file.display()))
    };
    if dump {
        let bytes = tree_size(path.join("exefs"))?
            .1
            .checked_add(tree_size(path.join("romfs"))?.1)
            .context("Dump size overflow")?;
        // DLC may already point at its romfs rather than the version root.
        if bytes == 0 {
            return Ok(tree_size(path)?.1);
        }
        return Ok(bytes);
    }
    if existing {
        return size(&path.join("RomFS.img"))?
            .checked_add(tree_size(path.join("ExeFS"))?.1)
            .context("Existing build size overflow");
    }
    size(&path)
}

fn tools(repo: &Path, work: &Path, mut modules: Vec<String>) -> Result<Value> {
    let code = work.join("extract/ExeFS");
    let logs = work.join("logs");
    let script = repo.join("dm/tools/insn_census.py");
    // The host replaces rtld. Every other module gets its own progress
    // update and log, in the same order as the report's module table.
    modules.retain(|m| m != "rtld");
    let mut census = Vec::with_capacity(modules.len());
    for (index, name) in modules.iter().enumerate() {
        ensure!(
            Path::new(name)
                .file_name()
                .is_some_and(|n| n == name.as_str()),
            "Invalid survey module {name}"
        );
        let progress = json!({"step":format!("rewrite sites in {name}"),
                               "done":index, "total":modules.len(), "unit":"modules"});
        census.push((
            progress,
            code.join(name),
            logs.join(format!("census_{name}.log")),
        ));
    }
    let imports = (
        repo.join("dm/tools/nso_syms.py"),
        repo.join("dm/host"),
        logs.join("nso_syms.log"),
    );
    Ok(json!([script, census, imports]))
}

// Match sorted Path.rglob. The caller builds a name-indexed dictionary,
// so the last path for a repeated basename wins without moving that name.
fn nro_files(root: PathBuf) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                pending.push(path);
            } else if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".nro") && !name.starts_with("._"))
                && path.is_file()
            {
                files.push(path);
            }
        }
    }
    files.sort_unstable();
    files
}

#[derive(Deserialize)]
pub(crate) struct Report {
    version: String,
    updates: Vec<(String, Package, bool)>,
    code: PathBuf,
    sysres: u64,
    // The driver's Counter preserves encounter order among equal counts.
    magics: Vec<(String, u64, u64)>,
    gl_files: Vec<u64>,
    pak: u64,
    unreal: bool,
    candidates: Vec<(String, bool)>,
}

impl Report {
    fn plan(mut self) -> Result<Value> {
        let selected = self
            .version
            .strip_prefix('v')
            .context("Invalid survey version")?;
        // One package can appear at several version numbers. Both identity
        // and version must match for the report to mark a row as selected.
        for (number, _, same) in &mut self.updates {
            *same &= number == selected;
        }
        let count = |magic: &str| {
            self.magics
                .iter()
                .find(|(m, _, _)| m == magic)
                .map_or(0, |(_, n, _)| *n)
        };
        let spirv = ["SPIR-V", "FSL shader", "RenderDragon material"]
            .into_iter()
            .map(count)
            .try_fold(0_u64, u64::checked_add)
            .context("Shader count overflow")?;
        let gl_files = self
            .gl_files
            .into_iter()
            .try_fold(0_u64, u64::checked_add)
            .context("GL file count overflow")?;
        let compilers: Vec<_> = self
            .candidates
            .into_iter()
            .filter_map(|(module, exports)| exports.then_some(module))
            .collect();
        let sources = json!({
            "glslc_mods":compilers, "spirv":spirv,
            "unreal_paks":if self.unreal { self.pak } else { 0 },
            "trinity_packs":count("Trinity pack"), "gl_files":gl_files,
            "oodle_pkz":count("PlatinumGames PKZ")
        });
        let sysres = self.code.join("main.npdm").exists().then_some(self.sysres);
        Ok(
            json!([sources, {"updates":self.updates, "sysres":sysres, "pak":self.pak, "magics":self.magics}]),
        )
    }
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        Ok(match self {
            Self::Versions { arch, dirs } => {
                if dirs.is_empty() || arch == "32" {
                    return Ok(Value::Null);
                }
                let dirs: Vec<_> = dirs
                    .into_iter()
                    .map(|(version, path)| (version, path.join("ExeFS")))
                    .collect();
                json!(dirs)
            }
            Self::Package {
                path,
                dump,
                existing,
            } => json!(package_size(path, dump, existing)?),
            Self::Start {
                app,
                folder,
                home,
                nup,
                existing,
            } => {
                let root = if existing {
                    folder.parent().unwrap_or(&folder)
                } else {
                    home.as_deref().unwrap_or(&folder)
                };
                // pathlib discards a leading "./" from the messages.
                let root = root.strip_prefix(".").unwrap_or(root);
                let work = root.join(format!("{app:016X}_survey"));
                let ex = work.join("extract");
                let reader = if nup {
                    "nup"
                } else if existing {
                    "existing"
                } else {
                    "dump"
                };
                json!({
                    "paths":[work,work.join("extract.partial"),ex,ex.join("ExeFS"),ex.join("control.nacp"),ex.join("romfs_nro")],
                    "reader":reader, "intro":format!("no game profile for {app:016X}: surveying first"),
                    "manifest":format!("extracting the code modules and a RomFS manifest (no game files written) → {}",ex.display()),
                    "report":format!("survey report: {}",work.join("survey.md").display())
                })
            }
            Self::Labels {
                app,
                name,
                fallback,
                display,
            } => {
                let title = if name.is_empty() { fallback } else { name };
                let label = if title.is_empty() { "?" } else { &title };
                let display = if display.is_empty() { "?" } else { &display };
                json!([title, label, display, format!("{label} ({app:016X})")])
            }
            Self::Tools {
                repo,
                work,
                modules,
            } => tools(&repo, &work, modules)?,
            Self::Modules { root, keep } => {
                let keep: Vec<_> = keep.split_whitespace().collect();
                json!([keep, nro_files(root)])
            }
            Self::Report(report) => report.plan()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_missing_image_and_unsafe_log_names() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        assert!(package_size(root.into(), false, true).is_err());
        for bad in ["/main", "sub/main", "..", "", "."] {
            assert!(tools(root, root, vec![bad.into()]).is_err());
        }
        let out = tools(root, root, vec!["rtld".into()])?;
        assert_eq!(out[1], json!([]));
        Ok(())
    }

    #[test]
    fn empty_and_relative_roots_match_pathlib() -> Result<()> {
        let plan = Request::Start {
            app: 1,
            folder: ".".into(),
            home: None,
            nup: false,
            existing: false,
        }
        .plan()?;
        assert_eq!(plan["paths"][0], "0000000000000001_survey");
        let plan = Request::Start {
            app: 1,
            folder: "version".into(),
            home: Some("other".into()),
            nup: false,
            existing: true,
        }
        .plan()?;
        assert_eq!(plan["paths"][0], "0000000000000001_survey");
        Ok(())
    }

    #[test]
    fn check_aggregate_counts_before_sending_to_shader_reader() {
        let report = || Report {
            version: "v1".into(),
            updates: vec![],
            code: "unused".into(),
            sysres: 0,
            magics: vec![("SPIR-V".into(), u64::MAX, 0), ("FSL shader".into(), 1, 0)],
            gl_files: vec![],
            pak: 0,
            unreal: false,
            candidates: vec![],
        };
        assert!(report().plan().is_err());
        let mut other = report();
        other.magics.clear();
        other.gl_files = vec![u64::MAX, 1];
        assert!(other.plan().is_err());
    }
}
