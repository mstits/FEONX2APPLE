//! Mac shader cache maintenance after a successful full translation. Retire
//! old generations only after adopting reusable Metal compiles. Never create,
//! reset or delete a database when the cache cannot be opened safely.
use crate::shaders::Image;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    collections::{BTreeSet, HashSet},
    ffi::CString,
    fs::{File, Metadata},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
struct Report {
    libraries: BTreeSet<String>,
    library_bytes: u64,
    kept: Vec<(usize, String, String)>,
    generations: Vec<String>,
    generation_bytes: u64,
    removed: usize,
    shader_bytes: u64,
    warnings: Vec<String>,
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn stamp(s: &str) -> bool {
    s.len() == 17
        && s.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b' ',
            _ => b.is_ascii_digit(),
        })
}

fn directory(p: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(p)
}

fn regular(p: &Path) -> Result<Option<Metadata>> {
    match p.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "Unsafe shader cache file {}",
                p.display()
            );
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn size(p: &Path) -> Result<u64> {
    let mut total = 0;
    let mut pending = vec![p.to_owned()];
    while let Some(path) = pending.pop() {
        let meta = path.symlink_metadata()?;
        if meta.is_dir() {
            for entry in path.read_dir()? {
                pending.push(entry?.path());
            }
        } else {
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "Unsafe shader library {}",
                path.display()
            );
            total += meta.len();
        }
    }
    Ok(total)
}

fn retire(path: &Path, stamp: &str, cache: bool, original: &Metadata) -> Result<()> {
    let from = path.parent().context("Missing shader cache folder")?;
    let shader = if cache {
        from.parent().context("Missing shader root")?
    } else {
        from
    };
    let source = directory(from)?;
    let mut target = shader.parent().context("Missing work folder")?.to_owned();
    let mut dest = directory(&target)?;
    let build = format!("{stamp} build");
    for part in ["obsolete", build.as_str(), "shader", "cache"]
        .into_iter()
        .take(if cache { 4 } else { 3 })
    {
        let name = CString::new(part)?;
        // SAFETY: a single, validated path component relative to an owned directory.
        if unsafe { libc::mkdirat(dest.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err.into());
            }
        }
        target.push(part);
        dest = directory(&target)?;
    }
    let now = path.symlink_metadata()?;
    ensure!(
        (original.dev(), original.ino()) == (now.dev(), now.ino()),
        "Replaced entry {}",
        path.display()
    );
    let name = CString::new(
        path.file_name()
            .context("Missing filename")?
            .as_encoded_bytes(),
    )?;
    // SAFETY: both directories are held open. One rename, no overwrite,
    // no cross-device deletion, and never descend through the source.
    if unsafe {
        libc::renameatx_np(
            source.as_raw_fd(),
            name.as_ptr(),
            dest.as_raw_fd(),
            name.as_ptr(),
            libc::RENAME_EXCL,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn library(name: &str, cache: bool, directory: bool, chain: &str) -> Option<String> {
    let (s, part) = if !cache && !directory {
        (name.strip_prefix("mac-b-")?.strip_suffix(".key")?, false)
    } else if cache {
        let key = name.strip_prefix("b-")?;
        if directory {
            (key, false)
        } else if let Some(old) = key.strip_suffix(".img.part") {
            (old, true)
        } else {
            (key.strip_suffix(".img")?, false)
        }
    } else {
        return None;
    };
    (hex(s, 12) && (s != chain || part)).then(|| format!("b-{s}"))
}

fn libraries(sh: &Path, chain: &str, stamp: &str, report: &mut Report) -> Result<()> {
    for (folder, cache) in [(sh.join("cache"), true), (sh.to_owned(), false)] {
        let _dir = match directory(&folder) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        for entry in folder.read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(version) = library(name, cache, entry.file_type()?.is_dir(), chain) else {
                continue;
            };
            let p = entry.path();
            let result = (|| -> Result<_> {
                let meta = p.symlink_metadata()?;
                let n = size(&p)?;
                retire(&p, stamp, cache, &meta)?;
                Ok(n)
            })();
            match result {
                Ok(n) => {
                    report.libraries.insert(version);
                    report.library_bytes += n;
                }
                Err(e) => report.warnings.push(format!(
                    "could not remove old shader libraries {}: {e}",
                    p.display()
                )),
            }
        }
    }
    Ok(())
}

fn open_file(path: &Path) -> Result<File> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(f.metadata()?.is_file(), "Expected a regular file");
    Ok(f)
}

fn mtime(meta: &Metadata) -> f64 {
    meta.mtime() as f64 + meta.mtime_nsec() as f64 / 1e9
}

const MAX_LIST: u64 = 64 << 20;
struct Used {
    path: PathBuf,
    meta: Metadata,
    keep: HashSet<[u8; 64]>,
}

impl Used {
    fn read(root: &Path, chain: &str) -> Result<Option<Self>> {
        let folder = root.join(format!("b-{chain}"));
        let path = folder.join("_b_cas.txt");
        let image = folder.with_extension("img");
        let exists = match directory(&folder) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        // The completed loose library takes precedence over an older packed image.
        let (file, path, start, len) = if regular(&image)?.is_some()
            && (!exists || regular(&folder.join("inputs.tsv"))?.is_none())
        {
            let idx = Image::from_file(open_file(&image)?, &image, 256 << 20)?;
            let dir = idx.entry(0);
            let Some(item) = (dir.start..dir.start + dir.size)
                .map(|k| idx.entry(k as usize))
                .find(|e| !e.directory && e.name == b"_b_cas.txt")
            else {
                return Ok(None);
            };
            ensure!(!item.damaged, "Damaged shader list");
            let (at, len) = (item.start, item.size);
            (idx.file, image, at, len)
        } else {
            if !exists || regular(&path)?.is_none() {
                return Ok(None);
            }
            let file = open_file(&path)?;
            let len = file.metadata()?.len();
            (file, path, 0, len)
        };
        ensure!(len <= MAX_LIST, "Oversized shader list");
        let meta = file.metadata()?;
        let mut data = vec![0; len as usize];
        file.read_exact_at(&mut data, start)?;
        let mut keep = HashSet::new();
        for token in std::str::from_utf8(&data)?.split_whitespace() {
            ensure!(hex(token, 64), "Malformed shader digest list");
            keep.insert(token.as_bytes().try_into()?);
        }
        Ok(Some(Self { path, meta, keep }))
    }
    fn check(&self) -> Result<()> {
        let identity = |m: &Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len());
        ensure!(
            identity(&self.meta) == identity(&self.path.symlink_metadata()?),
            "Shader list changed during pruning"
        );
        Ok(())
    }
}

// The regression builder leases this optional sidecar independently of
// SQLite, even while its connection is idle. Respect either kind of lock.
fn lease(path: &Path) -> Result<Option<File>> {
    let path = path.with_extension("db.lock");
    if regular(&path)?.is_none() {
        return Ok(None);
    }
    let file = open_file(&path)?;
    file.try_lock().context("Shader generation in use")?;
    Ok(Some(file))
}

fn database(path: &Path, exclusive: bool) -> Result<(Connection, bool)> {
    regular(path)?.context("Missing shader generation")?;
    for ext in ["db-wal", "db-shm", "db-journal"] {
        regular(&path.with_extension(ext))?;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    if exclusive {
        // An old generation may still be in use. Never relocate a database
        // while a reader holds it, or when committed pages remain in a WAL.
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
    }
    let columns = |query: &str| -> rusqlite::Result<Vec<String>> {
        db.prepare(query)?.query_map([], |r| r.get(1))?.collect()
    };
    let entry = columns("PRAGMA table_info(entry)")?;
    let blob = columns("PRAGMA table_info(blob)")?;
    let v2 = blob == ["id", "hash", "codec", "payload"];
    ensure!(
        entry == ["name", "blob", "mtime"] && (v2 || blob == ["id", "hash", "data"]),
        "Unrecognized shader database"
    );
    let foreign: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
          WHERE type IN ('view','trigger')
          OR (type='table' AND name NOT IN ('entry','blob') AND name NOT GLOB 'sqlite_*'))",
        [],
        |r| r.get(0),
    )?;
    ensure!(!foreign, "Unexpected cache schema");
    Ok((db, v2))
}

// Keep modification times, which determine generation priority, intact
// until adoption commits. The Apple SQLite VFS may preserve empty WALs
// across close. Consolidate before moving a single portable file.
fn consolidate(db: &Connection) -> Result<()> {
    let busy = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, i64>(0)
    })?;
    ensure!(busy == 0, "Busy shader cache");
    let journal: String = db.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    ensure!(
        journal == "delete",
        "Could not consolidate old shader cache"
    );
    Ok(())
}

// Never deserialize an entire library. Most generations can transfer encoded
// bytes unchanged. Only legacy uncompressed destinations require decoding.
fn transfer(
    db: &Connection,
    v2: bool,
    old: &Connection,
    old_v2: bool,
    prefix: &str,
) -> Result<usize> {
    let hi = format!("{prefix}\u{10ffff}");
    let links_only = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM entry WHERE name>=?1 AND name<?2)",
        params![prefix, hi],
        |r| r.get::<_, bool>(0),
    )?;
    let mut scan = old.prepare(
        "SELECT e.name,e.mtime,b.hash,b.id FROM entry e JOIN blob b ON b.id=e.blob
         WHERE e.name>=?1 AND e.name<?2",
    )?;
    let mut rows = scan.query(params![prefix, hi])?;
    let mut lookup = db.prepare("SELECT id FROM blob WHERE hash=?")?;
    let mut fetch = old.prepare(if old_v2 {
        "SELECT codec,payload FROM blob WHERE id=?"
    } else {
        "SELECT 0,data FROM blob WHERE id=?"
    })?;
    let mut put = db.prepare(if v2 {
        "INSERT INTO blob(hash,codec,payload) VALUES(?1,?2,?3)"
    } else {
        "INSERT INTO blob(hash,data) VALUES(?1,?2)"
    })?;
    let mut link = db.prepare("INSERT OR IGNORE INTO entry(name,blob,mtime) VALUES(?,?,?)")?;
    let mut copied = 0;
    while let Some(row) = rows.next()? {
        let hash = row.get_ref(2)?.as_blob()?;
        let blob = if let Some(id) = lookup
            .query_row([hash], |r| r.get::<_, i64>(0))
            .optional()?
        {
            id
        } else if links_only {
            continue;
        } else {
            let (codec, data) = fetch.query_row([row.get::<_, i64>(3)?], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?;
            ensure!(matches!(codec, 0 | 1), "Unsupported compiler cache codec");
            if v2 {
                put.execute(params![hash, codec, data])?;
            } else if codec == 0 {
                put.execute(params![hash, data])?;
            } else {
                let mut bytes = Vec::new();
                let limit = 256 << 20;
                ruzstd::decoding::StreamingDecoder::new(data.as_slice())
                    .map_err(|_| anyhow::anyhow!("Damaged cache frame"))?
                    .take(limit + 1)
                    .read_to_end(&mut bytes)?;
                ensure!(
                    bytes.len() <= limit as usize,
                    "Oversized shader cache frame"
                );
                put.execute(params![hash, bytes])?;
            }
            db.last_insert_rowid()
        };
        copied += link.execute(params![
            row.get_ref(0)?.as_str()?,
            blob,
            row.get::<_, f64>(1)?
        ])?;
    }
    Ok(if links_only { 0 } else { copied })
}

fn prune(db: &Connection, v2: bool, list: &Used) -> Result<(usize, u64)> {
    let since = mtime(&list.meta);
    ensure!(since.is_finite(), "Invalid shader list timestamp");
    // The index is ordered by digest. Track only digests to remove, without
    // a blob lookup or allocating a String per row on warm builds.
    let mut pending = None;
    let mut stale = Vec::new();
    let mut scan = db.prepare(
        "SELECT name,mtime FROM entry WHERE name>='shader/' AND name<'shader0' ORDER BY name",
    )?;
    let mut rows = scan.query([])?;
    while let Some(row) = rows.next()? {
        let key = row.get_ref(0)?.as_str()?;
        let Some((digest, _)) = key.strip_prefix("shader/").and_then(|s| s.split_once('/')) else {
            continue;
        };
        if !hex(digest, 64) {
            continue;
        }
        let mtime = row.get::<_, f64>(1)?;
        ensure!(mtime.is_finite(), "Invalid shader timestamp");
        let id: [u8; 64] = digest.as_bytes().try_into()?;
        if let Some((prior, drop)) = pending
            && prior != id
            && drop
        {
            stale.push(prior);
        }
        let unchanged = match pending {
            Some((prior, drop)) if prior == id => drop,
            _ => !list.keep.contains(&id),
        };
        pending = Some((id, unchanged && mtime.max(0.0) < since));
    }
    if let Some((id, true)) = pending {
        stale.push(id);
    }
    if stale.is_empty() {
        return Ok((0, 0));
    }
    let column = if v2 { "payload" } else { "data" };
    let mut size = db.prepare(&format!(
        "SELECT coalesce(sum(length(b.{column})),0) FROM entry e JOIN blob b ON b.id=e.blob
         WHERE e.name>=?1 AND e.name<?2 AND substr(e.name,-9)!='.metallib'"
    ))?;
    let mut remove = db.prepare("DELETE FROM entry WHERE name>=?1 AND name<?2")?;
    let mut total = 0u64;
    for digest in &stale {
        let d = std::str::from_utf8(digest)?;
        let bounds = [format!("shader/{d}/"), format!("shader/{d}0")];
        total +=
            u64::try_from(size.query_row(params![bounds[0], bounds[1]], |r| r.get::<_, i64>(0))?)?;
        remove.execute(params![bounds[0], bounds[1]])?;
    }
    db.execute(
        "DELETE FROM blob WHERE id NOT IN (SELECT blob FROM entry)",
        [],
    )?;
    list.check()?;
    Ok((stale.len(), total))
}

fn generations(cache: &Path, chain: &str) -> Result<Vec<PathBuf>> {
    let mut old = Vec::new();
    for entry in cache.read_dir()? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name != "cas.db"
            && !name
                .strip_prefix("cas-")
                .and_then(|s| s.strip_suffix(".db"))
                .is_some_and(|s| hex(s, 12) && s != chain)
        {
            continue;
        }
        let Some(meta) = regular(&path)? else {
            continue;
        };
        let mut written = meta.modified()?;
        if let Some(wal) = regular(&path.with_extension("db-wal"))?
            && wal.len() > 0
        {
            written = written.max(wal.modified()?);
        }
        old.push((name == "cas.db", std::cmp::Reverse(written), path));
    }
    old.sort_by_key(|(legacy, written, _)| (*legacy, *written));
    Ok(old.into_iter().map(|(_, _, p)| p).collect())
}

fn entries(sh: &Path, chain: &str, stamp: &str, report: &mut Report) -> Result<()> {
    let cache = sh.join("cache");
    let _dir = match directory(&cache) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let current = cache.join(format!("cas-{chain}.db"));
    let Some(before) = regular(&current)? else {
        return Ok(());
    };
    let list = Used::read(&cache, chain)?;
    let old = generations(&cache, chain)?;
    if old.is_empty() && list.is_none() {
        return Ok(());
    }
    let _lease = lease(&current)?;
    let (mut db, v2) = database(&current, false)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut locked = Vec::new();
    for path in old {
        let meta = regular(&path)?.context("Missing shader generation")?;
        let guard = lease(&path)?;
        let (conn, encoded) = database(&path, true)?;
        locked.push((path, meta, conn, encoded, guard));
    }
    let mut kept = vec![];
    for target in ["mac", "ios"] {
        for (path, _, conn, encoded, _) in &locked {
            let n = transfer(&tx, v2, conn, *encoded, &format!("metallib/{target}/"))?;
            if n > 0 {
                kept.push((
                    n,
                    target.into(),
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                ));
            }
        }
    }
    let counts = if let Some(list) = &list {
        prune(&tx, v2, list)?
    } else {
        (0, 0)
    };
    let now = regular(&current)?.context("Missing live cache")?;
    ensure!(
        (before.dev(), before.ino()) == (now.dev(), now.ino()),
        "Shader database replaced"
    );
    tx.commit()?;
    report.kept = kept;
    (report.removed, report.shader_bytes) = counts;
    if counts.0 > 0 {
        let _ = db.execute_batch("PRAGMA incremental_vacuum;");
    }
    if counts.0 > 0 || !locked.is_empty() {
        db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
    }
    for (path, meta, conn, _, _guard) in locked {
        match consolidate(&conn).and_then(|_| retire(&path, stamp, true, &meta)) {
            Ok(()) => {
                report.generation_bytes += meta.len();
                report
                    .generations
                    .push(path.file_name().unwrap().to_string_lossy().into_owned());
            }
            Err(e) => report.warnings.push(format!(
                "could not remove the old shader compile cache {}: {e}",
                path.display()
            )),
        }
        drop(conn);
    }
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [mode, sh, version, date] = args else {
        bail!("Expected shader cache operation, folder, chain and build timestamp")
    };
    let chain = version
        .to_str()
        .filter(|s| hex(s, 12))
        .context("Invalid shader chain")?;
    let stamp = date
        .to_str()
        .filter(|s| stamp(s))
        .context("Invalid build timestamp")?;
    ensure!(
        sh.file_name().is_some_and(|n| n == "shader")
            && !sh.components().any(|c| c == Component::ParentDir),
        "Expected a shader build folder"
    );
    let mut sh = std::path::absolute(sh)?;
    if sh.starts_with("/tmp") || sh.starts_with("/var") {
        sh = Path::new("/private").join(sh.strip_prefix("/")?);
    }
    let mut report = Report::default();
    if sh.try_exists()? {
        let dir = directory(&sh)?;
        dir.try_lock().context("Another shader cleanup is active")?;
        match mode.to_str() {
            Some("libraries") => libraries(&sh, chain, stamp, &mut report)?,
            Some("entries") => entries(&sh, chain, stamp, &mut report)?,
            _ => bail!("Unknown shader cache operation"),
        }
    }
    println!(
        "{}",
        serde_json::json!({
            "libraries":report.libraries, "library_bytes":report.library_bytes,
            "kept":report.kept, "generations":report.generations,
            "generation_bytes":report.generation_bytes, "removed":report.removed,
            "shader_bytes":report.shader_bytes, "warnings":report.warnings
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_recognized_names_are_retired() {
        let current = "123456abcdef";
        assert!(stamp("2026-12-31 235959"));
        assert!(!stamp("../../12-31 235959"));
        for i in 0..200 {
            let tag = format!("b-{i:012x}");
            assert_eq!(library(&tag, true, true, current), Some(tag.clone()));
            assert_eq!(
                library(&format!("mac-{tag}.key"), false, false, current),
                Some(tag.clone())
            );
            for suffix in [".img", ".img.part"] {
                assert_eq!(
                    library(&format!("{tag}{suffix}"), true, false, current),
                    Some(tag.clone())
                );
            }
            for suffix in [".img.bak", ".lock", ".IMG", ".key", "0", "/tmp"] {
                assert!(library(&format!("{tag}{suffix}"), true, false, current).is_none());
            }
        }
        assert!(library("b-123456abcdef.img", true, false, current).is_none());
        assert!(library("b-123456abcdef", true, true, current).is_none());
    }

    #[test]
    fn invalid_or_replaced_lists_cannot_discard_live_entries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().canonicalize()?;
        let chain = "abcdef012345";
        let path = dir.join(format!("b-{chain}/_b_cas.txt"));
        fs::create_dir(path.parent().unwrap())?;
        fs::write(&path, "bad digest")?;
        assert!(Used::read(&dir, chain).is_err());
        fs::write(&path, "")?;
        let keep = Used::read(&dir, chain)?.unwrap();
        fs::write(&path, "a".repeat(64))?;
        assert!(keep.check().is_err());
        let db = dir.join("cas.db");
        let lock = File::create(db.with_extension("db.lock"))?;
        lock.lock_shared()?;
        assert!(lease(&db).is_err());
        drop(lock);
        assert!(lease(&db)?.is_some());
        Ok(())
    }
}
