//! Exercise the installed survey command on synthetic extracted folders.
use anyhow::{Result, ensure};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
};

const HEADER: &str = "# path\tbytes\tfirst 32 bytes (hex)\n";

fn version(dir: &Path, program: u8) -> Result<()> {
    let mut npdm = [0u8; 256];
    npdm[..4].copy_from_slice(b"META");
    npdm[0x70] = 0x80;
    npdm[0x74] = 0x20;
    npdm[0x80..0x84].copy_from_slice(b"ACI0");
    npdm[0x97] = program;
    fs::create_dir_all(dir.join("src/exefs"))?;
    fs::write(dir.join("src/exefs/main.npdm"), npdm)?;
    fs::create_dir(dir.join("src/romfs"))?;
    Ok(())
}

fn survey(dir: &Path, dst: &str, layers: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(dir)
        .args(["dump-survey", "src", dst])
        .args(layers)
        .output()?)
}

fn manifest(dir: &Path, dst: &str, layers: &[&str], count: usize) -> Result<String> {
    let result = survey(dir, dst, layers)?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(String::from_utf8(result.stdout)?, format!("{count}\n"));
    let text = fs::read_to_string(dir.join(dst).join("romfs_manifest.tsv"))?;
    let rows = text.strip_prefix(HEADER).expect("survey header");
    assert_eq!(rows.lines().count(), count);
    Ok(rows.to_owned())
}

#[test]
fn merges_by_program_and_copies_only_winning_modules() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    version(dir, 1)?;
    for root in ["src/romfs", "base", "two", "ten"] {
        fs::create_dir_all(dir.join(root).join("bin"))?;
        fs::write(dir.join(root).join("bin/shared.NrO"), root)?;
        fs::write(dir.join(root).join(".listing"), "skip")?;
    }
    fs::write(dir.join("src/romfs/.hidden"), b"")?;
    fs::write(dir.join("base/b"), [0x80])?;
    fs::write(dir.join("two/b"), b"shadowed")?;
    fs::write(dir.join("two/bin/sibling.nro"), b"two")?;
    fs::write(dir.join("ten/bin/sibling.nro"), b"ten")?;
    fs::write(dir.join("ten/last"), [0xff])?;
    let rows = manifest(dir, "survey", &["base", "10", "ten", "2", "two"], 5)?;
    assert_eq!(
        rows,
        concat!(
            "/.hidden\t0\t\n",
            "/bin/shared.NrO\t9\t7372632f726f6d6673\n",
            "/b\t1\t80\n",
            "/bin/sibling.nro\t3\t74776f\tprogram:2\n",
            "/last\t1\tff\tprogram:10\n"
        )
    );
    let out = dir.join("survey/romfs_nro");
    assert_eq!(fs::read(out.join("bin/shared.NrO"))?, b"src/romfs");
    assert_eq!(fs::read(out.join("bin/sibling.nro"))?, b"two");
    assert!(!out.join("b").exists());
    assert!(!dir.join("survey/RomFS.img").exists());
    Ok(())
}

#[test]
fn records_short_and_long_heads_but_clones_entire_modules() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    version(dir, 1)?;
    let mut expected = BTreeSet::new();
    for n in 0..=255u8 {
        let path = format!("module {n}.nro");
        fs::write(dir.join("src/romfs").join(&path), vec![n; n as usize])?;
        let head = format!("{n:02x}").repeat(usize::from(n.min(32)));
        expected.insert(format!("/{path}\t{n}\t{head}"));
    }
    let rows = manifest(dir, "out dir", &["-"], expected.len())?;
    assert_eq!(
        rows.lines().map(String::from).collect::<BTreeSet<_>>(),
        expected
    );
    let module = dir.join("out dir/romfs_nro/module 255.nro");
    assert_eq!(fs::read(&module)?, [255; 255]);
    fs::write(module, b"changed")?;
    assert_eq!(fs::read(dir.join("src/romfs/module 255.nro"))?, [255; 255]);
    Ok(())
}

#[test]
fn stages_code_and_selects_control_for_the_program() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    version(dir, 4)?;
    fs::create_dir_all(dir.join("src/control/Acd_1"))?;
    fs::write(dir.join("src/control.nacp"), b"loose")?;
    fs::write(dir.join("src/control/control.nacp"), b"standard")?;
    fs::write(dir.join("src/control/Acd_1/control.nacp"), b"edition")?;
    fs::write(dir.join("src/control/icon_Japanese.dat"), b"ja")?;
    fs::write(dir.join("src/control/icon_AmericanEnglish.dat"), b"us")?;
    fs::write(dir.join("src/exefs/main"), b"program")?;
    fs::write(dir.join("src/exefs/.ignored"), b"hidden")?;
    fs::create_dir(dir.join("src/exefs/extra"))?;
    // A flat input keeps its survey beside the code and data directories.
    let dst = "src/0400000000000000_survey/extract.partial";
    assert!(manifest(dir, dst, &["-"], 0)?.is_empty());
    let out = dir.join(dst);
    assert_eq!(fs::read(out.join("control.nacp"))?, b"edition");
    assert_eq!(fs::read(out.join("icon.jpg"))?, b"us");
    assert_eq!(fs::read(out.join("ExeFS/main"))?, b"program");
    assert_eq!(
        fs::read(out.join("ExeFS/main.npdm"))?,
        fs::read(dir.join("src/exefs/main.npdm"))?
    );
    assert_eq!(fs::read_dir(out.join("ExeFS"))?.count(), 2);
    assert!(!out.join("romfs_nro").exists());
    Ok(())
}

#[test]
fn rejects_unsafe_paths_without_publishing_partial_data() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    version(dir, 1)?;
    fs::create_dir(dir.join("outside"))?;
    fs::write(dir.join("outside/data"), b"private")?;
    fs::write(dir.join("src/romfs/good.nro"), b"good")?;
    for (link, target) in [
        ("src/romfs/file.nro", "outside/data"),
        ("src/romfs/folder", "outside"),
        ("src/exefs/main", "outside/data"),
        ("src/control", "outside"),
    ] {
        symlink(dir.join(target), dir.join(link))?;
        assert!(!survey(dir, "out", &["-"])?.status.success(), "{link}");
        assert!(!dir.join("out").exists());
        fs::remove_file(dir.join(link))?;
    }
    for name in ["bad\tname", "bad\nname"] {
        let file = dir.join("src/romfs").join(name);
        fs::write(&file, b"tsv")?;
        assert!(!survey(dir, "out", &["-"])?.status.success());
        assert!(!dir.join("out").exists());
        fs::remove_file(file)?;
    }
    symlink(dir.join("outside"), dir.join("alias"))?;
    assert!(!survey(dir, "alias/out", &["-"])?.status.success());
    assert!(!dir.join("outside/out").exists());
    assert_eq!(fs::read(dir.join("outside/data"))?, b"private");
    Ok(())
}

#[test]
fn rejects_invalid_layers_overlapping_paths_and_existing_output() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    version(dir, 1)?;
    fs::create_dir(dir.join("base"))?;
    for args in [
        &["-", "1", "base", "1", "base"][..],
        &["-", "1"],
        &["-", "bad", "base"],
        &["missing"],
    ] {
        assert!(!survey(dir, "out", args)?.status.success(), "{args:?}");
        assert!(!dir.join("out").exists());
    }
    for dst in [
        "src/romfs/out",
        "src/exefs/out",
        "src/control/out",
        "base/out",
    ] {
        assert!(!survey(dir, dst, &["base"])?.status.success());
        assert!(!dir.join(dst).exists());
    }
    // A case-insensitive volume resolves this as the input control folder.
    fs::create_dir(dir.join("src/Control"))?;
    if dir.join("src/control").exists() {
        let dst = "src/Control/out";
        assert!(!survey(dir, dst, &["-"])?.status.success());
        assert!(!dir.join(dst).exists());
    }
    let npdm = dir.join("src/exefs/main.npdm");
    fs::rename(&npdm, dir.join("saved"))?;
    assert!(!survey(dir, "out", &["-"])?.status.success());
    assert!(!dir.join("out").exists());
    fs::rename(dir.join("saved"), npdm)?;
    fs::create_dir(dir.join("out"))?;
    let marker = dir.join("out/romfs_manifest.tsv");
    fs::write(&marker, b"previous")?;
    assert!(!survey(dir, "out", &["-"])?.status.success());
    assert_eq!(fs::read(marker)?, b"previous");
    assert_eq!(fs::read_dir(dir.join("out"))?.count(), 1);
    Ok(())
}
