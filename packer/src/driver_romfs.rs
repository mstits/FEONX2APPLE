//! Installed driver's native RomFS defaults. Only the index and changed
//! payloads are resident. Preserve the old payload offsets and append all
//! changes before writing one new index into the driver's private clone.
#[path = "../../native/romfs.rs"]
mod romfs;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    fs::OpenOptions,
    io::{Seek, SeekFrom, Write},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    panic::catch_unwind,
    path::{Path, PathBuf},
    ptr, slice,
};

const COMMAND: &str = "bin/commandline.txt";
const SCRIPT: &str = "script/lua/bin/release/main/main.blua";
const DESCRIPTOR: &str = "arc/data.trpfd";
const ADAPTERS: [&str; 6] = ["feral", "kt", "ini", "basil", "ue3", "gro"];
const WIDTH: usize = 24;
type Row = [u8; WIDTH];

#[derive(Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum Request {
    Discover(Discovery),
    Settings { text: String, adapter: String },
    Write(WritePlan),
}

#[derive(Deserialize)]
struct Discovery {
    repo: PathBuf,
    app: u64,
    alias: Option<PathBuf>,
    image: bool,
    overlay: bool,
    present: Vec<String>,
    files: Vec<String>,
}

// pathlib rglob follows individual files but does not descend into symlink
// directories. PathBuf ordering compares path components just like Path.
fn inventory(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            } else if path.is_file() {
                files.push(path.strip_prefix(root)?.to_owned());
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

impl Discovery {
    fn plan(self) -> Result<Value> {
        let title = format!("{:016X}", self.app);
        let primary = self.repo.join("dm/games").join(&title);
        let mut profiles = vec![primary.clone()];
        if let Some(alias) = self.alias
            && alias != primary
            && !matches!((primary.canonicalize(), alias.canonicalize()), (Ok(a), Ok(b)) if a == b)
        {
            profiles.push(alias);
        }
        // The profile's optional loose files and its first adapter table
        // are independent. A local table outranks every table in the alias.
        let defaults = profiles
            .iter()
            .map(|p| p.join("romfs_defaults"))
            .find(|path| path.is_dir())
            .unwrap_or_else(|| primary.join("romfs_defaults"));
        let files = inventory(&defaults)?;
        let adapter = profiles.iter().find_map(|dir| {
            ADAPTERS.iter().find_map(|name| {
                let path = dir.join(format!("{name}_defaults.tsv"));
                path.is_file().then_some((*name, path))
            })
        });
        let exists = |name: &str| self.present.iter().any(|p| p == name);
        let file = |name: &str| self.files.iter().any(|p| p == name);
        let red = self.image
            && !exists(COMMAND)
            && !defaults.join(COMMAND).is_file()
            && file("commandline.txt")
            && file("bin/gameconf.cfg")
            && file("content/content0/shaderswitch2.cache");
        let trinity = self.overlay
            && self.image
            && file("arc/data.trpfs")
            && file(DESCRIPTOR)
            && !exists(SCRIPT)
            && !exists("config/trinity_config/data.trowc");
        if files.is_empty() && adapter.is_none() && !red && !trinity {
            return Ok(Value::Null);
        }
        let mut names = files.clone();
        let mut tools = Vec::new();
        if red {
            names.push(COMMAND.into());
        }
        if trinity {
            names.extend([PathBuf::from(DESCRIPTOR), SCRIPT.into()]);
            tools.extend(
                ["trinity_steps.py", "shader_split.py"]
                    .map(|name| self.repo.join("dm/gfx/tools").join(name)),
            );
        }
        Ok(json!({
            "title":title, "adapter":adapter, "defaults":defaults, "files":files,
            "names":names, "tools":tools, "red":red, "trinity":trinity
        }))
    }
}

fn settings(text: &str, adapter: &str) -> Value {
    let rows = text
        .split([
            '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
            '\u{2029}',
        ])
        .filter(|s| !s.starts_with('#') && !s.trim().is_empty())
        .map(|s| s.split('\t').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let count = rows
        .len()
        .saturating_sub(usize::from(!matches!(adapter, "feral" | "kt")));
    json!([rows, count])
}

fn word(row: &Row, at: usize) -> u64 {
    u64::from_le_bytes(row[at..at + 8].try_into().unwrap())
}

fn set(row: &mut Row, at: usize, n: u64) {
    row[at..at + 8].copy_from_slice(&n.to_le_bytes());
}

struct Index {
    rows: Vec<Row>,
    pool: Vec<u8>,
}

impl Index {
    fn parse(index: &[u8], count: usize, limit: u64) -> Result<Self> {
        ensure!(
            romfs::validate(index, count, limit).is_some(),
            "Invalid RomFS index"
        );
        let (data, pool) = index.split_at(count * WIDTH);
        Ok(Self {
            rows: data.as_chunks::<WIDTH>().0.to_vec(),
            pool: pool.to_vec(),
        })
    }

    fn name(&self, row: &Row) -> &[u8] {
        let at = u32::from_le_bytes(row[16..20].try_into().unwrap()) as usize;
        let len = u16::from_le_bytes([row[20], row[21]]) as usize;
        &self.pool[at..at + len]
    }

    fn locate(&self, parent: usize, name: &[u8]) -> Result<Result<usize, usize>> {
        let dir = &self.rows[parent];
        ensure!(dir[22] == 0, "Not a RomFS directory");
        let start = word(dir, 0) as usize;
        let end = start + word(dir, 8) as usize;
        Ok(self.rows[start..end]
            .binary_search_by(|r| self.name(r).cmp(name))
            .map(|at| start + at)
            .map_err(|at| start + at))
    }

    fn replace(&mut self, key: usize, offset: u64, size: usize) -> Result<()> {
        let row = self
            .rows
            .get_mut(key)
            .context("Invalid RomFS replacement")?;
        ensure!(
            row[22..] == [1, 0],
            "RomFS replacement needs an intact file"
        );
        set(row, 0, offset);
        set(row, 8, size as u64);
        Ok(())
    }

    fn insert(
        &mut self,
        parent: usize,
        at: usize,
        name: &[u8],
        payload: Option<(u64, usize)>,
    ) -> Result<()> {
        ensure!(
            !name.is_empty()
                && name.len() <= 768
                && name != b"."
                && name != b".."
                && !name.contains(&0)
                && !name.contains(&b'\\')
                && !name.contains(&b'/'),
            "invalid name for a RomFS entry"
        );
        ensure!(
            self.rows.len() < u32::MAX as usize,
            "RomFS entry count overflow"
        );
        let mut row = [0; WIDTH];
        row[16..20].copy_from_slice(&u32::try_from(self.pool.len())?.to_le_bytes());
        row[20..22].copy_from_slice(&(name.len() as u16).to_le_bytes());
        self.pool.extend_from_slice(name);
        // Breadth-first numbering. A newly inserted empty directory shares
        // the start of the next directory's child range, even when empty.
        let dir = &mut self.rows[parent];
        let count = word(dir, 8);
        set(dir, 8, count + 1);
        for later in &mut self.rows[parent + 1..] {
            if later[22] == 0 {
                let first = word(later, 0);
                set(later, 0, first + 1);
            }
        }
        if let Some((offset, size)) = payload {
            set(&mut row, 0, offset);
            set(&mut row, 8, size as u64);
            row[22] = 1;
        } else {
            let child = self.rows[at..]
                .iter()
                .find(|r| r[22] == 0)
                .map_or(self.rows.len() as u64 + 1, |r| word(r, 0));
            set(&mut row, 0, child);
        }
        self.rows.insert(at, row);
        Ok(())
    }

    fn add(&mut self, path: &str, make_dirs: bool, offset: u64, size: usize) -> Result<()> {
        let mut parts = path.split('/').peekable();
        let mut parent = 0;
        while let Some(name) = parts.next() {
            let last = parts.peek().is_none();
            match self.locate(parent, name.as_bytes())? {
                Ok(_) if last => bail!("{name}"),
                Ok(key) => parent = key,
                Err(at) => {
                    ensure!(last || make_dirs, "Missing RomFS directory {name}");
                    self.insert(parent, at, name.as_bytes(), last.then_some((offset, size)))?;
                    parent = at;
                }
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct WritePlan {
    staged: PathBuf,
    count: usize,
    replacements: Vec<usize>,
    additions: Vec<String>,
    trinity: bool,
    settings: usize,
    paths: Vec<String>,
    changes: usize,
}

impl WritePlan {
    fn write(self, buffers: &[&[u8]]) -> Result<Value> {
        let (index, data) = buffers.split_first().context("Missing source index")?;
        ensure!(
            self.replacements.len() + self.additions.len() == data.len()
                && self.changes <= self.replacements.len(),
            "Invalid defaults payload count"
        );
        let mut out = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.staged)?;
        let meta = out.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "Expected a private RomFS copy"
        );
        let mut header = [0; 32];
        out.read_exact_at(&mut header, 0)?;
        let number = |at| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
        let (start, size, count) = (number(8), number(16), number(24));
        ensure!(
            &header[..8] == b"DMROMFS1"
                && self.count as u64 == count
                && size == index.len() as u64
                && start <= meta.len()
                && size <= meta.len() - start,
            "RomFS changed while cloning"
        );
        let base_end = start + size;
        if base_end != meta.len() {
            ensure!(meta.len() - base_end >= 64, "Truncated RomFS trailer");
            let mut footer = [0; 64];
            out.read_exact_at(&mut footer, meta.len() - 64)?;
            ensure!(
                romfs::valid_trailer(&footer, base_end, meta.len() - 64) && footer[40..].is_ascii(),
                "Invalid RomFS trailer"
            );
        }
        let mut entries = Index::parse(index, self.count, start)?;
        // Match the original writer's relocation point for images with an
        // appended trailer as well as ordinary images ending at the index.
        let mut offset = meta.len() - size;
        out.seek(SeekFrom::Start(offset))?;
        for (i, bytes) in data.iter().enumerate() {
            if let Some(&key) = self.replacements.get(i) {
                entries.replace(key, offset, bytes.len())?;
            } else {
                let path = &self.additions[i - self.replacements.len()];
                entries.add(path, self.trinity && path == SCRIPT, offset, bytes.len())?;
            }
            offset = offset
                .checked_add(bytes.len() as u64)
                .context("RomFS size overflow")?;
            out.write_all(bytes)?;
        }
        let rows = entries.rows.as_flattened();
        let length = (rows.len() + entries.pool.len()) as u64;
        out.write_all(rows)?;
        out.write_all(&entries.pool)?;
        header[8..16].copy_from_slice(&offset.to_le_bytes());
        header[16..24].copy_from_slice(&length.to_le_bytes());
        header[24..].copy_from_slice(&(entries.rows.len() as u64).to_le_bytes());
        out.write_all_at(&header, 0)?;
        let mut messages = Vec::new();
        if self.changes > 0 {
            let location = if let [one] = self.paths.as_slice() {
                one.clone()
            } else {
                format!("{} config archives", self.paths.len())
            };
            messages.push(format!(
                "game defaults: applied {} native settings in {location}",
                self.settings
            ));
        }
        messages.extend(
            self.additions
                .iter()
                .map(|p| format!("game defaults: added {p}")),
        );
        Ok(json!(messages))
    }
}

// Buffers borrowed from ctypes for this call. Binary payloads never go
// through JSON and can contain arbitrary bytes, including embedded NULs.
#[repr(C)]
pub struct Buffer {
    bytes: *const u8,
    len: usize,
}

fn request(input: &[u8], buffers: &[&[u8]]) -> Result<Value> {
    match serde_json::from_slice(input)? {
        Request::Discover(plan) => plan.plan(),
        Request::Settings { text, adapter } => Ok(settings(&text, &adapter)),
        Request::Write(plan) => plan.write(buffers),
    }
}

/// # Safety
/// `input` is a live NUL-terminated JSON string. `buffers` addresses `count`
/// initialized descriptors, each referencing its stated number of immutable
/// bytes until return. Release each non-null reply with feo_driver_romfs_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_driver_romfs(
    input: *const c_char,
    buffers: *const Buffer,
    count: usize,
) -> *mut c_char {
    if input.is_null()
        || count > isize::MAX as usize / size_of::<Buffer>()
        || (count > 0 && buffers.is_null())
    {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: all slices are call-local borrows of the caller's buffers.
        let input = unsafe { CStr::from_ptr(input) }.to_bytes();
        let mut data = Vec::new();
        if count > 0 {
            for buf in unsafe { slice::from_raw_parts(buffers, count) } {
                if buf.bytes.is_null() || buf.len > isize::MAX as usize {
                    return None;
                }
                data.push(unsafe { slice::from_raw_parts(buf.bytes, buf.len) });
            }
        }
        let reply = match request(input, &data) {
            Ok(value) => serde_json::to_vec(&(true, value)),
            Err(e) => serde_json::to_vec(&(false, e.to_string())),
        };
        CString::new(reply.ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `value` must be null or a live, unmodified reply from feo_driver_romfs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_driver_romfs_free(value: *mut c_char) {
    if !value.is_null() {
        // SAFETY: the caller returns sole ownership of this string.
        drop(unsafe { CString::from_raw(value) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_root() -> Result<Index> {
        let mut row = [0; WIDTH];
        set(&mut row, 0, 1);
        Index::parse(&row, 1, 32)
    }

    #[test]
    fn insertion_preserves_directory_ranges_and_original_offsets() -> Result<()> {
        for i in 0..256 {
            let mut index = empty_root()?;
            for n in 0..i % 11 {
                index.add(&format!("f{n}/keep"), true, 32, 2)?;
            }
            let data = format!("file{:03}", 255 - i);
            index.add(&data, false, 34, 0)?;
            index.add(SCRIPT, true, 34, i)?;
            index.add("script/lua/a", false, (34 + i) as u64, 4)?;
            let mut bytes = index.rows.as_flattened().to_vec();
            bytes.extend_from_slice(&index.pool);
            let checked = Index::parse(&bytes, index.rows.len(), (38 + i) as u64)?;
            for row in &checked.rows {
                if checked.name(row) == b"keep" {
                    assert_eq!((word(row, 0), word(row, 8)), (32, 2));
                }
            }
            assert!(index.add(SCRIPT, true, 32, 2).is_err());
            assert!(index.add("missing/child", false, 32, 2).is_err());
            assert!(index.add(&format!("{data}/child"), false, 32, 2).is_err());
        }
        Ok(())
    }

    #[test]
    fn invalid_indexes_and_damaged_replacements_fail() -> Result<()> {
        let mut index = empty_root()?;
        assert!(Index::parse(&[], 1, 32).is_err());
        assert!(Index::parse(&[0; WIDTH], 1, 32).is_err());
        assert!(index.replace(0, 32, 1).is_err());
        index.add("damaged", false, 32, 1)?;
        index.rows[1][23] = 1;
        assert!(index.replace(1, 33, 2).is_err());
        assert!(index.replace(2, 33, 2).is_err());
        for invalid in ["", ".", "..", "foo\\bar", "a\0b"] {
            assert!(index.add(invalid, false, 33, 2).is_err());
        }
        Ok(())
    }
}
