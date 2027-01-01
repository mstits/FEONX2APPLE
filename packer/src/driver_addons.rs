//! Select the add-on source and the exact contents to keep when repacking.
//! Check builder output after the progress callback, just before deciding
//! whether the native package writer must run.
use crate::image_index::Image;
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(crate) struct Request {
    work: PathBuf,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Action {
    Prepare {
        existing: bool,
        selected: bool,
        nup: bool,
        dump: bool,
    },
    Select {
        app: u64,
        built: bool,
        titles: Vec<u64>,
    },
}

fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(dir)?
        .map(|entry| entry.map(|file| file.path()))
        .collect()
}

fn image_file(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let bytes = name.as_encoded_bytes();
    // Path.suffix ignores leading dots. Ignore AppleDouble metadata even
    // on volumes where those sidecars look like regular image files.
    !bytes.starts_with(b"._")
        && bytes.len() > 4
        && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".img")
        && bytes[..bytes.len() - 4].iter().any(|&b| b != b'.')
        && path.is_file()
}

fn existing(out: &Path) -> io::Result<Value> {
    if !out.is_dir() {
        return Ok(json!({"ready":false}));
    }
    let mut images = entries(out)?;
    images.retain(|path| image_file(path));
    images.sort_unstable();
    for path in &images {
        // Follow a selected file symlink like Path.is_file(). Only a
        // rejection needs the pinned reader's detailed diagnostic.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path);
        if let Err(error) = file
            .map_err(anyhow::Error::from)
            .and_then(|file| Image::from_file(file, path, u64::MAX))
        {
            return Ok(json!({"invalid":path, "reason":error.to_string()}));
        }
    }
    Ok(json!({"ready":!images.is_empty()}))
}

fn retire(work: &Path, dump: bool) -> Value {
    // The dump writer owns its aoc directory and must retire it first.
    // All other empty selections remove the whole previous cache.
    let stale = [
        "aoc",
        "aoc.key",
        "aoc.partial",
        "aoc.old.partial",
        "aoc.sources",
    ];
    let remove = stale[usize::from(dump)..]
        .iter()
        .map(|name| work.join(name))
        .collect::<Vec<_>>();
    json!({"ready":false, "clear_dump":dump, "remove":remove})
}

// Repeated title IDs replace the value in the first insertion slot. Send
// only indices back to the owner of the opaque NUP packages and dump layers.
fn selected_rows(titles: &[u64]) -> Vec<usize> {
    let mut positions = HashMap::with_capacity(titles.len());
    let mut rows = Vec::with_capacity(titles.len());
    for (i, &title) in titles.iter().enumerate() {
        let position = *positions.entry(title).or_insert(rows.len());
        if position == rows.len() {
            rows.push(i);
        } else {
            rows[position] = i;
        }
    }
    rows
}

fn select(out: &Path, app: u64, built: bool, titles: &[u64]) -> io::Result<Value> {
    let rows = selected_rows(titles);
    let message = format!("{} DLC", titles.len());
    if built {
        // The experimental builder numbers images relative to the chosen
        // program. Use signed arithmetic even near either u64 boundary.
        let mut wanted = HashSet::with_capacity(rows.len());
        for &i in &rows {
            let slot = i128::from(titles[i]) - i128::from(app) - 0x1000;
            let image = format!("{slot}.img");
            if !out.join(&image).is_file() {
                // An incomplete set goes to the packer wholly untouched.
                return Ok(json!({"rows":rows, "message":message}));
            }
            wanted.insert(image);
        }
        let mut stale = entries(out)?;
        stale.retain(|path| {
            !path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| wanted.contains(s))
        });
        return Ok(json!({"remove":stale, "message":message}));
    }
    Ok(json!({"rows":rows, "message":message}))
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        let out = self.work.join("aoc");
        let result = match self.action {
            Action::Prepare { existing: true, .. } => existing(&out),
            Action::Prepare {
                selected: false,
                dump,
                ..
            } => Ok(retire(&self.work, dump)),
            Action::Prepare { nup, dump, .. } => {
                let stage = if nup {
                    ["unpack DLC", "unpacking"]
                } else if dump {
                    ["pack DLC", "packing"]
                } else {
                    bail!("Unsupported add-on source")
                };
                Ok(json!({"stage":stage, "nup":nup, "remove":[self.work.join("aoc.key")]}))
            }
            Action::Select { app, built, titles } => select(&out, app, built, &titles),
        };
        // Preserve the exception class and filename for a failed directory
        // listing. A rejected image follows the BuildError path instead.
        Ok(result.unwrap_or_else(|error| {
            json!({
                "errno":error.raw_os_error().unwrap_or(libc::EIO), "path":out
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_values_keep_first_slot() {
        for trial in 0..256 {
            let titles: Vec<_> = (0..trial)
                .map(|i| u64::MAX - (i * 17 + trial) % (trial % 31 + 1))
                .collect();
            let mut expected = Vec::new();
            for (i, id) in titles.iter().enumerate() {
                if !titles[..i].contains(id) {
                    expected.push(titles.iter().rposition(|t| t == id).unwrap());
                }
            }
            assert_eq!(selected_rows(&titles), expected);
        }
    }

    #[test]
    fn incomplete_output_preserves_unrelated_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let out = tmp.path();
        fs::write(out.join("1.img"), [])?;
        fs::write(out.join("3.img"), [])?;
        let titles = [0x1001, 0x1002, 0x1001];
        let incomplete = select(out, 0, true, &titles)?;
        assert_eq!(incomplete, json!({"message":"3 DLC","rows":[2,1]}));
        fs::write(out.join("2.img"), [])?;
        let complete = select(out, 0, true, &titles)?;
        assert_eq!(
            complete,
            json!({"message":"3 DLC","remove":[out.join("3.img")]})
        );
        assert!(out.join("3.img").is_file());
        Ok(())
    }
}
