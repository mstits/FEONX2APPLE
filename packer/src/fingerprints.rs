//! Build-stage input fingerprints, byte-compatible with the pinned driver.
//! Each item has a NUL-delimited tag. Preserve caller order for file groups
//! and sort directory entries by the full relative name, not path components.
use crate::shader_keys::{digest, hex};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
};

struct Entry<'a> {
    name: &'a str,
    file: Option<&'a Path>,
    bytes: Option<[u8; 32]>,
}

impl<'a> Entry<'a> {
    fn parse(input: &'a Value) -> Result<Self> {
        if let Some(path) = input.as_str() {
            let name = if path == "." {
                ""
            } else {
                path.rsplit('/').next().unwrap()
            };
            return Ok(Self {
                name,
                file: Some(Path::new(path)),
                bytes: None,
            });
        }
        // The virtual reader supplies a complete digest or a missing marker.
        let [name, value] = input.as_array().context("Invalid file entry")?.as_slice() else {
            bail!("Expected file name and digest")
        };
        let name = name.as_str().context("Invalid virtual file name")?;
        let bytes = if value.is_null() {
            None
        } else {
            let text = value.as_str().context("Invalid virtual file digest")?;
            ensure!(
                text.len() == 64 && text.bytes().all(|n| n.is_ascii_hexdigit()),
                "Invalid virtual file digest"
            );
            let mut bytes = [0; 32];
            for (pair, byte) in bytes.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&text[2 * pair..2 * pair + 2], 16)?;
            }
            Some(bytes)
        };
        Ok(Self {
            name,
            file: None,
            bytes,
        })
    }
}

fn read_batch(batch: &mut [Entry<'_>]) {
    let mut buf = vec![0; 256 << 10];
    for entry in batch {
        if let Some(file) = entry.file {
            // Any read error discards even a partial digest.
            entry.bytes = digest(file, &mut buf).ok().map(Into::into);
        }
    }
}

fn files(hash: &mut Sha256, value: &Value) -> Result<()> {
    let mut entries = value
        .as_array()
        .context("Expected a file list")?
        .iter()
        .map(Entry::parse)
        .collect::<Result<Vec<_>>>()?;
    // Large tool closures consist of many small independent files. Each
    // scoped reader reuses one buffer. Only fold the outputs in input order.
    if entries.len() >= 32 {
        thread::scope(|scope| -> Result<()> {
            let width = entries.len().div_ceil(8).max(8);
            let mut batches = entries.chunks_mut(width);
            let first = batches.next().unwrap();
            for batch in batches {
                thread::Builder::new().spawn_scoped(scope, move || read_batch(batch))?;
            }
            read_batch(first);
            Ok(())
        })?;
    } else {
        read_batch(&mut entries);
    }
    for entry in entries {
        hash.update(entry.name);
        hash.update([0]);
        hash.update(
            entry
                .bytes
                .as_ref()
                .map_or(&b"missing"[..], |b| b.as_slice()),
        );
    }
    Ok(())
}

fn row(hash: &mut Sha256, path: &str, size: u64, ns: i128, stat: bool) {
    hash.update(path);
    hash.update([0]);
    hash.update(size.to_string());
    hash.update([0]);
    if stat {
        hash.update(ns.to_string());
    }
    hash.update(b"\n");
}

fn tree(hash: &mut Sha256, value: &Value, stat: bool) -> Result<()> {
    if let Some(rows) = value.as_array() {
        // The mounted RomFS view yields sorted rows with its own times.
        for record in rows {
            let [path, size, mtime] = record
                .as_array()
                .context("Expected a metadata row")?
                .as_slice()
            else {
                bail!("Invalid metadata row")
            };
            row(
                hash,
                path.as_str().context("Invalid relative path")?,
                size.as_u64().context("Invalid file size")?,
                mtime.as_str().context("Invalid file time")?.parse()?,
                stat,
            );
        }
        return Ok(());
    }
    let root = Path::new(value.as_str().context("Expected a directory path")?);
    let mut todo = vec![root.to_owned()];
    let mut rows = Vec::new();
    while let Some(dir) = todo.pop() {
        let Ok(iter) = dir.read_dir() else { continue };
        for entry in iter {
            let entry = entry?;
            let path = entry.path();
            // A symlink contributes its own metadata, even for a directory.
            if entry.file_type()?.is_dir() {
                todo.push(path);
            } else {
                let metadata = entry.metadata()?;
                let ns = i128::from(metadata.mtime()) * 1_000_000_000
                    + i128::from(metadata.mtime_nsec());
                rows.push((
                    path.strip_prefix(root)?
                        .to_str()
                        .context("Invalid UTF-8 file name")?
                        .to_owned(),
                    metadata.len(),
                    ns,
                ));
            }
        }
    }
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (path, size, ns) in rows {
        row(hash, &path, size, ns, stat);
    }
    Ok(())
}

pub(crate) fn fingerprint(items: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    for item in items.as_array().context("Expected fingerprint items")? {
        let [tag, value] = item
            .as_array()
            .context("Invalid fingerprint item")?
            .as_slice()
        else {
            bail!("Expected a fingerprint tag and input")
        };
        let tag = tag.as_str().context("Invalid fingerprint tag")?;
        hash.update([0]);
        hash.update(tag);
        hash.update([0]);
        match tag {
            "repr" => hash.update(value.as_str().context("Expected a repr string")?),
            "files" => files(&mut hash, value)?,
            "tree" | "stat" => tree(&mut hash, value, tag == "stat")?,
            "cmd" | "tool" if value.is_null() => hash.update(b"missing"),
            "cmd" | "tool" => {
                for line in value
                    .as_str()
                    .context("Invalid command output")?
                    .split_inclusive('\n')
                {
                    if !(line.starts_with("InstalledDir:")
                        || tag == "tool" && line.starts_with("Target:"))
                    {
                        hash.update(line);
                    }
                }
            }
            _ => bail!("Unknown fingerprint input"),
        }
    }
    Ok(hex(&hash.finalize()))
}

pub fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "Expected fingerprints with a JSON request on stdin"
    );
    const LIMIT: u64 = 128 << 20;
    let mut data = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= LIMIT,
        "Fingerprint input list is too large"
    );
    let items: Value = serde_json::from_slice(&data)?;
    drop(data);
    println!("{}", fingerprint(&items)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserve_key_format_and_distinguish_tools_from_commands() -> Result<()> {
        let version = "InstalledDir: here\nBuild 1\nTarget: mac\nInstalledDir: there";
        let items = json!([
            ["repr", "'stage'"],
            ["cmd", version],
            ["tool", version],
            ["tool", null]
        ]);
        assert_eq!(
            fingerprint(&items)?,
            "a3c3d42a471315d5fd654763ad35c489ceb9db2a3a7c50ed5a973a1dffd93efc"
        );
        let rows = json!([["abc", 0, "-2"]]);
        assert_eq!(
            fingerprint(&json!([["stat", rows], ["tree", rows]]))?,
            "03c601beeb043984f80f88e3d1a419db95be3c9125cfc4c472a1d921d251d2f6"
        );
        Ok(())
    }

    #[test]
    fn malformed_inputs_do_not_become_missing_files() {
        for item in [
            json!(["bad", []]),
            json!(["repr", false]),
            json!(["files", [["file", "tiny"]]]),
            json!(["files", [["file", "+0".repeat(32)]]]),
            json!(["files", [[]]]),
            json!(["stat", [["file", -1, "12"]]]),
            json!(["tree", [["file", 1, "bad"]]]),
            json!(["cmd", []]),
        ] {
            assert!(fingerprint(&json!([item])).is_err());
        }
    }

    #[test]
    fn parallel_reads_keep_order_and_preserve_missing_entries() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut paths = vec![];
        let mut expected = vec![];
        for index in (0..200_u32).rev() {
            let name = format!("input-{index}");
            let path = temp.path().join(&name);
            let data = index.to_le_bytes();
            let digest = if index.is_multiple_of(5) {
                None
            } else {
                std::fs::write(&path, data)?;
                Some(hex(&Sha256::digest(data)))
            };
            paths.push(path);
            expected.push((name, digest));
        }
        assert_eq!(
            fingerprint(&json!([["files", paths]]))?,
            fingerprint(&json!([["files", expected]]))?
        );
        Ok(())
    }
}
