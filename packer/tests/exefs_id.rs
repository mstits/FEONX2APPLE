//! Exercise the selected-program check through the real ExeFS command.
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Command, Output},
};

const DEST: &str = "build/ExeFS";
const PATH: &str = "selected.nup";

fn npdm(id: u64, start: usize) -> Vec<u8> {
    let mut data = vec![0; start + 24];
    data[..4].copy_from_slice(b"META");
    data[0x70..0x74].copy_from_slice(&(start as u32).to_le_bytes());
    data[0x74] = 24;
    data[start..start + 4].copy_from_slice(b"ACI0");
    data[start + 16..].copy_from_slice(&id.to_le_bytes());
    data
}

// One package points to the root directory as ExeFS. Place its index at the end.
fn fixture(root: &Path, entries: &[(&str, &[u8])], update: bool, zstd: bool) -> Result<String> {
    let mut data = vec![0; 128];
    let mut toc = vec![0; 48 + 64 + 24];
    toc[..4].copy_from_slice(b"TOC\x01");
    toc[4] = 1;
    toc[8] = 1;
    toc[16] = entries.len() as u8;
    if update {
        toc[48 + 20] = 75;
        toc[48 + 24] = 1;
    }
    toc[112 + 12] = entries.len() as u8;
    let mut names = vec![];
    for &(name, bytes) in entries {
        let mut f = [0; 80];
        f[0] = names.len() as u8;
        f[4] = name.len() as u8;
        names.extend_from_slice(name.as_bytes());
        let size = bytes.len() as u64;
        f[8..16].copy_from_slice(&size.to_le_bytes());
        data.resize(data.len().next_multiple_of(16), 0);
        let offset = data.len() as u64;
        f[16..24].copy_from_slice(&offset.to_le_bytes());
        if zstd {
            // A single-segment Zstandard frame with one final raw block.
            f[64] = 1;
            data.extend([0x28, 0xb5, 0x2f, 0xfd, 0x20, u8::try_from(size)?]);
            data.extend_from_slice(&(((size as u32) << 3) | 1).to_le_bytes()[..3]);
        }
        data.extend_from_slice(bytes);
        f[24..32].copy_from_slice(&(data.len() as u64 - offset).to_le_bytes());
        f[32..64].copy_from_slice(&Sha256::digest(bytes));
        toc.extend(f);
    }
    for slot in 1..=entries.len() {
        toc.extend((slot as u32).to_le_bytes());
    }
    let pool = toc.len() as u64;
    toc[24..32].copy_from_slice(&pool.to_le_bytes());
    toc[32] = names.len() as u8;
    toc.extend(names);
    let hash = Sha256::digest(&toc);
    let at = data.len() as u64;
    data[..4].copy_from_slice(b"NUP\x01");
    data[4] = 128;
    data[6] = 1;
    data[8..16].copy_from_slice(&at.to_le_bytes());
    data[16..24].copy_from_slice(&(toc.len() as u64).to_le_bytes());
    data[24..56].copy_from_slice(&hash);
    data[72] = 1;
    data.extend(toc);
    fs::write(root.join(PATH), data)?;
    let mut digest = String::new();
    for b in hash {
        write!(digest, "{b:02x}")?;
    }
    Ok(digest)
}

fn run(root: &Path, sha: &str, expected: Option<&str>) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(root)
        .args(["nup-exefs", DEST, PATH, "0", "0", sha])
        .args(expected)
        .output()?)
}

fn reject(root: &Path, sha: &str, expected: &str, error: &str) -> Result<()> {
    let out = run(root, sha, Some(expected))?;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr)?.trim(),
        format!("Error: {error}")
    );
    Ok(())
}

#[test]
fn selected_id_precedes_publication_and_cache_reuse() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let output = root.join(DEST).join("main.npdm");
    for i in 0..256u64 {
        let pid = 0x8123_4567_89ab_c000 + i;
        let start = if i == 255 {
            (512 << 10) - 18
        } else {
            128 + i as usize % 100
        };
        let bytes = npdm(pid, start);
        let update = i % 2 == 1;
        let sha = fixture(
            root,
            &[("main.npdm", &bytes), ("main", b"stub")],
            update,
            i % 4 < 2,
        )?;
        let name = if update { "update 75" } else { "base" };
        reject(
            root,
            &sha,
            "42",
            &format!("selected.nup ({name}): program ID {pid:016X}, the base is 000000000000002A"),
        )?;
        if i == 0 {
            assert!(!root.join("build").exists());
        }
        let id = pid.to_string();
        let out = run(root, &sha, Some(&id))?;
        assert!(out.status.success() && out.stdout == b"packed\n", "{out:?}");
        assert_eq!(fs::read(&output)?, bytes);
        let ino = output.metadata()?.ino();
        let out = run(root, &sha, Some(&id))?;
        assert!(out.status.success() && out.stdout == b"kept\n", "{out:?}");
        if i % 32 == 0 {
            reject(
                root,
                &sha,
                "0",
                &format!(
                    "selected.nup ({name}): program ID {pid:016X}, the base is 0000000000000000"
                ),
            )?;
            // A damaged source must fail even if the destination is still reusable.
            let path = root.join(PATH);
            let mut data = fs::read(&path)?;
            data[151] ^= 0x80;
            fs::write(path, data)?;
            reject(
                root,
                &sha,
                &id,
                "selected.nup: main.npdm does not match its size or SHA-256 (damaged file)",
            )?;
        }
        assert_eq!(output.metadata()?.ino(), ino);
        assert_eq!(fs::read(&output)?, bytes);
    }
    Ok(())
}

#[test]
fn invalid_selection_never_touches_existing_modules() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let sha = fixture(
        root,
        &[("main", b"old"), ("main.npdm", b"legacy")],
        false,
        false,
    )?;
    let out = run(root, &sha, None)?;
    assert!(out.status.success() && out.stdout == b"packed\n", "{out:?}");
    for bad in ["", "-1", "0xAB", "18446744073709551616"] {
        reject(root, &sha, bad, "Invalid expected program ID")?;
    }
    reject(
        root,
        &sha,
        "3",
        "selected.nup (base) exefs/main.npdm: not an NPDM",
    )?;
    let mut bytes = npdm(3, 128);
    bytes[128] = 0;
    let sha = fixture(
        root,
        &[("main", b"new"), ("main.npdm", &bytes)],
        true,
        false,
    )?;
    reject(
        root,
        &sha,
        "3",
        "selected.nup (update 75) exefs/main.npdm: no ACI0 section",
    )?;
    for entry in ["main", "main.npdm"] {
        let sha = fixture(root, &[(entry, &bytes)], false, false)?;
        reject(
            root,
            &sha,
            "3",
            "selected.nup (base): no exefs/main and exefs/main.npdm",
        )?;
    }
    assert_eq!(fs::read(root.join(DEST).join("main"))?, b"old");
    assert_eq!(fs::read(root.join(DEST).join("main.npdm"))?, b"legacy");
    Ok(())
}

#[test]
fn invalidate_nsp_only_for_selected_nup_versions() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let bytes = npdm(3, 128);
    let sha = fixture(
        root,
        &[("main", b"new"), ("main.npdm", &bytes)],
        false,
        false,
    )?;
    let key = root.join("build/extract.key");
    fs::create_dir(root.join(DEST).parent().unwrap())?;
    fs::write(&key, "old")?;
    assert!(!run(root, &sha, Some("4"))?.status.success());
    assert_eq!(fs::read(&key)?, b"old");
    // A standalone ExeFS survey must leave the version's NSP marker alone.
    assert!(run(root, &sha, None)?.status.success());
    assert_eq!(fs::read(&key)?, b"old");
    assert_eq!(run(root, &sha, Some("3"))?.stdout, b"kept\n");
    assert!(!key.try_exists()?);

    let main = root.join(DEST).join("main");
    fs::write(&main, "previous")?;
    fs::create_dir(&key)?;
    assert!(!run(root, &sha, Some("3"))?.status.success());
    assert_eq!(fs::read(&main)?, b"previous");
    fs::remove_dir(&key)?;
    fs::write(&key, "old")?;
    assert_eq!(run(root, &sha, Some("3"))?.stdout, b"packed\n");
    assert_eq!(fs::read(&main)?, b"new");
    assert!(!key.try_exists()?);
    Ok(())
}
