//! Survey an extracted folder without materializing its RomFS. A flat dump
//! can keep its survey alongside exefs/ and romfs/, outside both input trees.
use crate::{dump_files, files};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

// Darwin's temporary directories use these aliases, even in paths supplied by
// the system. Expand them before rejecting links in user-supplied components.
fn absolute(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    if path.starts_with("/tmp") || path.starts_with("/var") {
        return Ok(Path::new("/private").join(path.strip_prefix("/")?));
    }
    Ok(path)
}

pub(crate) fn folder(path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY)
        .open(&path)
        .with_context(|| format!("Expected a directory at {}", path.display()))?;
    Ok(path.canonicalize()?)
}

// Resolve the existing part of the destination before creating any missing
// parent directories. A survey requires a fresh directory. A version build
// can reuse an existing output, but may never cover any of its image roots.
pub(crate) fn destination(
    out: &Path,
    src: &Path,
    inputs: &[PathBuf],
    fresh: bool,
) -> Result<PathBuf> {
    let out = absolute(out)?;
    let mut parent = out.as_path();
    loop {
        match parent.symlink_metadata() {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                ensure!(parent.file_name().is_some(), "Invalid dump destination");
                parent = parent.parent().context("Invalid dump parent")?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(!fresh || parent != out, "Survey output exists");
    let dest = folder(parent)?.join(out.strip_prefix(parent)?);
    // Control is optional. Reserve its name even when the folder has yet
    // to be created, including case variants on the default APFS volume.
    let control = dest
        .strip_prefix(src)
        .ok()
        .and_then(|relative| relative.iter().next())
        .is_some_and(|top| top.eq_ignore_ascii_case("control"));
    ensure!(
        !control
            && !src.starts_with(&dest)
            && !inputs
                .iter()
                .any(|input| dest.starts_with(input) || input.starts_with(&dest)),
        "Dump output would overlap an input folder"
    );
    let parent = dest.parent().context("Invalid dump parent")?;
    fs::create_dir_all(parent)?;
    Ok(folder(parent)?.join(dest.file_name().context("Invalid dump destination")?))
}

fn row(rows: &mut impl Write, path: &Path, name: &str, tag: &str) -> Result<()> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Invalid RomFS entry {}", path.display());
    let mut buf = [0; 32];
    let head = &mut buf[..meta.len().min(32) as usize];
    file.read_exact(head)?;
    write!(rows, "/{name}\t{}\t", meta.len())?;
    for b in head {
        write!(rows, "{b:02x}")?;
    }
    writeln!(rows, "{tag}")?;
    Ok(())
}

fn manifest(out: &Path, roots: &[(PathBuf, String)]) -> Result<usize> {
    let mut rows = BufWriter::new(File::create_new(out.join("romfs_manifest.tsv"))?);
    writeln!(rows, "# path\tbytes\tfirst 32 bytes (hex)")?;
    let modules = out.join("romfs_nro");
    let mut seen = HashSet::new();
    let mut budget = 512usize << 20;
    let mut count = 0;
    for (root, tag) in roots {
        // Python's os.walk emits files before descending into directories,
        // preserving the filesystem's enumeration order within each group.
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let start = stack.len();
            for entry in dir.read_dir()? {
                let entry = entry?;
                let ty = entry.file_type()?;
                let path = entry.path();
                if ty.is_dir() {
                    stack.push(path);
                    continue;
                }
                ensure!(ty.is_file(), "Invalid RomFS entry {}", path.display());
                if entry.file_name() == ".listing" {
                    continue;
                }
                let name = path
                    .strip_prefix(root)?
                    .to_str()
                    .context("Invalid RomFS name")?;
                ensure!(!name.contains(['\t', '\r', '\n']), "Invalid manifest path");
                budget = budget
                    .checked_sub(name.len() + 1)
                    .context("Oversized manifest paths")?;
                if roots.len() > 1 && !seen.insert(name.to_owned()) {
                    continue;
                }
                if name
                    .as_bytes()
                    .last_chunk::<4>()
                    .is_some_and(|s| s.eq_ignore_ascii_case(b".nro"))
                {
                    let target = modules.join(name);
                    fs::create_dir_all(target.parent().unwrap())?;
                    files::transfer(&path, &target)?;
                    row(&mut rows, &target, name, tag)?;
                } else {
                    row(&mut rows, &path, name, tag)?;
                }
                count += 1;
            }
            stack[start..].reverse();
        }
    }
    rows.flush()?;
    rows.get_ref().sync_all()?;
    Ok(count)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [src, out, under, siblings @ ..] = args else {
        anyhow::bail!("Expected dump source, destination and underlying RomFS");
    };
    ensure!(siblings.len().is_multiple_of(2), "Missing sibling RomFS");
    let src = folder(src)?;
    let exefs = src.join("exefs");
    let romfs = src.join("romfs");
    ensure!(
        exefs.symlink_metadata().is_ok_and(|m| m.is_dir())
            && exefs
                .join("main.npdm")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
            && romfs.symlink_metadata().is_ok_and(|m| m.is_dir()),
        "{}: no exefs/main.npdm and romfs",
        src.display()
    );
    let mut roots = vec![(folder(&romfs)?, String::new())];
    if under != Path::new("-") {
        roots.push((folder(under)?, String::new()));
    }
    let mut programs = BTreeMap::new();
    for pair in siblings.as_chunks::<2>().0 {
        let id = pair[0]
            .to_str()
            .context("Invalid program number")?
            .parse::<u16>()?;
        ensure!(
            id < 4096 && programs.insert(id, &pair[1]).is_none(),
            "Invalid sibling program"
        );
    }
    for (id, path) in programs {
        roots.push((folder(path)?, format!("\tprogram:{id}")));
    }

    let mut inputs = vec![folder(&exefs)?];
    inputs.extend(roots.iter().map(|(dir, _)| dir.clone()));
    let dest = destination(out, &src, &inputs, true)?;
    let stage = tempfile::tempdir_in(dest.parent().unwrap())?;
    dump_files::stage(&src, stage.path())?;
    let count = manifest(stage.path(), &roots)?;
    files::swap(stage.path(), &dest, false)?;
    println!("{count}");
    Ok(())
}
