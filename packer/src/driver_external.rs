//! External image staging and the DLC decoder memo. The published tree
//! and the extraction cache are separate. Validate each private copy before
//! the driver's interruptible directory exchange can make it visible.
use crate::image_index::Image;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fmt,
    fs::{self, File, Metadata},
    io::{self, BufReader, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

// Darwin times may precede 1970 or exceed i64 nanoseconds. Transport the
// exact decimal counts and convert them to Python integers for repr().
type Snapshot = Vec<(String, (u64, u64, String, String))>;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Inspect {
        source: PathBuf,
        out: PathBuf,
    },
    Copy {
        source: PathBuf,
        staged: PathBuf,
        inputs: Snapshot,
    },
    Decode {
        game: PathBuf,
        roots: Vec<PathBuf>,
    },
    Recall {
        work: PathBuf,
        key: String,
    },
    Store {
        work: PathBuf,
        key: String,
        text: Option<String>,
    },
}

fn nanos(seconds: i64, fraction: i64) -> String {
    (i128::from(seconds) * 1_000_000_000 + i128::from(fraction)).to_string()
}

fn modified(meta: &Metadata) -> String {
    nanos(meta.mtime(), meta.mtime_nsec())
}

// The driver formats file errors with the native errno and Python's
// filename quoting. Keep those distinct from invalid image diagnostics.
#[derive(Debug)]
struct FileError(i32, PathBuf);

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.1.display())
    }
}

fn at<T>(path: &Path, result: io::Result<T>) -> Result<T> {
    result.map_err(|e| {
        let code = e.raw_os_error().unwrap_or(libc::EIO);
        anyhow::Error::new(e).context(FileError(code, path.into()))
    })
}

fn image_name(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (ext.eq_ignore_ascii_case("img")
        && !stem.trim_start_matches('.').is_empty()
        && !name.starts_with("._"))
    .then_some(stem)
}

fn snapshot(dir: &Path, images_only: bool) -> Result<Snapshot> {
    let mut names = vec![];
    for entry in at(dir, dir.read_dir())? {
        let name = at(dir, entry)?
            .file_name()
            .into_string()
            .ok()
            .context("Invalid DLC file name")?;
        if !images_only || image_name(&name).is_some() {
            names.push(name);
        }
    }
    // Preserve the first failing output path even for multiple broken links.
    names.sort_unstable();
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let path = dir.join(&name);
        let meta = path.metadata();
        if images_only && !meta.as_ref().is_ok_and(Metadata::is_file) {
            continue;
        }
        let meta = at(&path, meta)?;
        rows.push((
            name,
            (
                meta.ino(),
                meta.len(),
                modified(&meta),
                nanos(meta.ctime(), meta.ctime_nsec()),
            ),
        ));
    }
    Ok(rows)
}

fn copy(source: &Path, staged: &Path, inputs: &Snapshot) -> Result<Value> {
    // The caller removed the old partial. Refuse to enter an existing tree.
    let tmp = staged.parent().context("Missing DLC staging directory")?;
    let work = tmp.parent().context("Missing DLC workspace")?;
    at(work, fs::create_dir_all(work))?;
    at(tmp, fs::create_dir(tmp))?;
    at(staged, fs::create_dir(staged))?;
    let changed = || {
        format!(
            "DLC images changed while copying; rebuild when --aoc-dir is stable: {}",
            source.display()
        )
    };
    for (name, _) in inputs {
        let image = source.join(name);
        let index = image_name(name).unwrap_or_default();
        ensure!(
            index.len() <= 4
                && !index.starts_with('0')
                && index.bytes().all(|b| b.is_ascii_digit())
                && index.parse::<u16>().is_ok_and(|i| i <= 2000),
            "--aoc-dir needs images named <index>.img with indices 1 to 2000: {}",
            image.display()
        );
        let target = staged.join(format!("{index}.img"));
        ensure!(
            !target.exists(),
            "--aoc-dir has more than one image for DLC index {index}: {}",
            source.display()
        );
        // Like Path.is_file, follow a selected symlink to a regular file.
        let input = at(
            &image,
            File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&image),
        )?;
        ensure!(at(&image, input.metadata())?.is_file(), changed());
        let mut output = at(
            &target,
            File::options()
                .create_new(true)
                .read(true)
                .write(true)
                .open(&target),
        )?;
        let mut reader = BufReader::with_capacity(1 << 20, input);
        at(&target, io::copy(&mut reader, &mut output))?;
        Image::from_file(output, &target, u64::MAX)
            .with_context(|| format!("invalid RomFS image (--aoc-dir): {}", image.display()))?;
    }
    ensure!(*inputs == snapshot(source, true)?, changed());
    Ok(serde_json::to_value(snapshot(staged, false)?)?)
}

fn decode(game: &Path, roots: &[PathBuf]) -> Value {
    if roots.is_empty() {
        return json!([null, null, {"oodle_packs":[false,""], "ue_legacy":[false,""]}]);
    }
    let main = game.join("ExeFS/main");
    // A directory or missing root disables the memo for the entire set.
    let mut images = Vec::with_capacity(roots.len());
    for path in roots {
        let Some(meta) = path.metadata().ok().filter(Metadata::is_file) else {
            return json!([main, null, null]);
        };
        images.push((path, meta.len(), modified(&meta)));
    }
    json!([main, images, null])
}

fn recall(work: &Path, key: &str) -> Option<String> {
    let memo = fs::read_to_string(work.join("aoc.sources")).ok()?;
    let (saved, text) = memo.split_once(['\r', '\n'])?;
    (saved == key).then(|| text.to_owned())
}

fn store(work: &Path, key: &str, text: Option<String>) -> io::Result<()> {
    let memo = work.join("aoc.sources");
    let Some(text) = text else {
        return fs::remove_file(memo);
    };
    let mut temp = tempfile::Builder::new()
        .prefix(".aoc.sources.")
        .tempfile_in(work)?;
    writeln!(temp, "{key}\n{text}")?;
    temp.persist(memo)?;
    Ok(())
}

impl Request {
    pub(crate) fn plan(self) -> Result<Value> {
        match self.execute() {
            Err(error) => match error.downcast_ref::<FileError>() {
                Some(FileError(code, path)) => Ok(json!({"errno":code, "path":path})),
                None => Err(error),
            },
            result => result,
        }
    }

    fn execute(self) -> Result<Value> {
        match self {
            Self::Inspect { source, out } => {
                let inputs = snapshot(&source, true)?;
                let existing = out.is_dir().then(|| snapshot(&out, false)).transpose()?;
                Ok(json!([inputs, existing]))
            }
            Self::Copy {
                source,
                staged,
                inputs,
            } => copy(&source, &staged, &inputs),
            Self::Decode { game, roots } => Ok(decode(&game, &roots)),
            Self::Recall { work, key } => Ok(json!(recall(&work, &key))),
            Self::Store { work, key, text } => {
                // A memo is optional. Never lose the decoder's result on a
                // read-only volume or if the workspace has disappeared.
                let _ = store(&work, &key, text);
                Ok(Value::Null)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_index_never_overwrites_first_copy() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let staged = root.path().join("work/external-dlc.partial/aoc");
        fs::create_dir(&source)?;
        let mut bytes = b"DMROMFS1".to_vec();
        for word in [32_u64, 24, 1, 1, 0, 0] {
            bytes.extend(word.to_le_bytes());
        }
        fs::write(source.join("1.IMG"), &bytes)?;
        let mut inputs = snapshot(&source, true)?;
        // Simulate a case-sensitive source on an ordinary Mac volume.
        inputs.push(("1.img".into(), inputs[0].1.clone()));
        let error = copy(&source, &staged, &inputs).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("more than one image for DLC index 1:")
        );
        assert_eq!(fs::read(staged.join("1.img"))?, bytes);
        Ok(())
    }
}
