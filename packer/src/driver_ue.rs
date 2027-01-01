//! Unreal shader cache inventories and decode scheduling. The driver owns
//! virtual image readers, archive callbacks and recoverable folder swaps.
use crate::driver_lib::grouped;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt::Write,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Scan {
        root: PathBuf,
        image: bool,
    },
    References {
        root: PathBuf,
        files: Vec<(String, Value)>,
        linked: Vec<PathBuf>,
    },
    Stamp {
        payload: Value,
    },
    Schedule {
        versions: Vec<(String, PathBuf, String)>,
        work: PathBuf,
        logs: PathBuf,
        dlc: Option<String>,
        tags: Vec<String>,
    },
    Listing {
        label: String,
        source: PathBuf,
        dlc: bool,
        entries: Vec<(String, u64, String)>,
        pending: u64,
    },
    Summary {
        base: Vec<u64>,
        addons: Vec<(usize, u64, u64)>,
    },
    Validate {
        label: String,
        before: String,
        after: String,
    },
}

// The persisted identity deliberately omits the device number, which can
// change after a reboot. Follow individual file links like os.stat.
fn identity(path: &Path) -> Result<Value> {
    let Ok(file) = path.metadata() else {
        return Ok(json!("missing"));
    };
    let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    Ok(serde_json::to_value((
        file.ino(),
        file.len(),
        ns(file.mtime(), file.mtime_nsec()),
        ns(file.ctime(), file.ctime_nsec()),
    ))?)
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_str()
        .context("Invalid Unreal archive path")?
        .to_owned())
}

fn loose(files: BTreeMap<String, Value>) -> Value {
    json!({"kind":"loose", "files":files.into_iter().collect::<Vec<_>>()})
}

fn scan(root: &Path, image: bool) -> Result<Value> {
    if image {
        return Ok(json!([{"kind":"image","image":identity(root)?}, []]));
    }
    let mut files = BTreeMap::new();
    let mut tocs = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        let start = pending.len();
        for entry in entries.flatten() {
            let path = entry.path();
            let ty = entry.file_type()?;
            if ty.is_dir() {
                pending.push(path);
                continue;
            }
            if ty.is_symlink() && path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let toc = name.ends_with(".utoc");
            let manifest = dir == root
                && name.starts_with("Manifest_")
                && name.ends_with(".txt")
                && path.is_file();
            if toc || name.ends_with(".pak") || name.ends_with(".ucas") || manifest {
                files.insert(relative(root, &path)?, identity(&path)?);
                if toc {
                    tocs.push(path);
                }
            }
        }
        // os.walk visits child directories in enumeration order. Preserve
        // that order for the TOC provider, but sort stamp rows by full name.
        pending[start..].reverse();
    }
    Ok(json!([loose(files), tocs]))
}

// Match json.dumps(..., sort_keys=True, separators=(',', ':')) including
// ASCII escapes and UTF-16 surrogate pairs for non-BMP names.
fn stamp(mut payload: Value) -> Result<String> {
    payload.sort_all_objects();
    let header = if payload.get("dlc").is_some() {
        "ue-aoc-archives-v1"
    } else {
        "ue-archives-v3"
    };
    let mut out = format!("{header}\n");
    crate::driver_build::append_ascii(&mut out, &payload)?;
    out.push('\n');
    Ok(out)
}

fn current(folder: &Path, expected: &str) -> Result<bool> {
    let path = folder.join("stamp");
    if !path.is_file() {
        return Ok(false);
    }
    let Ok(bytes) = fs::read(&path) else {
        return Ok(false);
    };
    let text = std::str::from_utf8(&bytes)
        .with_context(|| format!("Invalid UTF-8 in {}", path.display()))?;
    Ok(if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n") == expected
    } else {
        text == expected
    })
}

fn schedule(
    versions: Vec<(String, PathBuf, String)>,
    work: &Path,
    logs: &Path,
    dlc: Option<String>,
    tags: Vec<String>,
) -> Result<Value> {
    let job = |id: &str, addon: bool, out: PathBuf| {
        let suffix = if addon {
            format!("aoc_{id}")
        } else {
            id.to_owned()
        };
        let label = if addon {
            format!("DLC {id}")
        } else {
            id.to_owned()
        };
        json!({"label":label, "job":work.join(format!("tmp/ue_job_{suffix}")),
               "run":work.join("tmp/ue_run"), "log":logs.join(format!("ue_decode_{suffix}.log")),
               "partial":out})
    };
    let mut jobs = Vec::new();
    let mut reused = Vec::new();
    for (version, dir, expected) in versions {
        let dest = dir.join("ue_shaders");
        if current(&dest, &expected)? {
            reused.push(dest.display().to_string());
        } else {
            jobs.push(job(&version, false, dir.join("ue_shaders.partial")));
        }
    }
    let dest = work.join("aoc_ue_shaders");
    let mut remove = None;
    let mut addons = None;
    if let Some(expected) = dlc {
        if current(&dest, &expected)? {
            if dest.is_dir() {
                reused.push(dest.display().to_string());
            }
        } else {
            // Even an empty set of selected archives needs a new DLC stamp.
            let partial = work.join("aoc_ue_shaders.partial");
            let tasks = tags
                .iter()
                .map(|tag| job(tag, true, partial.join(tag)))
                .collect::<Vec<_>>();
            addons = Some(json!({"dest":dest, "partial":partial, "jobs":tasks}));
        }
    } else if dest.exists() {
        remove = Some(dest);
    }
    let reuse = (jobs.is_empty() && addons.is_none())
        .then(|| format!("reusing the decoded shader archives: {}", reused.join(", ")));
    Ok(json!({"jobs":jobs, "addons":addons, "remove":remove, "reuse":reuse}))
}

fn total(values: impl IntoIterator<Item = u64>) -> Result<u64> {
    values
        .into_iter()
        .try_fold(0_u64, u64::checked_add)
        .context("Too many Unreal shaders")
}

fn listing(
    label: &str,
    source: &Path,
    dlc: bool,
    entries: &[(String, u64, String)],
    pending: u64,
) -> Result<Value> {
    ensure!(
        dlc || !entries.is_empty(),
        "the RomFS has Unreal paks, but none under {} holds a shader code archive: \
         where the shaders are has to be found first",
        source.display()
    );
    let count = total(entries.iter().map(|(_, n, _)| *n))?;
    let mut message = None;
    if !dlc {
        let mut rows = Vec::new();
        for (name, shaders, compression) in entries {
            let mut row = format!("{name} {} shaders", grouped(*shaders));
            if !compression.is_empty() {
                write!(row, " ({compression})")?;
            }
            rows.push(row);
        }
        if pending != 0 {
            rows.push(format!(
                "decoding {} with the game's Oodle in the Mac host",
                grouped(pending)
            ));
        }
        message = Some(format!("{label}: {}", rows.join("; ")));
    }
    Ok(json!([message, [entries.len(), count, pending]]))
}

fn summary(base: Vec<u64>, addons: &[(usize, u64, u64)]) -> Result<Value> {
    let shaders = total(addons.iter().map(|v| v.1))?;
    let mut message = None;
    if !addons.is_empty() {
        let archives = total(addons.iter().map(|v| v.0 as u64))?;
        let decoded = total(addons.iter().map(|v| v.2))?;
        let mut line = format!(
            "DLC: {} shader archive(s), {} shaders across {} DLC",
            grouped(archives),
            grouped(shaders),
            addons.len()
        );
        if decoded != 0 {
            write!(line, " ({} decoded with Oodle)", grouped(decoded))?;
        }
        message = Some(line);
    }
    let count = total(base.into_iter().chain([shaders]))?;
    Ok(json!([message, grouped(count)]))
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Scan { root, image } => scan(&root, image),
            Self::References {
                root,
                files,
                linked,
            } => {
                let mut files = files.into_iter().collect::<BTreeMap<_, _>>();
                for path in linked {
                    // Missing partitions also participate, so their arrival
                    // invalidates an otherwise unchanged directory.
                    if let Entry::Vacant(slot) = files.entry(relative(&root, &path)?) {
                        slot.insert(identity(&path)?);
                    }
                }
                Ok(loose(files))
            }
            Self::Stamp { payload } => Ok(Value::String(stamp(payload)?)),
            Self::Schedule {
                versions,
                work,
                logs,
                dlc,
                tags,
            } => schedule(versions, &work, &logs, dlc, tags),
            Self::Listing {
                label,
                source,
                dlc,
                entries,
                pending,
            } => listing(&label, &source, dlc, &entries, pending),
            Self::Summary { base, addons } => summary(base, &addons),
            Self::Validate {
                label,
                before,
                after,
            } => {
                let error = (before != after).then(|| format!(
                    "{label}: Unreal shader inputs changed while decoding; run again when inputs are stable"
                ));
                Ok(json!(error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_sorted_ascii_stamps() -> Result<()> {
        assert_eq!(
            stamp(json!({"romfs":{"z":"\u{7f}é😀","a":"\n"},"main":"missing"}))?,
            "ue-archives-v3\n{\"main\":\"missing\",\"romfs\":{\"a\":\"\\n\",\"z\":\"\\u007f\\u00e9\\ud83d\\ude00\"}}\n"
        );
        Ok(())
    }

    #[test]
    fn no_dlc_and_empty_dlc_are_distinct() -> Result<()> {
        let work = tempfile::tempdir()?;
        let dir = work.path();
        fs::create_dir(dir.join("aoc_ue_shaders"))?;
        let empty = schedule(vec![], dir, dir, Some("a".into()), vec![])?;
        assert!(empty["addons"].is_object() && empty["reuse"].is_null());
        let absent = schedule(vec![], dir, dir, None, vec![])?;
        assert!(absent["remove"].is_string() && absent["reuse"].is_string());
        Ok(())
    }
}
