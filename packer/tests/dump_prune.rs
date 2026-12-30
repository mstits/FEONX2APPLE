//! Retire stale extracted images without disturbing files outside the build.
use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
    process::Command,
};

fn prune(folder: &Path, keep: &[&str], success: bool) -> Result<()> {
    let result = Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .arg("dump-prune")
        .arg(folder)
        .args(keep)
        .output()?;
    ensure!(
        result.status.code() == Some(i32::from(!success)) && (success || !result.stderr.is_empty()),
        "pruning {} with {keep:?} gave {result:?}",
        folder.display()
    );
    Ok(())
}

// Minimal DMROMFS1 image with a single empty root directory.
fn image() -> Vec<u8> {
    let mut data = b"DMROMFS1".to_vec();
    for word in [32u64, 24, 1, 1, 0, 0] {
        data.extend(word.to_le_bytes());
    }
    data
}

#[test]
fn keeps_only_wanted_image_families_in_both_output_folders() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let bytes = image();
    for n in 0..256usize {
        let (folder, ids) = if n & 1 == 0 {
            ("romfs_programs", ["0", "1", "17", "4095"])
        } else {
            ("aoc", ["1", "2", "17", "2000"])
        };
        let root = tmp.path().join(folder);
        fs::create_dir_all(&root)?;
        let mut wanted = Vec::new();
        let mut retained = Vec::new();
        for (i, id) in ids.into_iter().enumerate() {
            let keep = n & (2 << i) != 0;
            if keep {
                wanted.push(id);
            }
            for (suffix, data, present) in [
                ("", bytes.as_slice(), true),
                (".inputs.json", b"{}", n & (32 << (i % 3)) != 0),
                (".formats", b"0 0\n", n & (32 << ((i + 1) % 3)) != 0),
            ] {
                if !present {
                    continue;
                }
                let path = root.join(format!("{id}.img{suffix}"));
                fs::write(&path, data)?;
                if keep {
                    let inode = fs::metadata(&path)?.ino();
                    retained.push((path, data, inode));
                }
            }
        }
        prune(&root, &wanted, true)?;
        if wanted.is_empty() {
            assert!(!root.exists());
        } else {
            assert_eq!(fs::read_dir(&root)?.count(), retained.len(), "trial {n}");
            for (path, data, inode) in retained {
                assert_eq!(fs::metadata(&path)?.ino(), inode);
                assert_eq!(fs::read(path)?, data);
            }
            fs::remove_dir_all(root)?;
        }
    }
    Ok(())
}

#[test]
fn removes_orphan_sidecars_and_preserves_unrelated_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("romfs_programs");
    fs::create_dir_all(root.join("other"))?;
    let keep = [
        "notes",
        "cover.img",
        "03.img",
        "4096.img.inputs.json",
        "other/6.img",
        "4.img.part",
        "5.img.formats.bak",
    ];
    for name in keep {
        fs::write(root.join(name), b"keep")?;
    }
    fs::write(root.join("1.img.inputs.json"), b"{}")?;
    fs::write(root.join("2.img.formats"), b"0 0\n")?;
    fs::write(root.join("3.img"), image())?;
    fs::write(
        root.join("3.img.inputs.json"),
        br#"{"source":"hash","image":[1,56,3,4]}"#,
    )?;
    fs::write(root.join("3.img.formats"), b"[1,56,3,4]\n")?;
    prune(&root, &[], true)?;
    assert_eq!(fs::read_dir(&root)?.count(), keep.len());
    for name in keep {
        assert_eq!(fs::read(root.join(name))?, b"keep");
    }
    Ok(())
}

#[test]
fn handles_empty_and_missing_folders_and_legacy_addon_caches() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for folder in ["romfs_programs", "aoc"] {
        let path = tmp.path().join(folder);
        prune(&path, &[], true)?;
        assert!(!path.exists());
        fs::create_dir(&path)?;
        prune(&path, &[], true)?;
        assert!(!path.exists());
    }
    // Older builds can leave a numbered image and an empty JSON cache object.
    let aoc = tmp.path().join("aoc");
    fs::create_dir(&aoc)?;
    fs::write(aoc.join("7.img"), b"old")?;
    fs::write(aoc.join("7.img.inputs.json"), b"{}")?;
    prune(&aoc, &[], true)?;
    assert!(!aoc.exists());
    Ok(())
}

#[test]
fn validates_all_entries_before_removing_anything() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("aoc");
    fs::create_dir(&root)?;
    let stale = root.join("1.img");
    fs::write(&stale, image())?;
    let outside = tmp.path().join("safe");
    fs::write(&outside, b"keep")?;
    for name in ["9.img", "9.img.inputs.json", "9.img.formats"] {
        let item = root.join(name);
        symlink(&outside, &item)?;
        prune(&root, &[], false)?;
        assert!(item.is_symlink());
        fs::remove_file(&item)?;
        fs::hard_link(&outside, &item)?;
        prune(&root, &[], false)?;
        assert_eq!(item.metadata()?.ino(), outside.metadata()?.ino());
        fs::remove_file(&item)?;
        fs::create_dir(&item)?;
        fs::write(item.join("note"), b"keep")?;
        prune(&root, &[], false)?;
        assert_eq!(fs::read(item.join("note"))?, b"keep");
        fs::remove_dir_all(item)?;
        assert_eq!(fs::read(&stale)?, image());
        assert_eq!(fs::read(&outside)?, b"keep");
    }
    let unknown = root.join("11.img");
    fs::write(&unknown, b"personal image")?;
    prune(&root, &[], false)?;
    // A matching filename alone cannot establish that the image is generated.
    let stamp = root.join("11.img.inputs.json");
    fs::write(&stamp, b"personal notes")?;
    prune(&root, &[], false)?;
    assert_eq!(fs::read(&unknown)?, b"personal image");
    fs::remove_file(unknown)?;
    prune(&root, &[], false)?;
    assert_eq!(fs::read(&stamp)?, b"personal notes");
    fs::remove_file(stamp)?;
    let formats = root.join("11.img.formats");
    fs::write(&formats, b"notes")?;
    prune(&root, &[], false)?;
    assert_eq!(fs::read(formats)?, b"notes");
    assert_eq!(fs::read(stale)?, image());
    Ok(())
}

#[test]
fn refuses_wrong_targets_invalid_ids_and_active_builds() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let dir = root.join("actual/aoc");
    fs::create_dir_all(&dir)?;
    let file = dir.join("7.img");
    fs::write(&file, image())?;
    symlink(&dir, root.join("aoc"))?;
    symlink(root.join("actual"), root.join("link"))?;
    fs::write(root.join("regular"), b"file")?;
    for path in [
        "aoc",
        "link/aoc",
        "regular/aoc",
        "actual",
        "actual/../actual/aoc",
    ] {
        prune(&root.join(path), &[], false)?;
    }
    for args in [
        &["0"][..],
        &["2001"],
        &["02"],
        &["-1"],
        &["1", "1"],
        &["../7"],
    ] {
        prune(&dir, args, false)?;
    }
    let programs = root.join("romfs_programs");
    fs::create_dir(&programs)?;
    prune(&programs, &["4096"], false)?;
    let lock = fs::File::open(&dir)?;
    lock.try_lock()?;
    prune(&dir, &[], false)?;
    assert_eq!(fs::read(&file)?, image());
    drop(lock);
    prune(&dir, &[], true)?;
    assert!(!file.exists());
    Ok(())
}
