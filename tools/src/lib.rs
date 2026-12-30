//! Local repository tools for Apple silicon. Child Git operations are isolated
//! from the parent hook's index, object database and worktree.
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("Apple silicon macOS only");
pub mod candidates;
mod generate;
pub mod guard;
pub mod hooks;
pub mod maintain;
pub mod queue;
pub mod sync;
pub mod tree;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fmt::Write, fs, path::Path, process::Command};
pub const PIN_FILE: &str = ".upstream-ref";
pub const STAMP: &str = ".git/nx2apple-stamp";
pub const URL: &str = "https://github.com/seedds/nxnative.git";
pub const GENERATED: &[&str] = &[
    "docs/agents/game-patches.md",
    "docs/agents/symptoms.md",
    "docs/env_switches.tsv",
    "dm/ios/Sources/player_env.h",
    "docs/settings.md",
    "dm/fork_patches.txt",
];
pub fn clean(cmd: &mut Command) -> &mut Command {
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_QUARANTINE_PATH",
        "GIT_NAMESPACE",
        "GIT_CEILING_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd
}
pub fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/git");
    clean(&mut cmd)
        .current_dir(dir)
        .args([
            "--no-replace-objects",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .env("LC_ALL", "C");
    cmd
}
pub fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("Cannot run {}", cmd.get_program().to_string_lossy()))?;
    ensure!(
        out.status.success(),
        "{} failed with {}. {}",
        cmd.get_program().to_string_lossy(),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?)
}
pub fn query(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(output(git(dir).args(args))?.trim_end().to_owned())
}
pub fn hash(data: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").unwrap();
    }
    out
}
pub fn regular(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()
            .with_context(|| format!("Missing {}", path.display()))?
            .is_file(),
        "Expected regular file at {}",
        path.display()
    );
    Ok(fs::read_to_string(path)?.replace("\r\n", "\n"))
}
pub fn oid(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
pub fn pin(root: &Path) -> Result<String> {
    let p = regular(&root.join(PIN_FILE))?.trim().to_owned();
    ensure!(oid(&p), "Expected a full upstream commit ID");
    Ok(p)
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    tmp.write_all(bytes)?;
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(meta.is_file(), "Not a regular file");
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
