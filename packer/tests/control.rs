//! Exercise the packer's actual control command using minimal trailing-TOC
//! containers with a single package and an optional root-level control file.
use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
};

const SIZE: usize = 0x4000;
const ICON: &[u8] = b"\xff\xd8image";

fn tlv(records: &[(u16, &[u8])]) -> Vec<u8> {
    let mut bytes = vec![];
    for &(tag, data) in records {
        bytes.extend(tag.to_le_bytes());
        bytes.extend([0; 2]);
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
    }
    bytes
}

fn localized(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut bytes = vec![];
    for &(tag, data) in entries {
        bytes.push(tag.len() as u8);
        bytes.extend(tag.as_bytes());
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
    }
    bytes
}

struct Package {
    path: PathBuf,
    sha: String,
}

fn fixture(dir: &Path, name: &str, meta: &[u8], root_control: &[u8]) -> Result<Package> {
    let mut data = vec![0; 128];
    data.extend(root_control);
    let at = data.len();
    data.extend(meta);
    let file = !root_control.is_empty();
    let strings = 48 + 64 + 24 + if file { 84usize } else { 0 };
    let mut toc = vec![0; strings];
    toc[..4].copy_from_slice(b"TOC\x01");
    toc[4] = 1;
    toc[8] = 1;
    toc[16] = u8::from(file);
    toc[24..32].copy_from_slice(&(strings as u64).to_le_bytes());
    toc[48 + 12..48 + 20].fill(255);
    toc[48 + 32..48 + 40].copy_from_slice(&(at as u64).to_le_bytes());
    toc[48 + 40..48 + 44].copy_from_slice(&(meta.len() as u32).to_le_bytes());
    if file {
        let label = b"control.nacp";
        toc[32] = label.len() as u8;
        toc[112 + 12] = 1;
        let f = &mut toc[136..];
        f[4] = label.len() as u8;
        f[8..16].copy_from_slice(&(root_control.len() as u64).to_le_bytes());
        f[16] = 128;
        f[24..32].copy_from_slice(&(root_control.len() as u64).to_le_bytes());
        f[32..64].copy_from_slice(&Sha256::digest(root_control));
        f[80] = 1;
        toc.extend(label);
    }
    let offset = data.len() as u64;
    data[..4].copy_from_slice(b"NUP\x01");
    data[4] = 128;
    data[8..16].copy_from_slice(&offset.to_le_bytes());
    data[16..24].copy_from_slice(&(toc.len() as u64).to_le_bytes());
    let hash = Sha256::digest(&toc);
    data[24..56].copy_from_slice(&hash);
    data[72] = 1;
    data.extend(toc);
    let path = dir.join(name);
    fs::write(&path, data)?;
    let mut sha = String::new();
    for byte in hash {
        write!(sha, "{byte:02x}")?;
    }
    Ok(Package { path, sha })
}

fn run(dir: &Path, input: &[(&str, &Package)]) -> Result<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_feo-pack"));
    cmd.arg("nup-control").arg(dir);
    for (role, package) in input {
        cmd.arg(role).arg(&package.path).arg("0").arg(&package.sha);
    }
    let result = cmd.output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

#[test]
fn numbering_and_duplicates() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let mut nacp = [0; SIZE];
    nacp[..5].copy_from_slice(b"METAL");
    let mut npdm = [0; SIZE];
    npdm[..4].copy_from_slice(b"META");
    npdm[0x70] = 128;
    npdm[0x74] = 24;
    npdm[0x80..0x84].copy_from_slice(b"ACI0");
    let mut large = vec![0; 1024 * 1024 + 3];
    large[..12].copy_from_slice(b"RIFF....WEBP");
    for (records, warning) in [
        (
            tlv(&[(1, &nacp), (2, &large), (3, b"display")]),
            "one too low",
        ),
        (
            tlv(&[(1, &npdm), (2, &nacp), (3, &large), (7, b"source")]),
            "read as it is",
        ),
        (
            tlv(&[(2, &nacp), (2, &[1; SIZE]), (3, &large), (3, ICON)]),
            "",
        ),
    ] {
        let p = fixture(dir, "game.nup", &records, &[])?;
        let report = run(dir, &[("selected", &p)])?;
        if warning.is_empty() {
            assert_eq!(report["selected"], serde_json::json!([]));
        } else {
            assert!(report["selected"][0].as_str().unwrap().contains(warning));
        }
        assert_eq!(fs::read(dir.join("control.nacp"))?, nacp);
        assert_eq!(fs::read(dir.join("icon.jpg"))?, large);
    }
    Ok(())
}

#[test]
fn fallback_icon_priority_and_stale_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let nacp = [9; SIZE];
    let base = fixture(dir, "base.nup", &tlv(&[(2, &nacp), (3, ICON)]), &[])?;
    let icons = localized(&[
        ("ja", b"first"),
        ("en", b"english"),
        ("EN-us", b"us"),
        ("en-US", b"second"),
    ]);
    let own = fixture(dir, "update.nup", &tlv(&[(9, &icons), (0, b"meta")]), &[])?;
    let report = run(dir, &[("selected", &own), ("base", &base)])?;
    assert!(report.get("base").is_none());
    assert_eq!(fs::read(dir.join("icon.jpg"))?, b"us");
    assert!(!dir.join("control.nacp").exists());
    run(dir, &[("selected", &own), ("fallback", &base)])?;
    assert_eq!(fs::read(dir.join("control.nacp"))?, nacp);
    assert_eq!(fs::read(dir.join("icon.jpg"))?, ICON);
    let wrong = fixture(dir, "update.nup", &tlv(&[(2, &[0; SIZE - 1])]), &[])?;
    let report = run(dir, &[("selected", &wrong), ("base", &base)])?;
    assert!(
        report["selected"][0]
            .as_str()
            .unwrap()
            .contains("16,383 bytes")
    );
    assert!(!dir.join("control.nacp").exists());
    assert_eq!(fs::read(dir.join("icon.jpg"))?, ICON);
    let empty = fixture(dir, "empty.nup", &tlv(&[(3, b""), (3, ICON)]), &[])?;
    run(dir, &[("selected", &empty)])?;
    assert!(!dir.join("icon.jpg").exists());
    Ok(())
}

#[test]
fn validated_root_control_and_output_safety() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let nacp = [7; SIZE];
    let mut package = fixture(dir, "root.nup", &tlv(&[(3, ICON)]), &nacp)?;
    run(dir, &[("selected", &package)])?;
    let control = dir.join("control.nacp");
    let icon = dir.join("icon.jpg");
    assert_eq!(fs::read(&control)?, nacp);
    package.sha = "0".repeat(64);
    assert!(run(dir, &[("selected", &package)]).is_err());
    let mut damaged = fixture(dir, "root.nup", &[], &nacp)?;
    let mut bytes = fs::read(&damaged.path)?;
    bytes[129] ^= 1;
    fs::write(&damaged.path, bytes)?;
    assert!(run(dir, &[("selected", &damaged)]).is_err());
    let mut cut = tlv(&[(3, ICON)]);
    cut.pop();
    damaged = fixture(dir, "short.nup", &cut, &[])?;
    let err = run(dir, &[("selected", &damaged)]).unwrap_err();
    assert!(
        err.to_string()
            .contains("package 0: meta record 0x3 runs past its block")
    );
    assert_eq!(fs::read(&control)?, nacp);
    assert_eq!(fs::read(&icon)?, ICON);
    fs::remove_file(&icon)?;
    symlink(&control, &icon)?;
    let empty = fixture(dir, "empty.nup", &[], &[])?;
    assert!(run(dir, &[("selected", &empty)]).is_err());
    assert_eq!(fs::read(&control)?, nacp);
    assert!(icon.is_symlink());
    Ok(())
}
