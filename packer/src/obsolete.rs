//! Finish a successful build. The obsolete directory contains one generation
//! per build or archive retirement. Leave unknown entries and links alone.
use crate::shader_cache::stamp;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

fn previous(name: &str, now: &str) -> bool {
    let Some(created) = name
        .strip_suffix(" build")
        .or_else(|| name.strip_suffix(" pso_archive"))
    else {
        return false;
    };
    stamp(created) && created < now
}

// Count without traversing symlinks, including nested links in old directories.
fn remaining() -> Result<u64> {
    let mut pending = vec![PathBuf::from(".")];
    let mut total = 0_u64;
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(dir)? {
            let item = item?;
            let meta = item.metadata()?;
            if meta.is_dir() {
                pending.push(item.path());
            } else if meta.is_file() {
                total = total
                    .checked_add(meta.len())
                    .context("Invalid obsolete directory size")?;
            }
        }
    }
    Ok(total)
}

fn sweep(work: &Path, now: &str) -> Result<u64> {
    ensure!(stamp(now), "Invalid build start time");
    let root = std::path::absolute(work.join("obsolete"))?;
    let dir = match File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY | libc::O_CLOEXEC)
        .open(&root)
    {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    dir.try_lock().context("Obsolete directory busy")?;
    // This is a single-purpose process. Resolve every deletion relative to
    // the open directory even if someone redirects its pathname mid-cleanup.
    // SAFETY: dir owns a live directory descriptor for this entire operation.
    if unsafe { libc::fchdir(dir.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    for item in fs::read_dir(".")? {
        let item = item?;
        let name = item.file_name();
        if name.to_str().is_some_and(|s| previous(s, now)) && item.file_type()?.is_dir() {
            fs::remove_dir_all(Path::new(&name))?;
        }
    }
    let total = remaining()?;
    if total == 0 && fs::read_dir(".")?.next().is_none() {
        let opened = dir.metadata()?;
        let actual = root.symlink_metadata()?;
        if (actual.dev(), actual.ino()) == (opened.dev(), opened.ino()) {
            match fs::remove_dir(&root) {
                Ok(()) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(total)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [work, now] = args else {
        anyhow::bail!("Expected build folder and start time")
    };
    let bytes = sweep(work, now.to_str().context("Invalid timestamp")?)?;
    println!("{bytes}");
    Ok(())
}

#[test]
fn recognize_only_previous_generations() {
    for n in 0..200 {
        let now = format!("2026-12-30 00{:02}{:02}", n / 60, n % 60);
        assert!(previous("2026-12-29 120000 build", &now));
        assert!(previous("2026-12-29 120000 pso_archive", &now));
        assert!(!previous(&format!("{now} build"), &now));
        assert!(!previous(&format!("2026-12-29 120000 other{n}"), &now));
        assert!(!previous("2026-12-29 120000 build/child", &now));
    }
}
