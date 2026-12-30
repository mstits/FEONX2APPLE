//! The installer has already compiled a universal game host for this CPU.
//! Only the game profile varies across builds. Reuse the verified executable
//! without invoking make or fingerprinting every C object on a warm launch.
use crate::{files, metadata::regular};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fmt::Write, fs, io::Read, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn digest(path: &Path) -> Result<String> {
    let mut bytes = regular(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 65536];
    loop {
        let n = bytes.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    let mut hex = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}
fn verified(root: &Path, relative: &str, name: &str) -> Result<String> {
    let value = digest(&root.join(relative))?;
    let mut expected = String::new();
    regular(&root.join(name))?
        .take(66)
        .read_to_string(&mut expected)?;
    ensure!(
        expected.trim() == value,
        "Reinstall changed component {relative}"
    );
    Ok(value)
}

pub fn stage(root: &Path, game: &str, target: &Path) -> Result<()> {
    ensure!(
        target.file_name().is_some_and(|n| n == "dmhost"),
        "Unexpected host filename"
    );
    let dir = target.parent().context("Missing working directory")?;
    fs::create_dir_all(dir)?;
    let dir = dir.canonicalize()?;
    ensure!(
        !dir.starts_with(root),
        "Build must be outside the installed runtime"
    );
    let dest = dir.join("dmhost");
    let host = root.join("dm/host");
    let expected = verified(root, "dm/host/gen/dmhost", ".feo-executable")?;
    verified(root, "dm/host/feo-compile", ".feo-compile")?;
    let temp = tempfile::Builder::new()
        .prefix(".feo-host-")
        .tempdir_in(&dir)?;
    let profile = temp.path().join("game_profile.tsv");
    let status = Command::new(host.join("feo-compile"))
        .current_dir(&host)
        .arg("profile")
        .arg(game)
        .arg(&profile)
        .status()?;
    ensure!(
        status.success() && regular(&profile)?.metadata()?.len() > 0,
        "Failed to prepare the game profile"
    );
    let existing = dest.try_exists()?
        && regular(&dest)?.metadata()?.permissions().mode() & 0o100 != 0
        && digest(&dest)? == expected;
    if !existing {
        let next = temp.path().join("dmhost");
        files::transfer(&host.join("gen/dmhost"), &next)?;
        ensure!(digest(&next)? == expected, "Changed host during staging");
        // Stage the matching debugger symbols when the installer produced them.
        let symbols = host.join("gen/dmhost.dSYM");
        let current = dir.join("dmhost.dSYM");
        if symbols.try_exists()? {
            let next = temp.path().join("dmhost.dSYM");
            files::transfer(&symbols, &next)?;
            if current.try_exists()? {
                ensure!(
                    current.symlink_metadata()?.is_dir()
                        && current.join("Contents/Resources/DWARF/dmhost").is_file(),
                    "Unexpected debugger folder"
                );
            }
            files::swap(&next, &current, current.try_exists()?)?;
        }
        fs::rename(next, &dest)?;
    }
    let previous = dir.join("game_profile.tsv");
    if !previous.try_exists()? || digest(&previous)? != digest(&profile)? {
        fs::rename(profile, previous)?;
    }
    Ok(())
}
