//! Multi-program builds share profile roots and parent artifacts. The driver
//! keeps Python package objects live while Rust plans each recursive call.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Roots {
        prepend: bool,
        process: Vec<String>,
        local: Vec<String>,
        dirs: Vec<Option<String>>,
        first: Option<String>,
    },
    Present {
        index: u64,
        pid: u64,
        known: bool,
        nup: Option<u64>,
        dump: Option<Vec<(u64, PathBuf, u64)>>,
    },
    Children {
        parent: u64,
        automatic: bool,
        profile_root: Option<String>,
        base_version: String,
        targets: Vec<(u8, bool, bool)>,
    },
    Edition {
        app: u64,
        work: PathBuf,
        nup: bool,
        dump: bool,
    },
    Packages {
        selected: bool,
        sibling: Option<bool>,
    },
    Fallback {
        empty: Option<bool>,
        bytes: Option<u64>,
    },
}

// A colon or an opening bracket would make a plain path list ambiguous.
// Match the profile reader's JSON encoding, including surrogate pairs and
// spaces between entries, so child builds see the same environment string.
fn joined(dirs: impl Iterator<Item = String>) -> Result<String> {
    let mut seen = HashSet::new();
    let unique: Vec<_> = dirs
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect();
    if !unique.iter().any(|s| s.contains(':') || s.starts_with('[')) {
        return Ok(unique.join(":"));
    }
    crate::driver_build::path_list(&unique)
}

// A discovered program can exist in the base but not the selected update.
// Declared entries keep their order and inherit the requested version.
fn children(
    parent: u64,
    automatic: bool,
    profile_root: Option<String>,
    base_version: &str,
    targets: Vec<(u8, bool, bool)>,
) -> Result<Value> {
    let mut jobs = Vec::with_capacity(targets.len());
    for (index, base_only, present) in targets {
        ensure!(index != 0, "Program zero is the parent");
        if !present {
            continue;
        }
        let mut fields = json!({
            "program": index,
            "expect_title_id": null,
            "glslc_play": null,
            "romfs_overlay": null
        });
        if let Some(root) = &profile_root {
            fields["profile_out"] = json!(root);
        }
        if automatic && base_only {
            fields["package"] = json!(format!("v{base_version}"));
        }
        // Only survey-discovered programs may be omitted on Arm32Error.
        let skip = automatic.then(|| format!("program {index}: skipping 32-bit ARM sibling"));
        jobs.push((format!("==== program {index}"), fields, skip));
    }
    Ok(json!([parent, jobs]))
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Roots {
                prepend,
                process,
                local,
                dirs,
                first,
            } => {
                let extra = dirs.into_iter().flatten();
                let value = if prepend {
                    joined(extra.chain(process).chain(local))?
                } else {
                    joined(local.into_iter().chain(extra).chain(process))?
                };
                let mut global = json!({});
                if prepend || !value.is_empty() {
                    global["DM_GAMES_DIR"] = json!(value);
                }
                let mut child = global.clone();
                if !prepend && let Some(flag) = first.filter(|s| !s.is_empty()) {
                    child["DM_GAMES_FIRST"] = json!(flag);
                }
                Ok(json!([global, child]))
            }
            Self::Present {
                index,
                pid,
                known,
                nup,
                dump,
            } => {
                // An absent family means the caller did not request filtering.
                // For a known family, NUP membership outranks dump discovery.
                let present = match (nup, dump) {
                    _ if !known => true,
                    (Some(found), _) => found == pid,
                    (None, Some(rows)) => rows.iter().any(|(n, _, id)| (*n, *id) == (index, pid)),
                    _ => false,
                };
                Ok(json!(present))
            }
            Self::Children {
                parent,
                automatic,
                profile_root,
                base_version,
                targets,
            } => children(parent, automatic, profile_root, &base_version, targets),
            Self::Edition {
                app,
                work,
                nup,
                dump,
            } => {
                if app >> 56 != 1 || !(nup || dump) {
                    return Ok(Value::Null);
                }
                let out = work.join("edition_control");
                // The NUP writer needs the output directory. Dump metadata is
                // staged and exchanged by nacp-meta beside the destination.
                if nup {
                    Ok(json!(["nup", out, out]))
                } else {
                    Ok(json!(["dump", work, out]))
                }
            }
            Self::Packages { selected, sibling } => {
                // Detached records cannot supply the edition's control data.
                // A matching sibling base outranks all application metadata.
                if !selected || sibling == Some(false) {
                    return Ok(Value::Null);
                }
                Ok(json!(if sibling.is_some() {
                    "sibling"
                } else {
                    "inspect"
                }))
            }
            Self::Fallback { empty, bytes } => {
                // Never borrow the parent's display name from a populated
                // base. The application can still contribute its icon.
                ensure!(
                    empty.is_some() || bytes.is_some(),
                    "Missing application base size"
                );
                Ok(json!(empty.unwrap_or(bytes == Some(0))))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_path_encoding_and_order() -> Result<()> {
        let roots = ["[x]", "a:b", "α🚀", "[x]", "", "a:b"];
        assert_eq!(
            joined(roots.into_iter().map(str::to_string))?,
            r#"["[x]", "a:b", "\u03b1\ud83d\ude80"]"#
        );
        assert_eq!(
            joined(["z", "a", "z"].into_iter().map(str::to_string))?,
            "z:a"
        );
        Ok(())
    }

    #[test]
    fn detached_packages_and_cached_base_hints() -> Result<()> {
        for selected in [false, true] {
            for sibling in [None, Some(false), Some(true)] {
                let plan = Request::Packages { selected, sibling }.plan()?;
                assert_eq!(plan.is_null(), !selected || sibling == Some(false));
            }
        }
        for empty in [false, true] {
            let bytes = Some(u64::from(empty));
            assert_eq!(
                Request::Fallback {
                    empty: Some(empty),
                    bytes
                }
                .plan()?,
                empty
            );
            assert_eq!(Request::Fallback { empty: None, bytes }.plan()?, !empty);
        }
        assert!(
            Request::Fallback {
                empty: None,
                bytes: None
            }
            .plan()
            .is_err()
        );
        Ok(())
    }
}
