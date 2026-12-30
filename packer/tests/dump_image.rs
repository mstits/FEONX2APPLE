//! Synthetic folder images, including the on-disk index and reuse contract.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{
        fs::{MetadataExt, symlink},
        net::UnixListener,
    },
    path::Path,
    process::{Command, Output},
};

const IMAGE: &str = "build dir/RomFS.img";
const STAMP: &str = "build dir/RomFS.img.inputs.json";

fn run(dir: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(dir)
        .args(args)
        .output()?)
}

fn success(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = run(dir, args)?;
    ensure!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out.stdout)
}

fn reject(dir: &Path, args: &[&str]) -> Result<()> {
    let out = run(dir, args)?;
    ensure!(
        out.status.code() == Some(1) && out.stdout.is_empty() && !out.stderr.is_empty(),
        "{args:?}: {out:?}"
    );
    Ok(())
}

fn pack(dir: &Path, layered: bool, entries: usize, reused: bool) -> Result<Vec<u8>> {
    let mut args = vec!["dump-image", "own", IMAGE];
    if layered {
        args.push("under");
    }
    let report: Value = serde_json::from_slice(&success(dir, &args)?)?;
    assert_eq!(report, json!({"entries":entries,"reused":reused}));
    Ok(fs::read(dir.join(IMAGE))?)
}

enum Entry<'a> {
    Dir(u64, u64),
    File(&'a [u8]),
}
use Entry::*;

// Expected rows are supplied in breadth-first order, independently of the
// folder traversal. Check the exact payload offsets, flags and name pool.
fn check(dir: &Path, layered: bool, entries: &[(&str, Entry<'_>)]) -> Result<()> {
    let raw = pack(dir, layered, entries.len(), false)?;
    let mut data = Vec::new();
    let mut index = Vec::new();
    let mut names = Vec::new();
    for &(name, ref entry) in entries {
        let (a, b, kind) = match *entry {
            Dir(first, count) => (first, count, 0),
            File(bytes) => {
                let start = 32 + data.len() as u64;
                data.extend_from_slice(bytes);
                (start, bytes.len() as u64, 1)
            }
        };
        index.extend(a.to_le_bytes());
        index.extend(b.to_le_bytes());
        index.extend((names.len() as u32).to_le_bytes());
        index.extend((name.len() as u16).to_le_bytes());
        index.extend([kind, 0]);
        names.extend_from_slice(name.as_bytes());
    }
    let mut args = vec!["dump-size", "own"];
    if layered {
        args.push("under");
    }
    assert_eq!(success(dir, &args)?, format!("{}\n", data.len()).as_bytes());
    assert_eq!(&raw[..8], b"DMROMFS1");
    assert_eq!(raw[8..16], (32 + data.len() as u64).to_le_bytes());
    assert_eq!(
        raw[16..24],
        ((index.len() + names.len()) as u64).to_le_bytes()
    );
    assert_eq!(raw[24..32], (entries.len() as u64).to_le_bytes());
    assert_eq!(raw[32..], [data, index, names].concat());
    Ok(())
}

#[test]
fn flat_and_layered_images_match_the_guest_layout() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    for path in ["own/sub", "own/z", "under/a", "under/sub", "under/._skip"] {
        fs::create_dir_all(dir.join(path))?;
    }
    // A file replaces a directory at a, a directory replaces a file at z,
    // and two directories are merged at sub. Only layered mode drops ._*.
    for path in [
        "own/.listing",
        "own/sub/.listing",
        "under/a/gone",
        "under/._skip/unused",
        "under/._unused",
        "under/sub/leaf",
        "under/z",
    ] {
        fs::write(dir.join(path), b"ignored")?;
    }
    fs::write(dir.join("own/._flat"), b"F")?;
    fs::write(dir.join("own/sub/leaf"), b"own")?;
    fs::write(dir.join("under/extra"), b"base")?;
    fs::write(dir.join("under/sub/second"), [0, 255])?;
    for n in 0..=255u8 {
        let bytes = vec![n; usize::from(n)];
        fs::write(dir.join("own/a"), &bytes)?;
        if n & 1 == 0 {
            check(
                dir,
                false,
                &[
                    ("", Dir(1, 4)),
                    ("._flat", File(b"F")),
                    ("a", File(&bytes)),
                    ("sub", Dir(5, 1)),
                    ("z", Dir(6, 0)),
                    ("leaf", File(b"own")),
                ],
            )?;
        } else {
            check(
                dir,
                true,
                &[
                    ("", Dir(1, 4)),
                    ("a", File(&bytes)),
                    ("extra", File(b"base")),
                    ("sub", Dir(5, 2)),
                    ("z", Dir(7, 0)),
                    ("leaf", File(b"own")),
                    ("second", File(&[0, 255])),
                ],
            )?;
        }
    }
    Ok(())
}

#[test]
fn reuses_unchanged_images_and_invalidates_both_layers_and_outputs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let image = dir.join(IMAGE);
    let stamp = dir.join(STAMP);
    fs::create_dir(dir.join("own"))?;
    fs::create_dir(dir.join("under"))?;
    check(dir, false, &[("", Dir(1, 0))])?;
    fs::write(dir.join("own/a"), b"A")?;
    fs::write(dir.join("under/b"), b"B")?;
    let original = pack(dir, true, 3, false)?;
    let before = fs::metadata(&image)?;
    let saved = fs::read(&stamp)?;
    let cache: Value = serde_json::from_slice(&saved)?;
    assert!(cache["source"].is_string());
    assert_eq!(cache["image"][0], before.ino());
    assert_eq!(cache["image"][1], before.len());
    assert_eq!(pack(dir, true, 3, true)?, original);
    assert_eq!(fs::metadata(&image)?.ino(), before.ino());
    assert_eq!(fs::read(&stamp)?, saved);

    fs::write(dir.join("under/b"), b"C")?;
    assert_eq!(&pack(dir, true, 3, false)?[32..34], b"AC");
    fs::write(dir.join("own/a"), b"D")?;
    let packed = pack(dir, true, 3, false)?;
    assert_eq!(&packed[32..34], b"DC");
    let mut damaged = packed.clone();
    damaged[32] ^= 1;
    fs::write(&image, damaged)?;
    assert_eq!(pack(dir, true, 3, false)?, packed);
    fs::write(&stamp, b"{")?;
    assert_eq!(pack(dir, true, 3, false)?, packed);
    fs::remove_file(&stamp)?;
    assert_eq!(pack(dir, true, 3, false)?, packed);
    fs::remove_file(dir.join("own/a"))?;
    assert_eq!(pack(dir, true, 2, false)?[32], b'C');
    Ok(())
}

#[test]
fn restores_case_aliases_and_rejects_ambiguous_or_invalid_guest_names() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::create_dir_all(dir.join("own/.listing"))?;
    fs::write(dir.join("own/file"), b"lower")?;
    let alias = dir.join("own/.dm-case-1");
    fs::write(&alias, b"upper")?;
    for name in ["File", "file", "../bad"] {
        ensure!(
            Command::new("/usr/bin/xattr")
                .args(["-w", "org.d2rmobile.guest-name", name])
                .arg(&alias)
                .status()?
                .success(),
            "Could not set the fixture's guest name"
        );
        if name == "File" {
            check(
                dir,
                false,
                &[
                    ("", Dir(1, 3)),
                    (".listing", Dir(4, 0)),
                    ("File", File(b"upper")),
                    ("file", File(b"lower")),
                ],
            )?;
        } else {
            reject(dir, &["dump-image", "own", IMAGE])?;
            reject(dir, &["dump-size", "own"])?;
        }
    }
    Ok(())
}

#[test]
fn rejects_links_and_sockets_before_replacing_a_previous_image() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::create_dir(dir.join("own"))?;
    fs::create_dir(dir.join("under"))?;
    fs::write(dir.join("outside"), b"private")?;
    let image = pack(dir, true, 1, false)?;
    let stamp = fs::read(dir.join(STAMP))?;
    for path in ["own/link", "under/link"] {
        let path = dir.join(path);
        symlink(dir.join("outside"), &path)?;
        reject(dir, &["dump-image", "own", IMAGE, "under"])?;
        reject(dir, &["dump-size", "own", "under"])?;
        fs::remove_file(&path)?;
        let _listener = UnixListener::bind(&path)?;
        reject(dir, &["dump-image", "own", IMAGE, "under"])?;
        reject(dir, &["dump-size", "own", "under"])?;
        fs::remove_file(path)?;
    }
    assert_eq!(fs::read(dir.join(IMAGE))?, image);
    assert_eq!(fs::read(dir.join(STAMP))?, stamp);
    Ok(())
}

#[test]
fn interrupted_image_recovers_without_removing_existing_progress() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::create_dir(dir.join("own"))?;
    fs::write(dir.join("own/a"), b"last build")?;
    let original = pack(dir, false, 2, false)?;
    let part = dir.join("build dir/RomFS.img.part");
    assert!(!part.exists());
    // A stop can happen just after exposing the complete header, during
    // the copy, or after it finishes but before publication.
    for end in [32, 35, original.len()] {
        fs::write(&part, &original[..end])?;
        let before = fs::metadata(&part)?;
        fs::write(dir.join("own/a"), [end as u8; 31])?;
        let image = pack(dir, false, 2, false)?;
        assert_eq!(&image[32..63], &[end as u8; 31]);
        assert_eq!(pack(dir, false, 2, true)?, image);
        assert_eq!(fs::metadata(&part)?.ino(), before.ino());
        assert_eq!(fs::read(&part)?, &original[..end]);
        assert_eq!(dir.join("build dir").read_dir()?.count(), 3);
    }
    Ok(())
}

#[test]
fn malformed_progress_header_is_left_untouched() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::create_dir(dir.join("own"))?;
    fs::create_dir(dir.join("build dir"))?;
    let part = dir.join("build dir/RomFS.img.part");
    for data in [
        b"DMROMFS1".to_vec(),
        [b"DMROMFS1".as_slice(), &[0xff; 24]].concat(),
        vec![0; 32],
    ] {
        fs::write(&part, &data)?;
        reject(dir, &["dump-image", "own", IMAGE])?;
        assert_eq!(fs::read(&part)?, data);
        assert_eq!(dir.join("build dir").read_dir()?.count(), 1);
    }
    Ok(())
}

#[test]
fn refuses_overlapping_images_and_unsafe_output_paths() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    for root in ["own", "under", "build dir"] {
        fs::create_dir(dir.join(root))?;
    }
    for path in ["own/index.img", "under/deep/index.img"] {
        reject(dir, &["dump-image", "own", path, "under"])?;
        assert!(!dir.join(path).exists());
    }
    let keep = dir.join("keep");
    fs::write(&keep, b"private")?;
    symlink(dir.join("build dir"), dir.join("alias"))?;
    reject(dir, &["dump-image", "own", "alias/RomFS.img"])?;
    assert!(!dir.join(IMAGE).exists());
    for name in [IMAGE, STAMP, "build dir/RomFS.img.part"] {
        let path = dir.join(name);
        symlink(&keep, &path)?;
        reject(dir, &["dump-image", "own", IMAGE])?;
        assert!(path.is_symlink());
        fs::remove_file(&path)?;
        fs::hard_link(&keep, &path)?;
        reject(dir, &["dump-image", "own", IMAGE])?;
        assert_eq!(fs::metadata(&path)?.ino(), fs::metadata(&keep)?.ino());
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        reject(dir, &["dump-image", "own", IMAGE])?;
        fs::remove_dir(path)?;
    }
    fs::write(dir.join(IMAGE), b"unrelated")?;
    reject(dir, &["dump-image", "own", IMAGE])?;
    assert_eq!(fs::read(dir.join(IMAGE))?, b"unrelated");
    assert_eq!(fs::read(keep)?, b"private");
    Ok(())
}
