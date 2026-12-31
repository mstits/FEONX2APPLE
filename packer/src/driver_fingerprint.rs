//! Stage fingerprints and shader split reuse share the packer's byte format.
//! A cold split checks tables and its input stamp before reading the package.
use crate::{fingerprints, shader_keys};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Items {
        items: Value,
    },
    Package {
        pkg: PathBuf,
    },
    Output {
        pkg: PathBuf,
        pkg_key: Option<String>,
        tables: Tables,
    },
    Cache {
        pkg: PathBuf,
        key: Option<String>,
        tables: Tables,
        key_file: Option<PathBuf>,
        output_key_file: Option<PathBuf>,
        require_all_tables: bool,
    },
    Reused {
        path: PathBuf,
        key: Option<String>,
    },
    LastNote {
        path: PathBuf,
    },
    Profile {
        root: PathBuf,
        generated: Vec<String>,
    },
    Chain {
        repo: PathBuf,
        files: Vec<PathBuf>,
        loader: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Tables {
    Generated {
        folder: PathBuf,
        names: Vec<String>,
    },
    Registered {
        side: Vec<(String, PathBuf)>,
        tables_dir: Option<PathBuf>,
    },
}

impl Tables {
    // Registered tables are covered by the input key. Only side tables
    // absent from that profile contribute to the output key. A tables_dir
    // override can satisfy completeness without changing these output paths.
    fn outputs(&self, pkg: &Path, check: Option<bool>) -> Option<Vec<PathBuf>> {
        match self {
            Self::Generated { folder, names } => {
                let files: Vec<_> = names.iter().map(|name| folder.join(name)).collect();
                let complete = match check {
                    Some(true) => files.iter().all(|p| p.is_file()),
                    Some(false) => folder.join("shader_map.tsv").is_file(),
                    None => true,
                };
                complete.then_some(files)
            }
            Self::Registered { side, tables_dir } => {
                let mut files = Vec::new();
                for (name, registered) in side {
                    if registered.is_file() {
                        continue;
                    }
                    let path = pkg.with_file_name(name);
                    if check.is_some()
                        && !tables_dir
                            .as_ref()
                            .is_some_and(|dir| dir.join(name).is_file())
                        && !path.is_file()
                    {
                        return None;
                    }
                    files.push(path);
                }
                Some(files)
            }
        }
    }
}

// Match Path.read_text's universal newlines and str.strip, including the
// extra ASCII separators Python treats as whitespace. Empty notes are hits.
fn note(path: &Path, key: Option<&str>) -> Option<String> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let (first, body) = text.split_once(['\r', '\n']).unwrap_or((&text, ""));
    if key.is_some_and(|expected| expected != first) {
        return None;
    }
    let body = body.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    Some(body.replace("\r\n", "\n").replace('\r', "\n"))
}

fn profile(root: &Path, generated: &[String]) -> Result<Value> {
    let mut paths = Vec::new();
    for entry in root
        .read_dir()
        .with_context(|| format!("Cannot list {}", root.display()))?
    {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid profile file name")?;
        if name != "patches.py" && !generated.iter().any(|s| s == name) {
            paths.push(path);
        }
    }
    paths.sort_unstable();
    Ok(serde_json::to_value(paths)?)
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self {
            Self::Items { items } => Ok(Value::String(fingerprints::fingerprint(&items)?)),
            Self::Package { pkg } => Ok(Value::String(shader_keys::package(
                &pkg,
                &mut vec![0; 1 << 20],
            )?)),
            Self::Output {
                pkg,
                pkg_key,
                tables,
            } => {
                let mut buf = vec![0; 1 << 20];
                let key = match pkg_key {
                    Some(value) => value,
                    None => shader_keys::package(&pkg, &mut buf)?,
                };
                let files = tables
                    .outputs(&pkg, None)
                    .context("Missing shader table list")?;
                Ok(Value::String(shader_keys::output(&key, files, &mut buf)))
            }
            Self::Cache {
                pkg,
                key,
                tables,
                key_file,
                output_key_file,
                require_all_tables,
            } => {
                let Some(key) = key.filter(|s| !s.is_empty() && pkg.is_dir()) else {
                    return Ok(Value::Null);
                };
                let Some(files) = tables.outputs(&pkg, Some(require_all_tables)) else {
                    return Ok(Value::Null);
                };
                let input = key_file.unwrap_or_else(|| pkg.with_added_extension("key"));
                let Some(previous) = note(&input, Some(&key)) else {
                    return Ok(Value::Null);
                };
                let mut buf = vec![0; 1 << 20];
                let pkg_key = shader_keys::package(&pkg, &mut buf)?;
                let output = shader_keys::output(&pkg_key, files, &mut buf);
                let stamp =
                    output_key_file.unwrap_or_else(|| pkg.with_added_extension("outputs.key"));
                // A measured but stale output is distinct from a skipped scan.
                Ok(if note(&stamp, Some(&output)).is_some() {
                    json!([previous, pkg_key])
                } else {
                    json!([null, null])
                })
            }
            Self::Reused { path, key } => Ok(json!(key.and_then(|key| note(&path, Some(&key))))),
            Self::LastNote { path } => Ok(Value::String(note(&path, None).unwrap_or_default())),
            Self::Profile { root, generated } => profile(&root, &generated),
            Self::Chain {
                repo,
                mut files,
                loader,
            } => {
                let exclude = repo.join(loader);
                files.retain(|path| *path != exclude);
                files.push(repo.join("dm/gfx/tools/dmsh_chain.lock"));
                Ok(serde_json::to_value(files)?)
            }
        }
    }
}
