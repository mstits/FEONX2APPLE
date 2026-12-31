//! Finish a single fresh build before publishing the runtime. The linker
//! debug map alone still refers to the .o files, so retain the completed dSYM.
use super::read;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};

const INTERMEDIATES: &[&str] = &["obj", "vpx", "vorbis", "dav1d", "opus", "spirv_cross"];

fn matching_uuids(report: &str) -> Result<()> {
    let mut uuids = report.lines().map(|line| {
        let (uuid, _) = line.strip_prefix("UUID: ")?.split_once(" (arm64) ")?;
        let valid = uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            });
        valid.then_some(uuid)
    });
    let host = uuids.next().flatten().context("Invalid arm64 host UUID")?;
    ensure!(
        uuids.next().flatten() == Some(host) && uuids.next().is_none(),
        "Missing or mismatched game host debug symbols"
    );
    Ok(())
}

pub(super) fn finish(dir: &Path) -> Result<()> {
    let binary = dir.join("dmhost");
    let symbols = dir.join("dmhost.dSYM/Contents/Resources/DWARF/dmhost");
    for file in [&binary, &symbols] {
        ensure!(
            file.symlink_metadata()?.is_file(),
            "Invalid {}",
            file.display()
        );
    }
    matching_uuids(&read(
        Command::new("xcrun")
            .args(["dwarfdump", "--uuid"])
            .arg(binary)
            .arg(symbols),
    )?)?;
    trim(dir)
}

fn trim(dir: &Path) -> Result<()> {
    for name in INTERMEDIATES {
        ensure!(
            dir.join(name).symlink_metadata()?.is_dir(),
            "Invalid build directory {name}"
        );
    }
    for name in INTERMEDIATES {
        fs::remove_dir_all(dir.join(name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{check_symbols, required_symbols};
    use std::os::unix::fs::symlink;

    #[test]
    fn only_strong_symbols_in_their_declared_sections_satisfy_the_link() {
        let symbols: Vec<_> = required_symbols()
            .map(|(s, sect)| format!("0123456789abcdef {sect} external _{s}\n"))
            .collect();
        let nm = symbols.concat();
        check_symbols(&nm).unwrap();
        check_symbols(&nm.replace("external _", "external [cold func] _")).unwrap();
        for row in symbols {
            assert!(
                check_symbols(&nm.replace(&row, &row.replace(" external ", " weak external ")))
                    .is_err()
            );
            assert!(check_symbols(&nm.replace(&row, &row.replace("(__", "(BAD"))).is_err());
        }
    }

    #[test]
    fn retain_symbols_but_discard_compiler_products() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("gen");
        fs::create_dir(&dir)?;
        let keep = [
            "dmhost",
            "dmhost.dSYM",
            "msl-macosx",
            "arm32_bridges_gen.h",
            "arm32_bridges_gen.rs",
            "other",
        ];
        for name in keep {
            fs::write(dir.join(name), b"kept")?;
        }
        for name in INTERMEDIATES {
            fs::create_dir(dir.join(name))?;
            fs::write(dir.join(name).join("object.o"), b"object")?;
        }
        let external = root.path().join("keep");
        fs::write(&external, b"keep")?;
        symlink(&external, dir.join("obj/link"))?;
        trim(&dir)?;
        assert_eq!(fs::read_dir(&dir)?.count(), keep.len());
        for name in keep {
            assert_eq!(fs::read(dir.join(name))?, b"kept");
        }
        assert_eq!(fs::read(external)?, b"keep");
        Ok(())
    }

    #[test]
    fn only_a_matching_arm64_pair_is_accepted() -> Result<()> {
        for i in 0..200 {
            let id = format!("09A1EDEC-BA34-409F-8467-{i:012x}");
            let row = format!("UUID: {id} (arm64) ");
            let pair = format!("{row}path to/dmhost\n{row}path to/dmhost.dSYM");
            matching_uuids(&pair)?;
            assert!(matching_uuids(&row).is_err());
            assert!(
                matching_uuids(&pair.replacen(
                    &id,
                    &format!("{i:08x}-BA34-409F-8467-000000000000"),
                    1
                ))
                .is_err()
            );
            assert!(matching_uuids(&pair.replace("(arm64)", "(x86_64)")).is_err());
            assert!(matching_uuids(&format!("{pair}\n{row}extra")).is_err());
        }
        Ok(())
    }
}
