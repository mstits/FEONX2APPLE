// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Directory enumeration for nn::fs. Live folders retain their open descriptor.
//! Image mounts stream the validated, sorted child run. Only names contributed
//! by physical overlay folders need a snapshot.
use super::*;
use std::cell::OnceCell;

const OPEN: &CStr = c"_ZN2nn2fs13OpenDirectoryEPNS0_15DirectoryHandleEPKci";
const READ: &CStr = c"_ZN2nn2fs13ReadDirectoryEPlPNS0_14DirectoryEntryENS0_15DirectoryHandleEl";
const CLOSE: &CStr = c"_ZN2nn2fs14CloseDirectoryENS0_15DirectoryHandleE";
const COUNT: &CStr = c"_ZN2nn2fs22GetDirectoryEntryCountEPlNS0_15DirectoryHandleE";

#[repr(C)]
pub(super) struct DirectoryEntry {
    name: [u8; 0x301],
    pad0: [u8; 3],
    kind: u8,
    pad1: [u8; 3],
    size: i64,
}
const _: () = assert!(size_of::<DirectoryEntry>() == 0x310);

impl DirectoryEntry {
    fn new(name: &[u8], size: Option<i64>) -> Self {
        let mut item = Self {
            name: [0; 0x301],
            pad0: [0; 3],
            kind: u8::from(size.is_some()),
            pad1: [0; 3],
            size: size.unwrap_or(0),
        };
        let n = name.len().min(0x300);
        item.name[..n].copy_from_slice(&name[..n]);
        item
    }
}

fn wanted(mode: i32, file: bool) -> bool {
    mode & (if file { 2 } else { 1 }) != 0
}

// Darwin arm64. A live listing must continue to stat files relative to the
// original directory descriptor even if that folder was renamed after open.
#[repr(C)]
struct Dirent {
    ino: u64,
    seekoff: u64,
    reclen: u16,
    namlen: u16,
    kind: u8,
    name: [c_char; 0],
}
#[repr(C)]
struct Stat {
    device: i32,
    mode: u16,
    before_size: [u8; 90],
    size: i64,
    rest: [u8; 40],
}
const _: () = {
    assert!(std::mem::offset_of!(Dirent, name) == 21);
    assert!(size_of::<Stat>() == 144);
    assert!(std::mem::offset_of!(Stat, mode) == 4);
    assert!(std::mem::offset_of!(Stat, size) == 96);
};

unsafe extern "C" {
    fn opendir(path: Text) -> *mut c_void;
    fn closedir(dir: *mut c_void) -> i32;
    fn readdir(dir: *mut c_void) -> *const Dirent;
    fn dirfd(dir: *mut c_void) -> i32;
    fn fstatat(fd: i32, name: Text, stat: *mut Stat, flags: i32) -> i32;
}

struct Folder {
    dir: *mut c_void,
    fd: i32,
    path: Vec<u8>,
}

// SAFETY: A Folder owns one DIR stream. Every access to its cursor and
// lifetime is serialized by the directory table, including close and teardown.
unsafe impl Send for Folder {}

impl Drop for Folder {
    fn drop(&mut self) {
        let saved = errno();
        unsafe { closedir(self.dir) };
        set_errno(saved);
    }
}

enum ReadError {
    Stream(u32),
    Alias(u32),
}

impl Folder {
    fn open(path: Vec<u8>) -> Result<Self, u32> {
        let p = CString::new(path.as_slice()).map_err(|_| FAIL)?;
        let dir = unsafe { opendir(p.as_ptr()) };
        if dir.is_null() {
            return Err(err_res("opendir", &path, errno()));
        }
        Ok(Self {
            dir,
            fd: unsafe { dirfd(dir) },
            path,
        })
    }

    fn next(&mut self, mode: i32) -> Result<Option<DirectoryEntry>, ReadError> {
        loop {
            set_errno(0);
            let raw = unsafe { readdir(self.dir) };
            if raw.is_null() {
                return match errno() {
                    0 => Ok(None),
                    e => Err(ReadError::Stream(err_res("readdir", &self.path, e))),
                };
            }
            // SAFETY: readdir returns a NUL-terminated name valid until
            // the next call on this stream. Never borrow an entire dirent.
            let (name, kind) =
                unsafe { (CStr::from_ptr((&raw const (*raw).name).cast()), (*raw).kind) };
            let physical = name.to_bytes();
            if matches!(physical, b"." | b"..") {
                continue;
            }
            let size = if kind == 4 {
                // DT_DIR
                None
            } else {
                let mut stat = std::mem::MaybeUninit::<Stat>::uninit();
                if unsafe { fstatat(self.fd, name.as_ptr(), stat.as_mut_ptr(), 0) } != 0 {
                    continue;
                }
                // fstatat initialized these two fields. Leave padding untouched.
                let p = stat.as_ptr();
                unsafe { ((*p).mode & 0o170000 != 0o040000).then_some((*p).size) }
            };
            if !wanted(mode, size.is_some()) {
                continue;
            }
            if physical.starts_with(b".dm-case-") {
                let alias = guest_name(&self.path, physical).map_err(|e| {
                    let full = [&self.path[..], b"/", physical].concat();
                    ReadError::Alias(err_res("directory name", &full, e))
                })?;
                return Ok(Some(DirectoryEntry::new(&alias, size)));
            }
            return Ok(Some(DirectoryEntry::new(physical, size)));
        }
    }

    fn count(&self, mode: i32) -> Result<i64, u32> {
        let listing = std::fs::read_dir(path(&self.path))
            .map_err(|e| err_res("opendir", &self.path, code(e)))?;
        let mut n = 0;
        for item in listing {
            let item = item.map_err(|e| err_res("readdir", &self.path, code(e)))?;
            if let Ok(st) = item.path().metadata() {
                n += i64::from(wanted(mode, !st.is_dir()));
            }
        }
        Ok(n)
    }
}

struct SnapshotEntry {
    name: Arc<[u8]>,
    size: Option<i64>,
}

#[derive(Default)]
struct Listing {
    snapshot: Vec<SnapshotEntry>,
    image: Option<Arc<Image>>,
    first: usize,
    len: usize,
    hidden: Vec<usize>,
    cursor: usize,
    next_hidden: usize,
    filtered_count: OnceCell<i64>,
}

impl Listing {
    fn attach(&mut self, img: &Arc<Image>, k: usize) -> Result<(), i32> {
        let entry = img.entry(k).filter(|e| !e.file).ok_or(ENOTDIR)?;
        self.image = Some(Arc::clone(img));
        self.first = entry.a as usize;
        self.len = entry.b as usize;
        // Resolve shadowing once, in O(overlay names × log(image children)).
        // A shadowed file stays hidden even when the overlay is a directory
        // and the caller requested only files.
        for item in &self.snapshot {
            let mut lo = self.first;
            let mut hi = lo + self.len;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                match img.name(mid).cmp(&item.name) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => {
                        self.hidden.push(mid);
                        break;
                    }
                }
            }
        }
        self.hidden.sort_unstable();
        Ok(())
    }

    fn overlay(m: &Mount, rest: &[u8]) -> Result<Self, i32> {
        let mut result = Self::default();
        let mut names = HashSet::new();
        // The last physical overlay contributes names first. The first one
        // containing a given name wins for metadata, as for OpenFile.
        let roots: Vec<_> = m
            .img
            .is_none()
            .then_some(m.dir.as_slice())
            .into_iter()
            .chain(m.overlay.split(|&c| c == b':').filter(|s| !s.is_empty()))
            .take(65)
            .collect();
        for root in roots.into_iter().rev() {
            let Ok(parent) = root_path(root, rest) else {
                continue;
            };
            let Ok(entries) = std::fs::read_dir(path(&parent)) else {
                continue;
            };
            for entry in entries {
                let entry = entry.map_err(code)?;
                let Ok(name) = guest_name(&parent, entry.file_name().as_bytes()) else {
                    continue;
                };
                let name = Arc::<[u8]>::from(name);
                if names.insert(name.clone()) {
                    result.snapshot.push(SnapshotEntry { name, size: None });
                }
            }
        }
        let mut rel = rest.to_vec();
        rel.push(b'/');
        let prefix = rel.len();
        for item in &mut result.snapshot {
            rel.truncate(prefix);
            rel.extend_from_slice(&item.name);
            if let Ok(resolved) = overlay_path(m, &rel)
                && let Ok(st) = path(&resolved).metadata()
                && !st.is_dir()
            {
                item.size = Some(st.len() as i64);
            }
        }
        if let Some(img) = &m.img
            && let Ok(k) = img.find(rest)
            && img.entry(k).is_some_and(|e| !e.file)
        {
            result.attach(img, k)?;
        }
        Ok(result)
    }

    fn count(&self, mode: i32) -> i64 {
        match mode & 3 {
            0 => return 0,
            3 => return (self.snapshot.len() + self.len - self.hidden.len()) as i64,
            _ => {}
        }
        // Each fixed handle keeps the mode supplied at open. Repeated
        // mid-stream counts need only one scan of a large image directory.
        *self
            .filtered_count
            .get_or_init(|| self.count_filtered(mode))
    }

    fn count_filtered(&self, mode: i32) -> i64 {
        let mut n = self
            .snapshot
            .iter()
            .filter(|e| wanted(mode, e.size.is_some()))
            .count();
        if let Some(img) = &self.image {
            let matches = |&k: &usize| img.entry(k).is_some_and(|e| wanted(mode, e.file));
            n += (self.first..self.first + self.len).filter(matches).count();
            n -= self.hidden.iter().copied().filter(matches).count();
        }
        n as i64
    }

    fn next(&mut self, mode: i32) -> Option<DirectoryEntry> {
        while let Some(e) = self.snapshot.get(self.cursor) {
            self.cursor += 1;
            if wanted(mode, e.size.is_some()) {
                return Some(DirectoryEntry::new(&e.name, e.size));
            }
        }
        let img = self.image.as_ref()?;
        while self.cursor - self.snapshot.len() < self.len {
            let k = self.first + self.cursor - self.snapshot.len();
            self.cursor += 1;
            if self.hidden.get(self.next_hidden) == Some(&k) {
                self.next_hidden += 1;
                continue;
            }
            let e = img.entry(k)?;
            if wanted(mode, e.file) {
                return Some(DirectoryEntry::new(
                    img.name(k),
                    e.file.then_some(e.b as i64),
                ));
            }
        }
        None
    }
}

enum Directory {
    Live(Folder),
    Fixed(Listing),
}

fn open(ms: &[Mount], p: &[u8]) -> Result<Directory, u32> {
    let (name, rest) = split_path(p).map_err(|e| err_res("opendir", p, e))?;
    if name.len() + 1 + rest.len() >= 1024 && &p[name.len() + 1..] != rest.as_ref() {
        return Err(err_res("opendir", p, ENAMETOOLONG));
    }
    if let Some(found) = image_path(ms, p) {
        let (mi, k) = found.map_err(|e| err_res("opendir", p, e))?;
        let mut listing = Listing::default();
        listing
            .attach(ms[mi].img.as_ref().ok_or(FAIL)?, k)
            .map_err(|e| err_res("opendir", p, e))?;
        return Ok(Directory::Fixed(listing));
    }
    let (mi, hp) = host_path(ms, p, false).map_err(|e| err_res("path", p, e))?;
    let folder = Folder::open(hp)?;
    if ms[mi].overlay.is_empty() {
        return Ok(Directory::Live(folder));
    }
    let listing =
        Listing::overlay(&ms[mi], &rest).map_err(|e| err_res("opendir", &folder.path, e))?;
    Ok(Directory::Fixed(listing))
}

// DirectoryHandle is an opaque, 16-byte aligned token. Never interpret a stale
// guest value as a Rust pointer. Acquire MOUNTS before HANDLES for path work.
static HANDLES: LazyLock<Mutex<HashMap<u64, (i32, Directory)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT: AtomicU64 = AtomicU64::new(1 << 60);

pub(super) fn teardown() {
    *HANDLES.lock().unwrap() = HashMap::new();
}

pub(super) unsafe extern "C" fn open_directory(out: *mut u64, p: Text, mode: i32) -> u32 {
    unsafe { dm_thread_service_request() };
    if p.is_null() || out.is_null() {
        set_errno(22);
        return FAIL;
    }
    let sym = unsafe { sdk_path_call(p, OPEN) };
    if !sym.is_null() {
        let f: unsafe extern "C" fn(*mut u64, Text, i32) -> u32 =
            unsafe { std::mem::transmute(sym) };
        return unsafe { sdk_opened(f(out, p, mode), out, CLOSE) };
    }
    let ms = MOUNTS.lock().unwrap();
    let guest = unsafe { bytes(p) };
    let dir = match open(&ms, guest) {
        Ok(dir) => dir,
        Err(r) => return r,
    };
    let mut slots = HANDLES.lock().unwrap();
    if slots.try_reserve(1).is_err() {
        return err_res("directory allocation", guest, 12);
    }
    let h = NEXT.fetch_add(16, Ordering::Relaxed);
    slots.insert(h, (mode, dir));
    unsafe { out.write_unaligned(h) };
    0
}

pub(super) unsafe extern "C" fn read_directory(
    count: *mut i64,
    entries: *mut DirectoryEntry,
    h: u64,
    max: i64,
) -> u32 {
    unsafe { dm_thread_service_request() };
    if sdk_handle_known(h) {
        let sym = sdk_handle_sym(h, READ);
        if sym.is_null() {
            return FAIL;
        }
        let f: unsafe extern "C" fn(*mut i64, *mut DirectoryEntry, u64, i64) -> u32 =
            unsafe { std::mem::transmute(sym) };
        return unsafe { f(count, entries, h, max) };
    }
    if count.is_null() {
        return FAIL;
    }
    let _paths = MOUNTS.lock().unwrap();
    let mut slots = HANDLES.lock().unwrap();
    let Some((mode, dir)) = slots.get_mut(&h) else {
        unsafe { count.write_unaligned(0) };
        return FAIL;
    };
    let mut n = 0;
    while n < max {
        let next = match dir {
            Directory::Live(folder) => folder.next(*mode),
            Directory::Fixed(listing) => Ok(listing.next(*mode)),
        };
        match next {
            Ok(Some(item)) => {
                if entries.is_null() {
                    return FAIL;
                }
                // SAFETY: The caller supplies space for max entries, but
                // only initialized entries are written. Zero-length reads
                // accept a null pointer and leave the cursor untouched.
                unsafe { entries.add(n as usize).write_unaligned(item) };
                n += 1;
            }
            Ok(None) => break,
            Err(error) => {
                unsafe { count.write_unaligned(n) };
                return match error {
                    ReadError::Stream(r) => r,
                    ReadError::Alias(r) => {
                        // The host clears this slot before requesting its
                        // guest name. It is omitted from the returned count.
                        if !entries.is_null() {
                            unsafe {
                                entries
                                    .add(n as usize)
                                    .write_unaligned(DirectoryEntry::new(&[], None))
                            };
                        }
                        r
                    }
                };
            }
        }
    }
    unsafe { count.write_unaligned(n) };
    0
}

pub(super) unsafe extern "C" fn dir_count(out: *mut i64, h: u64) -> u32 {
    unsafe { dm_thread_service_request() };
    if sdk_handle_known(h) {
        let sym = sdk_handle_sym(h, COUNT);
        if sym.is_null() {
            return FAIL;
        }
        let f: unsafe extern "C" fn(*mut i64, u64) -> u32 = unsafe { std::mem::transmute(sym) };
        return unsafe { f(out, h) };
    }
    if out.is_null() {
        return FAIL;
    }
    let _paths = MOUNTS.lock().unwrap();
    let slots = HANDLES.lock().unwrap();
    let Some((mode, dir)) = slots.get(&h) else {
        return FAIL;
    };
    let n = match dir {
        Directory::Live(folder) => match folder.count(*mode) {
            Ok(n) => n,
            Err(r) => return r,
        },
        Directory::Fixed(listing) => listing.count(*mode),
    };
    unsafe { out.write_unaligned(n) };
    0
}

pub(super) unsafe extern "C" fn close_directory(h: u64) {
    unsafe { dm_thread_service_request() };
    if sdk_handle_known(h) {
        sdk_handle_forget(h);
        let sym = sdk_handle_sym(h, CLOSE);
        if !sym.is_null() {
            let f: unsafe extern "C" fn(u64) = unsafe { std::mem::transmute(sym) };
            unsafe { f(h) };
        }
    } else if h != 0 {
        HANDLES.lock().unwrap().remove(&h);
    }
}
