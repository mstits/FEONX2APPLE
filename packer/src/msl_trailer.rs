//! Inspect and restore the optional shader archive in a DMROMFS1 image.
//! The Python caller retains its open image. Positional reads on a duplicate
//! descriptor never invalidate the caller's buffered file position.
use crate::image_index::{ENTRY, HEADER, MAGIC, romfs};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CStr, CString, c_char},
    fs::{self, File, Metadata},
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    panic::catch_unwind,
    path::{Path, PathBuf},
    ptr,
};

const MAX_ENTRIES: usize = 2_000_000;
const MAX_BYTES: u64 = 128 << 30;
const CHUNK: u64 = 8 << 20;
// Even 2 million maximum-length entry names and their records fit inside
// this bound. Never allocate from an unchecked length in a sparse image.
const MAX_INDEX: u64 = 2 << 30;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Bounds {
        size: u64,
        offset: u64,
        length: u64,
    },
    Slice {
        offset: u64,
        length: u64,
        list: bool,
    },
    Inspect,
    Extract {
        out: PathBuf,
        absolute: PathBuf,
        entries: usize,
        bytes: u64,
    },
}

#[derive(Serialize, Default)]
struct Info {
    has_trailer: bool,
    version: u8,
    gfx_api: Option<&'static str>,
    flags: u8,
    multi_program: bool,
    chain: String,
    base_romfs_size: u64,
    msl_offset: u64,
    msl_size: u64,
    file_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<usize>,
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn bounds(file: &File, size: u64, offset: u64, length: u64, label: &str) -> Result<Info> {
    ensure!(
        size <= i64::MAX as u64 && offset >= HEADER && offset <= size && length <= size - offset,
        "incomplete or invalid RomFS image: {label}"
    );
    let end = offset + length;
    if end == size {
        return Ok(Info {
            base_romfs_size: end,
            file_size: size,
            ..Info::default()
        });
    }
    let mut raw = [0; 64];
    ensure!(
        size - end >= 64
            && file.read_exact_at(&mut raw, size - 64).is_ok()
            && romfs::valid_trailer(&raw, end, size - 64),
        "incomplete or invalid RomFS trailer: {label}"
    );
    let n = usize::from(u16::from_le_bytes([raw[14], raw[15]]));
    let chain = &raw[40..40 + n];
    ensure!(
        chain.is_ascii(),
        "non-ASCII chain in RomFS trailer: {label}"
    );
    Ok(Info {
        has_trailer: true,
        version: 1,
        gfx_api: Some(["nvn", "vulkan", "gl"][usize::from(raw[12]) - 1]),
        flags: raw[13],
        multi_program: raw[13] & 1 != 0,
        chain: std::str::from_utf8(chain)?.to_owned(),
        base_romfs_size: end,
        msl_offset: word(&raw, 24),
        msl_size: word(&raw, 32),
        file_size: size,
        files: None,
    })
}

type Row = [u8; ENTRY];

struct Index {
    data: Vec<u8>,
    count: usize,
}

impl Index {
    fn read(file: &File, offset: u64, size: u64, label: &str) -> Result<Self> {
        ensure!(
            size >= HEADER
                && offset
                    .checked_add(size)
                    .is_some_and(|n| n <= i64::MAX as u64),
            "invalid RomFS slice bounds: {label}"
        );
        let mut header = [0; HEADER as usize];
        file.read_exact_at(&mut header, offset)
            .with_context(|| format!("not a RomFS image: {label}"))?;
        let (at, len, count) = (word(&header, 8), word(&header, 16), word(&header, 24));
        ensure!(
            &header[..8] == MAGIC
                && (1..=u32::MAX as u64).contains(&count)
                && at >= HEADER
                && at <= size
                && len == size - at
                && count <= len / ENTRY as u64,
            "incomplete or invalid RomFS image: {label}"
        );
        ensure!(
            offset + size <= file.metadata()?.len(),
            "incomplete RomFS index: {label}"
        );
        ensure!(len <= MAX_INDEX, "RomFS index too large: {label}");
        let mut data = Vec::new();
        data.try_reserve_exact(len as usize)?;
        data.resize(len as usize, 0);
        file.read_exact_at(&mut data, offset + at)
            .with_context(|| format!("incomplete RomFS index: {label}"))?;
        let index = Self {
            data,
            count: count as usize,
        };
        if romfs::validate(&index.data, index.count, at).is_none() {
            bail!("{}: {label}", index.reason(at));
        }
        Ok(index)
    }

    fn rows(&self) -> &[Row] {
        self.data[..self.count * ENTRY].as_chunks::<ENTRY>().0
    }

    fn name(&self, row: &Row) -> Option<&[u8]> {
        let start =
            self.count * ENTRY + u32::from_le_bytes(row[16..20].try_into().unwrap()) as usize;
        let len = usize::from(u16::from_le_bytes([row[20], row[21]]));
        self.data.get(start..start + len)
    }

    // Preserve the public diagnostics on failure. The shared host validator
    // alone decides acceptance, and valid images never take this second pass.
    fn reason(&self, limit: u64) -> String {
        let rows = self.rows();
        if rows[0][22] != 0 || rows[0][20..22] != [0, 0] {
            return "invalid RomFS root entry".into();
        }
        let mut next = 1;
        for (i, row) in rows.iter().enumerate() {
            let name = self.name(row);
            if name.is_none() || row[22] > 1 || row[23] > row[22] {
                return format!("invalid RomFS entry {i}");
            }
            let name = name.unwrap();
            if i > 0
                && (name.is_empty()
                    || name.len() > 768
                    || name.contains(&0)
                    || name.contains(&b'/')
                    || matches!(name, b"." | b".."))
            {
                return "invalid RomFS entry name".into();
            }
            let (a, b) = (word(row, 0), word(row, 8));
            if row[22] == 1 {
                if a < HEADER || a > limit || b > limit - a {
                    return "invalid RomFS file range".into();
                }
            } else {
                if a != next || a <= i as u64 || a > self.count as u64 || b > self.count as u64 - a
                {
                    return "invalid RomFS directory tree".into();
                }
                next += b;
            }
        }
        if next != self.count as u64 {
            return "unreachable RomFS entries".into();
        }
        "unsorted or duplicate RomFS names".into()
    }

    // Visit siblings in reverse order to match the source module's LIFO
    // traversal. Keep one path buffer, even when many siblings share a prefix.
    fn visit(&self, mut handle: impl FnMut(&[u8], bool, u64, u64) -> Result<()>) -> Result<()> {
        let rows = self.rows();
        let mut stack = vec![(0, 0)];
        let mut path = Vec::new();
        while let Some((i, prefix)) = stack.pop() {
            let row = &rows[i];
            path.truncate(prefix);
            if prefix > 0 {
                path.push(b'/');
            }
            path.extend_from_slice(self.name(row).unwrap());
            let (a, b) = (word(row, 0), word(row, 8));
            if row[22] == 0 {
                if i != 0 {
                    handle(&path, true, 0, 0)?;
                }
                stack.extend((a..a + b).map(|child| (child as usize, path.len())));
            } else {
                handle(&path, false, a, b)?;
            }
        }
        Ok(())
    }

    fn listing(&self) -> Result<Vec<u8>> {
        let mut out = b"[true,[".to_vec();
        self.visit(|path, dir, offset, size| {
            // Deep directory chains can expand a small on-disk index into
            // a much larger list. Bound the materialized response as well.
            ensure!(
                out.len() + path.len() <= MAX_INDEX as usize,
                "RomFS listing too large"
            );
            if out.last() != Some(&b'[') {
                out.push(b',');
            }
            if let Ok(s) = std::str::from_utf8(path) {
                serde_json::to_writer(&mut out, &(s, dir, offset, size))?;
            } else {
                // Python uses surrogateescape. Send raw bytes only for those
                // uncommon names that cannot travel in a JSON string.
                serde_json::to_writer(&mut out, &(path, dir, offset, size))?;
            }
            Ok(())
        })?;
        out.extend_from_slice(b"]]");
        Ok(out)
    }
}

fn inspect(file: &File, label: &str) -> Result<(Info, Option<Index>)> {
    let size = file.metadata()?.len();
    let mut head = [0; HEADER as usize];
    ensure!(
        file.read_exact_at(&mut head, 0).is_ok() && &head[..8] == MAGIC,
        "not a RomFS image: {label}"
    );
    let mut info = bounds(file, size, word(&head, 8), word(&head, 16), label)?;
    let index = if info.has_trailer {
        let index = Index::read(
            file,
            info.msl_offset,
            info.msl_size,
            &format!("{label} [msl trailer]"),
        )?;
        info.files = Some(index.rows().iter().filter(|row| row[22] == 1).count());
        Some(index)
    } else {
        info.files = Some(0);
        None
    };
    Ok((info, index))
}

#[derive(Serialize)]
struct Extracted {
    #[serde(flatten)]
    info: Info,
    out_dir: PathBuf,
    extracted_files: usize,
    extracted_bytes: u64,
}

struct Payload {
    rel: PathBuf,
    start: u64,
    size: u64,
}

fn directory(path: &Path) -> Result<File> {
    Ok(File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(path)?)
}

fn component(name: &Path) -> Result<CString> {
    Ok(CString::new(
        name.file_name()
            .context("Missing shader name")?
            .as_encoded_bytes(),
    )?)
}

// Directory handles pin the parent during each mutation. Neither a replaced
// directory nor a leftover .part link can redirect a write.
fn create_directory(path: &Path) -> Result<()> {
    let parent = directory(path.parent().context("Missing directory parent")?)?;
    let name = component(path)?;
    // SAFETY: parent is open and name is a single checked component.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o777) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error.into());
        }
        directory(path)?;
    }
    Ok(())
}

struct Partial<'a> {
    parent: &'a File,
    name: CString,
    published: bool,
}

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        if !self.published {
            // SAFETY: unlink only the pending single-component name under
            // the original directory handle, which outlives this guard.
            unsafe {
                libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}

fn write_file(
    file: &File,
    parent: &File,
    path: &Path,
    item: &Payload,
    buffer: &mut [u8],
    label: &str,
) -> Result<()> {
    let name = component(path)?;
    let temp = CString::new(format!("{}.part.{}", name.to_str()?, std::process::id()))?;
    let fd = parent.as_raw_fd();
    // SAFETY: the descriptor and NUL-terminated name are valid. O_EXCL
    // prevents a stale temporary file from being opened or truncated.
    let raw = unsafe {
        libc::openat(
            fd,
            temp.as_ptr(),
            libc::O_WRONLY | libc::O_CLOEXEC | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o666 as libc::c_int,
        )
    };
    if raw < 0 {
        let error = io::Error::last_os_error();
        let part = path.with_file_name(temp.to_str()?);
        ensure!(
            !part.is_symlink(),
            "refusing to write through symlink {}: {label}",
            part.display()
        );
        return Err(error.into());
    }
    // SAFETY: openat returned a new owned descriptor.
    let mut out = unsafe { File::from_raw_fd(raw) };
    let mut partial = Partial {
        parent,
        name: temp,
        published: false,
    };
    let mut done = 0;
    while done < item.size {
        let n = (item.size - done).min(buffer.len() as u64) as usize;
        file.read_exact_at(&mut buffer[..n], item.start + done)
            .with_context(|| {
                format!(
                    "unexpected EOF reading '{}' from RomFS trailer: {label}",
                    item.rel.display()
                )
            })?;
        out.write_all(&buffer[..n])?;
        done += n as u64;
    }
    drop(out);
    ensure!(
        !path.is_symlink(),
        "refusing to overwrite symlink {}: {label}",
        path.display()
    );
    // SAFETY: both names are single components in the pinned directory.
    if unsafe { libc::renameat(fd, partial.name.as_ptr(), fd, name.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    partial.published = true;
    Ok(())
}

fn check_destination(
    root: &Path,
    rel: &Path,
    is_dir: bool,
    source: &Metadata,
    label: &str,
) -> Result<()> {
    let path = root.join(rel);
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        !meta.is_symlink(),
        "symlink component forbidden in extraction path {}: {label} [msl trailer]",
        path.display()
    );
    ensure!(
        (meta.dev(), meta.ino()) != (source.dev(), source.ino()),
        "refusing to overwrite the source image {}: {label}",
        path.display()
    );
    if is_dir {
        ensure!(
            meta.is_dir(),
            "cannot overwrite file with directory {}: {label}",
            path.display()
        );
    } else {
        ensure!(
            !meta.is_dir(),
            "cannot overwrite directory with file {}: {label}",
            path.display()
        );
    }
    Ok(())
}

fn extract(
    file: &File,
    label: &str,
    out: &Path,
    absolute: PathBuf,
    entries: usize,
    bytes: u64,
) -> Result<Extracted> {
    ensure!(
        !out.as_os_str().is_empty() && !out.as_os_str().as_encoded_bytes().contains(&0),
        "invalid extraction output directory"
    );
    let (info, index) = inspect(file, label)?;
    let index = index.with_context(|| format!("no DMMSLTR1 shader trailer in {label}"))?;
    ensure!(
        !out.is_symlink(),
        "extraction output directory must not be a symlink: {}",
        out.display()
    );
    ensure!(
        !out.exists() || out.is_dir(),
        "extraction output path is not a directory: {}",
        out.display()
    );
    let limit = entries.min(MAX_ENTRIES);
    let max_bytes = bytes.min(MAX_BYTES);
    ensure!(
        index.count - 1 <= limit,
        "RomFS trailer exceeds entry quota ({} > {limit}): {label}",
        index.count - 1
    );
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut total = 0;
    let mut max_chunk = 0;
    index.visit(|path, dir, start, size| {
        let name = std::str::from_utf8(path)
            .with_context(|| format!("non-UTF-8 path in RomFS trailer: {label} [msl trailer]"))?;
        ensure!(
            !name.contains(['\\', ':']),
            "unsafe relative path '{}' in RomFS trailer: {label} [msl trailer]",
            name.replace('\\', "\\\\")
        );
        ensure!(
            name.len() < libc::PATH_MAX as usize,
            "RomFS trailer path too long: {label}"
        );
        if dir {
            dirs.push(PathBuf::from(name));
        } else {
            ensure!(
                size <= max_bytes - total,
                "RomFS trailer exceeds byte quota ({max_bytes} bytes): {label}"
            );
            total += size;
            max_chunk = max_chunk.max(size.min(CHUNK));
            files.push(Payload {
                rel: name.into(),
                start: info.msl_offset + start,
                size,
            });
        }
        Ok(())
    })?;
    drop(index);
    fs::create_dir_all(out)?;
    let root = out.canonicalize()?;
    let source = file.metadata()?;
    ensure!(
        source.len() == info.file_size,
        "RomFS image size changed during extraction: {label}"
    );
    // Each prefix is a separate validated directory entry. Check all parents
    // before children, and all destinations before creating any descendants.
    dirs.sort_unstable();
    files.sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    for rel in &dirs {
        check_destination(&root, rel, true, &source, label)?;
    }
    for item in &files {
        check_destination(&root, &item.rel, false, &source, label)?;
    }
    for rel in &dirs {
        create_directory(&root.join(rel))?;
    }
    files.sort_unstable_by(|a, b| a.start.cmp(&b.start).then_with(|| a.rel.cmp(&b.rel)));
    let mut buffer = vec![0; max_chunk as usize];
    let mut current = None;
    for item in &files {
        let dest = root.join(&item.rel);
        let parent = dest.parent().context("Missing extraction parent")?;
        if current
            .as_ref()
            .is_none_or(|(p, _): &(PathBuf, File)| p != parent)
        {
            current = Some((parent.to_owned(), directory(parent)?));
        }
        write_file(
            file,
            &current.as_ref().unwrap().1,
            &dest,
            item,
            &mut buffer,
            label,
        )?;
    }
    ensure!(
        file.metadata()?.len() == info.file_size,
        "RomFS image size changed during extraction: {label}"
    );
    Ok(Extracted {
        info,
        out_dir: absolute,
        extracted_files: files.len(),
        extracted_bytes: total,
    })
}

fn reply(value: impl Serialize) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(true, value))?)
}

fn request(fd: i32, input: &[u8]) -> Result<Vec<u8>> {
    let (label, action): (String, Request) = serde_json::from_slice(input)?;
    // SAFETY: fcntl validates fd and duplicates it without transferring the
    // Python file object's ownership. All reads use pread on the duplicate.
    let raw = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: successful F_DUPFD_CLOEXEC returned a new owned descriptor.
    let file = unsafe { File::from_raw_fd(raw) };
    match action {
        Request::Bounds {
            size,
            offset,
            length,
        } => {
            let info = bounds(&file, size, offset, length, &label)?;
            reply(info.has_trailer.then_some(info))
        }
        Request::Slice {
            offset,
            length,
            list,
        } => {
            let index = Index::read(&file, offset, length, &label)?;
            if list { index.listing() } else { reply(()) }
        }
        Request::Inspect => reply(inspect(&file, &label)?.0),
        Request::Extract {
            out,
            absolute,
            entries,
            bytes,
        } => reply(extract(&file, &label, &out, absolute, entries, bytes)?),
    }
}

/// # Safety
/// The request must be a live NUL-terminated string for the duration of the
/// call. Free a non-null response once with feo_msl_trailer_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_msl_trailer(fd: i32, input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: input is borrowed only until this function returns.
        let data = unsafe { CStr::from_ptr(input) }.to_bytes();
        let bytes = match request(fd, data) {
            Ok(result) => result,
            Err(e) => serde_json::to_vec(&(false, e.to_string())).ok()?,
        };
        CString::new(bytes).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// The pointer must be null or the unmodified response to feo_msl_trailer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_msl_trailer_free(reply: *mut c_char) {
    if !reply.is_null() {
        // SAFETY: the original allocation is returned exactly once.
        drop(unsafe { CString::from_raw(reply) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Seek, os::unix::fs::symlink};

    #[test]
    fn interrupted_payload_preserves_previous_good_file_and_position() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let parent = directory(&root)?;
        let dest = root.join("shader");
        let partial = root.join(format!("shader.part.{}", std::process::id()));
        fs::write(&dest, b"previous")?;
        let mut source = tempfile::tempfile()?;
        source.write_all(b"headpayload")?;
        let mut item = Payload {
            rel: "shader".into(),
            start: 4,
            size: 8,
        };
        let copy = |item: &Payload| write_file(&source, &parent, &dest, item, &mut [0; 3], "image");
        assert!(
            copy(&item)
                .unwrap_err()
                .to_string()
                .contains("unexpected EOF")
        );
        assert_eq!(fs::read(&dest)?, b"previous");
        assert!(!partial.exists());

        item.size = 7;
        symlink(&dest, &partial)?;
        assert!(copy(&item).unwrap_err().to_string().contains("symlink"));
        assert_eq!(fs::read(&dest)?, b"previous");
        fs::remove_file(&partial)?;
        fs::write(&partial, b"unowned")?;
        assert!(copy(&item).is_err());
        assert_eq!(fs::read(&partial)?, b"unowned");
        fs::remove_file(&partial)?;

        copy(&item)?;
        assert_eq!(fs::read(&dest)?, b"payload");
        item.size = 0;
        copy(&item)?;
        assert_eq!(fs::metadata(&dest)?.len(), 0);
        assert!(!partial.exists());
        assert_eq!(source.stream_position()?, 11);
        Ok(())
    }

    #[test]
    fn malformed_request_cannot_take_the_callers_file() -> Result<()> {
        let mut source = tempfile::tempfile()?;
        source.write_all(b"short")?;
        let fd = source.as_raw_fd();
        let request_bytes = br#"["input",{"op":"inspect"}]"#;
        for _ in 0..200 {
            assert!(request(-1, request_bytes).is_err());
            assert!(request(fd, b"{").is_err());
            assert_eq!(
                request(fd, request_bytes).unwrap_err().to_string(),
                "not a RomFS image: input"
            );
        }
        assert_eq!(source.stream_position()?, 5);
        Ok(())
    }

    #[test]
    fn truncated_index_rejected_before_allocation() -> Result<()> {
        let mut source = tempfile::tempfile()?;
        source.write_all(MAGIC)?;
        for value in [HEADER, MAX_INDEX, 1] {
            source.write_all(&value.to_le_bytes())?;
        }
        assert_eq!(
            Index::read(&source, 0, HEADER + MAX_INDEX, "short")
                .err()
                .unwrap()
                .to_string(),
            "incomplete RomFS index: short"
        );
        Ok(())
    }
}
