//! Choose profile storage and look up an existing registration in one pass.
//! A provisional or derived output must never shadow a registered profile.
use crate::regular::regular;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{CStr, CString, c_char},
    fs,
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::fs::symlink,
    panic::catch_unwind,
    path::{Path, PathBuf},
    ptr,
};

#[derive(Deserialize)]
struct Request {
    app: u64,
    input: PathBuf,
    root: Option<PathBuf>,
    work: Option<PathBuf>,
    output: Option<PathBuf>,
    roots: Vec<PathBuf>,
    prepare: bool,
}

// Match game.py splitlines, including CR-only profile tables. Empty
// elements of a CRLF pair never contribute a title or build record.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split([
        '\r', '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}

// Only materialize a Game in the driver for the matching registration. The
// directory name controls shadowing, but the title_id row controls matching.
fn title_id(path: &Path, text: &mut String) -> Result<u64> {
    text.clear();
    let mut input = if path.is_symlink() {
        regular(&path.canonicalize()?)?
    } else {
        regular(path)?
    };
    input.read_to_string(text)?;
    let raw = lines(text)
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(k, v)| (k.trim() == "title_id").then_some(v.trim()))
        .with_context(|| format!("No title_id in {}", path.display()))?;
    let id = raw.strip_prefix('+').unwrap_or(raw);
    let id = id
        .strip_prefix("0x")
        .or_else(|| id.strip_prefix("0X"))
        .unwrap_or(id);
    ensure!(
        !id.starts_with('_') && !id.ends_with('_') && !id.contains("__"),
        "Invalid title_id in {}",
        path.display()
    );
    u64::from_str_radix(&id.replace('_', ""), 16)
        .with_context(|| format!("Invalid title_id in {}", path.display()))
}

// The only time the driver needs an alias is when no title matched.
// Collect it as the rows pass through the title scan. A later build row
// replaces an earlier row for the same version, but the first profile to
// register a main ID wins. Leave malformed rows to the driver's diagnostics.
type Aliases = BTreeMap<String, PathBuf>;

fn index_builds(rows: &str, folder: &Path, index: &mut Aliases) -> Option<()> {
    let mut versions = BTreeMap::new();
    for line in lines(rows) {
        let mut fields = line.split('\t').map(str::trim);
        if fields.next() != Some("build") {
            continue;
        }
        let version = fields.next()?;
        let _display = fields.next()?;
        let mut main = None;
        for module in fields {
            let (name, value) = module.split_once('=')?;
            if name == "main" {
                main = Some(value);
            }
        }
        versions.insert(version, main);
    }
    for main in versions.into_values().flatten() {
        index
            .entry(main.to_owned())
            .or_insert_with(|| folder.to_owned());
    }
    Some(())
}

fn registered(
    app: u64,
    roots: &[PathBuf],
    own: &[PathBuf],
) -> Result<(Option<PathBuf>, Option<Aliases>)> {
    if roots.is_empty() {
        return Ok((None, None));
    }
    let mut skip = HashSet::new();
    for folder in own {
        if folder.is_dir() {
            skip.insert(folder.canonicalize()?);
        }
    }
    let mut aliases = Some(Aliases::new());
    let mut seen = HashSet::new();
    let mut text = String::new();
    for root in roots {
        if !root.is_dir() || !skip.insert(root.canonicalize()?) {
            continue;
        }
        let mut names = root
            .read_dir()?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort_unstable();
        for name in names {
            let folder = root.join(&name);
            let path = folder.join("game.tsv");
            if !path.exists() || !seen.insert(name) {
                continue;
            }
            if title_id(&path, &mut text)? == app {
                return Ok((Some(folder), None));
            }
            if let Some(map) = aliases.as_mut()
                && index_builds(&text, &folder, map).is_none()
            {
                aliases = None;
            }
        }
    }
    Ok((None, aliases))
}

// Keep hand-edited files and relative links when adopting an old profile.
// Walk only real directories. Copy links as links, never their targets.
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let mut modes = Vec::new();
    let mut pending = vec![(src.to_owned(), dst.to_owned())];
    while let Some((from, to)) = pending.pop() {
        ensure!(
            from.symlink_metadata()?.is_dir(),
            "Profile directory changed during copy"
        );
        fs::create_dir(&to)?;
        modes.push((to.clone(), from.metadata()?.permissions()));
        for entry in from.read_dir()? {
            let e = entry?;
            let kind = e.file_type()?;
            let src = e.path();
            let dst = to.join(e.file_name());
            if kind.is_dir() {
                pending.push((src, dst));
            } else if kind.is_symlink() {
                symlink(fs::read_link(src)?, dst)?;
            } else {
                let mut input = regular(&src)?;
                let name = CString::new(dst.as_os_str().as_encoded_bytes())?;
                // SAFETY: input is a live regular-file descriptor and name is
                // NUL terminated. An APFS clone avoids streaming large tables.
                if unsafe {
                    libc::fclonefileat(input.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0)
                } == 0
                {
                    continue;
                }
                let meta = input.metadata()?;
                let mut output = fs::File::create_new(dst)?;
                ensure!(
                    io::copy(&mut input, &mut output)? == meta.len(),
                    "Profile changed during copy"
                );
                output.set_modified(meta.modified()?)?;
                output.set_permissions(meta.permissions())?;
            }
        }
    }
    for (folder, mode) in modes.into_iter().rev() {
        fs::set_permissions(folder, mode)?;
    }
    Ok(())
}

fn adopt(old: &Path, new: &Path) -> Result<bool> {
    if !old.is_dir() || new.exists() {
        return Ok(false);
    }
    let source = old.canonicalize()?;
    let parent = new.parent().context("Missing profile parent")?;
    ensure!(
        !parent.starts_with(&source),
        "Work folder is inside the original profile"
    );
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    ensure!(
        !parent.starts_with(&source),
        "Work folder overlaps the original profile"
    );
    let stage = tempfile::tempdir_in(&parent)?;
    let copy = stage.path().join("profile");
    copy_tree(&source, &copy)?;
    // An existing profile, even one created concurrently, always wins.
    let src = CString::new(copy.as_os_str().as_encoded_bytes())?;
    let dst = CString::new(new.as_os_str().as_encoded_bytes())?;
    // SAFETY: both paths are live NUL-terminated strings. RENAME_EXCL
    // prevents overwriting an existing profile, including an empty folder.
    if unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists && new.is_dir() {
            return Ok(false);
        }
        return Err(error.into());
    }
    Ok(true)
}

#[derive(Serialize)]
struct Plan {
    own: Vec<PathBuf>,
    destination: PathBuf,
    copied: Option<PathBuf>,
    found: Option<PathBuf>,
    aliases: Option<Aliases>,
}

fn plan(request: &[u8]) -> Result<Plan> {
    let Request {
        app,
        input,
        root,
        work,
        output,
        roots,
        prepare,
    } = serde_json::from_slice(request)?;
    let relative = PathBuf::from(format!("{app:016X}_build")).join("profile");
    let mut own = vec![input.join(&relative)];
    let mut destination = own[0].clone();
    let mut copied = None;
    if let Some(work) = work {
        destination = work.join("profile");
        own.push(destination.clone());
        if prepare && output.is_none() && adopt(&own[0], &destination)? {
            copied = Some(own[0].clone());
        }
    } else if let Some(root) = root
        && (!prepare || output.is_none())
    {
        ensure!(
            root.is_dir(),
            "no such folder (--build-root / BUILD_ROOT): {} (is its drive connected?)",
            root.display()
        );
        destination = root.join(relative);
        own.push(destination.clone());
    }
    if let Some(output) = output {
        destination = output;
        own.push(destination.clone());
    }
    let (found, aliases) = registered(app, &roots, &own)?;
    Ok(Plan {
        own,
        destination,
        copied,
        found,
        aliases,
    })
}

/// # Safety
/// The caller keeps the NUL-terminated JSON bytes live and immutable until
/// return, then releases each non-null result once via feo_profile_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_profile_lookup(request: *const c_char) -> *mut c_char {
    if request.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: ctypes keeps this immutable byte string live during the call.
    let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
    catch_unwind(|| {
        let reply = match plan(bytes) {
            Ok(value) => serde_json::to_vec(&(true, value)),
            Err(error) => serde_json::to_vec(&(false, error.to_string())),
        };
        CString::new(reply.ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// Only null or one unmodified, live feo_profile_lookup result is allowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_profile_free(value: *mut c_char) {
    if !value.is_null() {
        // SAFETY: the caller returns the original CString exactly once.
        drop(unsafe { CString::from_raw(value) });
    }
}
