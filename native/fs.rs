// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Horizon filesystem services. Names stay as byte strings throughout. MOUNTS
//! serializes lookup with namespace mutations (including case aliases), and
//! save publication with cloud snapshots. File I/O takes no namespace lock.
//! Transaction locks are always nested inside MOUNTS, never the reverse.
use crate::force::{Entry, service};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{self as host, File},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, FileExt, OpenOptionsExt},
    },
    path::Path,
    sync::{
        Arc, LazyLock, Mutex, RwLock,
        atomic::{AtomicI32, AtomicU64, Ordering},
    },
};

#[path = "fs_archive.rs"]
mod archive;
#[path = "fs_dirs.rs"]
mod dirs;
#[path = "fs_io.rs"]
mod io;
#[path = "fs_mounts.rs"]
mod mounts;
#[path = "fs_storage.rs"]
mod storage;

use dirs::*;
use io::*;
use mounts::*;
use storage::*;

type Text = *const c_char;
const FAIL: u32 = 0x2a2;
const NOT_FOUND: u32 = 0x202;
const EXISTS: u32 = 0x402;
const MAX_MOUNT: usize = 512;
const ENOENT: i32 = 2;
const EIO: i32 = 5;
const EEXIST: i32 = 17;
const ENOTDIR: i32 = 20;
const ENAMETOOLONG: i32 = 63;
const ENOATTR: i32 = 93;
const GUEST_NAME: &CStr = c"org.d2rmobile.guest-name";
const NOFOLLOW: i32 = 1;

unsafe extern "C" {
    static mut g_flag: [i32; 6];
    fn dm_thread_service_request();
    fn dm_log(format: Text, ...);
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn front_save_failed(err: i32);
    fn save_sync_committed_user(user: i32);
    fn ss_snapshot_committed_unlocked(save: Text, snap: Text) -> i32;
    fn ss_discard_snapshot(snap: Text);
    fn __error() -> *mut i32;
    fn clonefile(src: Text, dst: Text, flags: u32) -> i32;
    fn renamex_np(old: Text, new: Text, flags: u32) -> i32;
    fn getxattr(p: Text, key: Text, value: *mut c_void, size: usize, pos: u32, flags: i32)
    -> isize;
    fn setxattr(p: Text, key: Text, value: *const c_void, size: usize, pos: u32, flags: i32)
    -> i32;
    fn removexattr(p: Text, key: Text, flags: i32) -> i32;
}

// Keep the host's overridable front-end hook. A stronger definition, e.g.
// the host's failure observer in the comparison suite, takes precedence.
core::arch::global_asm!(
    ".text", ".p2align 2", ".globl _front_save_failed",
    ".weak_definition _front_save_failed",
    "_front_save_failed:", "b {default}", default=sym default_save_failed
);
extern "C" fn default_save_failed(err: i32) {
    unsafe {
        dm_log(c"[dm] front_save_failed(errno=%d): no front end attached (default weak implementation)".as_ptr(),err)
    }
}

unsafe fn bytes<'a>(s: Text) -> &'a [u8] {
    if s.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(s) }.to_bytes()
    }
}
fn path(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}
fn env(name: &str) -> Option<Vec<u8>> {
    std::env::var_os(name).map(OsStringExt::into_vec)
}
fn envdir(key: &str, rel: &str) -> Vec<u8> {
    env(key).unwrap_or_else(|| {
        let root = env("DM_ROOT")
            .unwrap_or_else(|| [env("HOME").unwrap_or_default().as_slice(), b"/dm-work"].concat());
        let mut p = [&root[..], b"/", rel.as_bytes()].concat();
        p.truncate(1023);
        p
    })
}
fn program_id() -> u64 {
    unsafe { (*crate::game_profile::dm_game_cur()).program_id }
}
fn errno() -> i32 {
    unsafe { *__error() }
}
fn set_errno(e: i32) {
    unsafe {
        *__error() = e;
    }
}
fn code(e: std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(EIO)
}
fn fs_trace() -> bool {
    unsafe { g_flag[2] != 0 }
}
fn err_res(op: &str, p: &[u8], e: i32) -> u32 {
    let result = match e {
        ENOENT | ENOTDIR => NOT_FOUND,
        EEXIST => EXISTS,
        _ => FAIL,
    };
    if result == FAIL || (result == NOT_FOUND && fs_trace()) {
        unsafe {
            dm_log(
                c"[dm] fs %.*s %.*s failed errno=%d".as_ptr(),
                op.len() as i32,
                op.as_ptr(),
                p.len() as i32,
                p.as_ptr(),
                e,
            )
        }
    }
    set_errno(e);
    result
}

static RO_LOGS: AtomicU64 = AtomicU64::new(0);
fn log_ro_write(p: &[u8]) {
    let n = RO_LOGS.fetch_add(1, Ordering::Relaxed);
    if n <= 8 {
        let suffix = if n == 8 {
            c" (suppressing further messages)"
        } else {
            c""
        };
        unsafe {
            dm_log(
                c"[dm] fs write to a read-only mount: %.*s%s".as_ptr(),
                p.len() as i32,
                p.as_ptr(),
                suffix.as_ptr(),
            )
        }
    }
}

// A validated breadth-first index resides in one allocation. Decode the
// 24-byte records by value, with no alignment requirement on the names pool.
struct Image {
    file: File,
    index: Vec<u8>,
    count: usize,
    reported: Mutex<HashSet<usize>>,
}
#[derive(Copy, Clone)]
struct ImageEntry {
    a: u64,
    b: u64,
    file: bool,
}
fn word(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

impl Image {
    fn open(p: &[u8]) -> Option<Self> {
        let file = File::open(path(p)).ok()?;
        let size = file.metadata().ok()?.len();
        let mut header = [0u8; 32];
        file.read_exact_at(&mut header, 0).ok()?;
        let offset = word(&header, 8);
        let len = word(&header, 16);
        let n = word(&header, 24);
        let end = offset.checked_add(len)?;
        if &header[..8] != b"DMROMFS1"
            || offset < 32
            || end > size
            || n == 0
            || n > u32::MAX as u64
            || n > len / 24
        {
            return None;
        }
        if size != end {
            if size - end < 64 {
                return None;
            }
            let mut trailer = [0u8; 64];
            file.read_exact_at(&mut trailer, size - 64).ok()?;
            if !crate::romfs::valid_trailer(&trailer, end, size - 64) {
                return None;
            }
        }
        let mut index = Vec::new();
        index.try_reserve_exact(len as usize).ok()?;
        index.resize(len as usize, 0);
        file.read_exact_at(&mut index, offset).ok()?;
        let damaged = crate::romfs::validate(&index, n as usize, offset)?;
        unsafe {
            dm_log(
                c"[dm] fs RomFS image %.*s: %llu entries".as_ptr(),
                p.len() as i32,
                p.as_ptr(),
                n,
            );
            if damaged != 0 {
                dm_log(
                    c"[dm] [RED] fs RomFS image %.*s: %llu damaged files".as_ptr(),
                    p.len() as i32,
                    p.as_ptr(),
                    damaged,
                );
            }
        }
        Some(Self {
            file,
            index,
            count: n as usize,
            reported: Mutex::new(HashSet::new()),
        })
    }
    fn len(&self) -> usize {
        self.count
    }
    fn entry(&self, k: usize) -> Option<ImageEntry> {
        if k >= self.count {
            return None;
        }
        let b = &self.index[k * 24..];
        Some(ImageEntry {
            a: word(b, 0),
            b: word(b, 8),
            file: b[22] != 0,
        })
    }
    fn name(&self, k: usize) -> &[u8] {
        let b = &self.index[k * 24..];
        let offset = self.count * 24 + u32::from_le_bytes(b[16..20].try_into().unwrap()) as usize;
        &self.index[offset..offset + u16::from_le_bytes([b[20], b[21]]) as usize]
    }
    fn find(&self, rest: &[u8]) -> Result<usize, i32> {
        let mut k = 0;
        for part in components(rest) {
            let e = self.entry(k).ok_or(ENOENT)?;
            if e.file {
                return Err(ENOTDIR);
            }
            let (mut lo, mut hi) = (e.a as usize, (e.a + e.b) as usize);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.name(mid) < part {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo == (e.a + e.b) as usize || self.name(lo) != part {
                return Err(ENOENT);
            }
            k = lo;
        }
        Ok(k)
    }
    fn report(&self, k: usize, p: &[u8]) {
        if self.index[k * 24 + 23] & 1 != 0 && self.reported.lock().unwrap().insert(k) {
            unsafe {
                dm_log(c"[dm] [RED] fs %.*s failed the NCA's hash check when it was extracted (a damaged NSP, --allow-damaged); its bytes may be wrong".as_ptr(),p.len() as i32,p.as_ptr())
            }
        }
    }
}

// Unmount releases the name only. An open image handle continues to name
// the same slot until host teardown and can be read without the path lock.
static IMAGES: [RwLock<Option<Arc<Image>>>; MAX_MOUNT] = [const { RwLock::new(None) }; MAX_MOUNT];
fn image_at(mi: usize) -> Option<Arc<Image>> {
    IMAGES.get(mi)?.read().unwrap().clone()
}

struct Mount {
    name: Vec<u8>,
    dir: Vec<u8>,
    overlay: Vec<u8>,
    commit: Vec<u8>,
    img: Option<Arc<Image>>,
    ro: bool,
    immutable: bool,
    releasable: bool,
    released: bool,
    txn_root: Option<usize>,
    sync_user: i32,
    mount_gen: u64,
}
static MOUNTS: Mutex<Vec<Mount>> = Mutex::new(Vec::new());

fn mounted(ms: &[Mount], name: &[u8]) -> Option<usize> {
    ms.iter().position(|m| !m.released && m.name == name)
}
fn components(p: &[u8]) -> impl Iterator<Item = &[u8]> {
    p.split(|&b| b == b'/')
        .filter(|s| !s.is_empty() && *s != b".")
}
// Most file opens already use canonical separators. Borrow that suffix so
// image lookups, including negative probes, allocate only for normalization.
fn split_path(p: &[u8]) -> Result<(&[u8], Cow<'_, [u8]>), i32> {
    let colon = p.iter().position(|&b| b == b':').ok_or(ENOENT)?;
    let mut rest = Cow::Borrowed(&p[colon + 1..]);
    if p.len() < 1024 && rest.contains(&b'\\') {
        for c in rest.to_mut() {
            if *c == b'\\' {
                *c = b'/';
            }
        }
    }
    if rest.windows(2).any(|w| w == b"/.")
        || matches!(&rest[..], b"." | b"..")
        || rest.starts_with(b"./")
        || rest.starts_with(b"../")
    {
        let mut clean = Vec::with_capacity(rest.len().min(1024));
        for s in components(&rest) {
            if s == b".." {
                clean.truncate(clean.iter().rposition(|&c| c == b'/').ok_or(ENOENT)?);
            } else {
                if clean.len() + s.len() + 2 > 1024 {
                    return Err(ENAMETOOLONG);
                }
                clean.push(b'/');
                clean.extend_from_slice(s);
            }
        }
        rest = Cow::Owned(clean);
    }
    Ok((&p[..colon], rest))
}

fn guest_name(parent: &[u8], physical: &[u8]) -> Result<Vec<u8>, i32> {
    if physical.starts_with(b".dm-case-") {
        let p = CString::new([parent, b"/", physical].concat()).map_err(|_| 22)?;
        let mut buf = [0u8; 0x300];
        let n = unsafe {
            getxattr(
                p.as_ptr(),
                GUEST_NAME.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
                NOFOLLOW,
            )
        };
        if n >= 0 {
            let s = &buf[..n as usize];
            return Ok(s.split(|&b| b == 0).next().unwrap().to_vec());
        }
        let err = errno();
        if err != ENOATTR {
            return Err(err);
        }
    }
    Ok(physical.to_vec())
}
fn set_guest_name(hp: &[u8], guest_path: &[u8]) -> Result<(), i32> {
    let mut s = guest_path;
    let separator = |b: u8| b == b'/' || (b == b'\\' && guest_path.len() < 1024);
    while s.last().is_some_and(|&b| separator(b)) {
        s = &s[..s.len() - 1];
    }
    let name = s.rsplit(|&c| separator(c) || c == b':').next().unwrap();
    if name.len() > 0x300 {
        return Err(ENAMETOOLONG);
    }
    let p = CString::new(hp).map_err(|_| 22)?;
    if hp.rsplit(|&c| c == b'/').next().unwrap() != name {
        if unsafe {
            setxattr(
                p.as_ptr(),
                GUEST_NAME.as_ptr(),
                name.as_ptr().cast(),
                name.len(),
                0,
                NOFOLLOW,
            )
        } != 0
        {
            return Err(errno());
        }
    } else if unsafe { removexattr(p.as_ptr(), GUEST_NAME.as_ptr(), NOFOLLOW) } != 0
        && errno() != ENOATTR
    {
        return Err(errno());
    }
    Ok(())
}

// Immutable ROM directories can contain tens of thousands of names. Retain
// a sorted, pooled byte index only after a complete successful enumeration.
#[derive(Default)]
struct Names {
    pool: Vec<u8>,
    // start of guest name, start of optional physical alias, end
    offsets: Vec<[usize; 3]>,
}
impl Names {
    fn index(dir: &[u8]) -> Result<Self, i32> {
        let mut index = Self::default();
        for e in host::read_dir(path(dir)).map_err(code)? {
            let name = e.map_err(code)?.file_name();
            let physical = name.as_bytes();
            let a = index.pool.len();
            if physical.starts_with(b".dm-case-") {
                index.pool.extend(guest_name(dir, physical)?);
            }
            let b = index.pool.len();
            index.pool.extend_from_slice(physical);
            index.offsets.push([a, b, index.pool.len()]);
        }
        let pool = &index.pool;
        index
            .offsets
            .sort_unstable_by_key(|&[a, b, c]| &pool[a..if b == a { c } else { b }]);
        Ok(index)
    }
    fn find(&self, part: &[u8]) -> Result<&[u8], i32> {
        let k = self
            .offsets
            .binary_search_by(|&[a, b, c]| self.pool[a..if b == a { c } else { b }].cmp(part))
            .map_err(|_| ENOENT)?;
        let [_, b, c] = self.offsets[k];
        Ok(&self.pool[b..c])
    }
}
static INDEX: LazyLock<Mutex<HashMap<Vec<u8>, Names>>> = LazyLock::new(Mutex::default);

fn append(parent: &mut Vec<u8>, name: &[u8], cap: usize) -> Result<(), i32> {
    if parent.len() + name.len() + 2 > cap {
        return Err(ENAMETOOLONG);
    }
    parent.push(b'/');
    parent.extend_from_slice(name);
    Ok(())
}
fn component(
    parent: &mut Vec<u8>,
    part: &[u8],
    create: bool,
    immutable: bool,
    cap: usize,
) -> Result<(), i32> {
    if part.len() > 0x300 {
        return Err(ENAMETOOLONG);
    }
    if matches!(part, b".." | b".") || part.contains(&b'/') {
        return Err(ENOENT);
    }
    if immutable && !create {
        let mut index = INDEX.lock().unwrap();
        if !index.contains_key(parent.as_slice())
            && let Ok(names) = Names::index(parent)
        {
            index.insert(parent.clone(), names);
        }
        if let Some(names) = index.get(parent.as_slice()) {
            return append(parent, names.find(part)?, cap);
        }
    }
    for e in host::read_dir(path(parent)).map_err(code)? {
        let name = e.map_err(code)?.file_name();
        let physical = name.as_bytes();
        let matches = if physical.starts_with(b".dm-case-") {
            guest_name(parent, physical)? == part
        } else {
            physical == part
        };
        if matches {
            return append(parent, name.as_bytes(), cap);
        }
    }
    if !create {
        return Err(ENOENT);
    }
    // A case-insensitive physical match does not imply a guest match.
    let base = parent.len();
    append(parent, part, cap)?;
    for i in 1u64.. {
        match host::symlink_metadata(path(parent)) {
            Ok(_) => {
                parent.truncate(base);
                append(parent, format!(".dm-case-{i}").as_bytes(), cap)?;
            }
            Err(e) if e.raw_os_error() == Some(ENOENT) => return Ok(()),
            Err(e) => return Err(code(e)),
        }
    }
    unreachable!()
}
fn resolve(root: &[u8], rest: &[u8], create: bool, immutable: bool) -> Result<Vec<u8>, i32> {
    let mut out = Vec::with_capacity((root.len() + rest.len() + 1).min(1024));
    out.extend_from_slice(root);
    let mut parts = components(rest).peekable();
    while let Some(part) = parts.next() {
        component(
            &mut out,
            part,
            create && parts.peek().is_none(),
            immutable,
            1024,
        )?;
    }
    Ok(out)
}
fn root_path(root: &[u8], rest: &[u8]) -> Result<Vec<u8>, i32> {
    resolve(root, rest, false, true)
}
fn overlay_path(m: &Mount, rest: &[u8]) -> Result<Vec<u8>, i32> {
    m.overlay
        .split(|&b| b == b':')
        .filter(|s| !s.is_empty())
        .chain(m.img.is_none().then_some(m.dir.as_slice()))
        .filter_map(|root| root_path(root, rest).ok())
        .find(|p| path(p).exists())
        .ok_or(ENOENT)
}
fn host_path(ms: &[Mount], p: &[u8], create: bool) -> Result<(usize, Vec<u8>), i32> {
    let (name, rest) = split_path(p)?;
    let i = mounted(ms, name).ok_or(ENOENT)?;
    let m = &ms[i];
    let hp = if !create && !m.overlay.is_empty() {
        overlay_path(m, &rest)?
    } else {
        resolve(&m.dir, &rest, create, m.immutable)?
    };
    Ok((i, hp))
}
fn image_path(ms: &[Mount], p: &[u8]) -> Option<Result<(usize, usize), i32>> {
    let i = mounted(ms, mount_prefix(p)?)?;
    let m = &ms[i];
    let img = m.img.as_ref()?;
    let rest = match split_path(p) {
        Ok((_, rest)) => rest,
        Err(e) => return Some(Err(e)),
    };
    if !m.overlay.is_empty() && overlay_path(m, &rest).is_ok() {
        return None;
    }
    Some(img.find(&rest).map(|k| (i, k)))
}
fn mount_prefix(p: &[u8]) -> Option<&[u8]> {
    p.iter().position(|&b| b == b':').map(|i| &p[..i])
}

fn mkdir(p: &[u8]) -> Result<(), i32> {
    host::DirBuilder::new()
        .mode(0o755)
        .create(path(p))
        .map_err(code)
}
fn rm_tree(p: &[u8]) -> Result<(), i32> {
    // Refuse to traverse a symlink substituted for the directory itself.
    if !host::symlink_metadata(path(p)).map_err(code)?.is_dir() {
        return Err(ENOTDIR);
    }
    host::remove_dir_all(path(p)).map_err(code)
}
fn clean(p: &[u8]) -> Result<(), i32> {
    for e in host::read_dir(path(p)).map_err(code)? {
        let item = e.map_err(code)?;
        if item.file_type().map_err(code)?.is_dir() {
            host::remove_dir_all(item.path())
        } else {
            host::remove_file(item.path())
        }
        .map_err(code)?;
    }
    Ok(())
}

// Older hosts saved backslashes literally. Snapshot each directory before
// moving entries so a rename cannot make the scan skip a later sibling.
fn save_old_names(from: &[u8], to: &[u8]) {
    let Ok(entries) = host::read_dir(path(from)) else {
        return;
    };
    let names: Vec<_> = entries
        .map_while(Result::ok)
        .map(|e| e.file_name())
        .collect();
    for physical in names {
        let src = [from, b"/", physical.as_bytes()].concat();
        let Ok(st) = host::symlink_metadata(path(&src)) else {
            continue;
        };
        let Ok(guest) = guest_name(from, physical.as_bytes()) else {
            continue;
        };
        if from == to && !guest.contains(&b'\\') {
            if st.is_dir() {
                save_old_names(&src, &src);
            }
            continue;
        }
        let mut dst = to.to_vec();
        let mut parts = guest
            .split(|&c| c == b'\\')
            .filter(|s| !s.is_empty())
            .peekable();
        let result = (|| -> Result<(), i32> {
            while let Some(part) = parts.next() {
                component(&mut dst, part, true, false, 1280)?;
                if parts.peek().is_some() {
                    match host::symlink_metadata(path(&dst)) {
                        Ok(md) if md.is_dir() => (),
                        Ok(_) => return Err(ENOTDIR),
                        Err(_) => {
                            mkdir(&dst)?;
                            set_guest_name(&dst, part)?;
                        }
                    }
                } else {
                    match host::symlink_metadata(path(&dst)) {
                        Err(_) => {
                            host::rename(path(&src), path(&dst)).map_err(code)?;
                            set_guest_name(&dst, part)?;
                            if st.is_dir() {
                                save_old_names(&dst, &dst);
                            }
                        }
                        Ok(md) if st.is_dir() && md.is_dir() && src != dst => {
                            save_old_names(&src, &dst);
                            let _ = host::remove_dir(path(&src));
                        }
                        Ok(_) => return Err(EEXIST),
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            unsafe {
                dm_log(
                    c"[dm] save: could not migrate legacy path %.*s (errno=%d)".as_ptr(),
                    src.len() as i32,
                    src.as_ptr(),
                    e,
                )
            }
        }
    }
}

struct Txn {
    lock: RwLock<()>,
    work_gen: AtomicU64,
    first_write_ns: AtomicU64,
    poison: AtomicI32,
}
static TXNS: [Txn; MAX_MOUNT] = [const {
    Txn {
        lock: RwLock::new(()),
        work_gen: AtomicU64::new(0),
        first_write_ns: AtomicU64::new(0),
        poison: AtomicI32::new(0),
    }
}; MAX_MOUNT];
static SAVE_WRITES: AtomicI32 = AtomicI32::new(0);
static COMMITS: AtomicU64 = AtomicU64::new(0);

fn poison(txn: usize, e: i32) {
    let _ = TXNS[txn].poison.compare_exchange(
        0,
        if e == 0 { EIO } else { e },
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
}
fn poison_path(ms: &[Mount], p: &[u8], e: i32) {
    if let Some(i) = mount_prefix(p).and_then(|n| mounted(ms, n))
        && !ms[i].ro
        && let Some(txn) = ms[i].txn_root
    {
        poison(txn, e);
    }
}
fn save_path_error(ms: &[Mount], op: &str, p: &[u8], e: i32) -> u32 {
    // Only host I/O errors taint a save. Guest errors such as an existing
    // name, invalid argument or nonempty directory leave the copy usable.
    if !matches!(
        e,
        ENOENT | ENOTDIR | EEXIST | 21 | 66 | ENAMETOOLONG | 92 | 22
    ) {
        poison_path(ms, p, e);
    }
    err_res(op, p, e)
}
fn inject(stage: &[u8]) -> Result<(), i32> {
    static FAULTS: Mutex<(Vec<u8>, [i32; 8])> = Mutex::new((Vec::new(), [0; 8]));
    let Some(mut spec) = env("DM_TEST_FS_FAILAT").filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let mut state = FAULTS.lock().unwrap();
    if state.0 != spec {
        spec.truncate(255);
        *state = (spec, [0; 8]);
    }
    let (spec, counters) = &mut *state;
    for (entry, count) in spec.split(|&c| c == b',').zip(counters) {
        let mut parts = entry.split(|&c| c == b':');
        if parts.next() == Some(stage) {
            let limit = parts.next().map_or(1, |s| {
                std::str::from_utf8(s)
                    .unwrap_or_default()
                    .parse::<i32>()
                    .unwrap_or_default()
            });
            if *count < limit {
                *count += 1;
                unsafe {
                    dm_log(
                        c"[dm] DM_TEST_FS_FAILAT: %.*s fails with ENOSPC (#%d)".as_ptr(),
                        stage.len() as i32,
                        stage.as_ptr(),
                        *count,
                    )
                }
                return Err(28);
            }
            break;
        }
    }
    Ok(())
}

fn clone_tree(from: &[u8], to: &[u8]) -> Result<(), i32> {
    let src = CString::new(from).map_err(|_| 22)?;
    let dest = CString::new(to).map_err(|_| 22)?;
    if unsafe { clonefile(src.as_ptr(), dest.as_ptr(), 0) } != 0 {
        Err(errno())
    } else {
        Ok(())
    }
}
fn clear_leftovers(dir: &[u8]) -> Result<(), i32> {
    if path(dir).exists() {
        rm_tree(dir)?;
    }
    Ok(())
}
fn make_work(dir: &[u8]) -> Result<Vec<u8>, i32> {
    let work = [dir, b".work"].concat();
    let _ = mkdir(dir);
    save_old_names(dir, dir);
    clear_leftovers(&work)?;
    clear_leftovers(&[dir, b".new"].concat())?;
    inject(b"mountclone")?;
    clone_tree(dir, &work)?;
    Ok(work)
}
enum MountKind {
    Rom,
    Temp,
    Media,
    Aoc,
    Save(i32),
    SaveRo,
}
fn mount(name: &[u8], dir: &[u8], kind: MountKind, overlay: &[u8]) -> u32 {
    let txn = matches!(kind, MountKind::Save(_));
    let immutable = matches!(kind, MountKind::Rom | MountKind::Aoc);
    let ro = immutable || matches!(kind, MountKind::SaveRo);
    let releasable = !matches!(kind, MountKind::Rom | MountKind::Temp);
    let mut ms = MOUNTS.lock().unwrap();
    let (mut back, mut root) = (None, None);
    for (i, m) in ms.iter().enumerate() {
        let backing = if m.commit.is_empty() {
            &m.dir
        } else {
            &m.commit
        };
        if !m.released && m.name == name {
            return if txn {
                0x7802
            } else if backing == dir && m.ro == ro && m.immutable == immutable {
                0
            } else {
                EXISTS
            };
        }
        if backing != dir {
            continue;
        }
        if txn && !m.released && m.txn_root.is_some() {
            root = m.txn_root;
        }
        if !(releasable && m.releasable && m.released) {
            continue;
        }
        if txn {
            if m.txn_root == Some(i)
                || (back.is_none() && (m.txn_root.is_some() || (m.ro && !m.immutable)))
            {
                back = Some(i);
            }
        } else if m.txn_root.is_none() && m.ro == ro && m.immutable == immutable {
            back = Some(i);
        }
    }
    let slot = back.unwrap_or(ms.len());
    if slot >= MAX_MOUNT {
        unsafe { dm_log(c"[dm] FATAL mount table full".as_ptr()) }
        std::process::abort();
    }
    let mut m = Mount {
        name: name[..name.len().min(31)].to_vec(),
        dir: dir.to_vec(),
        overlay: overlay[..overlay.len().min(4095)].to_vec(),
        commit: Vec::new(),
        img: None,
        ro,
        immutable,
        releasable,
        released: false,
        txn_root: None,
        sync_user: -1,
        mount_gen: ms.get(slot).map_or(1, |old| old.mount_gen.wrapping_add(1)),
    };
    let mut failure = None;
    if let Some(i) = root {
        m.txn_root = Some(i);
        m.sync_user = ms[i].sync_user;
        m.commit.clone_from(&ms[i].commit);
        m.dir.clone_from(&ms[i].dir);
    } else if let MountKind::Save(user) = kind {
        match make_work(dir) {
            Ok(work) => {
                m.commit = std::mem::replace(&mut m.dir, work);
                m.sync_user = user;
                m.txn_root = Some(slot);
                let t = &TXNS[slot];
                t.poison.store(0, Ordering::SeqCst);
                t.work_gen.fetch_add(1, Ordering::SeqCst);
                t.first_write_ns.store(0, Ordering::SeqCst);
            }
            Err(e) => {
                m.ro = true;
                failure = Some(e);
                unsafe {
                    dm_log(c"[dm] [RED] save transaction: cannot clone %.*s (errno=%d), mounting the committed directory read-only; save transactions require APFS".as_ptr(),dir.len() as i32,dir.as_ptr(),e)
                }
            }
        }
    } else if ro {
        if let Some(i) = back {
            m.img = ms[i].img.clone();
        } else if !path(dir).is_dir() {
            if !path(dir).is_file() {
                unsafe {
                    dm_log(c"[dm] FATAL the game files %.*s are missing: neither a folder nor a RomFS image (check DM_ROMFS)".as_ptr(),dir.len() as i32,dir.as_ptr())
                }
                std::process::abort();
            }
            let Some(img) = Image::open(dir) else {
                unsafe {
                    dm_log(
                        c"[dm] FATAL the game files %.*s are not a complete RomFS image".as_ptr(),
                        dir.len() as i32,
                        dir.as_ptr(),
                    )
                }
                std::process::abort();
            };
            m.img = Some(Arc::new(img));
        }
    } else {
        let _ = mkdir(dir);
    }
    *IMAGES[slot].write().unwrap() = m.img.clone();
    let desc = if m.ro {
        c" (read-only)"
    } else if txn {
        c" (transactional save: work directory, swapped in atomically on Commit)"
    } else {
        c""
    };
    unsafe {
        dm_log(
            c"[dm] fs mount %.*s: → %.*s%s%s".as_ptr(),
            name.len() as i32,
            name.as_ptr(),
            m.dir.len() as i32,
            m.dir.as_ptr(),
            desc.as_ptr(),
            if m.overlay.is_empty() {
                c""
            } else {
                c" (overlay first)"
            }
            .as_ptr(),
        )
    }
    if slot == ms.len() {
        ms.push(m);
    } else {
        ms[slot] = m;
    }
    drop(ms);
    if let Some(e) = failure {
        unsafe { front_save_failed(e) }
    }
    0
}
fn host_unmount(name: &[u8]) -> bool {
    let mut ms = MOUNTS.lock().unwrap();
    let Some(i) = mounted(&ms, name) else {
        return false;
    };
    let m = &mut ms[i];
    if !m.releasable {
        return true;
    }
    m.released = true;
    m.mount_gen = m.mount_gen.wrapping_add(1);
    unsafe {
        dm_log(
            c"[dm] fs unmount %.*s: released (%.*s)".as_ptr(),
            name.len() as i32,
            name.as_ptr(),
            m.dir.len() as i32,
            m.dir.as_ptr(),
        )
    }
    if let Some(root) = m.txn_root
        && !ms.iter().any(|m| !m.released && m.txn_root == Some(root))
    {
        let t = &TXNS[root];
        let _guard = t.lock.write().unwrap();
        t.work_gen.fetch_add(1, Ordering::SeqCst);
    }
    drop(ms);
    archive::invalidate(i);
    true
}

#[unsafe(no_mangle)]
extern "C" fn dm_fs_commit_count() -> u64 {
    COMMITS.load(Ordering::SeqCst)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_fs_snapshot_committed(save: Text, snap: Text) -> i32 {
    let guard = MOUNTS.lock().unwrap();
    let r = unsafe { ss_snapshot_committed_unlocked(save, snap) };
    let e = errno();
    drop(guard);
    if r == 0 {
        return 0;
    }
    set_errno(e);
    unsafe { ss_discard_snapshot(snap) }
    set_errno(e);
    -1
}

// Both commit and rollback clone to a sibling before the atomic swap. The
// target survives every failed step. Only the temporary clone is disposable.
fn replace_tree(src: &[u8], dst: &[u8], rollback: bool) -> Result<(), i32> {
    const RENAME_SWAP: u32 = 2;
    let staging = [dst, if rollback { b".re".as_slice() } else { b".new" }].concat();
    clear_leftovers(&staging)?;
    let src_c = CString::new(staging.as_slice()).map_err(|_| 22)?;
    let dst_c = CString::new(dst).map_err(|_| 22)?;
    let result = (|| {
        if rollback {
            inject(b"reclone")?;
        }
        clone_tree(src, &staging)?;
        if unsafe { renamex_np(src_c.as_ptr(), dst_c.as_ptr(), RENAME_SWAP) } != 0 {
            return Err(errno());
        }
        Ok(())
    })();
    let _ = rm_tree(&staging);
    result
}
fn truncated_files(dir: &[u8]) -> Vec<u8> {
    let mut files = Vec::new();
    for sub in host::read_dir(path(dir)).into_iter().flatten().flatten() {
        let parent = sub.file_name();
        if parent.as_bytes().starts_with(b".") {
            continue;
        }
        for f in host::read_dir(sub.path()).into_iter().flatten().flatten() {
            let name = f.file_name();
            if !name.as_bytes().starts_with(b".")
                && files.len() + parent.len() + name.len() + 3 < 512
                && f.path()
                    .metadata()
                    .is_ok_and(|s| s.is_file() && s.len() == 0)
            {
                files.extend_from_slice(parent.as_bytes());
                files.push(b'/');
                files.extend_from_slice(name.as_bytes());
                files.push(b' ');
            }
        }
    }
    if files.is_empty() {
        files.extend_from_slice(b"none");
    }
    files
}
fn publish(m: &Mount, root: usize) -> Result<(), i32> {
    static OPEN_LOGS: AtomicI32 = AtomicI32::new(0);
    let t = &TXNS[root];
    let _guard = t.lock.write().unwrap();
    let start = unsafe { clock_gettime_nsec_np(6) };
    let first = t.first_write_ns.swap(0, Ordering::SeqCst);
    let error = t.poison.swap(0, Ordering::SeqCst);
    let (opened, writable) = io::count_open(root, t.work_gen.load(Ordering::SeqCst));
    if writable != 0 && OPEN_LOGS.fetch_add(1, Ordering::Relaxed) < 8 {
        unsafe {
            dm_log(c"[dm] [RED] save commit with %d file(s) open for writing in this transaction (%d open in all); Horizon refuses such a commit, the host goes on".as_ptr(),writable,opened)
        }
    }
    if error != 0 {
        let torn = truncated_files(&m.dir);
        match replace_tree(&m.commit, &m.dir, true) {
            Ok(()) => {
                t.work_gen.fetch_add(1, Ordering::SeqCst);
            }
            Err(e) => {
                poison(root, error);
                unsafe {
                    dm_log(c"[dm] [RED] save transaction: recloning failed (errno=%d), work remains tainted until retry".as_ptr(),e)
                }
            }
        }
        unsafe {
            dm_log(c"[dm] [RED] save commit refused: a save write failed in this transaction errno=%d (0-byte files in the work directory: %.*s); the committed version is unchanged (%d open files)".as_ptr(),error,torn.len() as i32,torn.as_ptr(),opened)
        }
        return Err(error);
    }
    if let Err(e) = replace_tree(&m.dir, &m.commit, false) {
        unsafe {
            dm_log(c"[dm] [RED] save commit: clone or atomic swap failed errno=%d (committed version unchanged)".as_ptr(),e)
        }
        return Err(e);
    }
    let end = unsafe { clock_gettime_nsec_np(6) };
    let n = COMMITS.fetch_add(1, Ordering::SeqCst) + 1;
    unsafe {
        dm_log(c"[dm] save commit #%llu: %.*s swapped atomically into %.*s (%d save writes so far) (clone + swap %llu us, since this transaction's first write %llu us)".as_ptr(),n,m.dir.len() as i32,m.dir.as_ptr(),m.commit.len() as i32,m.commit.as_ptr(),SAVE_WRITES.load(Ordering::SeqCst),(end-start)/1000,if first==0{0}else{end.saturating_sub(first)/1000})
    }
    if m.sync_user >= 0 {
        unsafe { save_sync_committed_user(m.sync_user) }
    }
    Ok(())
}
fn finish_commit(ms: std::sync::MutexGuard<'_, Vec<Mount>>, slot: Option<usize>) -> u32 {
    let Some((m, root)) = slot.and_then(|i| ms[i].txn_root.map(|root| (&ms[i], root))) else {
        return 0;
    };
    let result = publish(m, root);
    drop(ms);
    if let Err(e) = result {
        unsafe { front_save_failed(e) }
        FAIL
    } else {
        0
    }
}
unsafe extern "C" fn commit(name: Text) -> u32 {
    unsafe { dm_thread_service_request() }
    let ms = MOUNTS.lock().unwrap();
    let slot = mounted(&ms, unsafe { bytes(name) });
    finish_commit(ms, slot)
}
unsafe extern "C" fn commit_list(names: *const Text, count: i32) -> u32 {
    unsafe { dm_thread_service_request() }
    if !(0..=MAX_MOUNT as i32).contains(&count) || count != 0 && names.is_null() {
        return FAIL;
    }
    let ms = MOUNTS.lock().unwrap();
    let mut target: Option<usize> = None;
    for n in 0..count as usize {
        let p = unsafe { names.add(n).read_unaligned() };
        if p.is_null() {
            return FAIL;
        }
        let len = (0..32).find(|&k| unsafe { *p.add(k) == 0 });
        let Some(k) = len else { return FAIL };
        let name = unsafe { std::slice::from_raw_parts(p.cast(), k) };
        let Some(i) = mounted(&ms, name) else {
            return FAIL;
        };
        if ms[i].ro {
            return FAIL;
        }
        if ms[i].txn_root.is_none() {
            continue;
        }
        if target.is_some_and(|j| ms[j].txn_root != ms[i].txn_root) {
            unsafe {
                dm_log(c"[dm] [RED] Commit mount list spans independent host saves; refused without a partial commit".as_ptr())
            }
            return FAIL;
        }
        target = Some(i);
    }
    finish_commit(ms, target)
}
unsafe extern "C" fn commit_opt(name: Text, _opt: *const c_void) -> u32 {
    unsafe { commit(name) }
}
unsafe extern "C" fn commit_save_data(name: Text) -> u32 {
    unsafe { commit(name) }
}

enum Change {
    Create(i64),
    Mkdir,
    Delete,
    Rmdir,
    Tree,
    Clean,
}
impl Change {
    fn apply(&self, hp: &[u8], guest: &[u8]) -> Result<(), i32> {
        let physical = path(hp);
        match *self {
            Self::Create(size) => {
                let file = File::options()
                    .write(true)
                    .create_new(true)
                    .mode(0o644)
                    .open(physical)
                    .map_err(code)?;
                let sized = file.set_len(size as u64).map_err(code);
                drop(file);
                if let Err(e) = sized.and_then(|_| set_guest_name(hp, guest)) {
                    let _ = host::remove_file(physical);
                    return Err(e);
                }
                Ok(())
            }
            Self::Mkdir => {
                mkdir(hp)?;
                if let Err(e) = set_guest_name(hp, guest) {
                    let _ = host::remove_dir(physical);
                    return Err(e);
                }
                Ok(())
            }
            Self::Delete => match host::remove_file(physical).map_err(code) {
                Err(1 | 21) if physical.symlink_metadata().is_ok_and(|s| s.is_dir()) => Err(ENOENT),
                other => other,
            },
            Self::Rmdir => host::remove_dir(physical).map_err(code),
            Self::Tree => rm_tree(hp),
            Self::Clean => clean(hp),
        }
    }
    fn run(&self, p: &[u8]) -> u32 {
        let ms = MOUNTS.lock().unwrap();
        let create = matches!(self, Self::Create(_) | Self::Mkdir);
        if create && let Some(k) = image_path(&ms, p) {
            return if k.is_ok() { EXISTS } else { FAIL };
        }
        let (i, hp) = match host_path(&ms, p, create) {
            Ok(v) => v,
            Err(e) => return save_path_error(&ms, "path", p, e),
        };
        if ms[i].ro {
            if create && path(&hp).exists() {
                return EXISTS;
            }
            log_ro_write(&hp);
            return FAIL;
        }
        let op = match self {
            Self::Create(_) => "create",
            Self::Mkdir => "mkdir",
            Self::Delete => "unlink",
            Self::Rmdir => "rmdir",
            Self::Tree => "rmtree",
            Self::Clean => "cleandir",
        };
        self.apply(&hp, p)
            .map_or_else(|e| save_path_error(&ms, op, p, e), |_| 0)
    }
}
unsafe extern "C" fn create_file(p: Text, size: i64) -> u32 {
    unsafe {
        dm_thread_service_request();
        let f = sdk_path_call(p, c"_ZN2nn2fs10CreateFileEPKcl");
        if !f.is_null() {
            return std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Text, i64) -> u32>(f)(
                p, size,
            );
        }
        Change::Create(size).run(bytes(p))
    }
}
macro_rules! single_change {
    ($name:ident,$sym:literal,$kind:ident) => {
        unsafe extern "C" fn $name(p: Text) -> u32 {
            unsafe {
                dm_thread_service_request();
                let f = sdk_path_call(p, $sym);
                if !f.is_null() {
                    return std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Text) -> u32>(
                        f,
                    )(p);
                }
                Change::$kind.run(bytes(p))
            }
        }
    };
}
single_change!(delete_file, c"_ZN2nn2fs10DeleteFileEPKc", Delete);
single_change!(create_directory, c"_ZN2nn2fs15CreateDirectoryEPKc", Mkdir);
single_change!(
    delete_dir_rec,
    c"_ZN2nn2fs26DeleteDirectoryRecursivelyEPKc",
    Tree
);
single_change!(
    clean_dir_rec,
    c"_ZN2nn2fs25CleanDirectoryRecursivelyEPKc",
    Clean
);
single_change!(delete_dir, c"_ZN2nn2fs15DeleteDirectoryEPKc", Rmdir);

unsafe fn rename_entry(a: Text, b: Text, sym: &CStr) -> u32 {
    unsafe { dm_thread_service_request() }
    let (from, to) = unsafe { (bytes(a), bytes(b)) };
    if let (Some(x), Some(y)) = (mount_prefix(from), mount_prefix(to))
        && x.len() < 48
        && y.len() < 48
        && x != y
    {
        return 0x2f2402;
    }
    let f = unsafe { sdk_path_call(a, sym) };
    if !f.is_null() {
        return unsafe {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Text, Text) -> u32>(f)(a, b)
        };
    }
    let ms = MOUNTS.lock().unwrap();
    let (src_i, src) = match host_path(&ms, from, false) {
        Ok(v) => v,
        Err(e) => return save_path_error(&ms, "path", from, e),
    };
    if ms[src_i].ro {
        log_ro_write(&src);
        return FAIL;
    }
    let (dst_i, dst) = match host_path(&ms, to, true) {
        Ok(v) => v,
        Err(e) => return save_path_error(&ms, "rename path", to, e),
    };
    if src_i != dst_i {
        return 0x2f2402;
    }
    match host::metadata(path(&dst)).map_err(code) {
        Ok(_) => return EXISTS,
        Err(ENOENT | ENOTDIR) => (),
        Err(e) => return save_path_error(&ms, "rename probe", to, e),
    }
    if let Err(e) = host::rename(path(&src), path(&dst)) {
        return save_path_error(&ms, "rename", from, code(e));
    }
    if let Err(e) = inject(b"guestname").and_then(|_| set_guest_name(&dst, to)) {
        if let Err(re) =
            inject(b"renameback").and_then(|_| host::rename(path(&dst), path(&src)).map_err(code))
        {
            poison_path(&ms, from, e);
            unsafe {
                dm_log(c"[dm] [RED] fs rename: writing the name metadata failed and so did the rollback errno=%d: %.*s stays at the new path".as_ptr(),re,dst.len() as i32,dst.as_ptr())
            }
        }
        return save_path_error(&ms, "rename name", from, e);
    }
    0
}
unsafe extern "C" fn rename_file(a: Text, b: Text) -> u32 {
    unsafe { rename_entry(a, b, c"_ZN2nn2fs10RenameFileEPKcS2_") }
}
unsafe extern "C" fn rename_dir(a: Text, b: Text) -> u32 {
    unsafe { rename_entry(a, b, c"_ZN2nn2fs15RenameDirectoryEPKcS2_") }
}
unsafe extern "C" fn get_entry_type(out: *mut i32, p: Text) -> u32 {
    unsafe { dm_thread_service_request() }
    let f = unsafe { sdk_path_call(p, c"_ZN2nn2fs12GetEntryTypeEPNS0_18DirectoryEntryTypeEPKc") };
    if !f.is_null() {
        return unsafe {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut i32, Text) -> u32>(f)(
                out, p,
            )
        };
    }
    let p = unsafe { bytes(p) };
    let ms = MOUNTS.lock().unwrap();
    let result = if let Some(img) = image_path(&ms, p) {
        img.map(|(i, k)| ms[i].img.as_ref().unwrap().entry(k).unwrap().file)
    } else {
        host_path(&ms, p, false)
            .and_then(|(_, hp)| host::metadata(path(&hp)).map_err(code).map(|m| !m.is_dir()))
    };
    match result {
        Ok(file) => {
            unsafe { out.write_unaligned(i32::from(file)) }
            0
        }
        Err(e) => err_res("stat", p, e),
    }
}

// The host uses the system page cache for all mounts. Horizon's optional
// user buffers, read priorities and service-side logging have no host state.
extern "C" fn enable_global_cache(_: *mut c_void, _: usize) {}
extern "C" fn disable_global_cache() {}
extern "C" fn enable_file_cache(_: Text, _: *mut c_void, _: usize) -> u32 {
    0
}
extern "C" fn disable_file_cache(_: Text) {}
extern "C" fn set_prio(_: i32) {}
extern "C" fn access_log_mask(_: u32) -> u32 {
    0
}
extern "C" fn access_log() -> u32 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_fs_teardown() {
    let mut ms = MOUNTS.lock().unwrap();
    io::teardown();
    dirs::teardown();
    archive::teardown();
    mounts::teardown();
    storage::teardown();
    for slot in &IMAGES[..ms.len()] {
        *slot.write().unwrap() = None;
    }
    ms.clear();
    INDEX.lock().unwrap().clear();
    RO_LOGS.store(0, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_fs_services: [Entry; 77] = [
    service!(c"_ZN2nn2fs22QueryMountRomCacheSizeEPm", c"fsp-srv; rom reads the host directory directly, the cache gets only the minimum size", query_rom_cache(*mut usize) -> u32),
    service!(c"_ZN2nn2fs8MountRomEPKcPvm", c"fsp-srv; rom → host RomFS directory", mount_rom(Text, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs31QueryMountAddOnContentCacheSizeEPmi", c"fsp-srv; add-on content reads the host directory directly, the cache is the size of its RomFS file table", query_aoc_cache(*mut usize, i32) -> u32),
    service!(c"_ZN2nn2fs17MountAddOnContentEPKciPvm", c"fsp-srv; add-on content → DM_AOC_DIR/<index> (read-only), with DM_AOC_OVERLAY_<index> first when set", mount_aoc(Text, i32, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs29QueryMountSystemDataCacheSizeEPmNS_3ncm12SystemDataIdE", c"fsp-srv; system data reads the host directory directly, the cache is the size of its RomFS file table", query_sys_data_cache(*mut usize, u64) -> u32),
    service!(c"_ZN2nn2fs15MountSystemDataEPKcNS_3ncm12SystemDataIdEPvm", c"fsp-srv; system data: the console's own from DM_SYSTEM_DIR, else the host's stand-in for the Switch's and the Switch 2's Mii model data", mount_sys_data(Text, u64, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs9IsMountedEPKc", c"fsp-srv; looks up the host mount table, then the SDK's own (a RAM disk)", is_mounted(Text) -> i32),
    service!(c"_ZN2nn2fs13IsPathMountedEPKc", c"fsp-srv; looks up the host mount table, then the SDK's own (a RAM disk)", is_path_mounted(Text) -> i32),
    service!(c"_ZN2nn2fs16GetPathLengthMaxEPmPKc", c"fsp-srv; every host mount takes Horizon's 0x300-byte paths", get_path_length_max(*mut u64, Text) -> u32),
    service!(c"_ZN2nn2fs21GetEntryNameLengthMaxEPmPKc", c"fsp-srv; every host mount takes Horizon's 0x300-byte entry names", get_entry_name_length_max(*mut u64, Text) -> u32),
    service!(c"_ZN2nn2fs21GetUtf16PathLengthMaxEPbPmPKc", c"fsp-srv; host mounts have no UTF-16 path limit", get_utf16_path_length_max(*mut u8, *mut u64, Text) -> u32),
    service!(c"_ZN2nn2fs26GetUtf16EntryNameLengthMaxEPbPmPKc", c"fsp-srv; host mounts have no UTF-16 entry name limit", get_utf16_entry_name_length_max(*mut u8, *mut u64, Text) -> u32),
    service!(c"_ZN2nn2fs21MountTemporaryStorageEPKc", c"fsp-srv; temporary storage → host directory", mount_temp(Text) -> u32),
    service!(c"_ZN2nn2fs11MountSdCardEPKc", c"fsp-srv; SD card → host directory", mount_sd_card(Text) -> u32),
    service!(c"_ZN2nn2fs19MountSdCardForDebugEPKc", c"fsp-srv; SD card → host directory", mount_sd_card_debug(Text) -> u32),
    service!(c"_ZN2nn2fs16IsSdCardInsertedEv", c"fsp-srv; the SD card is the host directory, always inserted", is_sd_card_inserted() -> i32),
    service!(c"_ZN2nn2fs20OpenCacheStorageListEPNS0_22CacheStorageListHandleE", c"fsp-srv; cache storage list: the cache folders that exist", open_cache_list(*mut u64) -> u32),
    service!(c"_ZN2nn2fs20ReadCacheStorageListEPiPNS0_16CacheStorageInfoENS0_22CacheStorageListHandleEi", c"fsp-srv; cache storage list: the cache folders that exist", read_cache_list(*mut i32, *mut c_void, u64, i32) -> u32),
    service!(c"_ZN2nn2fs21CloseCacheStorageListENS0_22CacheStorageListHandleE", c"fsp-srv; cache storage list", close_cache_list(u64)),
    service!(c"_ZN2nn2fs18CreateCacheStorageEill", c"fsp-srv; cache storage → host directory, its size recorded beside it", create_cache(i32, i64, i64) -> u32),
    service!(c"_ZN2nn2fs17MountCacheStorageEPKci", c"fsp-srv; cache storage → host directory", mount_cache(Text, i32) -> u32),
    service!(c"_ZN2nn2fs18DeleteCacheStorageEi", c"fsp-srv; cache storage → deletes the host directory", delete_cache(i32) -> u32),
    service!(c"_ZN2nn2fs17MountCacheStorageEPKc", c"fsp-srv; cache storage 0 → host directory (SDK 11 one-argument form, Monster Hunter Rise)", mount_cache0(Text) -> u32),
    service!(c"_ZN2nn2fs15GetSaveDataSizeEPlS1_RKNS_7account3UidE", c"fsp-srv; save data size from ExtendSaveData record or control.nacp", save_size(*mut i64, *mut i64, *const c_void) -> u32),
    service!(c"_ZN2nn2fs18GetSaveDataSizeMaxEPlS1_", c"fsp-srv; largest save data size from control.nacp", save_size_max(*mut i64, *mut i64) -> u32),
    service!(c"_ZN2nn2fs18GetCacheStorageMaxEPiPl", c"fsp-srv; cache storage limits from the application's control data", cache_max(*mut i32, *mut i64) -> u32),
    service!(c"_ZN2nn2fs19GetCacheStorageSizeEPlS1_i", c"fsp-srv; cache storage size: the size it was created with", cache_size(*mut i64, *mut i64, i32) -> u32),
    service!(c"_ZN2nn2fs16GetFreeSpaceSizeEPlPKc", c"fsp-srv; free space of a mount: 256 MB (the host directory has no size limit of its own)", free_space(*mut i64, Text) -> u32),
    service!(c"_ZN2nn2fs14ExtendSaveDataERKNS_7account3UidEll", c"fsp-srv; extend save data: record the new size beside DM_SAVE", extend_save(*const c_void, i64, i64) -> u32),
    service!(c"_ZN2nn2fs14EnsureSaveDataERKNS_7account3UidE", c"fsp-srv; the save directory is created at mount time", ensure_save(*const c_void) -> u32),
    service!(c"_ZN2nn2fs18IsSaveDataExistingENS_13ApplicationIdERKNS_7account3UidE", c"fsp-srv; only this game's own save data exists (ApplicationId 0 is the calling application)", save_existing(u64, *const c_void) -> i32),
    service!(c"_ZN2nn2fs18IsSaveDataExistingERKNS_7account3UidE", c"fsp-srv; this game's own save data exists for registered users (returns bool)", save_exists(*const c_void) -> i32),
    service!(c"_ZN2nn2fs21MountSaveDataReadOnlyEPKcNS_13ApplicationIdERKNS_7account3UidE", c"fsp-srv; this game's own save data read-only (the committed save; ApplicationId 0 is the calling application); another program's: none", mount_save_ro(Text, u64, *const c_void) -> u32),
    service!(c"_ZN2nn2fs13MountSaveDataEPKcRKNS_7account3UidE", c"fsp-srv; each registered account has its own host save transaction", mount_save(Text, *const c_void) -> u32),
    service!(c"_ZN2nn2fs19MountDeviceSaveDataEPKc", c"fsp-srv; device save data → the host save directory (one player, as the account save), or a save of its own when main mounts account save data too", mount_device_save(Text) -> u32),
    service!(c"_ZN2nn2fs21GetDeviceSaveDataSizeEPlS1_", c"fsp-srv; device save data size from ExtendDeviceSaveData record or control.nacp", device_save_size(*mut i64, *mut i64) -> u32),
    service!(c"_ZN2nn2fs20ExtendDeviceSaveDataEll", c"fsp-srv; extend device save data: record the new size beside DM_SAVE", extend_device_save(i64, i64) -> u32),
    service!(c"_ZN2nn2fs22GetSaveDataRestoreFlagEPbPKc", c"fsp-srv; save data restored from a backup: never", restore_flag(*mut u8, Text) -> u32),
    service!(c"_ZN2nn2fs6CommitEPKc", c"fsp-srv; transactional save: the whole work directory tree is cloned, then swapped atomically with the committed directory (renamex_np RENAME_SWAP)", commit(Text) -> u32),
    service!(c"_ZN2nn2fs6CommitEPKPKci", c"fsp-srv; commit a validated mount list sharing one host save transaction; independent multi-save commits are unsupported", commit_list(*const Text, i32) -> u32),
    service!(c"_ZN2nn2fs6CommitEPKcRKNS0_12CommitOptionE", c"fsp-srv; same as Commit (the option only clears the restore flag)", commit_opt(Text, *const c_void) -> u32),
    service!(c"_ZN2nn2fs14CommitSaveDataEPKc", c"fsp-srv; same as Commit (SDK 11's old name)", commit_save_data(Text) -> u32),
    service!(c"_ZN2nn2fs7UnmountEPKc", c"fsp-srv; releases save, add-on content and cache storage names; SDK-owned mounts (RAM disks) are released in the SDK", unmount(Text)),
    service!(c"_ZN2nn2fs8OpenFileEPNS0_10FileHandleEPKci", c"fsp-srv → open(2)", open_file(*mut u64, Text, i32) -> u32),
    service!(c"_ZN2nn2fs8ReadFileEPmNS0_10FileHandleElPvm", c"fsp-srv → pread(2)", read_file(*mut usize, u64, i64, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs9WriteFileENS0_10FileHandleElPKvmRKNS0_11WriteOptionE", c"fsp-srv → pwrite(2)", write_file(u64, i64, *const c_void, usize, *const c_void) -> u32),
    service!(c"_ZN2nn2fs11GetFileSizeEPlNS0_10FileHandleE", c"fsp-srv → fstat(2)", get_file_size(*mut i64, u64) -> u32),
    service!(c"_ZN2nn2fs11SetFileSizeENS0_10FileHandleEl", c"fsp-srv → ftruncate(2)", set_file_size(u64, i64) -> u32),
    service!(c"_ZN2nn2fs9FlushFileENS0_10FileHandleE", c"fsp-srv; host writes are already in the page cache, flushing is a no-op", flush_file(u64) -> u32),
    service!(c"_ZN2nn2fs9CloseFileENS0_10FileHandleE", c"fsp-srv → close(2)", close_file(u64)),
    service!(c"_ZN2nn2fs15GetFileOpenModeENS0_10FileHandleE", c"fsp-srv; the open mode is recorded by the host", get_file_open_mode(u64) -> i32),
    service!(c"_ZN2nn2fs10CreateFileEPKcl", c"fsp-srv → open(O_CREAT|O_EXCL)+ftruncate", create_file(Text, i64) -> u32),
    service!(c"_ZN2nn2fs10DeleteFileEPKc", c"fsp-srv → unlink(2)", delete_file(Text) -> u32),
    service!(c"_ZN2nn2fs15CreateDirectoryEPKc", c"fsp-srv → mkdir(2)", create_directory(Text) -> u32),
    service!(c"_ZN2nn2fs26DeleteDirectoryRecursivelyEPKc", c"fsp-srv → recursive delete (only inside writable mounts)", delete_dir_rec(Text) -> u32),
    service!(c"_ZN2nn2fs25CleanDirectoryRecursivelyEPKc", c"fsp-srv → recursively deletes the directory's contents and keeps the directory (only inside writable mounts)", clean_dir_rec(Text) -> u32),
    service!(c"_ZN2nn2fs25EnableGlobalFileDataCacheEPvm", c"fsp-srv global read cache; unused by the host", enable_global_cache(*mut c_void, usize)),
    service!(c"_ZN2nn2fs29EnableIndividualFileDataCacheEPKcPvm", c"fsp-srv read cache for one file; unused by the host", enable_file_cache(Text, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs30DisableIndividualFileDataCacheEPKc", c"fsp-srv read cache for one file; unused by the host", disable_file_cache(Text)),
    service!(c"_ZN2nn2fs26DisableGlobalFileDataCacheEv", c"fsp-srv global read cache; unused by the host (DRAGON QUEST XI S's nninitStartup turns it off again after its start-up thread)", disable_global_cache()),
    service!(c"_ZN2nn2fs15DeleteDirectoryEPKc", c"fsp-srv → rmdir(2) (the directory must be empty)", delete_dir(Text) -> u32),
    service!(c"_ZN2nn2fs10RenameFileEPKcS2_", c"fsp-srv → rename(2)", rename_file(Text, Text) -> u32),
    service!(c"_ZN2nn2fs15RenameDirectoryEPKcS2_", c"fsp-srv → rename(2) of a directory", rename_dir(Text, Text) -> u32),
    service!(c"_ZN2nn2fs12GetEntryTypeEPNS0_18DirectoryEntryTypeEPKc", c"fsp-srv → stat(2)", get_entry_type(*mut i32, Text) -> u32),
    service!(c"_ZN2nn2fs13OpenDirectoryEPNS0_15DirectoryHandleEPKci", c"fsp-srv → opendir(3)", open_directory(*mut u64, Text, i32) -> u32),
    service!(c"_ZN2nn2fs13ReadDirectoryEPlPNS0_14DirectoryEntryENS0_15DirectoryHandleEl", c"fsp-srv → readdir(3)", read_directory(*mut i64, *mut DirectoryEntry, u64, i64) -> u32),
    service!(c"_ZN2nn2fs14CloseDirectoryENS0_15DirectoryHandleE", c"fsp-srv → closedir(3)", close_directory(u64)),
    service!(c"_ZN2nn2fs8MountRomEPKc", c"fsp-srv; rom → host RomFS directory (overload without the cache arguments)", mount_rom1(Text) -> u32),
    service!(c"_ZN2nn2fs8MountRomEPKciPvm", c"fsp-srv; rom of the program with this index → its RomFS (romfs_programs/<index>.img or DM_PROGRAMS), else this program's", mount_rom_idx(Text, i32, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs22QueryMountRomCacheSizeEPmi", c"fsp-srv; the cache gets only the minimum size (overload with a program index)", query_rom_cache_idx(*mut usize, i32) -> u32),
    service!(c"_ZN2nn2fs8ReadFileENS0_10FileHandleElPvm", c"fsp-srv → pread(2), must read in full", read_file_exact(u64, i64, *mut c_void, usize) -> u32),
    service!(c"_ZN2nn2fs8ReadFileEPmNS0_10FileHandleElPvmRKNS0_10ReadOptionE", c"fsp-srv → pread(2) (overload with read options, which the host ignores)", read_file_opt(*mut usize, u64, i64, *mut c_void, usize, *const c_void) -> u32),
    service!(c"_ZN2nn2fs8ReadFileENS0_10FileHandleElPvmRKNS0_10ReadOptionE", c"fsp-srv → pread(2), must read in full (overload with read options, which the host ignores)", read_file_exact_opt(u64, i64, *mut c_void, usize, *const c_void) -> u32),
    service!(c"_ZN2nn2fs22GetDirectoryEntryCountEPlNS0_15DirectoryHandleE", c"fsp-srv; directory entry count (filtered by the mode given at open, read position untouched)", dir_count(*mut i64, u64) -> u32),
    service!(c"_ZN2nn2fs26SetPriorityOnCurrentThreadENS0_8PriorityE", c"fsp-srv; file read priority, ignored by the host", set_prio(i32)),
    service!(c"_ZN2nn2fs6detail18IsEnabledAccessLogEj", c"fsp-srv; access log always off (returns bool)", access_log_mask(u32) -> u32),
    service!(c"_ZN2nn2fs6detail18IsEnabledAccessLogEv", c"fsp-srv; access log always off (returns bool)", access_log() -> u32),
];
