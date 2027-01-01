//! Resolve the Mac driver's program and version choices. The scanner owns
//! the package objects. Refer to them by their inventory keys or row numbers.
use crate::profile_programs;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Sibling {
        row: BTreeMap<String, String>,
        siblings: Vec<(u64, u64)>,
    },
    Profile {
        mode: String,
        query: Value,
    },
    Nup {
        app: u64,
        application: Option<u64>,
        want: Option<u64>,
        path: String,
        own: BTreeSet<u64>,
        siblings: Vec<(u64, u64)>,
        updates: Vec<u64>,
        dlc: Vec<u64>,
    },
    NupError {
        message: String,
        count: usize,
    },
    Programs {
        path: String,
        program: Option<String>,
        ids: Vec<(u64, u64)>,
        want: Option<u64>,
    },
    Dump {
        app: u64,
        want: Option<u64>,
        pid: u64,
        path: String,
        package: String,
        selected: Option<u64>,
        under: bool,
        first: Option<PathBuf>,
    },
    Versions {
        base: Option<String>,
        updates: Vec<String>,
    },
    Picks {
        base: Option<String>,
        base_version: Option<String>,
        extracted: bool,
        have: BTreeMap<String, Option<String>>,
        versions: Vec<String>,
    },
}

fn mismatch(want: Option<u64>, application: Option<u64>, pid: u64, path: &str) -> Option<String> {
    let wanted = want.filter(|&wanted| wanted != pid && Some(wanted) != application)?;
    Some(format!(
        "no game {wanted:016X} (--title-id / TITLE_ID) in {path}, which holds {pid:016X}"
    ))
}

fn programs(
    path: String,
    program: Option<String>,
    mut ids: Vec<(u64, u64)>,
    want: Option<u64>,
) -> Result<Value> {
    // An ordinary dump (no numbered programs) follows its version inventory.
    if ids.is_empty() {
        return Ok(Value::Null);
    }
    ids.sort_unstable_by_key(|row| row.0);
    let (index, pid) = if let Some(ref text) = program {
        // Preserve arbitrary-size Python indices in the error message.
        text.parse::<u64>()
            .ok()
            .and_then(|n| ids.iter().find(|row| row.0 == n))
            .with_context(|| format!("{path} holds no program {text}"))?
    } else {
        ids.last().unwrap()
    };
    let follow = program.is_none() && want != Some(*pid);
    Ok(json!([index, pid, ids, follow]))
}

fn picks(
    base: Option<String>,
    base_version: Option<String>,
    extracted: bool,
    have: BTreeMap<String, Option<String>>,
    versions: &[String],
) -> Value {
    let mut notes = Vec::new();
    if let Some(base) = base {
        let suffix = base_version.map(|v| format!(" (v{v})")).unwrap_or_default();
        notes.push(format!("base: {base}{suffix}"));
    }
    // Earlier status messages must still reach the caller on a missing row.
    for version in versions {
        let Some(name) = have.get(version) else {
            let error = format!(
                "no NSP for update {version} (the game profile needs these versions: {})",
                versions.join(", ")
            );
            return json!([notes, error]);
        };
        if let Some(name) = name {
            notes.push(if extracted {
                format!("extracted {version}: {name}")
            } else {
                format!("update {version}: {name}")
            });
        }
    }
    json!([notes, null])
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        Ok(match self {
            Self::Sibling { row, siblings } => {
                json!(profile_programs::sibling(&row, &siblings).map(|(_, id)| id))
            }
            Self::Profile { mode, query } => {
                // JSON object keys in live profile rows are decimal title IDs.
                // Use the CLI's JSON decoder for its integer-keyed map.
                serde_json::from_value::<profile_programs::Request>(query)?.query(&mode)?
            }
            Self::Nup {
                app,
                application,
                want,
                path,
                own,
                siblings,
                mut updates,
                mut dlc,
            } => {
                // Re-read the sibling list after a profile redirect. The old
                // primary can now be a sibling packed as a separate program.
                let apart: Vec<_> = siblings
                    .into_iter()
                    .filter_map(|(index, pid)| own.contains(&pid).then_some(index))
                    .collect();
                updates.sort_unstable();
                dlc.sort_unstable();
                json!([apart, updates, dlc, mismatch(want, application, app, &path)])
            }
            Self::NupError { mut message, count } => {
                if count > 1 {
                    message.push_str("; the NUPs of a folder are read as one game: keep one game per folder, or give the .nup file to pack in place of the folder");
                }
                Value::String(message)
            }
            Self::Programs {
                path,
                program,
                ids,
                want,
            } => programs(path, program, ids, want)?,
            Self::Dump {
                app,
                want,
                pid,
                path,
                package,
                selected,
                under,
                first,
            } => {
                ensure!(
                    selected.is_none() || package.is_empty() || package == "v0",
                    "the version to pack (-p / PACKAGE) is not in the folder, which holds v0"
                );
                if let Some(error) = mismatch(want, Some(app), pid, &path) {
                    anyhow::bail!(error);
                }
                if selected.is_none_or(|i| i == 0) {
                    json!([null, []])
                } else {
                    let source = first.context("Missing program 0 in dump")?.join("romfs");
                    if under {
                        json!([source, []])
                    } else {
                        json!([null, [[0, source]]])
                    }
                }
            }
            Self::Versions { base, updates } => {
                // Later rows replace the package for an existing version but
                // retain that version's original position, including the base.
                let mut positions = BTreeMap::new();
                let mut rows = Vec::<(String, Option<usize>)>::new();
                for (version, index) in base
                    .iter()
                    .map(|v| (v, None))
                    .chain(updates.iter().enumerate().map(|(i, v)| (v, Some(i))))
                {
                    let slot = *positions.entry(version).or_insert(rows.len());
                    if slot == rows.len() {
                        rows.push((format!("v{version}"), index));
                    } else {
                        rows[slot].1 = index;
                    }
                }
                json!(rows)
            }
            Self::Picks {
                base,
                base_version,
                extracted,
                have,
                versions,
            } => picks(base, base_version, extracted, have, &versions),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_preserves_spelling_and_insertion_order() -> Result<()> {
        let rows = Request::Versions {
            base: Some("0".into()),
            updates: ["01", "1", "0", "01", "18446744073709551616"]
                .map(String::from)
                .to_vec(),
        }
        .plan()?;
        assert_eq!(
            rows,
            json!([
                ["v0", 2],
                ["v01", 3],
                ["v1", 1],
                ["v18446744073709551616", 4]
            ])
        );
        Ok(())
    }

    #[test]
    fn full_width_profile_ids_and_empty_siblings() -> Result<()> {
        let request: Request = serde_json::from_value(json!({
            "op":"profile", "mode":"nup",
            "query":{
                "app":u64::MAX, "follow":true, "siblings":[[7,0]],
                "rows":{"18446744073709551615":{"program_of":"0000000000000000"},
                        "0":{"programs":"7=ffffffffffffffff"}}
            }
        }))?;
        assert_eq!(request.plan()?, json!([7, [u64::MAX]]));
        let empty = programs("folder".into(), None, vec![], None)?;
        assert!(empty.is_null());
        Ok(())
    }

    #[test]
    fn preserve_oversized_program_in_diagnostic() {
        let bad = "18446744073709551616000";
        let error = programs("folder".into(), Some(bad.into()), vec![(0, 10)], None).unwrap_err();
        assert_eq!(error.to_string(), format!("folder holds no program {bad}"));
    }
}
