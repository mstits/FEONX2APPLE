//! Validate the entire input tree before writing into a private staging area.
//! Darwin's copy-on-write file cloning is preferred on the same APFS volume.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fmt::Write,
    fs, io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
fn raw(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_encoded_bytes())?)
}
pub fn swap(src: &Path, dest: &Path, replace: bool) -> Result<()> {
    let a = raw(src)?;
    let b = raw(dest)?;
    let flags = if replace {
        libc::RENAME_SWAP
    } else {
        libc::RENAME_EXCL
    };
    // SAFETY: both NUL-terminated names are alive during the call.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn children(folder: &Path) -> Result<Vec<PathBuf>> {
    ensure!(
        folder.symlink_metadata()?.is_dir(),
        "Expected a directory at {}",
        folder.display()
    );
    let mut list = Vec::new();
    for item in folder.read_dir()? {
        let item = item?;
        if item.file_name() == ".DS_Store" || item.file_name().as_encoded_bytes().starts_with(b"._")
        {
            continue;
        }
        list.push(item.path());
    }
    list.sort_unstable();
    Ok(list)
}
pub fn selected(dir: &Path, keep: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>> {
    children(dir)?
        .into_iter()
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(&keep))
        .map(|p| {
            ensure!(
                p.symlink_metadata()?.is_file(),
                "Expected regular file at {}",
                p.display()
            );
            Ok(p)
        })
        .collect()
}
pub fn transfer(src: &Path, dest: &Path) -> Result<()> {
    let meta = src.symlink_metadata()?;
    if meta.is_dir() {
        fs::create_dir(dest)?;
        for p in children(src)? {
            transfer(&p, &dest.join(p.file_name().unwrap()))?;
        }
        return Ok(());
    }
    ensure!(meta.is_file(), "Refusing non-file input {}", src.display());
    let a = raw(src)?;
    let b = raw(dest)?;
    // SAFETY: the two path strings outlive clonefile. CLONE_NOFOLLOW=1 avoids
    // following a substituted final symlink. Check type again before use.
    if unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), 1) } != 0 {
        let mut input = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(src)?;
        ensure!(input.metadata()?.is_file(), "File changed while packing");
        let mut out = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dest)?;
        ensure!(
            io::copy(&mut input, &mut out)? == meta.len(),
            "Short read from {}",
            src.display()
        );
    }
    ensure!(dest.symlink_metadata()?.is_file(), "Invalid cloned file");
    let mode = if meta.mode() & 0o111 == 0 {
        0o644
    } else {
        0o755
    };
    fs::set_permissions(dest, fs::Permissions::from_mode(mode))?;
    Ok(())
}
pub fn copies(items: &[PathBuf], dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for file in items {
        let name = file.file_name().context("Missing file name")?;
        transfer(file, &dest.join(name)).with_context(|| format!("Copying {}", file.display()))?;
    }
    Ok(())
}
#[derive(Default)]
pub struct Stamp(Sha256);
impl Stamp {
    pub fn field(&mut self, s: &[u8]) {
        self.0.update(s.len().to_le_bytes());
        self.0.update(s);
    }
    pub fn record(&mut self, path: &Path, excluded: &Path) -> Result<()> {
        let meta = path
            .symlink_metadata()
            .with_context(|| format!("Inspecting {}", path.display()))?;
        ensure!(
            meta.is_file() || meta.is_dir(),
            "Special files and links cannot be packed: {}",
            path.display()
        );
        self.field(path.as_os_str().as_encoded_bytes());
        for n in [
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mode() as u64,
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
        ] {
            self.0.update(n.to_le_bytes());
        }
        if meta.is_dir() {
            ensure!(
                !excluded.starts_with(path.canonicalize()?),
                "Output would be inside an input folder"
            );
            for sub in children(path)? {
                self.record(&sub, excluded)?;
            }
        }
        Ok(())
    }
    pub fn finish(self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.0.finalize() {
            write!(s, "{b:02x}").unwrap();
        }
        s
    }
}

// Match str.splitlines() for profile and module tables, including old Mac CR.
pub(crate) fn lines(s: &str) -> impl Iterator<Item = &str> {
    const EXTRA: [char; 9] = [
        '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    let mut rows = s.lines().flat_map(|row| row.split(EXTRA)).peekable();
    std::iter::from_fn(move || {
        let row = rows.next()?;
        if row.is_empty() && rows.peek().is_none() && s.ends_with(EXTRA) {
            None
        } else {
            Some(row)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clone_and_publish() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("source");
        let staging = tmp.path().join("next");
        let dest = tmp.path().join("published");
        let mut previous = String::new();
        for i in 0..200usize {
            let data = vec![i as u8; i * 129];
            fs::write(&file, &data)?;
            let mut stamp = Stamp::default();
            stamp.record(&file, &dest)?;
            let key = stamp.finish();
            assert_ne!(key, previous);
            previous = key;
            transfer(&file, &staging)?;
            swap(&staging, &dest, i > 0)?;
            if i > 0 {
                assert_eq!(fs::read(&staging)?.len(), (i - 1) * 129);
                fs::remove_file(&staging)?;
            }
            fs::write(&file, b"changed")?;
            assert_eq!(fs::read(&dest)?, data);
            std::os::unix::fs::symlink(&file, &staging)?;
            assert!(transfer(&staging, &dest).is_err());
            fs::remove_file(&staging)?;
        }
        Ok(())
    }
}
