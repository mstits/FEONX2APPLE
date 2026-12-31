// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Read-only archive overlays (hle_fs.c and arh1.h). A .arh index and the
// corresponding .ard share one immutable snapshot. Reads pin it across
// eviction, close and unmount, including the underlying file or RomFS image.
use super::*;
use std::{
    collections::VecDeque,
    fs::{File, metadata, read_dir},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt},
        },
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const HEADER: usize = 48;
const ROW: usize = 24;

fn word(row: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(row[offset..offset + 4].try_into().unwrap())
}

// Each trie edge names its parent. A negative next offset ends the path
// with a suffix and a file ID in the strings pool. Read just the nodes and
// suffixes needed by the overlay, keeping the on-disk index intact.
struct Index<'a> {
    mask: u32,
    strings: &'a [u8],
    nodes: &'a [[u8; 8]],
    table: &'a [[u8; ROW]],
    table_start: usize,
}

impl<'a> Index<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < HEADER || !bytes.starts_with(b"arh1") {
            return None;
        }
        let field = |at| word(bytes, at) as usize;
        let strings = bytes.get(field(12)..field(12) + field(16))?;
        let (nodes, tail) = bytes
            .get(field(20)..field(20) + field(24))?
            .as_chunks::<8>();
        if nodes.is_empty() || !tail.is_empty() {
            return None;
        }
        let table_start = field(28);
        let table = bytes
            .get(table_start..table_start + ROW * field(32))?
            .as_chunks::<ROW>()
            .0;
        Some(Self {
            mask: word(bytes, 36) ^ 0xf3f3_5353,
            strings,
            nodes,
            table,
            table_start,
        })
    }

    fn id(&self, mut path: &[u8]) -> Option<u32> {
        let mut node = 0;
        let start = loop {
            let next = (word(&self.nodes[node], 0) ^ self.mask) as i32;
            if next < 0 {
                break next.unsigned_abs() as usize;
            }
            let (&c, rest) = path.split_first()?;
            if !c.is_ascii() {
                return None;
            }
            let child = next as usize ^ c as usize;
            if (word(self.nodes.get(child)?, 4) ^ self.mask) as usize != node {
                return None;
            }
            node = child;
            path = rest;
        };
        let end = start + path.len();
        if end + 5 > self.strings.len() {
            return None;
        }
        // A partial word at the end of the pool is stored literally.
        let complete = self.strings.len() & !3;
        let mask = self.mask.to_le_bytes();
        let byte = |i: usize| self.strings[i] ^ if i < complete { mask[i & 3] } else { 0 };
        if byte(end) != 0 || path.iter().enumerate().any(|(i, &c)| c != byte(start + i)) {
            return None;
        }
        Some(u32::from_le_bytes(std::array::from_fn(|i| {
            byte(end + 1 + i)
        })))
    }

    fn entry(&self, path: &[u8]) -> Option<usize> {
        let id = self
            .id(path)
            .or_else(|| self.id(&path.to_ascii_lowercase()))?;
        // Sequential IDs are the common case. Respect a permuted file table.
        if self
            .table
            .get(id as usize)
            .is_some_and(|e| word(e, 20) == id)
        {
            Some(id as usize)
        } else {
            self.table.iter().position(|e| word(e, 20) == id)
        }
    }
}

// Follow links as FTS_LOGICAL does, skipping only cycles in the current
// ancestry so that two paths may legitimately refer to the same directory.
// Keep depth on the heap and preserve the filesystem's directory order.
fn walk(top: &Path, mut visit: impl FnMut(PathBuf, u64) -> Option<()>) -> Option<()> {
    let (Ok(stat), Ok(dir)) = (metadata(top), read_dir(top)) else {
        return Some(());
    };
    let mut stack = vec![((stat.dev(), stat.ino()), dir)];
    while let Some((_, dir)) = stack.last_mut() {
        let Some(item) = dir.next() else {
            stack.pop();
            continue;
        };
        let Ok(item) = item else { continue };
        if item.file_name().as_bytes().starts_with(b".") {
            continue;
        }
        let path = item.path();
        let Ok(stat) = metadata(&path) else { continue };
        if stat.is_dir() {
            let identity = (stat.dev(), stat.ino());
            if !stack.iter().any(|(id, _)| *id == identity)
                && let Ok(dir) = read_dir(&path)
            {
                stack.push((identity, dir));
            }
        } else if stat.is_file() {
            visit(path, stat.len())?;
        }
    }
    Some(())
}

fn roots(overlay: &[u8]) -> Vec<Vec<u8>> {
    let mut dirs = Vec::new();
    let mut include = |spec: &[u8]| {
        for mut root in spec.split(|&c| c == b':').filter(|s| !s.is_empty()) {
            while root.len() > 1 && root.ends_with(b"/") {
                root = &root[..root.len() - 1];
            }
            if !dirs.iter().any(|r| r == root) {
                dirs.push(root.to_vec());
            }
        }
    };
    include(overlay);
    if let Some(spec) = std::env::var_os("DM_ROMFS_OVERLAY") {
        include(spec.as_bytes());
    }
    let mut addons = Vec::new();
    for (name, spec) in std::env::vars_os() {
        if let Some(num) = name.as_bytes().strip_prefix(b"DM_AOC_OVERLAY_")
            && !num.is_empty()
            && num.iter().all(u8::is_ascii_digit)
            && !spec.is_empty()
        {
            let index = num.iter().fold(0i64, |x, c| {
                x.saturating_mul(10).saturating_add((c - b'0') as i64)
            });
            addons.push((index, spec));
        }
    }
    addons.sort_by_key(|(idx, _)| *idx);
    for (_, spec) in addons {
        include(spec.as_bytes());
    }
    dirs
}

#[derive(PartialEq, Eq)]
struct Key {
    mount: usize,
    generation: u64,
    stem: Vec<u8>,
    roots_hash: u64,
}

enum Source {
    Directory {
        root: Vec<u8>,
        arh: Vec<u8>,
        ard: Vec<u8>,
    },
    Image {
        img: Arc<Image>,
        arh: ImageEntry,
        ard: ImageEntry,
    },
}

struct Request {
    key: Key,
    name: Vec<u8>,
    dirs: Vec<Vec<u8>>,
    source: Source,
    index: bool,
}

enum Base {
    File(File),
    Image(Arc<Image>, u64),
}

struct Member {
    start: u64,
    end: u64,
    file: PathBuf,
}

struct Pair {
    name: Vec<u8>,
    index: Vec<u8>,
    base: Base,
    base_len: u64,
    members: Vec<Member>,
}

fn is_archive(p: &[u8]) -> bool {
    p.len() >= 5 && (p.ends_with(b".arh") || p.ends_with(b".ard"))
}

fn exists(root: &[u8], rest: &[u8]) -> bool {
    root_path(root, rest).is_ok_and(|p| path(&p).exists())
}

fn read_index(file: &File, offset: u64, len: u64, label: &str) -> Option<Vec<u8>> {
    if !(HEADER as u64..=1 << 30).contains(&len) {
        return None;
    }
    // Check the magic before allocating what can be a large buffer.
    let mut magic = [0; 4];
    file.read_exact_at(&mut magic, offset).ok()?;
    if &magic != b"arh1" {
        return None;
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(len as usize).is_err() {
        log(format!(
            "[RED] fs archive {label}: out of memory reading index ({len} bytes)"
        ));
        return None;
    }
    bytes.resize(len as usize, 0);
    if file.read_exact_at(&mut bytes, offset).is_err() {
        log(format!("[RED] fs archive {label}: could not read index"));
        return None;
    }
    Some(bytes)
}

fn log(message: String) {
    if let Ok(text) = CString::new(message) {
        unsafe { dm_log(c"[dm] %s".as_ptr(), text.as_ptr()) };
    }
}

impl Request {
    fn lookup(p: &[u8]) -> Option<Self> {
        let (name, rest) = split_path(p).ok()?;
        if !is_archive(&rest) {
            return None;
        }
        let index = rest.ends_with(b".arh");
        let mut rest = rest.into_owned();
        rest.truncate(rest.len() - 4);
        if !rest.starts_with(b"/") {
            rest.insert(0, b'/');
        }
        if rest.len() >= 508 {
            return None;
        }
        let arh = [rest.as_slice(), b".arh"].concat();
        let ard = [rest.as_slice(), b".ard"].concat();
        let (mount, generation, overlay, source) = {
            let ms = MOUNTS.lock().unwrap();
            let mount = mounted(&ms, name)?;
            let m = &ms[mount];
            if !m.ro || m.txn_root.is_some() {
                return None;
            }
            for root in m.overlay.split(|&c| c == b':').filter(|s| !s.is_empty()) {
                if exists(root, &arh) || exists(root, &ard) {
                    return None;
                }
            }
            let source = if let Some(img) = &m.img {
                let entry = |rest| img.entry(img.find(rest).ok()?).filter(|e| e.file);
                Source::Image {
                    img: img.clone(),
                    arh: entry(&arh)?,
                    ard: entry(&ard)?,
                }
            } else {
                Source::Directory {
                    root: m.dir.clone(),
                    arh: root_path(&m.dir, &arh).ok()?,
                    ard: root_path(&m.dir, &ard).ok()?,
                }
            };
            (mount, m.mount_gen, m.overlay.clone(), source)
        };
        let dirs = roots(&overlay);
        if dirs.is_empty() {
            return None;
        }
        let mut roots_hash = 1469598103934665603u64;
        for dir in &dirs {
            for &c in dir.iter().chain([&0]) {
                roots_hash = (roots_hash ^ c as u64).wrapping_mul(1099511628211);
            }
        }
        Some(Self {
            key: Key {
                mount,
                generation,
                stem: rest,
                roots_hash,
            },
            name: name.to_vec(),
            dirs,
            source,
            index,
        })
    }

    fn loose(&self, full: &[u8]) -> bool {
        match &self.source {
            Source::Image { img, .. } => img.find(full).is_ok(),
            Source::Directory { root, .. } => exists(root, full),
        }
    }

    fn build(&self) -> Option<Arc<Pair>> {
        let stem = self.key.stem.as_slice();
        let name = [self.name.as_slice(), b":", stem].concat();
        let label = format!("{}.arh", String::from_utf8_lossy(&name));
        let mut bytes = match &self.source {
            Source::Directory { arh, ard, .. } => {
                let file = File::open(path(arh)).ok()?;
                let stat = file.metadata().ok()?;
                if !stat.is_file() || !path(ard).is_file() {
                    return None;
                }
                read_index(&file, 0, stat.len(), &label)?
            }
            Source::Image { img, arh, .. } => read_index(&img.file, arh.a, arh.b, &label)?,
        };
        let Some(index) = Index::parse(&bytes) else {
            log(format!(
                "[RED] fs archive {label}: not an ARH1 index the host can read"
            ));
            return None;
        };
        let dir = &stem[..stem.iter().rposition(|&c| c == b'/')?];
        let mut taken = Vec::new();
        taken.try_reserve_exact(index.table.len()).ok()?;
        taken.resize(index.table.len(), false);
        let mut files = Vec::new();
        let mut unmatched = 0;
        let mut first = Vec::new();
        let trace = fs_trace();
        for root in &self.dirs {
            let Ok(top) = root_path(root, dir) else {
                continue;
            };
            let top = path(&top);
            walk(top, |file, len| {
                let rel = file.strip_prefix(top).ok()?.as_os_str().as_bytes();
                let rel = [b"/", rel].concat();
                let full = [dir, &rel].concat();
                if is_archive(&full) && &full[..full.len() - 4] == stem {
                    return Some(());
                }
                let Some(row) = index.entry(&rel) else {
                    if unmatched == 0 {
                        first = rel;
                    }
                    unmatched += 1;
                    return Some(());
                };
                if taken[row] || self.loose(&full) {
                    return Some(());
                }
                // Empty files are commonly the result of a failed unpack.
                if len == 0 || len > u32::MAX as u64 {
                    let reason = if len == 0 { "empty" } else { "over 4 GB" };
                    log(format!(
                        "[RED] fs archive {label}: {} is {reason}, keeping the original member",
                        file.display()
                    ));
                    return Some(());
                }
                if trace {
                    log(format!(
                        "fs archive {label}: {} from {} ({len} bytes)",
                        String::from_utf8_lossy(&rel),
                        file.display()
                    ));
                }
                files.try_reserve(1).ok()?;
                taken[row] = true;
                files.push((row, file, len));
                Some(())
            })?;
        }
        if trace && unmatched != 0 {
            log(format!(
                "fs archive {label}: {unmatched} unmatched files (first: {})",
                String::from_utf8_lossy(&first)
            ));
        }
        if files.is_empty() {
            return None;
        }
        let (base, base_len) = match &self.source {
            Source::Directory { ard, .. } => {
                let file = File::open(path(ard)).ok()?;
                let stat = file.metadata().ok()?;
                if !stat.is_file() {
                    return None;
                }
                (Base::File(file), stat.len())
            }
            Source::Image { img, ard, .. } => (Base::Image(img.clone(), ard.a), ard.b),
        };
        let mut members = Vec::new();
        members.try_reserve_exact(files.len()).ok()?;
        let mut end = base_len;
        let mut added = 0u64;
        let table_start = index.table_start;
        for (row, file, len) in files {
            let start = end.checked_next_multiple_of(16)?;
            end = start.checked_add(len)?;
            let entry = &mut bytes[table_start + row * ROW..][..ROW];
            entry[..8].copy_from_slice(&start.to_le_bytes());
            entry[8..12].copy_from_slice(&(len as u32).to_le_bytes());
            entry[12..16].fill(0);
            entry[16] &= !2; // unwrapped, keeping the hidden bit and all other flags
            members.push(Member { start, end, file });
            added += len;
        }
        log(format!(
            "fs archive {label}: {} members replaced by files of the mod folders ({:.1} MB, read past the archive's {:.2} GB)",
            members.len(),
            added as f64 / 1e6,
            base_len as f64 / 1e9
        ));
        Some(Arc::new(Pair {
            name,
            index: bytes,
            base,
            base_len,
            members,
        }))
    }
}

const PAIRS: usize = 16;
const NEGATIVES: usize = 64;
const MOD_FILES: usize = 16;
const GEN_MASK: u64 = (1 << 33) - 1;
const SLOTS: usize = 1 << 24;

#[derive(Clone)]
pub(super) struct Handle {
    pair: Arc<Pair>,
    index: bool,
    generation: u64,
}

struct Cache {
    pairs: Vec<(Key, Arc<Pair>)>,
    negative: VecDeque<Option<Key>>,
    slots: Vec<Option<Handle>>,
    generation: u64,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    pairs: Vec::new(),
    negative: VecDeque::new(),
    slots: Vec::new(),
    generation: 1,
});

impl Cache {
    fn touch(&mut self, key: &Key) -> Option<Arc<Pair>> {
        let i = self.pairs.iter().position(|(k, _)| k == key)?;
        let entry = self.pairs.remove(i);
        let pair = entry.1.clone();
        self.pairs.push(entry);
        Some(pair)
    }

    fn miss(&mut self, key: Key) {
        if !self.negative.iter().flatten().any(|k| k == &key) {
            if self.negative.len() == NEGATIVES {
                self.negative.pop_front();
            }
            self.negative.push_back(Some(key));
        }
    }

    fn allocate(&mut self, pair: Arc<Pair>, index: bool) -> Option<u64> {
        let slot = match self.slots.iter().position(Option::is_none) {
            Some(slot) => slot,
            None => {
                if self.slots.len() == SLOTS {
                    return None;
                }
                self.slots.try_reserve(1).ok()?;
                self.slots.push(None);
                self.slots.len() - 1
            }
        };
        // 24-bit slot and non-zero 33-bit generation below the virtual
        // handle tag. Expose the same 16-byte alignment as SDK handles.
        self.generation = ((self.generation + 1) & GEN_MASK).max(1);
        self.slots[slot] = Some(Handle {
            pair,
            index,
            generation: self.generation,
        });
        Some(((1 << 57) | (self.generation << 24) | slot as u64) << 4)
    }

    fn slot(&mut self, handle: u64) -> Option<&mut Option<Handle>> {
        let slot = self.slots.get_mut(handle as usize & (SLOTS - 1))?;
        (slot.as_ref()?.generation == ((handle >> 24) & GEN_MASK)).then_some(slot)
    }
}

pub(super) fn pin(handle: u64) -> Option<Handle> {
    CACHE.lock().unwrap().slot(handle)?.clone()
}

pub(super) fn close(handle: u64) {
    let _old = CACHE.lock().unwrap().slot(handle).and_then(Option::take);
}

pub(super) fn open(p: &[u8], mode: i32) -> Option<u64> {
    if mode & (2 | 4) != 0 || !is_archive(p) {
        return None;
    }
    let req = Request::lookup(p)?;
    let hit = {
        let mut cache = CACHE.lock().unwrap();
        if let Some(pair) = cache.touch(&req.key) {
            Some(cache.allocate(pair, req.index)?)
        } else if cache.negative.iter().flatten().any(|k| k == &req.key) {
            return None;
        } else {
            None
        }
    };
    let handle = if let Some(handle) = hit {
        handle
    } else {
        // Scan without either global lock. Recheck both mount generation and
        // cache on publication, because another opener may have built it too.
        let built = req.build();
        let _evicted;
        let ms = MOUNTS.lock().unwrap();
        let m = ms.get(req.key.mount)?;
        if m.released || m.mount_gen != req.key.generation {
            return None;
        }
        let mut cache = CACHE.lock().unwrap();
        let Some(pair) = built.as_ref() else {
            cache.miss(req.key);
            return None;
        };
        if let Some(existing) = cache.touch(&req.key) {
            cache.allocate(existing, req.index)?
        } else {
            if cache.pairs.len() == PAIRS {
                let victim = cache
                    .pairs
                    .iter()
                    .position(|(_, p)| Arc::strong_count(p) == 1)
                    .unwrap_or(0);
                _evicted = cache.pairs.remove(victim);
            }
            cache.pairs.push((req.key, pair.clone()));
            cache.allocate(pair.clone(), req.index)?
        }
    };
    io::fslog_init();
    if fs_trace() {
        let cached = if hit.is_some() { " (cached)" } else { "" };
        log(format!(
            "fs open {} mode={mode} → archive with mod files{cached}",
            String::from_utf8_lossy(p)
        ));
    }
    Some(handle)
}

struct ModFile {
    path: PathBuf,
    file: File,
}

static FILES: Mutex<Vec<Arc<ModFile>>> = Mutex::new(Vec::new());

fn mod_file(p: &Path) -> Result<Arc<ModFile>, u32> {
    {
        let mut files = FILES.lock().unwrap();
        if let Some(i) = files.iter().position(|f| f.path == p) {
            let file = files.remove(i);
            files.push(file.clone());
            return Ok(file);
        }
    }
    let file = File::open(p).map_err(|e| {
        err_res(
            "open",
            p.as_os_str().as_bytes(),
            e.raw_os_error().unwrap_or(5),
        )
    })?;
    let opened = Arc::new(ModFile {
        path: p.to_owned(),
        file,
    });
    let _evicted;
    let mut files = FILES.lock().unwrap();
    if files.len() == MOD_FILES {
        let Some(i) = files.iter().position(|f| Arc::strong_count(f) == 1) else {
            return Ok(opened); // all busy, this read owns an uncached descriptor
        };
        _evicted = files.remove(i);
    }
    files.push(opened.clone());
    Ok(opened)
}

pub(super) fn invalidate(mi: usize) {
    // Invalidating a mount detaches snapshots. Existing handles still own
    // their snapshots. Release idle files and snapshots outside the locks.
    let _dead: Vec<_> = {
        let mut cache = CACHE.lock().unwrap();
        for slot in &mut cache.negative {
            if slot.as_ref().is_some_and(|k| k.mount == mi) {
                *slot = None;
            }
        }
        cache.pairs.extract_if(.., |(k, _)| k.mount == mi).collect()
    };
    let _idle: Vec<_> = FILES
        .lock()
        .unwrap()
        .extract_if(.., |f| Arc::strong_count(f) == 1)
        .collect();
}

pub(super) fn teardown() {
    let mut cache = CACHE.lock().unwrap();
    let old = (
        std::mem::take(&mut cache.pairs),
        std::mem::take(&mut cache.negative),
        std::mem::take(&mut cache.slots),
    );
    drop(cache);
    let _idle = std::mem::take(&mut *FILES.lock().unwrap());
    drop(old);
}

impl Handle {
    pub(super) fn size(&self) -> u64 {
        if self.index {
            self.pair.index.len() as u64
        } else {
            self.pair
                .members
                .last()
                .map_or(self.pair.base_len, |m| m.end)
        }
    }

    pub(super) fn log_path(&self) -> Vec<u8> {
        let ext = if self.index { b".arh" } else { b".ard" };
        [self.pair.name.as_slice(), ext].concat()
    }

    // The caller prepared a writable guest buffer of size sz and clamped
    // that size to the remaining file length before entering this method.
    pub(super) unsafe fn read(&self, off: i64, buf: *mut c_void, sz: usize) -> Result<usize, u32> {
        if sz == 0 {
            return Ok(0);
        }
        let p = &self.pair;
        let mut pos = off as u64;
        let dst = buf.cast::<u8>();
        if self.index {
            let src = &p.index[pos as usize..][..sz];
            unsafe { dst.copy_from_nonoverlapping(src.as_ptr(), sz) };
            return Ok(sz);
        }
        let mut retries = 0;
        let mut got = 0;
        if pos < p.base_len {
            let (file, at) = match &p.base {
                Base::File(file) => (file, pos),
                Base::Image(img, offset) => (&img.file, offset + pos),
            };
            let n = sz.min((p.base_len - pos) as usize);
            got = unsafe { io::read_at(file.as_raw_fd(), at as i64, buf, n, &mut retries)? };
            if got < n || got == sz {
                return Ok(got);
            }
            pos += got as u64;
        }
        // Find the first segment ending after pos once, then stream
        // sequentially, synthesizing the zero padding between members.
        let first = p.members.partition_point(|m| m.end <= pos);
        for m in &p.members[first..] {
            if pos < m.start {
                let pad = (sz - got).min((m.start - pos) as usize);
                unsafe { dst.add(got).write_bytes(0, pad) };
                got += pad;
                if got == sz {
                    break;
                }
                pos += pad as u64;
            }
            let n = (sz - got).min((m.end - pos) as usize);
            let f = mod_file(&m.file)?;
            let read = unsafe {
                io::read_at(
                    f.file.as_raw_fd(),
                    (pos - m.start) as i64,
                    dst.add(got).cast(),
                    n,
                    &mut retries,
                )?
            };
            got += read;
            if read < n || got == sz {
                break;
            }
            pos += read as u64;
        }
        Ok(got)
    }
}
