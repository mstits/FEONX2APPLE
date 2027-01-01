//! Publish the Rust shader translator and its locked source identity.
//! The stamp is the build-time digest of every source path and byte,
//! manifest and locked Rust dependency. No SDK or source tree is staged.
use crate::{hash, pinned, read, run};
use anyhow::{Result, ensure};
use std::{fs, path::Path, process::Command};

const LOCK: &str = "d207ab2e8665a61102d8e977886239696e4c2f0cf9a44f27af5acedf23971a79";
const STAMP: &str = "gfx/tools/dmsh_xlate/inputs.sha256";
const INPUTS: &str = concat!(env!("FEO_RYU_INPUTS"), "\n");

pub(crate) fn source_id() -> String {
    // Preserve the chain protocol (relative POSIX name, NUL, bytes, NUL).
    hash(format!("{STAMP}\0{INPUTS}\0").as_bytes())[..16].to_owned()
}

fn update(pins: &str, binary: &str) -> Result<String> {
    let mut text = pins.to_owned();
    for (key, old, id) in [
        ("dmsh_xlate", "a6e4a4021ffec38a", &binary[..16]),
        ("xlate_source", "c3ef3714b4418bee", &source_id()),
    ] {
        let row = format!("{key}\t{old}\n");
        ensure!(text.matches(&row).count() == 1, "Unexpected {key} pin");
        text = text.replace(&row, &format!("{key}\t{id}\n"));
    }
    Ok(text)
}

pub(crate) fn install(tree: &Path, output: &Path) -> Result<()> {
    let dm = tree.join("dm");
    let lock = dm.join("gfx/tools/dmsh_chain.lock");
    let pins = pinned(&lock, LOCK)?;
    let exe = dm.join("gfx/tools/dmsh_xlate_bin/dmsh_xlate");
    let stamp = dm.join(STAMP);
    ensure!(
        output.symlink_metadata()?.is_file(),
        "Missing Rust translator"
    );
    ensure!(!exe.try_exists()?, "Unexpected staged translator");
    fs::create_dir(stamp.parent().unwrap())?;
    fs::write(stamp, INPUTS)?;
    fs::copy(output, &exe)?;
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(&exe))?;
    ensure!(
        read(Command::new(&exe).arg("--source-sha"))? == source_id(),
        "Translator source stamp mismatch"
    );
    let binary = hash(&fs::read(exe)?);
    fs::write(lock, update(&pins, &binary)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the verified engine checkout"]
    fn source_pin() -> Result<()> {
        let lock = pinned(Path::new("../engine/dm/gfx/tools/dmsh_chain.lock"), LOCK)?;
        let binary = hash(b"sample tool");
        let next = update(&lock, &binary)?;
        assert_eq!(INPUTS.len(), 65);
        assert_eq!(source_id().len(), 16);
        assert!(next.contains(&format!("xlate_source\t{}\n", source_id())));
        assert!(next.contains(&format!("dmsh_xlate\t{}\n", &binary[..16])));
        for row in lock.lines().skip(3) {
            assert!(next.lines().any(|s| s == row));
        }
        assert!(update(&next, &binary).is_err());
        Ok(())
    }
}
