//! Exercise the extracted-folder version handoff with synthetic code and metadata.
use anyhow::Result;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
    process::{Command, Output},
};

const APP: u64 = 0x0400_0000_0000_1000;

fn version(root: &Path, id: u64, offset: usize) -> Result<()> {
    let mut npdm = vec![0; offset + 24];
    npdm[..4].copy_from_slice(b"META");
    npdm[0x70..0x74].copy_from_slice(&(offset as u32).to_le_bytes());
    npdm[0x74] = 24;
    npdm[offset..offset + 4].copy_from_slice(b"ACI0");
    npdm[offset + 16..].copy_from_slice(&id.to_le_bytes());
    fs::create_dir_all(root.join("src/exefs"))?;
    fs::create_dir_all(root.join("src/romfs"))?;
    fs::write(root.join("src/exefs/main.npdm"), npdm)?;
    fs::write(root.join("src/exefs/main"), id.to_le_bytes())?;
    Ok(())
}

fn run(root: &Path, out: &str, app: u64) -> Result<Output> {
    run_with_sources(root, out, app, &[])
}

fn run_with_sources(root: &Path, out: &str, app: u64, romfs: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(root)
        .args(["dump-stage", "src", out, &app.to_string()])
        .args(romfs)
        .output()?)
}

fn stage(root: &Path, app: u64, expected: &str) -> Result<()> {
    let result = run(root, "build", app)?;
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, format!("{expected}\n").as_bytes());
    assert!(!root.join("build/extract.key").try_exists()?);
    Ok(())
}

fn reject(root: &Path, out: &str, app: u64) -> Result<String> {
    let result = run(root, out, app)?;
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty());
    Ok(String::from_utf8(result.stderr)?)
}

#[test]
fn variant_programs_select_each_control_file_independently() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let src = root.join("src");
    let out = root.join("build");
    fs::create_dir_all(src.join("control/Acd_1"))?;
    fs::create_dir_all(src.join("exefs/subdir"))?;
    fs::write(src.join("exefs/.hidden"), "skip")?;
    fs::create_dir(&out)?;
    fs::write(out.join("RomFS.img"), "image")?;
    fs::write(out.join("html.key"), "offline")?;

    for n in 0..256u64 {
        let edition = n & 1 != 0;
        let pid = (if edition { APP } else { 1 << 56 }) + n;
        version(root, pid, 128 + n as usize)?;
        fs::write(out.join("extract.key"), "previous")?;
        let mut nacp = None;
        let mut icon = None;
        // Fill candidates in ascending priority, from loose files to edition overrides.
        for (mask, file, is_icon, enabled) in [
            (2, "control.nacp", false, true),
            (4, "icon.jpg", true, true),
            (8, "control/control.nacp", false, true),
            (16, "control/icon_BritishEnglish.dat", true, true),
            (32, "control/icon_AmericanEnglish.dat", true, true),
            (64, "control/Acd_1/control.nacp", false, edition),
            (128, "control/Acd_1/icon_German.dat", true, edition),
        ] {
            if n & mask != 0 {
                fs::write(src.join(file), file)?;
                if enabled {
                    if is_icon {
                        icon = Some(file);
                    } else {
                        nacp = Some(file);
                    }
                }
            } else if src.join(file).exists() {
                fs::remove_file(src.join(file))?;
            }
        }
        stage(root, pid, "packed")?;
        for (file, expected) in [("control.nacp", nacp), ("icon.jpg", icon)] {
            let path = out.join(file);
            assert_eq!(path.try_exists()?, expected.is_some(), "{n} {file}");
            if let Some(text) = expected {
                assert_eq!(fs::read_to_string(&path)?, text, "{n} {file}");
            }
        }
        assert_eq!(fs::read_dir(out.join("ExeFS"))?.count(), 2);
        assert_eq!(fs::read(out.join("ExeFS/main"))?, pid.to_le_bytes());
        assert_eq!(
            fs::read(out.join("ExeFS/main.npdm"))?,
            fs::read(src.join("exefs/main.npdm"))?
        );
    }
    assert_eq!(fs::read(out.join("RomFS.img"))?, b"image");
    assert_eq!(fs::read(out.join("html.key"))?, b"offline");
    Ok(())
}

#[test]
fn reuse_and_changes_preserve_unrelated_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    version(root, APP, 128)?;
    let src = root.join("src");
    let out = root.join("build");
    let mut code = vec![b'x'; (1024 << 10) + 1];
    fs::write(src.join("exefs/main"), &code)?;
    fs::write(src.join("icon.jpg"), "art")?;
    fs::write(src.join("control.nacp"), "name")?;
    stage(root, APP, "packed")?;
    let main = out.join("ExeFS/main");
    let icon = out.join("icon.jpg");
    let nacp = out.join("control.nacp");
    let stamp = |p: &Path| -> Result<_> {
        let m = p.metadata()?;
        Ok((m.ino(), m.modified()?))
    };
    let first = [stamp(&main)?, stamp(&icon)?, stamp(&nacp)?];
    fs::write(out.join("extract.key"), "old")?;
    stage(root, APP, "kept")?;
    assert_eq!(first, [stamp(&main)?, stamp(&icon)?, stamp(&nacp)?]);
    fs::write(src.join("icon.jpg"), "new")?;
    stage(root, APP, "packed")?;
    assert_eq!(stamp(&main)?, first[0]);
    assert_eq!(stamp(&nacp)?, first[2]);
    assert_eq!(fs::read(&icon)?, b"new");
    let new_icon = stamp(&icon)?;
    *code.last_mut().unwrap() = b'y';
    fs::write(src.join("exefs/main"), &code)?;
    stage(root, APP, "packed")?;
    assert_eq!(fs::read(main)?, code);
    assert_eq!(stamp(&icon)?, new_icon);
    fs::remove_file(src.join("control.nacp"))?;
    stage(root, APP, "packed")?;
    assert!(!nacp.try_exists()?);
    Ok(())
}

#[test]
fn invalid_inputs_preserve_code_and_keys() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    version(root, APP, 128)?;
    let out = root.join("build");
    let why = reject(root, "new/build", APP + 1)?;
    assert!(
        why.contains(&format!(
            "program ID {APP:016X}, the base is {:016X}",
            APP + 1
        )),
        "{why}"
    );
    assert!(!root.join("new").try_exists()?);
    stage(root, APP, "packed")?;
    fs::write(out.join("extract.key"), "old")?;
    fs::write(root.join("src/exefs/main"), "replacement")?;
    reject(root, "build", APP + 1)?;
    fs::write(root.join("src/exefs/main.npdm"), "malformed")?;
    reject(root, "build", APP)?;
    for item in ["exefs/main", "exefs/main.npdm", "romfs"] {
        version(root, APP, 128)?;
        let path = root.join("src").join(item);
        if path.is_dir() {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
        let why = reject(root, "build", APP)?;
        assert!(
            why.contains("no exefs/main, exefs/main.npdm and romfs"),
            "{why}"
        );
    }
    assert_eq!(fs::read(out.join("extract.key"))?, b"old");
    fs::remove_file(out.join("extract.key"))?;
    fs::create_dir(out.join("extract.key"))?;
    fs::write(out.join("extract.key/user"), "keep")?;
    version(root, APP, 128)?;
    fs::write(root.join("src/exefs/main"), "replacement")?;
    reject(root, "build", APP)?;
    assert_eq!(fs::read(out.join("extract.key/user"))?, b"keep");
    assert_eq!(fs::read(out.join("ExeFS/main"))?, APP.to_le_bytes());
    Ok(())
}

#[test]
fn reject_overlap_and_unrelated_output_trees() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    version(root, APP, 128)?;
    fs::create_dir(root.join("src/control"))?;
    for out in [
        "src",
        "src/exefs/build",
        "src/romfs/build",
        "src/control/build",
    ] {
        reject(root, out, APP)?;
    }
    fs::create_dir_all(root.join("build/ExeFS"))?;
    fs::write(root.join("build/ExeFS/unrelated"), "keep")?;
    reject(root, "build", APP)?;
    assert_eq!(fs::read(root.join("build/ExeFS/unrelated"))?, b"keep");
    fs::rename(
        root.join("build/ExeFS/unrelated"),
        root.join("build/ExeFS/main"),
    )?;
    reject(root, "build", APP)?;
    assert_eq!(fs::read(root.join("build/ExeFS/main"))?, b"keep");
    assert_eq!(fs::read(root.join("src/exefs/main"))?, APP.to_le_bytes());
    Ok(())
}

#[test]
fn additional_romfs_roots_are_protected_before_publication() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    version(root, APP, 128)?;
    let inputs = ["under/romfs", "other program/romfs"];
    for input in inputs {
        let dir = root.join(input);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("extract.key"), input)?;
        fs::write(dir.join("control.nacp"), input)?;
    }
    for input in inputs {
        let parent = input.strip_suffix("/romfs").unwrap();
        for out in [
            parent.to_owned(),
            input.to_owned(),
            format!("{input}/new/build"),
        ] {
            let result = run_with_sources(root, &out, APP, &inputs)?;
            assert_eq!(result.status.code(), Some(1), "{out} {result:?}");
        }
        assert_eq!(fs::read_dir(root.join(parent))?.count(), 1);
        let dir = root.join(input);
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        for entry in ["extract.key", "control.nacp"] {
            assert_eq!(fs::read_to_string(dir.join(entry))?, input);
        }
    }
    // Flat versions may put generated files beside the input subtrees.
    let result = run_with_sources(root, "src/build/v0", APP, &inputs)?;
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        fs::read(root.join("src/build/v0/ExeFS/main"))?,
        APP.to_le_bytes()
    );
    Ok(())
}

#[test]
fn preserve_another_raw_version() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    version(root, APP, 128)?;
    version(&root.join("other"), APP + 1, 144)?;
    let other = root.join("other/src");
    fs::write(other.join("extract.key"), "keep")?;
    fs::write(other.join("icon.jpg"), "keep")?;
    reject(root, "other/src", APP)?;
    assert_eq!(fs::read(other.join("exefs/main"))?, (APP + 1).to_le_bytes());
    assert_eq!(fs::read(other.join("extract.key"))?, b"keep");
    assert_eq!(fs::read(other.join("icon.jpg"))?, b"keep");
    Ok(())
}

#[test]
fn exact_module_names_and_exclusive_lock() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    version(root, APP, 128)?;
    fs::write(root.join("src/exefs/sdk"), "module")?;
    stage(root, APP, "packed")?;
    let out = root.join("build");
    let modules = out.join("ExeFS");
    fs::rename(modules.join("sdk"), modules.join("SDK"))?;
    fs::write(out.join("extract.key"), "preserve")?;
    let lock = fs::File::open(&out)?;
    lock.try_lock()?;
    let why = reject(root, "build", APP)?;
    assert!(why.contains("Another dump build is active"), "{why}");
    assert_eq!(fs::read(out.join("extract.key"))?, b"preserve");
    drop(lock);
    stage(root, APP, "packed")?;
    assert!(modules.read_dir()?.any(|e| e.unwrap().file_name() == "sdk"));
    Ok(())
}

#[test]
fn never_follow_symlinked_sources_or_destinations() -> Result<()> {
    for path in [
        "src/exefs/sdk",
        "src/control",
        "src/icon.jpg",
        "build",
        "build/ExeFS",
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        version(root, APP, 128)?;
        let external = root.join("outside");
        fs::create_dir(&external)?;
        fs::write(external.join("untouched"), "old")?;
        let link = root.join(path);
        fs::create_dir_all(link.parent().unwrap())?;
        if path.ends_with("sdk") || path.ends_with("jpg") {
            symlink(external.join("untouched"), link)?;
        } else {
            symlink(&external, link)?;
        }
        reject(root, "build", APP)?;
        assert_eq!(fs::read_dir(&external)?.count(), 1);
        assert_eq!(fs::read(external.join("untouched"))?, b"old");
    }
    Ok(())
}
