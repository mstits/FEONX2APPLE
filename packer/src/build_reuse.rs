//! Check every selected extraction against its registered module IDs in one
//! pass. Report aliases, mixed builds and any coverage the rewriter recorded.
use crate::{derive, files::lines, metadata::regular};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

// Rows are ordered pairs because both the version order and module order
// appear in diagnostics. The profile reader has already resolved duplicates.
type Row = Vec<(String, String)>;
type Packed<'a> = HashMap<&'a str, &'a str>;

#[derive(Deserialize)]
struct Selection {
    root: PathBuf,
    version: String,
    row: Option<Row>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Check {
        selections: Vec<Selection>,
        batch: bool,
    },
    Matches {
        got: Row,
        want: Row,
        modules: HashSet<String>,
    },
    Coverage {
        patched: PathBuf,
        modules: Vec<String>,
    },
    Profile {
        got: Row,
        builds: Vec<(String, Row)>,
        modules: HashSet<String>,
        version: String,
        same_title: bool,
        patched: Option<PathBuf>,
    },
}

fn check(selections: &[Selection], batch: bool) -> Result<Vec<String>> {
    let mut issues = Vec::new();
    for selection in selections {
        let version = &selection.version;
        let prefix = if batch {
            format!("{version}: ")
        } else {
            String::new()
        };
        let Some(row) = &selection.row else {
            issues.push(format!("{prefix}{version} has no build row"));
            continue;
        };
        let exefs = selection.root.join("ExeFS");
        for (name, expected) in row {
            if name != "display" {
                derive::module(name)?;
                // Read once, including when a mismatch needs a diagnostic.
                let actual = derive::build_id(&exefs.join(name))?;
                if actual != *expected {
                    issues.push(format!("{prefix}{name} {actual} (registered {expected})"));
                }
            }
        }
    }
    Ok(issues)
}

fn packed(row: &Row) -> Packed<'_> {
    row.iter()
        .filter(|(name, _)| name != "display")
        .map(|(name, id)| (name.as_str(), id.as_str()))
        .collect()
}

fn matches(got: &Packed<'_>, want: &Row, modules: &HashSet<String>) -> bool {
    if got.is_empty() {
        return false;
    }
    let mut count = 0;
    for (name, id) in want {
        // A row may include unloaded modules, but every actual import must
        // match even if the profile did not explicitly list it for loading.
        match got.get(name.as_str()) {
            Some(actual) if *actual == id => count += 1,
            Some(_) => return false,
            None if modules.contains(name) => return false,
            None => (),
        }
    }
    count == got.len()
}

#[derive(Default, Serialize)]
struct Coverage {
    name: String,
    registered: String,
    sdk_applied: Vec<String>,
    sdk_absent: Vec<String>,
    applied: Vec<String>,
    missing: Vec<(String, String)>,
    uncovered: bool,
}

fn coverage(patched: &Path, modules: &[String]) -> Result<Vec<Coverage>> {
    let mut reports = Vec::new();
    for name in modules {
        derive::module(name)?;
        let Ok(mut file) = regular(&patched.join(format!("{name}.match.tsv"))) else {
            continue;
        };
        let mut text = String::new();
        if let Err(error) = file.read_to_string(&mut text) {
            if error.kind() == io::ErrorKind::InvalidData {
                return Err(error.into());
            }
            continue;
        }
        let mut row = Coverage {
            name: name.clone(),
            ..Coverage::default()
        };
        let mut known = Vec::new();
        for line in lines(&text) {
            let mut parts = line.split('\t');
            let (Some(kind), Some(field), Some(offsets), Some(detail), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                continue;
            };
            match kind {
                "registered" => {
                    let tag: String = field.chars().take(8).collect();
                    known.push(format!("{offsets} ({tag}…) has {detail} cuts"));
                }
                "sdk" if offsets == "-" => row.sdk_absent.push(field.into()),
                "sdk" => row.sdk_applied.push(field.into()),
                "patch" if offsets == "-" => row.missing.push((field.into(), detail.into())),
                "patch" => row.applied.push(field.into()),
                _ => (),
            }
        }
        row.uncovered = !known.is_empty()
            && row.sdk_applied.is_empty()
            && row.applied.is_empty()
            && row.missing.is_empty();
        row.registered = known.join("; ");
        reports.push(row);
    }
    Ok(reports)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "build-reuse reads one JSON request on stdin"
    );
    let mut out = io::BufWriter::new(io::stdout().lock());
    match serde_json::from_reader(io::stdin().lock())? {
        Request::Check { selections, batch } => {
            serde_json::to_writer(&mut out, &check(&selections, batch)?)?
        }
        Request::Matches { got, want, modules } => {
            serde_json::to_writer(&mut out, &matches(&packed(&got), &want, &modules))?
        }
        Request::Coverage { patched, modules } => {
            serde_json::to_writer(&mut out, &coverage(&patched, &modules)?)?
        }
        Request::Profile {
            got,
            builds,
            modules,
            version,
            same_title,
            patched,
        } => {
            let actual = packed(&got);
            let mut known = HashSet::new();
            let mut labels = Vec::new();
            let mut versions = Vec::new();
            for (tag, row) in &builds {
                let mut display = "";
                for (name, id) in row {
                    if name == "display" {
                        display = id;
                    } else {
                        known.insert((name, id));
                    }
                }
                labels.push(format!("{tag} {display}"));
                if matches(&actual, row, &modules) {
                    versions.push(tag.as_str());
                }
            }
            let other: Vec<_> = got
                .iter()
                .filter(|(name, id)| name != "display" && !known.contains(&(name, id)))
                .map(|(name, _)| name.clone())
                .collect();
            let kind = if versions.contains(&version.as_str()) {
                if same_title { "registered" } else { "alias" }
            } else if versions.is_empty() {
                "unknown"
            } else {
                "retagged"
            };
            let reports = match patched {
                Some(dir) => coverage(&dir, &other)?,
                None => Vec::new(),
            };
            serde_json::to_writer(
                &mut out,
                &(kind, versions, labels.join(", "), other, reports),
            )?;
        }
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_can_expand_but_never_shrink_the_loaded_set() {
        let row = vec![
            ("display".into(), "1".into()),
            ("main".into(), "a".into()),
            ("sdk".into(), "b".into()),
            ("extra".into(), "c".into()),
        ];
        let required = HashSet::from(["main".into(), "sdk".into()]);
        assert!(!matches(&Packed::new(), &row, &required));
        assert!(!matches(&Packed::from([("main", "a")]), &row, &required));
        assert!(matches(
            &Packed::from([("main", "a"), ("sdk", "b")]),
            &row,
            &required
        ));
        let mut with_extra = packed(&row);
        assert!(matches(&with_extra, &row, &required));
        with_extra.insert("extra", "wrong");
        assert!(!matches(&with_extra, &row, &required));
        with_extra.insert("extra", "c");
        with_extra.insert("another", "id");
        assert!(!matches(&with_extra, &row, &required));
    }
}
