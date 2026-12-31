//! Publish one extracted version's code and metadata. The image builder
//! handles RomFS separately, so never replace the surrounding directory.
use crate::{dump, dump_files as source, files, metadata::regular};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

fn same(a: &Path, b: &Path, buffer: &mut [u8]) -> Result<bool> {
    let (mut a, mut b) = (regular(a)?, regular(b)?);
    let mut left = a.metadata()?.len();
    if left != b.metadata()?.len() {
        return Ok(false);
    }
    let (x, y) = buffer.split_at_mut(buffer.len() / 2);
    while left != 0 {
        let n = left.min(x.len() as u64) as usize;
        a.read_exact(&mut x[..n])?;
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(true)
}

// A pre-existing version can contain obsolete modules. Reject foreign trees,
// links and nested folders before a swap could retire them with the old code.
pub(crate) fn same_modules(old: &Path, next: &Path, buffer: &mut [u8]) -> Result<bool> {
    let mut old_entries = old.read_dir()?.peekable();
    if old_entries.peek().is_none() {
        return Ok(false);
    }
    ensure!(
        source::file(old.join("main"))?.is_some() && source::file(old.join("main.npdm"))?.is_some(),
        "Unrecognized ExeFS directory"
    );
    // Paths differing only by case can open the same file on APFS. Match
    // actual directory entries, so a changed module spelling triggers a swap.
    let mut names = next
        .read_dir()?
        .map(|item| item.map(|f| f.file_name()))
        .collect::<io::Result<HashSet<_>>>()?;
    let mut equal = true;
    for entry in old_entries {
        let entry = entry?;
        ensure!(entry.file_type()?.is_file(), "Invalid ExeFS entry");
        let name = entry.file_name();
        equal = equal && names.remove(&name) && same(&entry.path(), &next.join(name), buffer)?;
    }
    Ok(equal && names.is_empty())
}

fn existing(path: &Path, directory: bool) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                },
                "Invalid output at {}",
                path.display()
            );
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

struct Change {
    from: PathBuf,
    to: PathBuf,
    replace: bool,
}

pub(crate) fn publish(stage: tempfile::TempDir, out: &Path, with_code: bool) -> Result<bool> {
    let mut changes = Vec::new();
    let mut buffer = vec![0; 256 << 10];
    for name in ["ExeFS", "control.nacp", "icon.jpg"] {
        if !with_code && name == "ExeFS" {
            continue;
        }
        let next = stage.path().join(name);
        let old = out.join(name);
        let code = name == "ExeFS";
        let replace = existing(&old, code)?;
        if !existing(&next, code)? {
            // Retire stale metadata by moving it to staging. This also makes
            // the removal reversible until all three paths have succeeded.
            ensure!(!code, "Missing staged code");
            if replace {
                changes.push(Change {
                    from: old,
                    to: next,
                    replace: false,
                });
            }
            continue;
        }
        if replace
            && if code {
                same_modules(&old, &next, &mut buffer)?
            } else {
                same(&old, &next, &mut buffer)?
            }
        {
            continue;
        }
        changes.push(Change {
            from: next,
            to: old,
            replace,
        });
    }

    // A subsequent image build can be interrupted, even on a warm ExeFS hit.
    // Invalidate the previous NSP marker under the output lock first.
    let key = out.join("extract.key");
    if with_code && existing(&key, false)? {
        fs::remove_file(key)?;
    }
    for (i, change) in changes.iter().enumerate() {
        if let Err(e) = files::swap(&change.from, &change.to, change.replace) {
            for previous in changes[..i].iter().rev() {
                if let Err(rollback) = files::swap(&previous.to, &previous.from, previous.replace) {
                    let backup = stage.keep();
                    bail!(
                        "Dump publication failed ({e}) and rollback failed ({rollback}). Staged data retained at {}",
                        backup.display()
                    );
                }
            }
            return Err(e);
        }
    }
    Ok(!changes.is_empty())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [src, out, expected, extra @ ..] = args else {
        bail!("Expected a dump version, destination and program ID");
    };
    let expected = expected
        .to_str()
        .filter(|n| n.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|n| n.parse::<u64>().ok())
        .context("Invalid expected program ID")?;
    let changed = stage(src, out, expected, extra)?;
    println!("{}", if changed { "packed" } else { "kept" });
    Ok(())
}

pub(crate) fn stage(src: &Path, out: &Path, expected: u64, extra: &[PathBuf]) -> Result<bool> {
    let missing = || {
        format!(
            "{}: no exefs/main, exefs/main.npdm and romfs",
            src.display()
        )
    };
    ensure!(source::directory(src)?, "{}", missing());
    let root = dump::folder(src)?;
    let npdm = source::code(src)?.with_context(missing)?;
    let exefs = root.join("exefs");
    let romfs = root.join("romfs");
    ensure!(
        source::file(exefs.join("main"))?.is_some() && source::directory(&romfs)?,
        "{}",
        missing()
    );
    let id = source::program_id(&npdm)?;
    ensure!(
        id == expected,
        "{}: program ID {id:016X}, the base is {expected:016X}",
        src.display()
    );

    // Sibling and lower-layer RomFS roots may be outside this version.
    // The image builder still needs them after the code is published.
    let mut inputs = vec![dump::folder(&exefs)?, dump::folder(&romfs)?];
    for path in extra {
        inputs.push(dump::folder(path)?);
    }
    let dest = dump::destination(out, &root, &inputs, false)?;
    fs::create_dir_all(&dest)?;
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(&dest)?;
    lock.try_lock().context("Another dump build is active")?;
    // On a case-insensitive volume output/ExeFS aliases output/exefs.
    // Never replace another input version mistaken for generated output.
    ensure!(
        !(source::directory(&dest.join("romfs"))? && source::code(&dest)?.is_some()),
        "Dump output contains an extracted version"
    );
    let stage = tempfile::tempdir_in(&dest)?;
    let staged = source::stage(&root, stage.path())?;
    ensure!(
        staged.id()? == expected && existing(&stage.path().join("ExeFS/main"), false)?,
        "Dump changed while staging"
    );
    publish(stage, &dest, true)
}
