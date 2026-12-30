//! Synthetic DMROMFS1 images only. The .formats sidecar is also read by the
//! pinned Python driver, so compare its exact bytes independently of the CLI.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fmt::Write,
    fs::{self, File},
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
    process::{Command, Output},
};

// A row is (guest name, first child or byte offset, count or size, type).
fn image<'a>(data: &[u8], entries: impl IntoIterator<Item = (&'a str, u64, u64, u8)>) -> Vec<u8> {
    let mut rows = Vec::new();
    let mut pool = Vec::new();
    for (name, a, b, kind) in entries {
        rows.extend(a.to_le_bytes());
        rows.extend(b.to_le_bytes());
        rows.extend((pool.len() as u32).to_le_bytes());
        rows.extend((name.len() as u16).to_le_bytes());
        rows.extend([kind, 0]);
        pool.extend_from_slice(name.as_bytes());
    }
    let mut bytes = b"DMROMFS1".to_vec();
    bytes.extend((32 + data.len() as u64).to_le_bytes());
    bytes.extend(((rows.len() + pool.len()) as u64).to_le_bytes());
    bytes.extend((rows.len() as u64 / 24).to_le_bytes());
    bytes.extend(data);
    bytes.extend(rows);
    bytes.extend(pool);
    bytes
}

fn sample(data: &[u8]) -> Vec<u8> {
    image(data, [("", 1, 1, 0), ("file.Zs", 32, data.len() as u64, 1)])
}

fn identity(path: &Path) -> Result<String> {
    let m = path.metadata()?;
    Ok(format!(
        "[{}, {}, {}, {}]\n",
        m.ino(),
        m.len(),
        m.mtime() * 1_000_000_000 + m.mtime_nsec(),
        m.ctime() * 1_000_000_000 + m.ctime_nsec()
    ))
}

fn invoke(path: &Path) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(path.parent().unwrap())
        .arg("check-formats")
        .arg(path)
        .output()?)
}

fn scan(path: &Path) -> Result<Value> {
    let out = invoke(path)?;
    ensure!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn reject(path: &Path) -> Result<()> {
    let out = invoke(path)?;
    ensure!(
        out.status.code() == Some(1) && out.stdout.is_empty() && !out.stderr.is_empty(),
        "Expected a diagnostic for {}: {out:?}",
        path.display()
    );
    Ok(())
}

#[test]
fn skippable_frame_mask_and_standard_magic() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("RomFS.img");
    let stamp = temp.path().join("RomFS.img.formats");
    for first in 0..=255u8 {
        fs::write(&path, sample(&[first, 0x2a, 0x4d, 0x18, 0xfe]))?;
        let bad = !(0x50..=0x5f).contains(&first);
        let hex = format!("{first:02x}2a4d18");
        let rows = if bad {
            json!([["file.Zs", 5, hex]])
        } else {
            json!([])
        };
        assert_eq!(
            scan(&path)?,
            json!({"count": usize::from(bad), "bad": rows, "reused": false})
        );
        let mut body = identity(&path)?;
        if bad {
            writeln!(body, "file.Zs\t5\t{hex}")?;
        }
        assert_eq!(fs::read_to_string(&stamp)?, body);
        fs::remove_file(&stamp)?;
    }
    for (head, count) in [
        ([0x28, 0xb5, 0x2f, 0xfd], 0),
        ([0x28, 0xb5, 0x2f, 0xfc], 1),
        ([0x51, 0x2a, 0x4d, 0x19], 1),
    ] {
        fs::write(&path, sample(&head))?;
        assert_eq!(scan(&path)?["count"], count);
        fs::remove_file(&stamp)?;
    }
    Ok(())
}

#[test]
fn offsets_sizes_then_paths_determine_report_order() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("1.img");
    // Short aliases of a valid frame must never borrow bytes past their end.
    // A leading run of periods alone does not introduce an extension.
    fs::write(
        &path,
        image(
            &[0x28, 0xb5, 0x2f, 0xfd, 0xaa],
            [
                ("", 1, 8, 0),
                ("...zs", 36, 1, 1),
                (".zs", 36, 1, 1),
                ("A.zs", 32, 3, 1),
                ("C.zs", 32, 4, 1),
                ("Empty.zs", 37, 0, 1),
                ("Folder.zs", 9, 5, 0),
                ("later.ZS", 36, 1, 1),
                ("z.zS", 32, 3, 1),
                (".data.zs", 32, 2, 1),
                ("alias.zs", 32, 3, 1),
                ("backup.zs.gz", 36, 1, 1),
                ("fake.zst", 36, 1, 1),
                ("音..ZS", 32, 1, 1),
            ],
        ),
    )?;
    let rows = json!([
        ["Folder.zs/音..ZS", 1, "28"],
        ["Folder.zs/.data.zs", 2, "28b5"],
        ["A.zs", 3, "28b52f"],
        ["Folder.zs/alias.zs", 3, "28b52f"],
        ["z.zS", 3, "28b52f"],
        ["later.ZS", 1, "aa"]
    ]);
    for reused in [false, true] {
        assert_eq!(
            scan(&path)?,
            json!({"count": 6, "bad": rows, "reused": reused})
        );
    }
    Ok(())
}

#[test]
fn noisy_image_caches_every_row_but_reports_only_twenty() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("large image.img");
    let names: Vec<_> = (0..4097).map(|i| format!("{i:04}.zs")).collect();
    let files = names
        .iter()
        .zip((32..32 + names.len() as u64).rev())
        .map(|(name, offset)| (name.as_str(), offset, 1, 1));
    let rows = std::iter::once(("", 1, names.len() as u64, 0)).chain(files);
    fs::write(&path, image(&vec![0xab; names.len()], rows))?;
    let mut expected = identity(&path)?;
    for name in names.iter().rev() {
        writeln!(expected, "{name}\t1\tab")?;
    }
    let bad: Vec<_> = names
        .iter()
        .rev()
        .take(20)
        .map(|n| json!([n, 1, "ab"]))
        .collect();
    for reused in [false, true] {
        let result = Command::new(env!("CARGO_BIN_EXE_feo-pack"))
            .arg("check-formats")
            .arg(&path)
            .arg("--progress")
            .output()?;
        ensure!(result.status.success(), "Scan failed: {result:?}");
        let mut lines = serde_json::Deserializer::from_slice(&result.stdout)
            .into_iter::<Value>()
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert_eq!(
            lines.pop(),
            Some(json!({"count": names.len(), "bad": bad, "reused": reused}))
        );
        if reused {
            assert!(lines.is_empty());
        } else {
            assert_eq!(lines, [json!([0, 4097]), json!([4096, 4097])]);
        }
        assert_eq!(
            fs::read_to_string(temp.path().join("large image.img.formats"))?,
            expected
        );
    }
    Ok(())
}

#[test]
fn dense_and_sparse_runs_keep_their_exact_headers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("RomFS.img");
    let mut bytes = vec![0; 1 << 20];
    let mut names = Vec::new();
    // Span multiple 64 KiB buffers, then leave a large gap before the last
    // frame. A short file at EOF must not cause a read beyond the payload.
    for offset in (0..=131072).step_by(4096) {
        bytes[offset..offset + 4].copy_from_slice(&[0x28, 0xb5, 0x2f, 0xfd]);
        names.push(format!("{offset:06}.zs"));
    }
    bytes[65537] = 0;
    bytes.push(0x51);
    let files = names
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), 32 + i as u64 * 4096, 4, 1));
    let rows = std::iter::once(("", 1, names.len() as u64 + 1, 0))
        .chain(files)
        .chain([("last.zs", 32 + (1 << 20), 1, 1)]);
    fs::write(&path, image(&bytes, rows))?;
    assert_eq!(
        scan(&path)?,
        json!({
            "count": 2,
            "bad": [["065536.zs", 4, "28002ffd"], ["last.zs", 1, "51"]],
            "reused": false
        })
    );
    Ok(())
}

#[test]
fn stale_and_malformed_python_stamps_force_a_rescan() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("RomFS.img");
    let stamp = temp.path().join("RomFS.img.formats");
    fs::write(&path, sample(&[0x28, 0xb5, 0x2f, 0xfd]))?;
    let before = path.metadata()?;
    let id = identity(&path)?;
    fs::write(&stamp, &id)?;
    assert_eq!(scan(&path)?, json!({"count": 0, "bad": [], "reused": true}));
    for malformed in [
        format!("{} {}\n", before.len(), before.mtime()),
        format!("{id}item.zs\t4\n"),
        format!("{id}item.zs\tnan\t01234567\n"),
        format!("{id}item.zs\t+4\t01234567\n"),
        format!("{id}item.zs\t4\t1234567x\n"),
        format!("{id}item.zs\t4\t1234567\n"),
    ] {
        fs::write(&stamp, malformed)?;
        assert_eq!(
            scan(&path)?,
            json!({"count": 0, "bad": [], "reused": false})
        );
        assert_eq!(fs::read_to_string(&stamp)?, id);
    }
    let replacement = temp.path().join("replacement");
    fs::write(&replacement, sample(&[0; 4]))?;
    File::open(&replacement)?.set_modified(before.modified()?)?;
    fs::rename(replacement, &path)?;
    assert_eq!(path.metadata()?.modified()?, before.modified()?);
    assert_eq!(path.metadata()?.len(), before.len());
    assert_eq!(
        scan(&path)?,
        json!({"count": 1, "bad": [["file.Zs", 4, "00000000"]], "reused": false})
    );
    Ok(())
}

#[test]
fn reject_corrupt_indexes_and_unsafe_sidecars() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("RomFS.img");
    let stamp = temp.path().join("RomFS.img.formats");
    let sentinel = temp.path().join("other");
    let clean = sample(&[0; 4]);
    fs::write(&sentinel, &clean)?;
    symlink(&sentinel, &path)?;
    reject(&path)?;
    fs::remove_file(&path)?;
    fs::write(&path, &clean)?;
    // A matching clean stamp reached through a link must not hide damage.
    let forged = identity(&path)?;
    fs::write(&sentinel, &forged)?;
    symlink(&sentinel, &stamp)?;
    reject(&path)?;
    assert_eq!(fs::read_link(&stamp)?, sentinel);
    assert_eq!(fs::read_to_string(&sentinel)?, forged);
    fs::remove_file(&stamp)?;
    fs::hard_link(&sentinel, &stamp)?;
    reject(&path)?;
    assert_eq!(fs::read_to_string(&sentinel)?, forged);
    fs::remove_file(&stamp)?;

    // Even a valid frame must not give an undecodable entry a clean stamp.
    let mut invalid = sample(&[0x28, 0xb5, 0x2f, 0xfd]);
    invalid[84] = 0xff;
    fs::write(&path, invalid)?;
    reject(&path)?;
    assert!(!stamp.exists());

    // Magic, index placement, count, root, file range, name and flags.
    for offset in [0, 8, 16, 24, 36, 60, 68, 76, 82, 83] {
        let mut damaged = clean.clone();
        damaged[offset] = 0xff;
        fs::write(&path, damaged)?;
        reject(&path)?;
        assert!(!stamp.exists());
    }
    fs::write(&path, &clean[..clean.len() - 1])?;
    reject(&path)?;
    assert!(!stamp.exists());
    fs::write(&path, [clean.as_slice(), b"DMMSLTR1"].concat())?;
    reject(&path)?;
    assert!(!stamp.exists());
    for name in ["line\nbreak.zs", "a\tb.zs"] {
        fs::write(&path, image(&[0], [("", 1, 1, 0), (name, 32, 1, 1)]))?;
        reject(&path)?;
        assert!(!stamp.exists());
    }
    Ok(())
}
