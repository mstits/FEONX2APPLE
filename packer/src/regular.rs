use anyhow::{Context, Result, ensure};
use std::{fs::File, os::unix::fs::OpenOptionsExt, path::Path};

pub(crate) fn regular(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "Not a regular file: {}",
        path.display()
    );
    Ok(file)
}
