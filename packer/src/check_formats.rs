//! Check the Zstandard signatures promised by RomFS filenames. Cache every
//! mismatch next to the image, but return only the driver's first 20 examples.
use crate::{image_index::Image, regular::regular};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fmt::Write as _,
    fs::{File, Metadata},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

pub(crate) const MAX_INDEX: u64 = 512 << 20;
const MAX_STAMP: u64 = 128 << 20;
const MAX_PATH: usize = 64 << 10;
const EXAMPLES: usize = 20;

#[derive(Default)]
pub(crate) struct Report {
    pub(crate) count: usize,
    pub(crate) bad: Vec<(String, u64, String)>,
}

impl Report {
    fn record(&mut self, name: &str, size: u64, head: &str) {
        self.count += 1;
        if self.bad.len() < EXAMPLES {
            self.bad.push((name.to_owned(), size, head.to_owned()));
        }
    }
}

// Match json.dumps(romfs_image.file_identity(img)), including spaces and
// signed nanosecond timestamps. A remounted volume can change st_dev.
pub(crate) fn identity(meta: &Metadata) -> String {
    let nanos = |s: i64, ns: i64| i128::from(s) * 1_000_000_000 + i128::from(ns);
    format!(
        "[{}, {}, {}, {}]",
        meta.ino(),
        meta.len(),
        nanos(meta.mtime(), meta.mtime_nsec()),
        nanos(meta.ctime(), meta.ctime_nsec())
    )
}

fn zs(name: &[u8]) -> bool {
    // Like splitext, ignore leading dots in an otherwise empty basename.
    name.len() > 3
        && name[name.len() - 3..].eq_ignore_ascii_case(b".zs")
        && name[..name.len() - 3].iter().any(|&b| b != b'.')
}

fn stamp_path(name: &str) -> bool {
    // The Python stamp uses tabs and str.splitlines(), with no escaping.
    name.len() <= MAX_PATH
        && !name.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn cached(file: File, ident: &str) -> Result<Option<Report>> {
    if file.metadata()?.len() > MAX_STAMP {
        return Ok(None);
    }
    let mut input = BufReader::new(file);
    let mut bytes = Vec::new();
    let mut total = 0;
    let mut report = Report::default();
    loop {
        bytes.clear();
        let n = (&mut input)
            .take(MAX_PATH as u64 + 64)
            .read_until(b'\n', &mut bytes)?;
        if n == 0 {
            return Ok((total != 0).then_some(report));
        }
        let first = total == 0;
        total += n as u64;
        if total > MAX_STAMP || n == MAX_PATH + 64 {
            return Ok(None);
        }
        let Ok(line) = str::from_utf8(&bytes) else {
            return Ok(None);
        };
        let line = line.trim_end_matches(['\n', '\r']);
        if first {
            if line != ident {
                return Ok(None);
            }
            continue;
        }
        let mut columns = line.split('\t');
        let (Some(name), Some(size), Some(head), None) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) else {
            return Ok(None);
        };
        if !size.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        let Ok(size) = size.parse::<u64>() else {
            return Ok(None);
        };
        if !stamp_path(name)
            || !zs(name.rsplit('/').next().unwrap_or_default().as_bytes())
            || size == 0
            || head.len() != 2 * size.min(4) as usize
            || !head.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok(None);
        }
        report.record(name, size, head);
    }
}

pub(crate) fn guest_path(image: &Image, parents: &[u32], mut index: u32) -> Result<String> {
    let mut parts = Vec::new();
    let mut length = 0;
    while index != 0 {
        let name = image.entry(index as usize).name;
        length += name.len() + usize::from(!parts.is_empty());
        ensure!(length <= MAX_PATH, "RomFS path too long for format stamp");
        parts.push(str::from_utf8(name)?);
        index = parents[index as usize];
    }
    parts.reverse();
    let name = parts.join("/");
    ensure!(
        stamp_path(&name),
        "RomFS path cannot be represented in format stamp"
    );
    Ok(name)
}

fn scan(
    image: &Image,
    out: &mut impl Write,
    mut progress: impl FnMut(usize, usize) -> Result<()>,
) -> Result<Report> {
    // Keep only compact indices and parent links. Build full guest paths
    // lazily for failures, never for all files in a large texture archive.
    let mut parents = vec![0u32; image.len()];
    let mut files = Vec::new();
    for i in 0..image.len() {
        let entry = image.entry(i);
        str::from_utf8(entry.name).context("Invalid UTF-8 in RomFS filename")?;
        if entry.directory {
            parents[entry.start as usize..(entry.start + entry.size) as usize].fill(i as u32);
        } else if entry.size != 0 && zs(entry.name) {
            files.push(i as u32);
        }
    }
    let key = |&i: &u32| {
        let e = image.entry(i as usize);
        (e.start, e.size)
    };
    files.sort_unstable_by_key(key);
    let total = files.len();
    progress(0, total)?;
    let mut done = 0;
    let mut next_update = 4096;
    let mut report = Report::default();
    let mut budget = MAX_STAMP - 128;
    // Read adjacent heads together on dense images. Sparse runs read only
    // the requested bytes, never a full block for each isolated texture.
    let mut buf = [0u8; 64 << 10];
    let mut left = files.as_slice();
    while let Some(first) = left.first() {
        let (start, size) = key(first);
        let mut end = start + size.min(4);
        let mut count = 1;
        for item in &left[1..] {
            let (offset, n) = key(item);
            let next = offset + n.min(4);
            if offset > end + 4096 || next - start > buf.len() as u64 {
                break;
            }
            end = end.max(next);
            count += 1;
        }
        image
            .file
            .read_exact_at(&mut buf[..(end - start) as usize], start)?;
        let (items, rest) = left.split_at(count);
        left = rest;
        for group in items.chunk_by(|a, b| key(a) == key(b)) {
            // Count files, not physical reads. Many aliases can share a head.
            done += group.len();
            while next_update < done {
                progress(next_update, total)?;
                next_update += 4096;
            }
            let (offset, size) = key(&group[0]);
            let head = &buf[(offset - start) as usize..][..size.min(4) as usize];
            if matches!(
                head,
                [0x28, 0xb5, 0x2f, 0xfd] | [0x50..=0x5f, 0x2a, 0x4d, 0x18]
            ) {
                continue;
            }
            let mut hex = String::with_capacity(8);
            for byte in head {
                write!(hex, "{byte:02x}")?;
            }
            // File aliases with identical offset and size sort by guest path.
            let mut paths = Vec::new();
            for &i in group {
                let path = guest_path(image, &parents, i)?;
                budget = budget
                    .checked_sub(path.len() as u64 + 32)
                    .context("Format stamp too large")?;
                paths.push(path);
            }
            paths.sort_unstable();
            for path in paths {
                writeln!(out, "{path}\t{size}\t{hex}")?;
                report.record(&path, size, &hex);
            }
        }
    }
    Ok(report)
}

fn stamp_metadata(path: &Path) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(
                m.is_file() && m.nlink() == 1,
                "Expected a regular format stamp with a single link"
            );
            Ok(Some(identity(&m)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn check(
    path: &Path,
    progress: impl FnMut(usize, usize) -> Result<()>,
) -> Result<(Report, bool)> {
    let parent = path.parent().context("Missing image directory")?;
    ensure!(
        parent.symlink_metadata()?.is_dir(),
        "Invalid image directory"
    );
    let file = regular(path)?;
    let before = identity(&file.metadata()?);
    let mut name = path.as_os_str().to_owned();
    name.push(".formats");
    let stamp = PathBuf::from(name);
    let original = stamp_metadata(&stamp)?;
    let recheck = || -> Result<()> {
        ensure!(
            identity(&regular(path)?.metadata()?) == before,
            "RomFS image changed while checking file formats"
        );
        ensure!(
            stamp_metadata(&stamp)? == original,
            "Format stamp changed while checking file formats"
        );
        Ok(())
    };
    if original.is_some()
        && let Some(report) = cached(regular(&stamp)?, &before)?
    {
        recheck()?;
        return Ok((report, true));
    }
    let image = Image::from_file(file, path, MAX_INDEX)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let report = {
        let mut out = BufWriter::new(temp.as_file_mut());
        writeln!(out, "{before}")?;
        let report = scan(&image, &mut out, progress)?;
        out.flush()?;
        report
    };
    temp.as_file().sync_all()?;
    recheck()?;
    if original.is_some() {
        temp.persist(stamp)?;
    } else {
        temp.persist_noclobber(stamp)?;
    }
    Ok((report, false))
}

pub fn run(args: &[PathBuf]) -> Result<()> {
    let (path, progress) = match args {
        [path] => (path, false),
        [path, flag] if flag.as_os_str() == "--progress" => (path, true),
        _ => anyhow::bail!("Expected a RomFS image and optional --progress"),
    };
    let (report, reused) = check(&std::env::current_dir()?.join(path), |done, total| {
        if progress {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "[{done},{total}]")?;
            stdout.flush()?;
        }
        Ok(())
    })?;
    println!(
        "{}",
        json!({"count":report.count,"bad":report.bad,"reused":reused})
    );
    Ok(())
}
