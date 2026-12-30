//! Stream a flat or layered extracted RomFS to the host's DMROMFS1 layout.
use crate::{
    dump,
    dump_tree::{self, Entry, Tree, open},
    extraction::identity,
    files,
    shaders::romfs,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{self, BufWriter, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempPath};

const MAGIC: &[u8; 8] = b"DMROMFS1";
const HEADER: u64 = 32;

// Encode the fixed-width entries and name pool in a single allocation.
fn index(tree: &Tree) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let count = tree.entries.len();
    let size = tree
        .entries
        .iter()
        .try_fold(count.checked_mul(24).context("RomFS too large")?, |n, e| {
            n.checked_add(e.name.len())
        })
        .context("RomFS index too large")?;
    bytes.try_reserve_exact(size)?;
    let mut offset = HEADER;
    let mut pool = 0u32;
    for e in &tree.entries {
        let start = if e.file.is_some() {
            let at = offset;
            offset = offset.checked_add(e.b).context("RomFS too large")?;
            at
        } else {
            e.a
        };
        let len = u16::try_from(e.name.len())?;
        bytes.extend(start.to_le_bytes());
        bytes.extend(e.b.to_le_bytes());
        bytes.extend(pool.to_le_bytes());
        bytes.extend(len.to_le_bytes());
        bytes.extend([u8::from(e.file.is_some()), 0]);
        pool = pool
            .checked_add(u32::from(len))
            .context("RomFS name pool too large")?;
    }
    for e in &tree.entries {
        bytes.extend_from_slice(&e.name);
    }
    ensure!(
        offset - HEADER == tree.bytes && offset <= i64::MAX as u64 - size as u64,
        "Invalid RomFS size"
    );
    ensure!(
        romfs::validate(&bytes, count, offset) == Some(0),
        "Invalid RomFS index"
    );
    Ok(bytes)
}

// Expose the progress path only after a complete header has been written.
// If a previous run was killed, leave its data untouched and keep the new
// image at its private name. The driver's byte counter can stay stale on
// that retry, but publication and cache validation still work normally.
fn progress(image: NamedTempFile, out: &Path) -> Result<NamedTempFile> {
    let part = out.with_extension("img.part");
    if existing(&part)?.is_some() {
        let mut header = [0; HEADER as usize];
        open(&part, false)?
            .0
            .read_exact(&mut header)
            .with_context(|| format!("Unrecognized progress file {}", part.display()))?;
        let word = |i| u64::from_le_bytes(header[i..i + 8].try_into().unwrap());
        let (offset, size, count) = (word(8), word(16), word(24));
        ensure!(
            &header[..8] == MAGIC
                && offset >= HEADER
                && (1..=u32::MAX as u64).contains(&count)
                && (count * 24 + count - 1..=count * 24 + (count - 1) * 768).contains(&size)
                && offset <= i64::MAX as u64 - size,
            "Unrecognized progress file {}",
            part.display()
        );
        return Ok(image);
    }
    let file = image.persist_noclobber(&part)?;
    Ok(NamedTempFile::from_parts(
        file,
        TempPath::try_from_path(part)?,
    ))
}

fn copy_files(entries: &[Entry], dst: &mut impl Write) -> Result<()> {
    for e in entries {
        if let Some(path) = &e.file {
            let (input, meta) = open(path, false)?;
            ensure!(
                meta.len() == e.b && io::copy(&mut input.take(e.b), dst)? == e.b,
                "RomFS changed while packing {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn payload(entries: &[Entry]) -> u64 {
    entries
        .iter()
        .filter(|e| e.file.is_some())
        .map(|e| e.b)
        .sum()
}

// Concurrent opens help on large runs of small files. Keep the first
// chunk on the writer and drain the others in index order. Cap the total
// queued payload, streaming larger batches directly to the image.
fn write_batch(entries: &[Entry], dst: &mut impl Write) -> Result<()> {
    if entries.len() < dump_tree::PARALLEL_MIN || payload(entries) > 16 << 20 {
        return copy_files(entries, dst);
    }
    std::thread::scope(|scope| -> Result<()> {
        let mut parts = entries.chunks(entries.len().div_ceil(dump_tree::READERS));
        let first = parts.next().unwrap();
        let mut pending = Vec::with_capacity(parts.len());
        for part in parts {
            pending.push(std::thread::Builder::new().spawn_scoped(
                scope,
                move || -> Result<_> {
                    let mut data = Vec::with_capacity(payload(part) as usize);
                    copy_files(part, &mut data)?;
                    Ok(data)
                },
            )?);
        }
        copy_files(first, dst)?;
        for job in pending {
            let bytes = job
                .join()
                .map_err(|_| anyhow::anyhow!("RomFS reader panicked"))??;
            dst.write_all(&bytes)?;
        }
        Ok(())
    })
}

fn stage(tree: &Tree, out: &Path) -> Result<NamedTempFile> {
    let data = index(tree)?;
    let mut image = NamedTempFile::new_in(out.parent().unwrap())?;
    image.write_all(MAGIC)?;
    for n in [
        HEADER + tree.bytes,
        data.len() as u64,
        tree.entries.len() as u64,
    ] {
        image.write_all(&n.to_le_bytes())?;
    }
    let image = progress(image, out)?;
    let mut dst = BufWriter::with_capacity(1 << 20, image.as_file());
    for entries in tree.entries.chunks(dump_tree::BATCH) {
        write_batch(entries, &mut dst)?;
    }
    dst.write_all(&data)?;
    dst.flush()?;
    drop(dst);
    image.as_file().sync_all()?;
    Ok(image)
}

// Validate the deepest existing parent before creating any new folders.
// The parent itself may hold both the source folder and a sibling image.
fn destination(out: &Path, inputs: &[PathBuf]) -> Result<PathBuf> {
    ensure!(
        out.extension() == Some(OsStr::new("img")),
        "Expected a RomFS .img destination"
    );
    let out = std::path::absolute(out)?;
    let mut ancestor = out.parent().context("Missing RomFS output folder")?;
    loop {
        match ancestor.symlink_metadata() {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                ensure!(ancestor.file_name().is_some(), "Invalid RomFS destination");
                ancestor = ancestor.parent().context("Missing output parent")?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let base = dump::folder(ancestor)?;
    ensure!(
        !inputs.iter().any(|p| base.starts_with(p)),
        "Output inside RomFS input"
    );
    let dst = base.join(out.strip_prefix(ancestor)?);
    let parent = dst.parent().context("Missing output parent")?;
    fs::create_dir_all(parent)?;
    let parent = dump::folder(parent)?;
    ensure!(
        !inputs.iter().any(|p| parent.starts_with(p)),
        "Output inside RomFS input"
    );
    Ok(parent.join(out.file_name().context("Missing RomFS file name")?))
}

type Identity = [u64; 4];

fn existing(path: &Path) -> Result<Option<Identity>> {
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(
                m.is_file() && m.nlink() == 1,
                "Invalid image output {}",
                path.display()
            );
            Ok(Some(identity(path)?))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn publish(
    image: NamedTempFile,
    out: &Path,
    stamp: &Path,
    digest: &str,
    replace: bool,
    replace_stamp: bool,
) -> Result<()> {
    let mut cache = NamedTempFile::new_in(out.parent().unwrap())?;
    let inode = image.as_file().metadata()?.ino();
    ensure!(identity(image.path())?[0] == inode, "Staged RomFS changed");
    files::swap(image.path(), out, replace)?;
    // Renaming changes ctime, so compute the Python-compatible identity
    // after the image reaches its final path. Keep the old file for rollback.
    let mut save = || -> Result<()> {
        let id = identity(out)?;
        ensure!(id[0] == inode, "Published RomFS changed");
        serde_json::to_writer(&mut cache, &json!({"source":digest,"image":id}))?;
        cache.as_file().sync_all()?;
        files::swap(cache.path(), stamp, replace_stamp)
    };
    if let Err(e) = save() {
        if let Err(rollback) = files::swap(out, image.path(), replace) {
            let backup = image.path().to_owned();
            let _ = image.keep();
            bail!(
                "Error publishing stamp ({e}), rollback failed ({rollback}). Check {}",
                backup.display()
            );
        }
        return Err(e);
    }
    Ok(())
}

pub(crate) fn pack(own: &Path, out: &Path, under: Option<&Path>) -> Result<(usize, bool)> {
    let mut inputs = vec![dump::folder(own)?];
    if let Some(lower) = under {
        inputs.push(dump::folder(lower)?);
    }
    let out = destination(out, &inputs)?;
    let parent = out.parent().unwrap();
    let (lock, folder) = open(parent, true)?;
    lock.try_lock().context("Another RomFS build is active")?;
    let mut name = out.as_os_str().to_owned();
    name.push(".inputs.json");
    let stamp = PathBuf::from(name);
    let old = existing(&out)?;
    let prior = existing(&stamp)?;
    if old.is_some() {
        let mut magic = [0; 8];
        ensure!(
            open(&out, false)?.0.read_exact(&mut magic).is_ok() && &magic == MAGIC,
            "Refusing to replace unrelated output"
        );
    }
    if let Some(id) = prior {
        ensure!(id[1] < 4096, "Unexpected RomFS cache file");
    }
    let tree = dump_tree::scan(own, under)?;
    let count = tree.entries.len();
    if let Some(id) = old
        && prior.is_some()
        && serde_json::from_reader::<_, Value>(open(&stamp, false)?.0.take(4096)).ok()
            == Some(json!({"source":tree.digest,"image":id}))
        && existing(&out)? == old
    {
        return Ok((count, true));
    }

    let image = stage(&tree, &out)?;
    let digest = tree.digest;
    drop(tree.entries);
    ensure!(
        dump_tree::scan(own, under)?.digest == digest,
        "RomFS changed while packing"
    );
    let (_, current) = open(parent, true)?;
    ensure!(
        (folder.dev(), folder.ino()) == (current.dev(), current.ino())
            && existing(&out)? == old
            && existing(&stamp)? == prior,
        "RomFS output changed while packing"
    );
    publish(image, &out, &stamp, &digest, old.is_some(), prior.is_some())?;
    Ok((count, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, os::unix::fs::symlink};

    #[test]
    fn many_small_files_keep_guest_order_and_reject_changed_payloads() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let own = tmp.path().join("own");
        let under = tmp.path().join("under");
        fs::create_dir(&own)?;
        fs::create_dir(&under)?;
        let mut expected = Vec::new();
        for i in 0..1500_u16 {
            let name = format!("item{i:04}");
            let data = i.to_le_bytes();
            let src = if i % 2 == 0 { &own } else { &under };
            fs::write(src.join(name), data)?;
            expected.extend(data);
        }
        let out = tmp.path().join("RomFS.img");
        assert_eq!(pack(&own, &out, Some(&under))?, (1501, false));
        let raw = fs::read(&out)?;
        assert_eq!(&raw[32..32 + expected.len()], expected.as_slice());
        assert_eq!(pack(&own, &out, Some(&under))?, (1501, true));
        let tree = dump_tree::scan(&own, Some(&under))?;
        fs::write(under.join("item1499"), b"unexpected change")?;
        assert!(stage(&tree, &out).is_err());
        assert_eq!(fs::read(&out)?, raw);
        assert!(!out.with_extension("img.part").exists());
        Ok(())
    }

    #[test]
    fn reject_changed_payload_and_invalid_index() -> Result<()> {
        let src = tempfile::tempdir()?;
        let leaf = src.path().join("item");
        fs::write(&leaf, b"payload")?;
        let mut tree = dump_tree::scan(src.path(), None)?;
        fs::write(leaf, b"short")?;
        let dir = tempfile::tempdir()?;
        assert!(stage(&tree, &dir.path().join("RomFS.img")).is_err());
        assert!(dir.path().read_dir()?.next().is_none());
        tree.entries[0].b += 1;
        assert!(index(&tree).is_err());
        Ok(())
    }

    #[test]
    fn failed_stamp_swap_rolls_back_new_and_replaced_images() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("RomFS.img");
        let stamp = dir.path().join("RomFS.img.inputs.json");
        // Simulate another writer creating a stamp after the final check.
        fs::write(&stamp, b"keep")?;
        for replace in [false, true] {
            if replace {
                fs::write(&out, b"previous")?;
            }
            let mut image = NamedTempFile::new_in(dir.path())?;
            image.write_all(b"new")?;
            assert!(publish(image, &out, &stamp, "digest", replace, false).is_err());
            assert_eq!(out.exists(), replace);
            if replace {
                assert_eq!(fs::read(&out)?, b"previous");
            }
            assert_eq!(fs::read(&stamp)?, b"keep");
        }
        Ok(())
    }

    #[test]
    fn honor_directory_lock_and_preserve_existing_progress_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("source");
        fs::create_dir(&src)?;
        let out = dir.path().join("RomFS.img");
        let part = dir.path().join("RomFS.img.part");
        let lock = File::open(dir.path())?;
        lock.try_lock()?;
        assert!(pack(&src, &out, None).is_err());
        drop(lock);
        let keep = dir.path().join("keep");
        fs::write(&keep, b"important")?;
        symlink(&keep, &part)?;
        assert!(pack(&src, &out, None).is_err());
        assert!(part.is_symlink());
        assert_eq!(fs::read(&keep)?, b"important");
        fs::remove_file(&part)?;
        fs::write(&part, b"unrelated")?;
        assert!(pack(&src, &out, None).is_err());
        assert_eq!(fs::read(&part)?, b"unrelated");
        assert!(!out.exists());
        Ok(())
    }
}
