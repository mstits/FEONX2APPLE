//! Retire only generated, numbered sibling and add-on outputs. Validate the
//! entire inventory before deletion and keep all unrecognized entries.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString},
    fs::{File, Metadata},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
};

fn number(text: &str, dlc: bool) -> Option<u16> {
    let id = text.parse::<u16>().ok()?;
    let valid = if dlc {
        (1..=2000).contains(&id)
    } else {
        id < 4096
    };
    (valid && text == id.to_string()).then_some(id)
}

fn child(dir: &File, name: &CStr) -> Result<File> {
    // SAFETY: Only single components from read_dir, never relative paths.
    // The descriptor pins the directory even if an ancestor is renamed.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openat returned a new, owned descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "Invalid image cache entry {name:?}"
    );
    Ok(file)
}

fn identity(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

// A stale sidecar can outlive its image. Verify the cache signature before
// removing it or using it to identify a truncated legacy image.
fn sidecar(name: &str, file: &File) -> Result<bool> {
    if name.ends_with(".inputs.json") {
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        let Ok(serde_json::Value::Object(stamp)) = serde_json::from_slice(&bytes) else {
            return Ok(false);
        };
        return Ok(bytes.len() <= 4096
            && (stamp.is_empty()
                || (stamp.get("source").is_some_and(|v| v.is_string())
                    && stamp.get("image").is_some_and(|v| v.is_array()))));
    }
    // .formats starts with a file identity. Do not read its potentially
    // large list of format mismatches.
    let mut prefix = Vec::new();
    file.take(256).read_to_end(&mut prefix)?;
    let first = prefix
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    Ok(first == b"0 0" || serde_json::from_slice::<[i128; 4]>(first).is_ok())
}

fn unlink(dir: &File, name: &CStr, flags: i32) -> io::Result<()> {
    // SAFETY: The directory is held open and the name is one component.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [path, ids @ ..] = args else {
        bail!("Missing image cache directory")
    };
    let dlc = match path.file_name().and_then(|s| s.to_str()) {
        Some("aoc") => true,
        Some("romfs_programs") => false,
        _ => bail!("Unexpected image cache directory"),
    };
    ensure!(
        !path.components().any(|p| p == Component::ParentDir),
        "Invalid image cache path"
    );
    let mut keep = BTreeSet::new();
    for arg in ids {
        let id = arg
            .to_str()
            .and_then(|s| number(s, dlc))
            .context("Invalid image index")?;
        ensure!(keep.insert(id), "Duplicate image index");
    }

    let mut path = std::path::absolute(path)?;
    if path.starts_with("/var") || path.starts_with("/tmp") {
        path = Path::new("/private").join(path.strip_prefix("/")?);
    }
    let open_dir = |p: &Path| {
        File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
            .open(p)
    };
    let dir = match open_dir(&path) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    dir.try_lock().context("Another image build is active")?;
    let before = dir.metadata()?;
    let mut stale = BTreeMap::new();
    let mut leftovers = false;
    for entry in path.read_dir()? {
        let entry = entry?;
        let ty = entry.file_type()?;
        ensure!(!ty.is_symlink(), "Linked entry in image cache");
        let name = entry.file_name();
        let label = name.to_str().unwrap_or_default();
        let stem = label
            .strip_suffix(".inputs.json")
            .or_else(|| label.strip_suffix(".formats"))
            .unwrap_or(label);
        let Some(id) = stem.strip_suffix(".img").and_then(|s| number(s, dlc)) else {
            leftovers = true;
            continue;
        };
        ensure!(ty.is_file(), "Invalid image cache entry {label}");
        let key = CString::new(label)?;
        let file = child(&dir, &key)?;
        if keep.contains(&id) {
            continue;
        }
        let meta = file.metadata()?;
        let mut prefix = [0; 8];
        let image = label == stem;
        let known = if image {
            (&file).read_exact(&mut prefix).is_ok() && &prefix == b"DMROMFS1"
        } else {
            ensure!(
                sidecar(label, &file)?,
                "Unrecognized image sidecar: {label}"
            );
            true
        };
        stale.insert(label.to_owned(), (key, identity(&meta), known));
    }
    // An interrupted legacy image may be short but still have its stamp.
    for (name, (_, _, known)) in &stale {
        ensure!(
            *known || stale.contains_key(&format!("{name}.inputs.json")),
            "Unrecognized image in cache: {name}"
        );
    }
    let current = open_dir(&path)?.metadata()?;
    ensure!(
        identity(&before) == identity(&current),
        "Image cache changed during cleanup"
    );
    for (name, before, _) in stale.values() {
        ensure!(
            identity(&child(&dir, name)?.metadata()?) == *before,
            "Image cache entry changed during cleanup"
        );
        unlink(&dir, name, 0)?;
    }
    if keep.is_empty() && !leftovers {
        let parent = open_dir(path.parent().context("Missing cache parent")?)?;
        let current = open_dir(&path)?.metadata()?;
        ensure!(
            (current.dev(), current.ino()) == (before.dev(), before.ino()),
            "Image cache replaced"
        );
        let name = if dlc { c"aoc" } else { c"romfs_programs" };
        unlink(&parent, name, libc::AT_REMOVEDIR)?;
    }
    Ok(())
}
