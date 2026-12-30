//! Synthetic NUPs with a trailing table and raw, Zstandard and LZ4B members.
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs,
    path::Path,
    process::{Command, Output},
};

fn fixture(path: &Path, damaged: bool, count: usize) -> Result<String> {
    // Two of the damaged members cannot be discovered through a directory
    // walk. One is a dump artifact and the last record has no parent.
    let mut data = vec![0u8; 128];
    let mut table = vec![0u8; 48 + 64 + 24];
    table[..4].copy_from_slice(b"TOC\x01");
    table[4] = 1;
    table[8] = 1;
    table[16..24].copy_from_slice(&(count as u64).to_le_bytes());
    table[124..128].copy_from_slice(&((count - 1) as u32).to_le_bytes());
    let mut names = Vec::new();
    for i in 0..count {
        let name = match i {
            0 => ".listing".into(),
            1 => "zstd\n42".into(),
            2 => "lz4b".into(),
            _ => format!("item-{i}"),
        };
        let mut row = [0u8; 80];
        row[..4].copy_from_slice(&(names.len() as u32).to_le_bytes());
        row[4..8].copy_from_slice(&(name.len() as u32).to_le_bytes());
        names.extend_from_slice(name.as_bytes());
        if i < 6 {
            let plain = [i as u8 + 1; 64];
            row[64] = (i % 3) as u8;
            let mut encoded = match row[64] {
                0 => Vec::new(),
                // Short single-segment Zstandard frame, final raw block.
                1 => vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 64, 1, 2, 0],
                _ => {
                    let mut header = b"LZ4B".to_vec();
                    header.extend(12u32.to_le_bytes());
                    header.extend(1u32.to_le_bytes());
                    header.extend(0u32.to_le_bytes());
                    header.extend(32u64.to_le_bytes());
                    header.extend(96u64.to_le_bytes());
                    header
                }
            };
            encoded.extend(plain);
            if damaged && i < 3 {
                encoded[0] ^= 0xff;
            }
            data.resize(data.len().next_multiple_of(16), 0);
            row[8] = 64;
            row[16..24].copy_from_slice(&(data.len() as u64).to_le_bytes());
            row[24..32].copy_from_slice(&(encoded.len() as u64).to_le_bytes());
            row[32..64].copy_from_slice(&Sha256::digest(plain));
            data.extend(encoded);
        } else {
            row[32..64].copy_from_slice(&Sha256::digest([]));
            if damaged && i == count - 1 {
                row[32] ^= 1;
            }
        }
        table.extend(row);
    }
    for i in 1..count {
        table.extend((i as u32).to_le_bytes());
    }
    let offset = table.len() as u64;
    table[24..32].copy_from_slice(&offset.to_le_bytes());
    table[32..40].copy_from_slice(&(names.len() as u64).to_le_bytes());
    table.extend(names);
    let pos = data.len() as u64;
    let digest = Sha256::digest(&table);
    data[..4].copy_from_slice(b"NUP\x01");
    data[4] = 128;
    data[6] = 1;
    data[8..16].copy_from_slice(&pos.to_le_bytes());
    data[16..24].copy_from_slice(&(table.len() as u64).to_le_bytes());
    data[24..56].copy_from_slice(&digest);
    data[72] = 1;
    data.extend(table);
    fs::write(path, data)?;
    let mut hex = String::with_capacity(64);
    for byte in digest {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

fn verify(path: &Path, digest: &str) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(path.parent().unwrap())
        .arg("nup-verify")
        .arg(path)
        .arg(digest)
        .output()?)
}

#[test]
fn scan_reports_each_damaged_entry_and_never_extracts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("check this.nup");
    let digest = fixture(&path, false, 7)?;
    let clean = verify(&path, &digest)?;
    assert!(clean.status.success(), "{clean:?}");
    assert_eq!(clean.stdout, b"0\n");
    assert!(clean.stderr.is_empty());

    let damaged = fixture(&path, true, 50_001)?;
    let before = fs::read(&path)?;
    let output = verify(&path, &damaged)?;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout)?;
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 6, "{text}");
    for (i, name) in [
        (0, ".listing"),
        (1, "zstd�42"),
        (2, "lz4b"),
        (4, "item-50000"),
    ] {
        assert!(
            lines[i].starts_with("[RED] ") && lines[i].contains(name),
            "{text}"
        );
    }
    assert_eq!(lines[3], "  50,000 of 50,001 files checked, 3 damaged");
    assert_eq!(lines[5], "4");
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(tmp.path().read_dir()?.count(), 1);
    Ok(())
}

#[test]
fn stale_selection_and_broken_inventory_are_fatal() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("sample.nup");
    let digest = fixture(&path, false, 7)?;
    let stale = verify(&path, &"0".repeat(64))?;
    assert!(!stale.status.success() && stale.stdout.is_empty());
    let mut bytes = fs::read(&path)?;
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, bytes)?;
    let corrupt = verify(&path, &digest)?;
    assert!(!corrupt.status.success() && corrupt.stdout.is_empty());
    Ok(())
}
