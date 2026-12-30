//! Materialize a clean player tree from the pinned Git objects. Never copy
//! worktree files or run checkout filters, and never mutate the engine index.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

// A fresh sync can have different commit dates and HEAD IDs, but the same
// tree. Pin its selected paths/modes and the raw cat-file --batch stream too.
const TREE: &str = "d1a801ab9e7da6daa3d8dbb6fd894e411bedbc6b";
const LIST: &str = "3fcff8684956e13043ff1a2705b5e72d3abb9bce939628268458e905d51ade29";
const BLOBS: &str = "26a25ece208c69ee68f44988396195e816e5759453f46d0eb63d8a44729e0e9b";
const DATE: &str = "2026-12-30T12:38:05Z";

fn git() -> Command {
    let mut cmd = Command::new("/usr/bin/git");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "--no-replace-objects",
            "--no-optional-locks",
            "-C",
            "engine",
            "-c",
            "core.fsmonitor=false",
        ]);
    cmd
}

fn query(args: &[&str]) -> Result<String> {
    let out = git().args(args).output()?;
    ensure!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn regular(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Invalid file {}",
        path.display()
    );
    Ok(fs::read_to_string(path)?.replace("\r\n", "\n"))
}

// Same LF normalization and ordering as tools/engine.py stamp_key.
fn stamp(pin: &str) -> Result<String> {
    let patches = Path::new("patches");
    let mut key = format!("pin {pin}\n");
    for line in regular(&patches.join("series"))?.lines() {
        let name = line.split('#').next().unwrap().trim();
        if name.is_empty() {
            continue;
        }
        ensure!(
            name.ends_with(".patch") && !name.contains('/'),
            "Invalid patch name"
        );
        let hash = crate::hash(regular(&patches.join(name))?.as_bytes());
        key.push_str(&format!("patch {name}\n{hash}\n"));
    }
    let hash = crate::hash(regular(&patches.join("fork_env_switches.tsv"))?.as_bytes());
    key.push_str(&format!("switches {hash}\n"));
    Ok(crate::hash(key.as_bytes()))
}

fn verify() -> Result<&'static str> {
    for dir in ["engine", "engine/.git", "patches"] {
        ensure!(
            Path::new(dir).symlink_metadata()?.is_dir(),
            "Invalid {dir} directory"
        );
    }
    let (pin, id) = crate::ID
        .trim()
        .split_once('-')
        .context("Invalid engine ID")?;
    let key = stamp(pin)?;
    ensure!(
        regular(Path::new(".upstream-ref"))?.trim() == pin && &key[..12] == id,
        "Engine pin or patch queue changed"
    );
    let head = query(&["rev-parse", "--verify", "HEAD"])?;
    ensure!(
        regular(Path::new("engine/.git/nx2apple-stamp"))?
            == format!("nx2apple-engine 1\npin {pin}\nkey {key}\nhead {head}"),
        "Stale engine checkout"
    );
    ensure!(
        query(&["rev-parse", "--verify", "HEAD^{tree}"])?.trim() == TREE,
        "Unexpected engine tree"
    );
    ensure!(
        query(&["status", "--porcelain=v1", "--untracked-files=normal"])?.is_empty(),
        "Engine checkout has local changes"
    );
    ensure!(
        query(&["show", "-s", "--format=%ct", pin])?.trim() == "1798634285",
        "Unexpected upstream date"
    );
    Ok(pin)
}

fn create(dest: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut f = fs::File::create_new(dest)?;
    f.write_all(data)?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn extract(tree: &Path, entries: &[(&str, &str, u32)], mut stream: impl BufRead) -> Result<()> {
    let mut digest = Sha256::new();
    let mut buf = Vec::new();
    for &(name, oid, mode) in entries {
        buf.clear();
        stream.by_ref().take(128).read_until(b'\n', &mut buf)?;
        digest.update(&buf);
        let header = std::str::from_utf8(&buf)?;
        let size: usize = header
            .strip_prefix(oid)
            .and_then(|s| s.strip_prefix(" blob "))
            .and_then(|s| s.strip_suffix('\n'))
            .context("Unexpected object header")?
            .parse()?;
        ensure!(size <= 16 * 1024 * 1024, "Oversized engine file {name}");
        buf.resize(size + 1, 0);
        stream.read_exact(&mut buf)?;
        ensure!(buf[size] == b'\n', "Missing object delimiter");
        digest.update(&buf);
        let dest = tree.join(name);
        fs::create_dir_all(dest.parent().unwrap())?;
        create(&dest, &buf[..size], mode)?;
    }
    ensure!(
        stream.fill_buf()?.is_empty(),
        "Unexpected extra Git objects"
    );
    let mut hash = String::new();
    for byte in digest.finalize() {
        use std::fmt::Write;
        write!(hash, "{byte:02x}")?;
    }
    ensure!(hash == BLOBS, "Unexpected engine object data");
    Ok(())
}

/// The caller owns this empty staging directory and discards it on failure.
pub fn export(tree: &Path) -> Result<()> {
    ensure!(
        tree.symlink_metadata()?.is_dir() && tree.read_dir()?.next().is_none(),
        "Expected an empty engine staging directory"
    );
    let pin = verify()?;
    let listing = query(&[
        "ls-tree",
        "-rz",
        TREE,
        "--",
        "dm",
        "scripts",
        "docs",
        "ref",
        "AGENTS.md",
        "LICENSE",
    ])?;
    ensure!(
        crate::hash(listing.as_bytes()) == LIST,
        "Unexpected engine paths or modes"
    );
    // File-backed input avoids filling the subprocess pipe while Git writes
    // the first batches of objects. Only one blob at a time lives in memory.
    let mut ids = tempfile::tempfile()?;
    let mut entries = Vec::new();
    for row in listing.split_terminator('\0') {
        let (object, name) = row.split_once('\t').context("Invalid tree entry")?;
        let (mode, oid) = object.split_once(" blob ").context("Expected a blob")?;
        ensure!(
            name.split('/')
                .all(|s| !matches!(s, "" | "." | ".." | ".git")),
            "Unsafe engine path"
        );
        let mode = match mode {
            "100755" => 0o755,
            "100644" => 0o644,
            _ => anyhow::bail!("Unsupported file type at {name}"),
        };
        writeln!(ids, "{oid}")?;
        entries.push((name, oid, mode));
    }
    ids.rewind()?;
    let mut proc = git()
        .args(["cat-file", "--batch"])
        .stdin(ids)
        .stdout(Stdio::piped())
        .spawn()?;
    let result = extract(tree, &entries, BufReader::new(proc.stdout.take().unwrap()));
    let status = proc.wait()?;
    result?;
    ensure!(status.success(), "git cat-file failed: {status}");
    let mut names: Vec<_> = entries.iter().map(|e| e.0).collect();
    ensure!(
        names.contains(&"dm/fork_patches.txt"),
        "Missing fork patch list"
    );
    for (name, value) in [
        (".upstream-ref", pin),
        (".upstream-date", DATE),
        (".engine-id", crate::ID.trim()),
    ] {
        create(&tree.join(name), format!("{value}\n").as_bytes(), 0o644)?;
        names.push(name);
    }
    names.sort_unstable();
    create(
        &tree.join(".engine-files"),
        (names.join("\n") + "\n").as_bytes(),
        0o644,
    )
}
