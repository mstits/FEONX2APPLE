//! Export a synced developer checkout, independently of the release installer's
//! fixed object pin. All filesystem and archive data comes from a private stage.
use crate::{atomic, git, hash, oid, output, pin, query, queue, regular, sync};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, write::DeflateEncoder};
use std::{
    ffi::CString,
    fs,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

const PATHS: &[&str] = &["dm", "scripts", "docs", "ref", "AGENTS.md", "LICENSE"];
const MANIFEST: &str = ".engine-files";

fn destination(root: &Path, value: &str) -> Result<PathBuf> {
    let path = root.join(value);
    let parent = path.parent().context("Expected an output name")?;
    let name = path.file_name().context("Expected an output name")?;
    // Permit the standard macOS aliases for temporary directories. Refuse
    // user-controlled symlinked output parents, including dangling links.
    let mut dir = PathBuf::new();
    for component in parent.components() {
        ensure!(
            !matches!(component, Component::ParentDir),
            "Ambiguous output path"
        );
        dir.push(component);
        match dir.symlink_metadata() {
            Ok(_) if dir == Path::new("/tmp") || dir == Path::new("/var") => {
                dir = dir.canonicalize()?
            }
            Ok(meta) => ensure!(meta.is_dir(), "Invalid output parent {}", dir.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    let dest = dir.join(name);
    ensure!(
        !root.starts_with(&dest)
            && !["engine", "patches", ".git"]
                .iter()
                .any(|p| dest.starts_with(root.join(p))),
        "Output overlaps the checkout"
    );
    ensure!(!dest.is_symlink(), "Refusing symlinked output");
    Ok(dest)
}

fn validate(dir: &Path) -> Result<()> {
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Expected an engine directory"
    );
    let marker = regular(&dir.join(".engine-id"))?;
    let (pin, key) = marker
        .trim()
        .split_once('-')
        .context("Invalid engine marker")?;
    ensure!(
        oid(pin) && key.len() == 12 && key.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid engine marker"
    );
    Ok(())
}

fn files(root: &Path, manifest: bool) -> Result<Vec<String>> {
    fn walk(root: &Path, dir: &Path, manifest: bool, list: &mut Vec<String>) -> Result<()> {
        for entry in dir.read_dir()? {
            let entry = entry?;
            let p = entry.path();
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Non-UTF8 engine path"))?;
            ensure!(!name.contains(['\r', '\n', '\\']), "Ambiguous engine path");
            let kind = entry.file_type()?;
            if manifest && (name == ".git" || (kind.is_dir() && name == "__pycache__")) {
                continue;
            }
            ensure!(name != ".git", "Unexpected git directory");
            if kind.is_dir() {
                walk(root, &p, manifest, list)?;
                continue;
            }
            if kind.is_symlink() {
                // Preserve relative in-tree aliases without ever recursing
                // through them or archiving external file contents.
                let target = fs::read_link(&p)?;
                ensure!(
                    target.is_relative()
                        && !target.as_os_str().as_encoded_bytes().contains(&b'\\')
                        && p.canonicalize()?.starts_with(root),
                    "External symlink {}",
                    p.display()
                );
            } else {
                ensure!(kind.is_file(), "Unsupported entry {}", p.display());
            }
            let rel = p
                .strip_prefix(root)?
                .to_str()
                .context("Non-UTF8 engine path")?;
            if manifest && (rel == MANIFEST || name.ends_with(".pyc") || name.ends_with(".pyo")) {
                continue;
            }
            list.push(rel.to_owned());
        }
        Ok(())
    }
    let mut list = Vec::new();
    walk(root, root, manifest, &mut list)?;
    list.sort_unstable();
    Ok(list)
}

fn manifest(dir: &Path) -> Result<usize> {
    validate(dir)?;
    let names = files(dir, true)?;
    let path = dir.join(MANIFEST);
    atomic(&path, (names.join("\n") + "\n").as_bytes())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    Ok(names.len())
}

fn can_replace(dir: &Path) -> Result<bool> {
    if !dir.try_exists()? {
        return Ok(false);
    }
    ensure!(dir.symlink_metadata()?.is_dir(), "Invalid output directory");
    if dir.read_dir()?.next().is_some() {
        validate(dir).context("Output is not an engine tree")?;
        let mut names = files(dir, false)?;
        names.retain(|n| n != MANIFEST);
        ensure!(
            regular(&dir.join(MANIFEST))? == names.join("\n") + "\n",
            "Prior export has unmanaged or missing files"
        );
    }
    Ok(true)
}

fn extract(root: &Path, tree: &Path) -> Result<String> {
    let eng = root.join("engine");
    let rev = query(&eng, &["rev-parse", "--verify", "HEAD"])?;
    sync::current(root).context("Engine is not a current sync")?;
    let upstream = pin(root)?;
    let key = queue::key(root, &upstream, &queue::load(root)?)?;
    let id = format!("{upstream}-{}", &key[..12]);
    let date = output(git(&eng).env("TZ", "UTC0").args([
        "log",
        "-1",
        "--format=%cd",
        "--date=format-local:%Y-%m-%dT%H:%M:%SZ",
        &upstream,
    ]))?;
    ensure!(!date.trim().is_empty(), "Missing pin timestamp");
    let top = query(&eng, &["ls-tree", "--name-only", &rev])?;
    let names: Vec<_> = top.lines().filter(|name| PATHS.contains(name)).collect();
    ensure!(!names.is_empty(), "No engine paths to export");
    let mut tar = git(&eng)
        .args([
            "-c",
            "tar.umask=0022",
            "archive",
            "--format=tar",
            &rev,
            "--",
        ])
        .args(names)
        .stdout(Stdio::piped())
        .spawn()?;
    let extracted = Command::new("/usr/bin/tar")
        .args(["-xf", "-", "-C"])
        .arg(tree)
        .env("COPYFILE_DISABLE", "1")
        .stdin(tar.stdout.take().unwrap())
        .status();
    let archived = tar.wait()?;
    ensure!(
        archived.success() && extracted?.success(),
        "Could not export engine objects"
    );
    ensure!(
        tree.join("dm/fork_patches.txt")
            .symlink_metadata()?
            .is_file(),
        "Missing fork patch list"
    );
    for (name, value) in [
        (".upstream-ref", upstream.as_str()),
        (".engine-id", id.as_str()),
        (".upstream-date", date.trim()),
    ] {
        fs::File::create_new(tree.join(name))?.write_all(format!("{value}\n").as_bytes())?;
    }
    manifest(tree)?;
    for name in files(tree, false)? {
        let path = tree.join(name);
        let meta = path.symlink_metadata()?;
        if meta.is_file() {
            let mode = if meta.permissions().mode() & 0o111 == 0 {
                0o644
            } else {
                0o755
            };
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        }
    }
    sync::current(root)?;
    ensure!(
        query(&eng, &["rev-parse", "HEAD"])? == rev
            && pin(root)? == upstream
            && queue::key(root, &upstream, &queue::load(root)?)? == key,
        "Engine changed during export"
    );
    Ok(id)
}

// ZIP32, one file at a time. Fixed Unix permissions, no host-specific extra
// fields, no directory entries. Refuse offsets or sizes needing ZIP64.
fn zip(tree: &Path, to: &mut impl Write) -> Result<usize> {
    let names = files(tree, false)?;
    let count = u16::try_from(names.len())?;
    let mut index = Vec::new();
    let mut cursor = 0u32;
    for rel in &names {
        let path = tree.join(rel);
        let meta = path.symlink_metadata()?;
        let (mode, method, data) = if meta.is_symlink() {
            (
                0o120755u32,
                0u16,
                fs::read_link(path)?.into_os_string().into_encoded_bytes(),
            )
        } else {
            ensure!(
                meta.is_file() && meta.len() < u32::MAX.into(),
                "Invalid ZIP input"
            );
            let mode = if meta.permissions().mode() & 0o111 == 0 {
                0o100644
            } else {
                0o100755
            };
            (mode, 8, fs::read(path)?)
        };
        let size = u32::try_from(data.len())?;
        let crc = crc32fast::hash(&data);
        let encoded = if method == 0 {
            data
        } else {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
            encoder.write_all(&data)?;
            encoder.finish()?
        };
        let compressed = u32::try_from(encoded.len())?;
        let n = u16::try_from(rel.len())?;
        let flags = if rel.is_ascii() { 0 } else { 0x800u16 };
        // Common local and central fields, DOS date 2020-01-01 00:00.
        let mut header = Vec::with_capacity(26);
        for v in [20u16, flags, method, 0, 0x5021] {
            header.extend(v.to_le_bytes());
        }
        for v in [crc, compressed, size] {
            header.extend(v.to_le_bytes());
        }
        header.extend(n.to_le_bytes());
        header.extend(0u16.to_le_bytes());
        to.write_all(b"PK\x03\x04")?;
        to.write_all(&header)?;
        to.write_all(rel.as_bytes())?;
        to.write_all(&encoded)?;
        index.extend(b"PK\x01\x02\x14\x03");
        index.extend(&header);
        index.extend([0; 6]);
        index.extend((mode << 16).to_le_bytes());
        index.extend(cursor.to_le_bytes());
        index.extend(rel.as_bytes());
        cursor = u32::try_from(u64::from(cursor) + 30 + u64::from(n) + u64::from(compressed))?;
    }
    let len = u32::try_from(index.len())?;
    ensure!(cursor.checked_add(len).is_some(), "Engine needs ZIP64");
    to.write_all(&index)?;
    to.write_all(b"PK\x05\x06\0\0\0\0")?;
    to.write_all(&count.to_le_bytes().repeat(2))?;
    to.write_all(&len.to_le_bytes())?;
    to.write_all(&cursor.to_le_bytes())?;
    to.write_all(&[0; 2])?;
    Ok(names.len())
}

fn publish(stage: tempfile::TempDir, out: &Path) -> Result<()> {
    let replace = can_replace(out)?;
    let src = CString::new(stage.path().as_os_str().as_encoded_bytes())?;
    let dst = CString::new(out.as_os_str().as_encoded_bytes())?;
    let flags = if replace {
        libc::RENAME_SWAP
    } else {
        libc::RENAME_EXCL
    };
    // SAFETY: Both NUL-terminated paths remain live for this synchronous
    // Darwin operation. Only a verified old tree goes into TempDir cleanup.
    if unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if !replace {
        let _ = stage.keep();
    }
    Ok(())
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let root = root.canonicalize()?;
    let (cmd, options) = args
        .split_first()
        .context("Expected tree or tree-manifest")?;
    ensure!(matches!(cmd.as_str(), "tree" | "tree-manifest"));
    let (mut out, mut archive) = (None, None);
    for pair in options.chunks(2) {
        let [key, value] = pair else {
            bail!("Expected a path after {}", pair[0]);
        };
        match key.as_str() {
            "--out" if out.is_none() => out = Some(value),
            "--zip" if cmd == "tree" && archive.is_none() => archive = Some(value),
            _ => bail!("Unexpected option {key}"),
        }
    }
    let out = destination(&root, out.context("Missing --out directory")?)?;
    if cmd == "tree-manifest" {
        println!(
            "engine tree manifest: {} entries in {}",
            manifest(&out)?,
            out.display()
        );
        return Ok(());
    }
    can_replace(&out)?;
    let archive = archive.map(|p| destination(&root, p)).transpose()?;
    if let Some(path) = &archive {
        ensure!(
            !path.starts_with(&out) && !out.starts_with(path),
            "ZIP overlaps engine output"
        );
        if path.try_exists()? {
            let mut magic = [0; 4];
            ensure!(
                path.symlink_metadata()?.is_file(),
                "Invalid ZIP destination"
            );
            fs::File::open(path)?.read_exact(&mut magic)?;
            ensure!(
                &magic == b"PK\x03\x04",
                "Refusing to replace a non-ZIP file"
            );
        }
    }
    fs::create_dir_all(out.parent().unwrap())?;
    let stage = tempfile::Builder::new()
        .prefix("feo-tree-")
        .tempdir_in(out.parent().unwrap())?;
    let id = extract(&root, stage.path())?;
    let packed = if let Some(path) = archive {
        fs::create_dir_all(path.parent().unwrap())?;
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        let count = zip(stage.path(), &mut file)?;
        file.as_file().sync_all()?;
        Some((file, path, count))
    } else {
        None
    };
    publish(stage, &out)?;
    println!("engine tree: {id} in {}", out.display());
    if let Some((file, path, count)) = packed {
        let bytes = file.as_file().metadata()?.len();
        file.persist(&path)?;
        println!(
            "engine zip: {} ({count} entries, {bytes} bytes, sha256 {})",
            path.display(),
            hash(&fs::read(&path)?)
        );
    }
    Ok(())
}
