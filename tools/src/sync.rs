//! Always construct a new checkout in private staging. Any failure leaves
//! the live checkout intact. Successful updates preserve the previous tree.
use crate::queue::{self, Patch};
use crate::*;
use std::{ffi::CString, os::unix::fs::OpenOptionsExt};

pub fn install_hooks(root: &Path) -> Result<()> {
    if !root.join(".githooks/pre-push").is_file() {
        return Ok(());
    }
    // Git walks up from an unpacked source archive. Never install this
    // fork's hooks into a repository that happens to contain the archive.
    let marker = root.join(".git");
    let meta = match marker.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.is_file() {
        // A linked worktree's administrative directory points back to
        // its .git file. A copied or redirected .git file does not.
        let admin = query(root, &["rev-parse", "--absolute-git-dir"])?;
        let back = Path::new(&admin).join("gitdir");
        if !back.is_file()
            || Path::new(&admin)
                .join(regular(&back)?.trim_end())
                .canonicalize()?
                != marker.canonicalize()?
        {
            return Ok(());
        }
    } else if !meta.is_dir() {
        return Ok(());
    }
    let top = query(root, &["rev-parse", "--show-toplevel"])?;
    if Path::new(&top).canonicalize()? != root.canonicalize()? {
        return Ok(());
    }
    match query(root, &["config", "--get", "core.hooksPath"]) {
        Ok(s) if s.trim_end_matches('/') == ".githooks" => {}
        Ok(s) => eprintln!("Retaining configured hooks at {s}. This fork uses .githooks."),
        Err(_) => {
            query(root, &["config", "--local", "core.hooksPath", ".githooks"])?;
        }
    }
    Ok(())
}
fn repo(dir: &Path) -> Result<()> {
    ensure!(
        dir.symlink_metadata()?.is_dir() && dir.join(".git").symlink_metadata()?.is_dir(),
        "Invalid engine directory"
    );
    ensure!(
        Path::new(&query(dir, &["rev-parse", "--show-toplevel"])?).canonicalize()?
            == dir.canonicalize()?,
        "Unexpected Git checkout"
    );
    Ok(())
}
fn clean_checkout(dir: &Path) -> Result<()> {
    repo(dir)?;
    ensure!(
        query(dir, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty(),
        "Local changes in engine/. Preserve them before syncing."
    );
    Ok(())
}
fn stamp_value(id: &str, key: &str, head: &str) -> String {
    format!("nx2apple-engine 1\npin {id}\nkey {key}\nhead {head}\n")
}
pub fn current(root: &Path) -> Result<()> {
    let dir = root.join("engine");
    let id = pin(root)?;
    let key = queue::key(root, &id, &queue::load(root)?)?;
    clean_checkout(&dir)?;
    let stamp = regular(&dir.join(STAMP))?;
    ensure!(
        stamp == stamp_value(&id, &key, &query(&dir, &["rev-parse", "HEAD"])?),
        "Stale engine stamp"
    );
    Ok(())
}

fn acquire(root: &Path, id: &str, dir: &Path) -> Result<()> {
    query(dir, &["init", "--quiet", "--initial-branch=nx2apple"])?;
    query(dir, &["config", "core.autocrlf", "false"])?;
    query(dir, &["remote", "add", "seedds", URL])?;
    let checkout = root.join("engine");
    let source = if repo(&checkout).is_ok()
        && query(&checkout, &["cat-file", "-e", &format!("{id}^{{commit}}")]).is_ok()
    {
        checkout.into_os_string()
    } else {
        std::env::var_os("NX2APPLE_ENGINE_URL").unwrap_or_else(|| URL.into())
    };
    output(
        git(dir)
            .args(["fetch", "--quiet", "--no-tags", "--depth=1", "--"])
            .arg(source)
            .arg(id),
    )?;
    query(dir, &["checkout", "--quiet", "-B", "nx2apple", id])?;
    ensure!(
        query(dir, &["rev-parse", "HEAD"])? == id,
        "Fetched a different commit"
    );
    Ok(())
}
pub fn stage(root: &Path, dir: &Path, validate: bool) -> Result<String> {
    let id = pin(root)?;
    let queue = queue::load(root)?;
    let key = queue::key(root, &id, &queue)?;
    queue::pages(root, &id, false)?;
    for p in &queue {
        queue::headers(p).with_context(|| format!("Invalid patch {}", p.name))?;
    }
    acquire(root, &id, dir)?;
    for p in &queue {
        queue::apply(dir, p)?;
    }
    finish(root, dir, &id, &key, &queue, validate)
}
fn finish(
    root: &Path,
    dir: &Path,
    id: &str,
    key: &str,
    queue: &[Patch],
    validate: bool,
) -> Result<String> {
    generate::refresh(root, dir, queue)?;
    let mut cmd = git(dir);
    cmd.args(["add", "-f", "--"]);
    for file in GENERATED {
        if dir.join(file).is_file() {
            cmd.arg(file);
        }
    }
    output(&mut cmd)?;
    query(
        dir,
        &[
            "-c",
            "user.name=FEONX2APPLE tools",
            "-c",
            "user.email=engine@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "NX2Apple: generated files (indexes, dm/fork_patches.txt)",
        ],
    )?;
    let tree = query(dir, &["rev-parse", "HEAD^{tree}"])?;
    if validate && format!("{id}-{}", &key[..12]) == include_str!("../../native/engine-id").trim() {
        ensure!(
            tree == "d1a801ab9e7da6daa3d8dbb6fd894e411bedbc6b",
            "Generated engine differs from the reviewed tree. Got {tree}"
        );
    }
    ensure!(
        pin(root)? == id && queue::key(root, id, &queue::load(root)?)? == key,
        "Queue changed during sync"
    );
    clean_checkout(dir)?;
    atomic(
        &dir.join(STAMP),
        stamp_value(id, key, &query(dir, &["rev-parse", "HEAD"])?).as_bytes(),
    )?;
    Ok(tree)
}
pub fn check(root: &Path) -> Result<()> {
    let tmp = tempfile::Builder::new().prefix("feo-check-").tempdir()?;
    let tree = stage(root, tmp.path(), true)?;
    println!(
        "Verified {} patches and generated tree {tree}",
        queue::load(root)?.len()
    );
    Ok(())
}
fn replace(dir: &Path, dest: &Path, flags: u32) -> Result<()> {
    let from = CString::new(dir.as_os_str().as_encoded_bytes())?;
    let to = CString::new(dest.as_os_str().as_encoded_bytes())?;
    // SAFETY: both C strings remain alive throughout the synchronous call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn sync(root: &Path, force: bool) -> Result<()> {
    install_hooks(root)?;
    let lock = if root.join(".git").is_dir() {
        root.join(".git/feo-sync.lock")
    } else {
        root.join(".feo-sync.lock")
    };
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(lock)?;
    lock.try_lock().context("A sync is already running")?;
    if !force && current(root).is_ok() {
        return Ok(());
    }
    let dest = root.join("engine");
    let exists = dest.symlink_metadata().is_ok();
    let verify_old = || -> Result<()> {
        if exists {
            ensure!(dest.symlink_metadata()?.is_dir(), "Unexpected engine path");
            if dest.read_dir()?.next().is_some() {
                repo(&dest)?;
                if !force {
                    clean_checkout(&dest)?;
                    let head = query(&dest, &["rev-parse", "HEAD"])?;
                    ensure!(
                        regular(&dest.join(STAMP))?
                            .lines()
                            .any(|l| l == format!("head {head}")),
                        "Unrecognized engine HEAD. Preserve local commits before syncing."
                    );
                }
            }
        }
        Ok(())
    };
    verify_old()?;
    let tmp = tempfile::Builder::new()
        .prefix("feo-engine-")
        .tempdir_in(root)?;
    stage(root, tmp.path(), true)?;
    verify_old()?;
    // The swap puts the prior checkout in the staging directory. Relinquish
    // TempDir ownership before the swap so a panic cannot delete local work.
    let dir = tmp.keep();
    if let Err(e) = replace(
        &dir,
        &dest,
        if exists {
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        },
    ) {
        eprintln!("Unpublished engine remains at {}", dir.display());
        return Err(e);
    }
    if exists {
        println!("Previous engine checkout kept at {}", dir.display());
    }
    println!("Synced {}", pin(root)?);
    Ok(())
}
