//! Isolated Git fixtures for the developer CLI. No access to the real engine.
use anyhow::{Result, ensure};
use feo_tools::{STAMP, git, output, query, queue};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

fn fixture(root: &Path, n: usize) -> Result<()> {
    let eng = root.join("engine");
    fs::create_dir_all(eng.join("dm"))?;
    fs::create_dir(root.join("patches"))?;
    fs::write(root.join("patches/series"), "")?;
    query(&eng, &["init", "-q"])?;
    fs::write(eng.join("dm/fork_patches.txt"), "test\n")?;
    fs::write(eng.join(".gitignore"), "ignored\n")?;
    fs::write(eng.join("dm/ignored"), "must not export")?;
    fs::write(eng.join("AGENTS.md"), "fixture")?;
    fs::write(eng.join("dm/é.txt"), "utf8")?;
    symlink("fork_patches.txt", eng.join("dm/link"))?;
    for i in 0..n {
        let path = eng.join(format!("dm/file-{i}"));
        fs::write(&path, vec![i as u8; i * 11])?;
        if i % 2 == 1 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
    }
    query(&eng, &["add", "."])?;
    output(
        git(&eng)
            .env("GIT_COMMITTER_DATE", "2026-01-01T01:00:00+0100")
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ]),
    )?;
    let id = query(&eng, &["rev-parse", "HEAD"])?;
    fs::write(root.join(".upstream-ref"), format!("{id}\n"))?;
    let key = queue::key(root, &id, &[])?;
    fs::write(
        eng.join(STAMP),
        format!("nx2apple-engine 1\npin {id}\nkey {key}\nhead {id}\n"),
    )?;
    Ok(())
}

fn cli(root: &Path, args: &[&str], success: bool) -> Result<()> {
    let out = Command::new(env!("CARGO_BIN_EXE_feo-tools"))
        .current_dir(root)
        .args(args)
        .output()?;
    ensure!(
        out.status.success() == success,
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}
const EXPORT: &[&str] = &["tree", "--out", "product", "--zip", "bundle.zip"];

#[test]
fn export_content_modes_and_boundaries() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fixture(root, 200)?;
    let tree = root.join("product");
    let archive = root.join("bundle.zip");
    cli(root, EXPORT, true)?;
    let first = fs::read(&archive)?;
    cli(root, EXPORT, true)?;
    assert_eq!(fs::read(&archive)?, first);
    assert_eq!(
        fs::read_to_string(tree.join(".upstream-date"))?,
        "2026-01-01T00:00:00Z\n"
    );
    assert_eq!(
        fs::read_link(tree.join("dm/link"))?,
        Path::new("fork_patches.txt")
    );
    assert!(!tree.join("dm/ignored").exists() && !tree.join(".git").exists());
    let unpack = root.join("unpacked");
    output(
        Command::new("/usr/bin/unzip")
            .arg("-qq")
            .arg(&archive)
            .arg("-d")
            .arg(&unpack),
    )?;
    assert!(unpack.join("dm/link").is_symlink());
    for i in 0..200 {
        let name = format!("dm/file-{i}");
        for file in [tree.join(&name), unpack.join(&name)] {
            assert_eq!(fs::read(&file)?, vec![i as u8; i * 11]);
            assert_eq!(
                file.metadata()?.permissions().mode() & 0o777,
                if i % 2 == 1 { 0o755 } else { 0o644 }
            );
        }
    }
    let refresh = &["tree-manifest", "--out", "product"];
    fs::write(tree.join("added"), "new")?;
    cli(root, EXPORT, false)?;
    fs::create_dir(tree.join("__pycache__"))?;
    fs::write(tree.join("stale.pyc"), "")?;
    cli(root, refresh, true)?;
    let text = fs::read_to_string(tree.join(".engine-files"))?;
    assert!(text.lines().any(|s| s == "added"));
    assert!(!text.contains("stale.pyc") && !text.contains(".engine-files"));
    assert!(text.lines().zip(text.lines().skip(1)).all(|(a, b)| a < b));
    symlink("../.upstream-ref", tree.join("outside"))?;
    cli(root, refresh, false)?;
    symlink(&tree, root.join("alias"))?;
    for out in [
        "alias",
        "alias/sub",
        "engine/new/out",
        "patches",
        "engine",
        "..",
    ] {
        cli(root, &["tree", "--out", out], false)?;
    }
    assert!(!root.join("engine/new").exists());
    cli(
        root,
        &["tree", "--out", "new", "--zip", "new/inside.zip"],
        false,
    )?;
    fs::write(root.join("engine/dm/file-0"), "dirty")?;
    cli(root, &["tree", "--out", "new"], false)?;
    assert!(!root.join("new").exists());
    Ok(())
}

#[test]
#[ignore = "200 complete export, ZIP and manifest cycles"]
fn repeat_tree() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fixture(root, 2)?;
    let mut first = Vec::new();
    for i in 0..200 {
        cli(root, EXPORT, true)?;
        let bytes = fs::read(root.join("bundle.zip"))?;
        if i == 0 {
            first = bytes;
        } else {
            ensure!(bytes == first, "ZIP differed on cycle {i}");
        }
        let path = root.join("product/.engine-files");
        let before = fs::read(&path)?;
        cli(root, &["tree-manifest", "--out", "product"], true)?;
        ensure!(fs::read(path)? == before, "Manifest differed on cycle {i}");
    }
    Ok(())
}
