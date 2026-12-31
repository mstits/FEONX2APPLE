//! Run the real CLI on synthetic byte-addressed NUP v1 files. The fixture
//! writer and RomFS reader are independent of the production parser.
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs::{self, File},
    os::unix::fs::{FileExt, MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const ROM: &str = "nup-romfs";
const EXE: &str = "nup-exefs";
const IMAGE: &str = "build/romfs.img";
const STAMP: &str = "build/romfs.img.inputs.json";
const MODULES: &str = "build/ExeFS";

fn set32(b: &mut [u8], pos: usize, n: usize) {
    b[pos..pos + 4].copy_from_slice(&(n as u32).to_le_bytes());
}
fn set64(b: &mut [u8], pos: usize, n: usize) {
    b[pos..pos + 8].copy_from_slice(&(n as u64).to_le_bytes());
}
fn size(b: &[u8], pos: usize) -> usize {
    u64::from_le_bytes(b[pos..pos + 8].try_into().unwrap()) as usize
}

#[derive(Clone)]
struct Layer {
    path: PathBuf,
    digest: String,
    index: u32,
    partial: bool,
    blob: usize,
}

// Short fixture paths use exefs/ and romfs/ relative to program/0. A trailing
// table omits the explicit RomFS pointer to exercise lookup via its ExeFS.
fn fixture(root: &Path, file: &str, entries: &[(&[u8], &[u8])], trailing: bool) -> Result<Layer> {
    let mut dirs: Vec<(usize, &[u8])> = vec![
        (usize::MAX, b""),
        (0, b"program"),
        (1, b"0"),
        (2, b"exefs"),
        (2, b"romfs"),
    ];
    let mut files = vec![];
    for &(path, bytes) in entries {
        let mut names = path.split(|&x| x == b'/');
        let leaf = names.next_back().unwrap();
        let mut parent = if path.contains(&b'/') { 2 } else { 0 };
        for part in names {
            parent = dirs
                .iter()
                .position(|d| *d == (parent, part))
                .unwrap_or_else(|| {
                    dirs.push((parent, part));
                    dirs.len() - 1
                });
        }
        files.push((parent, leaf, bytes));
    }
    let labels: Vec<_> = dirs
        .iter()
        .copied()
        .chain(files.iter().map(|&(p, n, _)| (p, n)))
        .collect();
    let dir_start = 48 + 64;
    let file_start = dir_start + 24 * dirs.len();
    let slot_start = file_start + 80 * files.len();
    let strings = slot_start + 4 * (labels.len() - 1);
    let mut toc = vec![0; strings];
    toc[..4].copy_from_slice(b"TOC\x01");
    set32(&mut toc, 4, 1);
    set64(&mut toc, 8, dirs.len());
    set64(&mut toc, 16, files.len());
    set64(&mut toc, 24, strings);
    set32(&mut toc, 48 + 12, 3);
    set32(
        &mut toc,
        48 + 16,
        if trailing { u32::MAX as usize } else { 4 },
    );
    let mut slot = 0;
    for (i, &(_, name)) in labels.iter().enumerate() {
        let start = if i < dirs.len() {
            let at = dir_start + i * 24;
            let first = slot;
            for (id, &(parent, _)) in labels.iter().enumerate() {
                if parent == i {
                    set32(&mut toc, slot_start + 4 * slot, id);
                    slot += 1;
                }
            }
            set32(&mut toc, at + 8, first);
            set32(&mut toc, at + 12, slot - first);
            at
        } else {
            file_start + 80 * (i - dirs.len())
        };
        let offset = toc.len() - strings;
        set32(&mut toc, start, offset);
        set32(&mut toc, start + 4, name.len());
        toc.extend(name);
    }
    let names = toc.len() - strings;
    set64(&mut toc, 32, names);
    let blob = if trailing {
        128
    } else {
        (128 + toc.len()).next_multiple_of(16)
    };
    let mut nup = vec![0; blob];
    for (i, &(_, _, data)) in files.iter().enumerate() {
        let row = &mut toc[file_start + i * 80..][..80];
        row[32..64].copy_from_slice(&Sha256::digest(data));
        if !data.is_empty() {
            nup.resize(nup.len().next_multiple_of(16), 0);
            set64(row, 8, data.len());
            set64(row, 16, nup.len());
            set64(row, 24, data.len());
            nup.extend(data);
        }
    }
    let at = if trailing {
        let pos = nup.len();
        nup.extend(&toc);
        pos
    } else {
        nup[128..128 + toc.len()].copy_from_slice(&toc);
        128
    };
    let length = nup.len();
    nup[..4].copy_from_slice(b"NUP\x01");
    nup[4] = 128;
    nup[6] = 1;
    set64(&mut nup, 8, at);
    set64(&mut nup, 16, toc.len());
    let digest = Sha256::digest(&toc);
    nup[24..56].copy_from_slice(&digest);
    set64(&mut nup, 56, blob);
    set64(&mut nup, 64, length);
    set32(&mut nup, 72, 1);
    let path = root.join(file);
    fs::write(&path, nup)?;
    let mut hex = String::new();
    for b in digest {
        write!(hex, "{b:02x}")?;
    }
    Ok(Layer {
        path,
        digest: hex,
        index: 0,
        partial: false,
        blob,
    })
}

fn run(root: &Path, mode: &str, layers: &[&Layer], status: &str) -> Result<()> {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_feo-pack"));
    cli.current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .arg(mode)
        .arg(if mode == ROM { IMAGE } else { MODULES });
    for layer in layers {
        cli.arg(&layer.path)
            .arg(layer.index.to_string())
            .arg(if layer.partial { "1" } else { "0" })
            .arg(&layer.digest);
    }
    let out = cli.output()?;
    let msg = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8(out.stdout)?;
    if status == "error" {
        ensure!(
            out.status.code() == Some(1) && !msg.is_empty() && stdout.is_empty(),
            "Expected rejection for {mode}, got {} {stdout} {msg}",
            out.status
        );
    } else {
        ensure!(
            out.status.success() && stdout.trim() == status,
            "{mode} expected {status}, got {} {stdout} {msg}",
            out.status
        );
    }
    Ok(())
}

// Inspect every entry, not just strings that happen to occur in the image.
// Check all files and the breadth-first, ordered child spans including empty dirs.
fn image(bytes: &[u8]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    assert_eq!(&bytes[..8], b"DMROMFS1");
    let (offset, length, count) = (size(bytes, 8), size(bytes, 16), size(bytes, 24));
    assert_eq!(offset + length, bytes.len());
    let (rows, pool) = bytes[offset..].split_at(24 * count);
    let mut paths = vec![Vec::<u8>::new()];
    let mut out = BTreeMap::new();
    let mut next = 32;
    for (i, row) in rows.as_chunks::<24>().0.iter().enumerate() {
        let (a, b) = (size(row, 0), size(row, 8));
        assert_eq!(row[23], 0);
        if row[22] == 0 {
            assert_eq!(a, paths.len());
            let mut previous = &[][..];
            for j in a..a + b {
                let child = &rows[j * 24..];
                let start = u32::from_le_bytes(child[16..20].try_into().unwrap()) as usize;
                let length = u16::from_le_bytes(child[20..22].try_into().unwrap()) as usize;
                let name = &pool[start..start + length];
                assert!(name > previous);
                previous = name;
                let mut path = paths[i].clone();
                if i != 0 {
                    path.push(b'/');
                }
                path.extend(name);
                paths.push(path);
            }
        } else {
            assert_eq!(row[22], 1);
            assert_eq!(a, next);
            next += b;
            assert!(
                out.insert(paths[i].clone(), bytes[a..next].to_vec())
                    .is_none()
            );
        }
    }
    assert_eq!(paths.len(), count);
    assert_eq!(next, offset);
    out
}

#[test]
fn raw_round_trips() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for i in 0..200usize {
        let bytes: Vec<_> = (0..i * 13).map(|k| (k * 17 + i) as u8).collect();
        let key = format!("romfs/dir/leaf-{i}");
        let layer = fixture(
            root,
            "raw sample.nup",
            &[
                (key.as_bytes(), &bytes),
                (b"romfs/.listing", b"ignored"),
                (b"exefs/main", &bytes),
                (b"exefs/main.npdm", b"metadata"),
                (b"exefs/.hidden", b"ignored"),
                (b"exefs/nested/ignored", b"ignored"),
            ],
            i % 2 == 1,
        )?;
        run(root, ROM, &[&layer], "packed")?;
        let expected = BTreeMap::from([(key.as_bytes()[6..].to_vec(), bytes.clone())]);
        assert_eq!(image(&fs::read(root.join(IMAGE))?), expected);
        run(root, EXE, &[&layer], "packed")?;
        let dir = root.join(MODULES);
        assert_eq!(fs::read(dir.join("main"))?, bytes);
        assert_eq!(fs::read(dir.join("main.npdm"))?, b"metadata");
        assert_eq!(fs::read_dir(dir)?.count(), 2);
    }
    Ok(())
}

#[test]
fn layers_reuse_and_recovery() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let base = fixture(
        root,
        "base.nup",
        &[
            (b"romfs/prune/last", b"x"),
            (b"romfs/folder/delete", b"gone"),
            (b"romfs/remove", b"remove"),
            (b"romfs/folder/keep", b"kept"),
            (b"romfs/edit", b"old"),
            (b"romfs/\xff", b"raw name"),
            (b"romfs/replace", b"now a directory"),
            (b"romfs/was_dir/child", b"gone"),
        ],
        false,
    )?;
    let mut patch = fixture(
        root,
        "update.nup",
        &[
            (
                b"REMOVED-FILES.txt",
                b"\xef\xbb\xbf /prune/last \r\nfolder\\delete\n./remove\rnot-present\n",
            ),
            (b"romfs/edit", b"new"),
            (b"romfs/replace/new", b"nested"),
            (b"romfs/was_dir", b"leaf"),
        ],
        true,
    )?;
    patch.partial = true;
    let layers = [&base, &patch];
    let path = root.join(IMAGE);
    let stamp = root.join(STAMP);
    run(root, ROM, &[&base], "packed")?;
    run(root, ROM, &layers, "packed")?;
    let expected = fs::read(&path)?;
    let inode = fs::metadata(&path)?.ino();
    assert_eq!(size(&expected, 24), 8); // root, folder, replace and five leaves
    assert_eq!(
        image(&expected),
        BTreeMap::from([
            (b"folder/keep".to_vec(), b"kept".to_vec()),
            (b"edit".to_vec(), b"new".to_vec()),
            (b"\xff".to_vec(), b"raw name".to_vec()),
            (b"replace/new".to_vec(), b"nested".to_vec()),
            (b"was_dir".to_vec(), b"leaf".to_vec())
        ])
    );
    run(root, ROM, &layers, "kept")?;
    fs::remove_file(&stamp)?;
    run(root, ROM, &layers, "verified")?;
    fs::write(&stamp, b"truncated")?;
    run(root, ROM, &layers, "verified")?;
    run(root, ROM, &layers, "kept")?;
    assert_eq!(fs::metadata(&path)?.ino(), inode);
    for pos in [32, expected.len() - 1] {
        File::options()
            .write(true)
            .open(&path)?
            .write_all_at(&[expected[pos] ^ 0x80], pos as u64)?;
        run(root, ROM, &layers, "packed")?;
        assert_eq!(fs::read(&path)?, expected);
    }
    Ok(())
}

fn source(root: &Path) -> Result<Layer> {
    fixture(
        root,
        "initial.nup",
        &[
            (b"exefs/main", b"original"),
            (b"exefs/main.npdm", b"metadata"),
            (b"romfs/base", b"original"),
        ],
        false,
    )
}

#[test]
fn exefs_reuse_and_atomic_replacement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let base = source(root)?;
    let dir = root.join(MODULES);
    let main = dir.join("main");
    run(root, EXE, &[&base], "packed")?;
    let old = fs::metadata(&main)?.ino();
    run(root, EXE, &[&base], "kept")?;
    assert_eq!(fs::metadata(&main)?.ino(), old);
    fs::write(&main, b"tampered")?;
    run(root, EXE, &[&base], "packed")?;
    assert_eq!(fs::read(&main)?, b"original");
    fs::remove_file(dir.join("main.npdm"))?;
    run(root, EXE, &[&base], "packed")?;
    assert_eq!(fs::read(dir.join("main.npdm"))?, b"metadata");
    let update = fixture(
        root,
        "new.nup",
        &[
            (b"exefs/main", b"changed"),
            (b"exefs/main.npdm", b"metadata"),
            (b"exefs/sdk", b"sdk"),
        ],
        true,
    )?;
    run(root, EXE, &[&update], "packed")?;
    assert_eq!(fs::read(&main)?, b"changed");
    assert_eq!(fs::read(dir.join("sdk"))?, b"sdk");
    run(root, EXE, &[&base], "packed")?;
    assert!(!dir.join("sdk").exists());
    assert_eq!(fs::read(&main)?, b"original");
    Ok(())
}

#[test]
fn rejected_builds_preserve_outputs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let good = source(root)?;
    run(root, ROM, &[&good], "packed")?;
    run(root, EXE, &[&good], "packed")?;
    let before = fs::read(root.join(IMAGE))?;
    let stamp = fs::read(root.join(STAMP))?;
    let modules = root.join(MODULES);
    let inode = fs::metadata(&modules)?.ino();
    let bad_index = Layer {
        index: 1,
        ..good.clone()
    };
    let stale = Layer {
        digest: "0".repeat(64),
        ..good.clone()
    };
    let linked = Layer {
        path: root.join("input-link.nup"),
        ..good.clone()
    };
    symlink(&good.path, &linked.path)?;
    let trunc = Layer {
        path: root.join("short.nup"),
        ..good.clone()
    };
    fs::write(&trunc.path, b"NUP\x01")?;
    let unsafe_name = fixture(
        root,
        "traversal.nup",
        &[(b"exefs/../outside", b"bad")],
        false,
    )?;
    for (mode, folder) in [(ROM, "romfs/main"), (EXE, "exefs/main")] {
        // The inventory and selected digest are valid. Fail in the payload
        // decoder after staging starts, before the atomic output exchange.
        let bad = fixture(
            root,
            "corrupt.nup",
            &[(folder.as_bytes(), b"new data")],
            true,
        )?;
        File::options()
            .write(true)
            .open(&bad.path)?
            .write_all_at(b"X", bad.blob as u64)?;
        for rejected in [&bad_index, &stale, &linked, &trunc, &unsafe_name, &bad] {
            run(root, mode, &[rejected], "error")?;
        }
        let held = File::open(root.join("build"))?;
        held.try_lock()?;
        run(root, mode, &[&good], "error")?;
    }
    let duplicate = fixture(
        root,
        "duplicate.nup",
        &[(b"exefs/main", b"a"), (b"exefs/main", b"b")],
        false,
    )?;
    run(root, EXE, &[&duplicate], "error")?;
    run(root, EXE, &[&good, &good], "error")?;
    assert!(!root.join("build/outside").exists());
    assert_eq!(fs::read(root.join(IMAGE))?, before);
    assert_eq!(fs::read(root.join(STAMP))?, stamp);
    assert_eq!(fs::metadata(&modules)?.ino(), inode);
    assert_eq!(fs::read(modules.join("main"))?, b"original");
    assert_eq!(fs::read(modules.join("main.npdm"))?, b"metadata");
    run(root, ROM, &[&good], "kept")?;
    run(root, EXE, &[&good], "kept")?;
    Ok(())
}

#[test]
fn outputs_do_not_follow_links_or_replace_unrelated_data() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let good = source(root)?;
    let build = root.join("build");
    let other = root.join("unrelated");
    fs::create_dir(&other)?;
    symlink(&other, &build)?;
    for mode in [ROM, EXE] {
        run(root, mode, &[&good], "error")?;
    }
    assert_eq!(fs::read_dir(&other)?.count(), 0);
    fs::remove_file(&build)?;
    fs::create_dir(&build)?;
    let target = other.join("keep");
    fs::write(&target, b"important")?;
    for (mode, name) in [(ROM, IMAGE), (ROM, STAMP), (EXE, MODULES)] {
        let link = root.join(name);
        if link.exists() {
            fs::remove_file(&link)?;
        }
        for dest in [&target, &other.join("missing")] {
            symlink(dest, &link)?;
            run(root, mode, &[&good], "error")?;
            assert_eq!(fs::read_link(&link)?, *dest);
            assert_eq!(fs::read(&target)?, b"important");
            assert!(!other.join("missing").exists());
            fs::remove_file(&link)?;
        }
    }
    fs::write(root.join(IMAGE), b"unrelated data")?;
    run(root, ROM, &[&good], "error")?;
    assert_eq!(fs::read(root.join(IMAGE))?, b"unrelated data");
    let modules = root.join(MODULES);
    fs::create_dir(&modules)?;
    fs::write(modules.join("other"), b"unrelated")?;
    run(root, EXE, &[&good], "error")?;
    assert_eq!(fs::read(modules.join("other"))?, b"unrelated");
    fs::remove_file(modules.join("other"))?;
    symlink(&target, modules.join("main"))?;
    run(root, EXE, &[&good], "error")?;
    assert!(modules.join("main").is_symlink());
    assert_eq!(fs::read(&target)?, b"important");
    Ok(())
}

fn probe(root: &Path, mode: &str, layers: &[(&Layer, &str)]) -> Result<std::process::Output> {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_feo-pack"));
    cli.current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .arg(mode)
        .arg(root);
    for (layer, scope) in layers {
        cli.arg(&layer.path)
            .arg(layer.index.to_string())
            .arg(if layer.partial { "1" } else { "0" })
            .arg(&layer.digest)
            .arg(scope);
    }
    Ok(cli.output()?)
}
#[test]
fn survey_and_disk_estimates() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let base = fixture(
        root,
        "base.nup",
        &[(b"romfs/a", b"keep"), (b"romfs/x/hidden", b"pruned")],
        false,
    )?;
    let other = fixture(
        root,
        "second.nup",
        &[(b"romfs/a", b"conflict"), (b"romfs/z", b"Z")],
        true,
    )?;
    for i in 0..200usize {
        let run = tempfile::tempdir_in(root)?;
        let out = run.path();
        let bytes = vec![i as u8; i];
        let mut patch = fixture(
            root,
            "patch.nup",
            &[
                (b"REMOVED-FILES.txt", b"x/hidden\n"),
                (b"romfs/dir/m.NRO", &bytes),
            ],
            i % 2 == 1,
        )?;
        patch.partial = true;
        let layers = [(&base, "-"), (&patch, "-"), (&other, "2")];
        let estimate = probe(out, "nup-size", &layers)?;
        assert!(estimate.status.success(), "{estimate:?}");
        assert_eq!(String::from_utf8(estimate.stdout)?, format!("{}\n", 13 + i));
        assert_eq!(fs::read_dir(out)?.count(), 0);
        let survey = probe(out, "nup-survey", &layers)?;
        assert!(survey.status.success(), "{survey:?}");
        assert_eq!(survey.stdout, b"3\n");
        let prefix = format!("{i:02x}").repeat(i.min(32));
        assert_eq!(
            fs::read_to_string(out.join("romfs_manifest.tsv"))?,
            format!(
                "# path\tbytes\tfirst 32 bytes (hex)\n/a\t4\t6b656570\n/dir/m.NRO\t{i}\t{prefix}\n/z\t1\t5a\tprogram:2\n"
            )
        );
        assert_eq!(fs::read(out.join("romfs_nro/dir/m.NRO"))?, bytes);
        assert_eq!(fs::read_dir(out)?.count(), 2);
    }
    Ok(())
}
#[test]
fn invalid_survey_leaves_no_modules() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let out = tempfile::tempdir_in(root)?;
    let module = fixture(
        root,
        "corrupt module.nup",
        &[(b"romfs/z.nro", b"data")],
        false,
    )?;
    File::options()
        .write(true)
        .open(&module.path)?
        .write_all_at(b"x", module.blob as u64)?;
    let malformed = fixture(root, "bad name.nup", &[(b"romfs/bad\trow", b"data")], true)?;
    for (layer, scope) in [
        (&module, "-"),
        (&malformed, "-"),
        (&module, "4096"),
        (&module, "1"),
    ] {
        let survey = probe(out.path(), "nup-survey", &[(layer, scope)])?;
        assert_eq!(survey.status.code(), Some(1));
        assert_eq!(fs::read_dir(out.path())?.count(), 0);
    }
    Ok(())
}

fn amend(mut layer: Layer, edit: impl FnOnce(&mut [u8])) -> Result<Layer> {
    let mut body = fs::read(&layer.path)?;
    let start = size(&body, 8);
    let end = start + size(&body, 16);
    edit(&mut body[start..end]);
    let digest = Sha256::digest(&body[start..end]);
    body[24..56].copy_from_slice(&digest);
    layer.digest.clear();
    for b in digest {
        write!(layer.digest, "{b:02x}")?;
    }
    fs::write(&layer.path, body)?;
    Ok(layer)
}

#[test]
fn duplicate_labels_are_not_overlays() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let base = source(root)?;
    run(root, ROM, &[&base], "packed")?;
    let original = fs::read(root.join(IMAGE))?;
    for n in 0..200 {
        let leaf = format!("romfs/file-{n}");
        let nested = format!("{leaf}/child");
        let entries: &[(&[u8], &[u8])] = match n % 3 {
            0 => &[(leaf.as_bytes(), b"a"), (leaf.as_bytes(), b"b")],
            1 => &[(leaf.as_bytes(), b"file"), (nested.as_bytes(), b"child")],
            _ => &[
                (b"REMOVED-FILES.txt", b"base"),
                (b"REMOVED-FILES.txt", b"other"),
            ],
        };
        let mut patch = fixture(root, "duplicate.nup", entries, n % 2 == 1)?;
        patch.partial = true;
        run(root, ROM, &[&base, &patch], "error")?;
        assert_eq!(fs::read(root.join(IMAGE))?, original);
    }
    Ok(())
}

#[test]
fn ambiguous_program_directory_rejected_in_either_order() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for n in 0..200 {
        let leaf = format!("romfs/file-{n}");
        let layer = fixture(
            root,
            "ambiguous.nup",
            &[(leaf.as_bytes(), b"data"), (b"1/unused", b"")],
            true,
        )?;
        let layer = amend(layer, |toc| {
            // Both programs reference ExeFS 3. Only program 0 has RomFS 4.
            // Place the program without data first for half the cases.
            let dirs = 48 + 64;
            let slots = dirs + 6 * 24 + 2 * 80;
            let spans = [(0, 1), (1, 2), (3, 2), (5, 0), (5, 1), (6, 1)];
            for (i, (at, count)) in spans.into_iter().enumerate() {
                set32(toc, dirs + 24 * i + 8, at);
                set32(toc, dirs + 24 * i + 12, count);
            }
            let mut children = [1, 5, 2, 3, 4, 6, 3];
            if n % 2 == 1 {
                children.swap(1, 2);
            }
            for (i, child) in children.into_iter().enumerate() {
                set32(toc, slots + 4 * i, child);
            }
        })?;
        let probe = probe(root, "nup-size", &[(&layer, "-")])?;
        assert_eq!(probe.status.code(), Some(1));
        assert!(String::from_utf8(probe.stderr)?.contains("Ambiguous program directories"));
    }
    Ok(())
}

#[test]
fn survey_checks_terminal_lz4_offset_before_first_block() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut bytes = vec![0; 40 + 4096 + 16];
    bytes[..4].copy_from_slice(b"LZ4B");
    set32(&mut bytes, 4, 12);
    set32(&mut bytes, 8, 2);
    set64(&mut bytes, 16, 40);
    set64(&mut bytes, 24, 40 + 4096);
    set64(&mut bytes, 32, 40 + 4096 + 16);
    let layer = fixture(root, "lz4.nup", &[(b"romfs/file", &bytes)], false)?;
    let layer = amend(layer, |toc| {
        let file = 48 + 64 + 5 * 24;
        set64(toc, file + 8, 4096 + 16);
        toc[file + 32..file + 64].copy_from_slice(&Sha256::digest(&bytes[40..]));
        toc[file + 64] = 2;
    })?;
    let good = tempfile::tempdir_in(root)?;
    let result = probe(good.path(), "nup-survey", &[(&layer, "-")])?;
    assert!(result.status.success(), "{result:?}");
    let file = File::options().write(true).open(&layer.path)?;
    for n in 1..=200u64 {
        let end = bytes.len() as u64 + n;
        file.write_all_at(&end.to_le_bytes(), layer.blob as u64 + 32)?;
        let result = probe(root, "nup-survey", &[(&layer, "-")])?;
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8(result.stderr)?.contains("Invalid last LZ4B offset"));
        assert!(!root.join("romfs_manifest.tsv").exists());
    }
    Ok(())
}

fn addon(root: &Path, slot: usize, bytes: &[u8]) -> Result<Layer> {
    let layer = fixture(
        root,
        &format!("extra-{slot}.nup"),
        &[(b"romfs/data", bytes)],
        false,
    )?;
    amend(layer, |toc| {
        set64(toc, 48, 0x1000 + slot);
        toc[48 + 24] = 2;
    })
}

fn run_dlc(root: &Path, groups: &[&Layer], expected: &str) -> Result<()> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_feo-pack"));
    cmd.current_dir(root)
        .env_clear()
        .env("HOME", root)
        .args(["nup-dlc", "aoc", "4096"]);
    for l in groups {
        cmd.arg(&l.path).arg(&l.digest).arg("0");
    }
    let out = cmd.output()?;
    if expected == "error" {
        assert_eq!(out.status.code(), Some(1), "{out:?}");
    } else {
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout)?.trim(), expected);
    }
    Ok(())
}

#[test]
fn addon_set_publish_and_repair() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let out = root.join("aoc");
    fs::create_dir(&out)?;
    fs::write(out.join("1.img"), b"old cache")?;
    fs::write(out.join("8.img"), b"removed")?;
    let fixed = addon(root, 1, b"base")?;
    for i in 0..200 {
        let data = format!("test {i}");
        let current = addon(root, 2, data.as_bytes())?;
        run_dlc(root, &[&fixed, &current], "packed")?;
        let id = fs::metadata(&out)?.ino();
        run_dlc(root, &[&current, &fixed], "kept")?;
        assert_eq!(id, fs::metadata(&out)?.ino());
        assert_eq!(fs::read_dir(&out)?.count(), 4);
        assert_eq!(
            image(&fs::read(out.join("1.img"))?)[b"data".as_slice()],
            b"base"
        );
        assert_eq!(
            image(&fs::read(out.join("2.img"))?)[b"data".as_slice()],
            data.as_bytes()
        );
    }
    let old = fs::read(out.join("1.img"))?;
    let id = fs::metadata(&out)?.ino();
    let other = addon(root, 3, b"lost")?;
    File::options()
        .write(true)
        .open(&other.path)?
        .write_all_at(b"!", other.blob as u64)?;
    run_dlc(root, &[&fixed, &other], "error")?;
    run_dlc(root, &[&fixed, &fixed], "error")?;
    assert_eq!(fs::metadata(&out)?.ino(), id);
    assert_eq!(fs::read(out.join("1.img"))?, old);
    let link = out.join("5.img");
    symlink(&fixed.path, &link)?;
    run_dlc(root, &[&fixed], "error")?;
    assert_eq!(fs::read_link(&link)?, fixed.path);
    fs::remove_file(link)?;
    fs::write(out.join("keep"), b"unrelated")?;
    run_dlc(root, &[&fixed], "error")?;
    assert_eq!(fs::read(out.join("keep"))?, b"unrelated");
    fs::remove_file(out.join("keep"))?;
    run_dlc(root, &[&fixed], "packed")?;
    assert_eq!(fs::read_dir(&out)?.count(), 2);
    Ok(())
}

#[test]
fn addon_cleanup_preserves_desktop_metadata() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let out = root.join("aoc");
    run_dlc(root, &[], "kept")?;
    assert!(!out.exists());
    fs::create_dir(&out)?;
    let finder = out.join(".DS_Store");
    let resource = out.join("._1.img");
    let addon = addon(root, 1, b"content")?;
    for n in 0..200 {
        let data = format!("Finder data {n}");
        fs::write(&finder, &data)?;
        fs::write(&resource, n.to_string())?;
        run_dlc(root, &[&addon], "packed")?;
        run_dlc(root, &[&addon], "kept")?;
        assert_eq!(fs::read_to_string(&finder)?, data);
        assert_eq!(fs::read_to_string(&resource)?, n.to_string());
        assert!(out.join("1.img").is_file());
        fs::write(out.join("1.img.formats"), b"cache")?;
        run_dlc(root, &[], "packed")?;
        assert_eq!(fs::read_dir(&out)?.count(), 2);
        assert_eq!(fs::read_to_string(&finder)?, data);
        assert_eq!(fs::read_to_string(&resource)?, n.to_string());
    }
    run_dlc(root, &[], "kept")?;
    let unrelated = out.join("1.img");
    fs::write(&unrelated, b"unrelated content")?;
    run_dlc(root, &[], "error")?;
    assert_eq!(fs::read(&unrelated)?, b"unrelated content");
    fs::remove_file(&unrelated)?;
    for file in [&finder, &resource] {
        fs::remove_file(file)?;
        symlink(&addon.path, file)?;
        run_dlc(root, &[&addon], "error")?;
        run_dlc(root, &[], "error")?;
        assert_eq!(fs::read_link(file)?, addon.path);
        fs::remove_file(file)?;
        fs::create_dir(file)?;
        run_dlc(root, &[&addon], "error")?;
        fs::remove_dir(file)?;
    }
    Ok(())
}
