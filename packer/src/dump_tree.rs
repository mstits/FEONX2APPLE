//! A breadth-first RomFS inventory. Each directory owns a contiguous run
//! sorted by guest name. Layering changes the view, never the source folders.
use crate::dump::folder;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write,
    fs::{File, Metadata},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

// Bound the working set independently of the number of source files.
// On the M4 Max, worker startup outweighs the savings for short lists.
pub(crate) const BATCH: usize = 1024;
pub(crate) const PARALLEL_MIN: usize = 384;
pub(crate) const READERS: usize = 8;

#[derive(Debug)]
pub(crate) struct Entry {
    pub name: Vec<u8>,
    pub file: Option<PathBuf>,
    // Directory: first child and count. File: offset assigned by writer, size.
    pub a: u64,
    pub b: u64,
}

#[derive(Debug)]
pub(crate) struct Tree {
    pub entries: Vec<Entry>,
    pub digest: String,
    pub bytes: u64,
}

pub(crate) fn open(path: &Path, dir: bool) -> Result<(File, Metadata)> {
    let mut flags = libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK;
    if dir {
        flags |= libc::O_DIRECTORY;
    }
    let file = File::options()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .with_context(|| format!("Opening RomFS input {}", path.display()))?;
    let meta = file.metadata()?;
    if !dir {
        ensure!(
            meta.is_file(),
            "Expected a RomFS file at {}",
            path.display()
        );
    }
    Ok((file, meta))
}

const GUEST_NAME: &std::ffi::CStr = c"org.d2rmobile.guest-name";

fn guest_name(path: &Path, dir: bool) -> Result<Vec<u8>> {
    let mut name = path
        .file_name()
        .context("Missing RomFS name")?
        .as_encoded_bytes()
        .to_vec();
    if name.starts_with(b".dm-case-") {
        let (file, _) = open(path, dir)?;
        let mut buf = [0u8; 769];
        // SAFETY: both buffers and the checked descriptor are live for this
        // synchronous call. The attribute is read from the opened item.
        let n = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                GUEST_NAME.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
                0,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if !matches!(
                err.raw_os_error(),
                Some(libc::ENOATTR | libc::ENOTSUP | libc::EOPNOTSUPP)
            ) {
                return Err(err)
                    .with_context(|| format!("Reading guest name of {}", path.display()));
            }
        } else {
            name = buf[..n as usize].to_vec();
            while name.last() == Some(&b'\n') {
                name.pop();
            }
        }
    }
    ensure!(
        (1..=768).contains(&name.len())
            && name != b"."
            && name != b".."
            && !name.contains(&0)
            && !name.contains(&b'/')
            && std::str::from_utf8(&name).is_ok(),
        "Invalid RomFS guest name at {}",
        path.display()
    );
    Ok(name)
}

// Volume numbers can change across mounts. Use the same stable fields as
// the host cache, including both change times at nanosecond precision.
fn identity(hash: &mut Sha256, meta: &Metadata) {
    hash.update(meta.ino().to_le_bytes());
    hash.update(meta.len().to_le_bytes());
    hash.update(meta.mtime().to_le_bytes());
    hash.update(meta.mtime_nsec().to_le_bytes());
    hash.update(meta.ctime().to_le_bytes());
    hash.update(meta.ctime_nsec().to_le_bytes());
}

enum Child {
    File(PathBuf),
    Dir(Vec<PathBuf>),
}

fn children(root: &Path, layered: bool, hash: &mut Sha256) -> Result<BTreeMap<Vec<u8>, Child>> {
    let (_, meta) = open(root, true)?;
    identity(hash, &meta);
    let mut children = BTreeMap::new();
    for item in root.read_dir()? {
        let item = item?;
        let kind = item.file_type()?;
        let path = item.path();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "Unsupported RomFS input {}",
            path.display()
        );
        let name = guest_name(&path, kind.is_dir())?;
        // Only layered dumps omit AppleDouble. A directory called .listing
        // (unlike a listing artifact file) is part of the guest namespace.
        if (kind.is_file() && name == b".listing") || (layered && name.starts_with(b"._")) {
            continue;
        }
        let child = if kind.is_dir() {
            Child::Dir(vec![path])
        } else {
            Child::File(path)
        };
        ensure!(
            children.insert(name, child).is_none(),
            "Duplicate RomFS guest name in {}",
            root.display()
        );
    }
    let (_, after) = open(root, true)?;
    ensure!(
        (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            == (after.dev(), after.ino(), after.ctime(), after.ctime_nsec()),
        "RomFS changed while scanning {}",
        root.display()
    );
    Ok(children)
}

fn merge(entries: &mut BTreeMap<Vec<u8>, Child>, next: BTreeMap<Vec<u8>, Child>) {
    for (name, mut child) in next {
        if let Child::Dir(upper) = &mut child
            && let Some(Child::Dir(lower)) = entries.get_mut(&name)
        {
            lower.append(upper);
        } else {
            entries.insert(name, child);
        }
    }
}

// Metadata reads use the same no-follow opens as the payload writer. Only
// overlap large directory listings. Fold snapshots into the digest in guest
// order once all reads in the batch have completed.
fn snapshots(entries: &[Entry]) -> Result<Vec<Metadata>> {
    std::thread::scope(|scope| {
        let mut pending = Vec::new();
        for part in entries.chunks(entries.len().div_ceil(READERS)) {
            pending.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                part.iter()
                    .filter_map(|entry| entry.file.as_ref())
                    .map(|path| open(path, false).map(|(_, meta)| meta))
                    .collect::<Result<Vec<_>>>()
            })?);
        }
        let mut result = Vec::with_capacity(entries.len());
        for job in pending {
            result.extend(
                job.join()
                    .map_err(|_| anyhow::anyhow!("RomFS metadata reader panicked"))??,
            );
        }
        Ok(result)
    })
}

pub(crate) fn scan(own: &Path, under: Option<&Path>) -> Result<Tree> {
    let roots = under
        .into_iter()
        .chain([own])
        .map(folder)
        .collect::<Result<Vec<_>>>()?;
    let mut hash = Sha256::new();
    hash.update(b"feo/dump-tree/v1\0");
    hash.update([roots.len() as u8]);
    for root in &roots {
        hash.update(root.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    let mut entries = vec![Entry {
        name: vec![],
        file: None,
        a: 0,
        b: 0,
    }];
    let mut pending = VecDeque::from([(0usize, roots)]);
    let mut bytes = 0u64;
    let mut pool = 0u32;
    while let Some((parent, dirs)) = pending.pop_front() {
        hash.update((parent as u64).to_le_bytes());
        hash.update([dirs.len() as u8]);
        let mut kids = children(&dirs[0], under.is_some(), &mut hash)?;
        if let Some(own) = dirs.get(1) {
            merge(&mut kids, children(own, true, &mut hash)?);
        }
        let first = entries.len() as u64;
        let count = kids.len() as u64;
        ensure!(
            first + count <= u64::from(u32::MAX),
            "Too many RomFS entries"
        );
        entries[parent].a = first;
        entries[parent].b = count;
        hash.update(count.to_le_bytes());
        entries.try_reserve(kids.len())?;
        for (name, child) in kids {
            pool = pool
                .checked_add(name.len() as u32)
                .context("RomFS name pool too large")?;
            let file = match child {
                Child::Dir(dirs) => {
                    pending.push_back((entries.len(), dirs));
                    None
                }
                Child::File(path) => Some(path),
            };
            entries.push(Entry {
                name,
                file,
                a: 0,
                b: 0,
            });
        }
        for batch in entries[first as usize..].chunks_mut(BATCH) {
            let mut ready = if batch.len() >= PARALLEL_MIN {
                snapshots(batch)?.into_iter()
            } else {
                Vec::new().into_iter()
            };
            for e in batch {
                hash.update((e.name.len() as u16).to_le_bytes());
                hash.update(&e.name);
                hash.update([u8::from(e.file.is_some())]);
                if let Some(path) = &e.file {
                    let meta = match ready.next() {
                        Some(meta) => meta,
                        None => open(path, false)?.1,
                    };
                    identity(&mut hash, &meta);
                    e.b = meta.len();
                    bytes = bytes
                        .checked_add(e.b)
                        .context("RomFS file sizes overflow")?;
                }
            }
        }
    }
    let overhead = 32 + 24 * entries.len() as u64 + u64::from(pool);
    ensure!(bytes <= i64::MAX as u64 - overhead, "RomFS image too large");
    let mut digest = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(digest, "{byte:02x}")?;
    }
    Ok(Tree {
        entries,
        digest,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::{fs::symlink, net::UnixListener},
    };

    #[test]
    fn layered_folders_and_collisions() -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = work.path().canonicalize()?;
        let lower = root.join("under");
        let upper = root.join("own");
        for dir in [&lower, &upper] {
            fs::create_dir_all(dir.join("a/sub"))?;
            fs::write(dir.join("a/.listing"), b"ignored")?;
            fs::write(dir.join("._ignored"), b"x")?;
        }
        fs::write(lower.join("a/from-lower"), b"lower")?;
        fs::write(lower.join("a/sub/same"), b"overridden")?;
        fs::write(upper.join("a/from-upper"), b"own")?;
        fs::create_dir_all(lower.join("b"))?;
        fs::write(lower.join("b/masked"), b"old")?;
        fs::write(upper.join("b"), b"file")?;
        fs::write(lower.join("c"), b"old")?;
        fs::create_dir(upper.join("c"))?;
        let mut previous = String::new();
        for n in 0..200 {
            let path = upper.join("a/sub/same");
            fs::write(&path, vec![0; n])?;
            let tree = scan(&upper, Some(&lower))?;
            assert_eq!(tree.bytes, 12 + n as u64);
            assert_eq!(tree.digest.len(), 64);
            assert_ne!(tree.digest, previous);
            assert_eq!(tree.digest, scan(&upper, Some(&lower))?.digest);
            previous = tree.digest;
            let e = tree.entries;
            let names = e
                .iter()
                .map(|e| std::str::from_utf8(&e.name).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                ["", "a", "b", "c", "from-lower", "from-upper", "sub", "same"]
            );
            for (i, first, count) in [(0, 1, 3), (1, 4, 3), (3, 7, 0), (6, 7, 1)] {
                assert!(e[i].file.is_none());
                assert_eq!((e[i].a, e[i].b), (first, count));
            }
            assert_eq!(e[7].file.as_ref(), Some(&path));
            assert_eq!((e[7].a, e[7].b), (0, n as u64));
        }
        // These artifact files never enter the guest index. They do change
        // the identities of the two physical directories behind a/sub.
        for source in [&lower, &upper] {
            fs::write(source.join("a/sub/.listing"), b"ignored")?;
            let current = scan(&upper, Some(&lower))?;
            assert_ne!(current.digest, previous);
            assert_eq!(current.bytes, 211);
            previous = current.digest;
        }
        Ok(())
    }

    #[test]
    fn aliases_and_artifacts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let src = tmp.path();
        let alias = File::create(src.join(".dm-case-1"))?;
        let set = |name: &[u8]| -> Result<()> {
            // SAFETY: open fixture descriptor and readable bytes live for this call.
            if unsafe {
                libc::fsetxattr(
                    alias.as_raw_fd(),
                    GUEST_NAME.as_ptr(),
                    name.as_ptr().cast(),
                    name.len(),
                    0,
                    0,
                )
            } != 0
            {
                return Err(io::Error::last_os_error().into());
            }
            Ok(())
        };
        fs::write(src.join("a"), b"a")?;
        fs::write(src.join("._record"), b"kept")?;
        fs::create_dir(src.join(".listing"))?;
        assert_eq!(scan(src, None)?.entries[1].name, b"._record");
        set(b"A")?;
        let tree = scan(src, None)?;
        assert_eq!(tree.bytes, 5);
        assert_eq!(tree.entries[2].name, b".listing");
        assert_eq!(tree.entries[3].name, b"A");
        assert_eq!(tree.entries[4].name, b"a");
        for name in [
            b"a".as_slice(),
            b".",
            b"..",
            b"nested/name",
            b"nul\0byte",
            &[b'a'; 769],
        ] {
            set(name)?;
            assert!(scan(src, None).is_err());
        }
        Ok(())
    }

    #[test]
    fn refuses_links_and_special_inputs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("root");
        let src = root.join("src");
        fs::create_dir_all(&src)?;
        let link = tmp.path().join("link");
        symlink(&root, &link)?;
        assert!(scan(&link.join("src"), None).is_err());
        symlink(&root, src.join("cycle"))?;
        assert!(scan(&src, None).is_err());
        fs::remove_file(src.join("cycle"))?;
        let _listener = UnixListener::bind(src.join("socket"))?;
        assert!(scan(&src, None).is_err());
        Ok(())
    }
}
