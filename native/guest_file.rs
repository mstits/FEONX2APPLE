// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Optional sparse guest memory, derived from nxnative dm/host/hle_svc.c.
//! SVC owns the virtual addresses and joins the watcher before teardown.
//! This module owns every descriptor, including the loader's module .bss.
use crate::{profile::Game, svc};
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    ptr,
    sync::{
        RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::Instant,
};

type Ptr = *mut c_void;
type Text = *const c_char;
type CFRef = *const c_void;
const MIB: usize = 1 << 20;
const GIB: f64 = (1 << 30) as f64;
const MAX_FILES: usize = 1024;
const MAX_BSS: usize = 8;
const MAP_FIXED: i32 = 0x10;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE_ANON: i32 = 0x1002;
const PROT_RW: i32 = 3;

// Darwin arm64 sys/mount.h, sys/resource.h and sys/fcntl.h.
#[repr(C)]
struct StatFs {
    block_size: u32,
    io_size: i32,
    blocks: u64,
    free: u64,
    available: u64,
    files: u64,
    free_files: u64,
    id: [i32; 2],
    owner: u32,
    kind: u32,
    flags: u32,
    subtype: u32,
    name: [c_char; 16],
    paths: [u8; 2048],
    tail: [u32; 8],
}
#[repr(C)]
#[derive(Default)]
struct UsageV4 {
    uuid_and_cpu: [u64; 6],
    pageins: u64,
    process_and_child: [u64; 11],
    read: u64,
    qos: [u64; 10],
    logical_writes: u64,
    peak: u64,
    tail: [u64; 6],
}
#[repr(C)]
struct Hole {
    flags: u32,
    reserved: u32,
    offset: i64,
    length: i64,
}
const _: () = {
    assert!(size_of::<StatFs>() == 2168);
    assert!(size_of::<UsageV4>() == 296);
    assert!(size_of::<Hole>() == 24);
};

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_game_cur() -> *const Game;
    fn dm_session_events_end_crash_exit(code: i32);
    fn _exit(status: i32) -> !;
    fn atoi(s: Text) -> i32;
    fn strtoull(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn confstr(key: i32, dest: *mut c_char, capacity: usize) -> usize;
    fn getpagesize() -> i32;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    #[cfg_attr(test, link_name = "gf_mmap")]
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    #[cfg_attr(test, link_name = "gf_mincore")]
    fn mincore(base: Ptr, len: usize, flags: *mut u8) -> i32;
    fn sched_yield() -> i32;
    #[cfg_attr(test, link_name = "gf_fstatfs")]
    fn fstatfs(fd: i32, fs: *mut StatFs) -> i32;
    #[cfg_attr(test, link_name = "gf_rusage")]
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: Ptr) -> i32;
    #[cfg_attr(test, link_name = "gf_sysctl")]
    fn sysctlbyname(name: Text, buffer: Ptr, len: *mut usize, new: Ptr, new_len: usize) -> i32;
    fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFURLVolumeAvailableCapacityForImportantUsageKey: CFRef;
    fn CFURLCreateFromFileSystemRepresentation(
        alloc: CFRef,
        path: *const u8,
        n: isize,
        dir: u8,
    ) -> CFRef;
    #[cfg_attr(test, link_name = "gf_capacity")]
    fn CFURLCopyResourcePropertyForKey(
        url: CFRef,
        key: CFRef,
        value: *mut CFRef,
        error: *mut CFRef,
    ) -> u8;
    fn CFNumberGetTypeID() -> usize;
    fn CFGetTypeID(value: CFRef) -> usize;
    fn CFNumberGetValue(value: CFRef, kind: isize, out: Ptr) -> u8;
    fn CFRelease(obj: CFRef);
}

macro_rules! log {
    ($format:expr $(, $value:expr)* $(,)?) => {{
        unsafe { dm_log($format.as_ptr() $(, $value)*) }
    }};
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or_default()
}

fn env(name: &CStr) -> Option<CString> {
    let v = std::env::var_os(OsStr::from_bytes(name.to_bytes()))?;
    (!v.is_empty()).then(|| CString::new(v.as_bytes()).unwrap())
}

fn env_size(name: &CStr, min: usize, default: usize) -> usize {
    let Some(s) = env(name) else { return default };
    let mut end = ptr::null_mut();
    // strtoull preserves the host's base-0, whitespace and sign handling.
    let value = unsafe { strtoull(s.as_ptr(), &mut end, 0) };
    let shift = match unsafe { CStr::from_ptr(end) }.to_bytes() {
        [] => 0,
        [b'K' | b'k'] => 10,
        [b'M' | b'm'] => 20,
        [b'G' | b'g'] => 30,
        _ => 64,
    };
    if shift >= 64
        || value > u64::MAX >> shift
        || (value << shift) < min as u64
        || !(value << shift).is_multiple_of(MIB as u64)
    {
        log!(
            c"[dm] FATAL %s=%s: at least %zu MB, in whole %zu KB units (bytes, or whole K / M / G)",
            name.as_ptr(),
            s.as_ptr(),
            min >> 20,
            MIB >> 10
        );
        std::process::abort();
    }
    (value << shift) as usize
}

struct Config {
    dir: CString,
    chunk: usize,
    min_free: u64,
}

impl Config {
    fn load() -> Option<Self> {
        // macOS can swap. Only the explicit switch opts in, but the
        // shared host-margin setting still gets validated at startup.
        env_size(c"DM_GUEST_FILE_HOST", 0, 0);
        if env(c"DM_GUEST_FILE").is_none_or(|s| unsafe { atoi(s.as_ptr()) } <= 0) {
            return None;
        }
        let min_free = env_size(c"DM_GUEST_FILE_MIN_FREE", 0, 2 << 30) as u64;
        let chunk = env_size(c"DM_GUEST_FILE_CHUNK", 64 * MIB, 1 << 30);
        let punch = env(c"DM_GUEST_FILE_PUNCH").is_none_or(|s| unsafe { atoi(s.as_ptr()) } > 0);
        PUNCH.store(punch, Ordering::Release);
        let dir = if let Some(s) = env(c"DM_GUEST_FILE_DIR") {
            let mut bytes = s.into_bytes();
            bytes.truncate(1023);
            CString::new(bytes).unwrap()
        } else {
            let mut path = [0; 1024];
            // _CS_DARWIN_USER_TEMP_DIR
            if unsafe { confstr(65537, path.as_mut_ptr(), path.len()) } == 0 {
                log!(c"[dm] [RED] [mem] guest memory: anonymous (DM_GUEST_FILE: no temporary folder, errno %d)", errno());
                return None;
            }
            unsafe { CStr::from_ptr(path.as_ptr()) }.to_owned()
        };
        Some(Self {
            dir,
            chunk,
            min_free,
        })
    }

    // NSURL caches properties. Query a fresh object for each sample so
    // the pressure check can confirm a low reading before stopping.
    fn important(&self) -> f64 {
        let path = self.dir.as_bytes();
        unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(
                ptr::null(),
                path.as_ptr(),
                path.len() as isize,
                1,
            );
            if url.is_null() {
                return -1.0;
            }
            let mut output = ptr::null();
            let ok = CFURLCopyResourcePropertyForKey(
                url,
                kCFURLVolumeAvailableCapacityForImportantUsageKey,
                &mut output,
                ptr::null_mut(),
            );
            CFRelease(url);
            if ok == 0 || output.is_null() {
                return -1.0;
            }
            let mut bytes = 0_i64;
            let number = CFGetTypeID(output) == CFNumberGetTypeID()
                && CFNumberGetValue(output, 4, (&raw mut bytes).cast()) != 0;
            CFRelease(output);
            if number && bytes >= 0 {
                bytes as f64
            } else {
                -1.0
            }
        }
    }

    fn create(&self, name: Option<&CStr>, index: usize) -> Result<File, String> {
        let mut path = self.dir.as_bytes().to_vec();
        if !path.ends_with(b"/") {
            path.push(b'/');
        }
        path.extend_from_slice(format!("guest-{}-", std::process::id()).as_bytes());
        if let Some(name) = name {
            let bytes = if name.is_empty() {
                b"mod"
            } else {
                name.to_bytes()
            };
            path.extend_from_slice(b"bss-");
            // The original 64-byte tag includes "bss-" and a terminator.
            path.extend_from_slice(&bytes[..bytes.len().min(59)]);
            path.push(b'-');
        }
        path.extend_from_slice(format!("{index}.mem").as_bytes());
        path.truncate(1099);
        let path = OsStr::from_bytes(&path);
        let mut open = OpenOptions::new();
        open.read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(0x100); // O_NOFOLLOW
        let file = open
            .open(path)
            .or_else(|e| {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
                let _ = fs::remove_file(path);
                open.open(path)
            })
            .map_err(|e| {
                format!(
                    "cannot create {}, errno {}",
                    path.to_string_lossy(),
                    e.raw_os_error().unwrap_or_default()
                )
            })?;
        fs::remove_file(path).map_err(|e| {
            format!(
                "cannot unlink {}, errno {}",
                path.to_string_lossy(),
                e.raw_os_error().unwrap_or_default()
            )
        })?;
        Ok(file)
    }

    fn chunk_for(&self, total: usize) -> usize {
        if total.div_ceil(self.chunk) > MAX_FILES {
            total.div_ceil(MAX_FILES).next_multiple_of(MIB)
        } else {
            self.chunk
        }
    }

    // SAFETY: the caller owns this page-aligned reservation exclusively.
    // The file mappings can replace only its pages, never their neighbors.
    unsafe fn map(
        &self,
        base: usize,
        len: usize,
        name: Option<&CStr>,
    ) -> Result<(Mapping, StatFs), String> {
        let chunk = self.chunk_for(len);
        let n = len.div_ceil(chunk);
        let mut files = Vec::new();
        files.try_reserve_exact(n).map_err(|_| "out of memory")?;
        for i in 0..n {
            files.push(self.create(name, i)?);
        }
        let fs = StatFs::read(&files[0])
            .map_err(|e| format!("cannot read their disk's free space, errno {e}"))?;
        let avail = fs.avail();
        let want = self.min_free.wrapping_add(8 << 30) as f64;
        if avail < want {
            let imp = self.important();
            if imp < want || avail < self.min_free as f64 / 2.0 {
                return Err(format!(
                    "{:.1} GB free on their disk ({:.1} with what the system can purge), under {:.1}",
                    avail / GIB,
                    imp / GIB,
                    want / GIB
                ));
            }
        }

        let prot = if name.is_some() { PROT_RW } else { 0 };
        for (i, file) in files.iter().enumerate() {
            let offset = i * chunk;
            let size = (len - offset).min(chunk);
            let at = (base + offset) as Ptr;
            let error = if let Err(e) = file.set_len(size as u64) {
                format!(
                    "cannot size file {i} to {:.2} GB, errno {}",
                    size as f64 / GIB,
                    e.raw_os_error().unwrap_or_default()
                )
            } else if unsafe { mmap(at, size, prot, MAP_SHARED | MAP_FIXED, file.as_raw_fd(), 0) }
                != at
            {
                format!("cannot map file {i}, errno {}", errno())
            } else {
                continue;
            };
            // Close all files and put a partially mapped reservation back
            // exactly as it was: anonymous, with its original protection.
            drop(files);
            if offset != 0
                && unsafe {
                    mmap(
                        base as Ptr,
                        offset,
                        prot,
                        MAP_PRIVATE_ANON | MAP_FIXED,
                        -1,
                        0,
                    )
                } != base as Ptr
            {
                log!(
                    c"[dm] FATAL restore anonymous range after DM_GUEST_FILE failure (errno %d)",
                    errno()
                );
                std::process::abort();
            }
            return Err(error);
        }
        Ok((
            Mapping {
                base,
                len,
                chunk,
                files,
            },
            fs,
        ))
    }
}

impl StatFs {
    fn read(file: &File) -> Result<Self, i32> {
        let mut fs: Self = unsafe { std::mem::zeroed() };
        if unsafe { fstatfs(file.as_raw_fd(), &mut fs) } != 0 {
            return Err(errno());
        }
        fs.name[15] = 0;
        Ok(fs)
    }
    fn avail(&self) -> f64 {
        self.available as f64 * self.block_size as f64
    }
}

struct Mapping {
    base: usize,
    len: usize,
    chunk: usize,
    files: Vec<File>,
}

struct State {
    // Cache the decision even when the first mapping was a module .bss
    // or when the decision was to use anonymous memory.
    config: std::sync::OnceLock<Option<Config>>,
    main: Option<Mapping>,
    bss: Vec<Mapping>,
}
impl State {
    const fn new() -> Self {
        Self {
            config: std::sync::OnceLock::new(),
            main: None,
            bss: Vec::new(),
        }
    }
    fn mappings(&self) -> impl Iterator<Item = &Mapping> {
        self.main.iter().chain(&self.bss)
    }
}

#[unsafe(link_section = "__DATA,__dm_keep")]
static STATE: RwLock<State> = RwLock::new(State::new());
const MAIN: u8 = 1;
const BSS: u8 = 2;
static ACTIVE: AtomicU8 = AtomicU8::new(0);
static PUNCH: AtomicBool = AtomicBool::new(true);
static PUNCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn backed() -> bool {
    ACTIVE.load(Ordering::Acquire) & MAIN != 0
}
pub(crate) fn punching() -> bool {
    PUNCH.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_guest_file_active() -> i32 {
    i32::from(ACTIVE.load(Ordering::Acquire) != 0)
}

/// The loader must supply an unused, writable page range. A non-null
/// name points to a terminated module name outside that reservation.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_guest_file_map_bss(name: Text, base: Ptr, len: usize) -> i32 {
    if base.is_null() || len == 0 {
        return 0;
    }
    let name = if name.is_null() {
        c"mod"
    } else {
        unsafe { CStr::from_ptr(name) }
    };
    let pg = unsafe { getpagesize() } as usize;
    if !(base.addr() | len).is_multiple_of(pg) {
        log!(c"[dm] [RED] [mem] guest memory (%s bss): anonymous (DM_GUEST_FILE: range %p+%#zx is not %zu-byte aligned)",name.as_ptr(),base,len,pg);
        return 0;
    }
    let mut state = STATE.write().unwrap();
    let Some(cfg) = state.config.get_or_init(Config::load) else {
        return 0;
    };
    if state.bss.len() >= MAX_BSS {
        log!(c"[dm] [RED] [mem] guest memory (%s bss): anonymous (DM_GUEST_FILE: more than %d file-backed module bss ranges)",name.as_ptr(),MAX_BSS as i32);
        return 0;
    }
    let (mapping, fs) = match unsafe { cfg.map(base.addr(), len, Some(name)) } {
        Ok(v) => v,
        Err(e) => {
            log!(
                c"[dm] [RED] [mem] guest memory (%s bss): anonymous (DM_GUEST_FILE: %s)",
                name.as_ptr(),
                CString::new(e).unwrap().as_ptr()
            );
            return 0;
        }
    };
    log!(c"[dm] [mem] guest memory (%s bss): %d files of %.2f GB in %s (unlinked, sparse, shared), %.2f GB in all, on the %s volume, %.1f GB free on it (%.1f with what the system can purge)",
        name.as_ptr(), mapping.files.len() as i32, mapping.chunk.min(len) as f64/GIB,cfg.dir.as_ptr(),len as f64/GIB,fs.name.as_ptr(),fs.avail()/GIB,cfg.important()/GIB);
    state.bss.push(mapping);
    ACTIVE.fetch_or(BSS, Ordering::Release);
    1
}

/// The caller must own an unused PROT_NONE reservation of len bytes at base.
pub(crate) unsafe fn guest_file_init(base: usize, len: usize) {
    let mut state = STATE.write().unwrap();
    let Some(cfg) = state.config.get_or_init(Config::load) else {
        return;
    };
    let (mapping, fs) = match unsafe { cfg.map(base, len, None) } {
        Ok(v) => v,
        Err(e) => {
            log!(
                c"[dm] [RED] [mem] guest memory: anonymous (DM_GUEST_FILE: %s)",
                CString::new(e).unwrap().as_ptr()
            );
            return;
        }
    };
    let avail = fs.avail();
    let imp = cfg.important();
    let most = avail.max(imp);
    let mode = if punching() {
        c"on"
    } else {
        c"off (DM_GUEST_FILE_PUNCH=0)"
    };
    log!(c"[dm] [mem] guest memory: %d files of %.2f GB in %s (unlinked, sparse, shared), %.2f GB in all, on the %s volume, %.1f GB free on it (%.1f with what the system can purge); holes punched where the game gives memory back: %s",
        mapping.files.len() as i32,mapping.chunk as f64/GIB,cfg.dir.as_ptr(),len as f64/GIB,fs.name.as_ptr(),avail/GIB,imp/GIB,mode.as_ptr());
    let pool = unsafe { (*dm_game_cur()).app_pool };
    if cfg.min_free != 0 && most < pool.wrapping_add(cfg.min_free) as f64 {
        log!(c"[dm] [RED] [mem] guest file: the files may take up to the memory pool, %.1f GB, and %.1f GB is free: the game is stopped if under %.1f GB is left",pool as f64/GIB,most/GIB,cfg.min_free as f64/GIB);
    }
    if unsafe { CStr::from_ptr(fs.name.as_ptr()) } != c"apfs" || fs.flags & 0x1000 == 0 {
        log!(c"[dm] [RED] [mem] guest file: not on a local APFS volume, where it may not be sparse, or be slow");
    }
    state.main = Some(mapping);
    ACTIVE.fetch_or(MAIN, Ordering::Release);
}

pub(crate) fn guest_file_teardown() {
    let mut state = STATE.write().unwrap();
    ACTIVE.store(0, Ordering::Release);
    *state = State::new();
    PUNCH.store(true, Ordering::Release);
    PUNCHED.store(0, Ordering::Relaxed);
}

// A release may straddle file boundaries. The final chunk can be short.
// Wired pages can survive a punch, so SVC still zeroes reopened ranges.
pub(crate) fn guest_file_punch(mut lo: usize, hi: usize) {
    static ERRORS: AtomicU64 = AtomicU64::new(0);
    let state = STATE.read().unwrap();
    let Some(map) = &state.main else {
        return;
    };
    if lo < map.base || hi > map.base + map.len {
        return;
    }
    while lo < hi {
        let offset = lo - map.base;
        let index = offset / map.chunk;
        let start = offset % map.chunk;
        let len = (hi - lo).min(map.chunk - start);
        let hole = Hole {
            flags: 0,
            reserved: 0,
            offset: start as i64,
            length: len as i64,
        };
        // F_PUNCHHOLE consumes a pointer to fpunchhole_t.
        if unsafe { fcntl(map.files[index].as_raw_fd(), 99, &raw const hole) } == 0 {
            PUNCHED.fetch_add(len as u64, Ordering::Relaxed);
        } else if ERRORS.fetch_add(1, Ordering::Relaxed) < 4 {
            log!(c"[dm] [RED] [mem] guest file: F_PUNCHHOLE file %zu +%#zx+%#zx failed (errno %d): the range keeps its disk blocks",index,start,len,errno());
        }
        lo += len;
    }
}

// Limit XNU's per-file lock hold on the fault path. One slice is at
// most 16 MiB on either host page size and needs no heap allocation.
fn dirty_pages(mut base: usize, len: usize, pg: usize) -> Option<usize> {
    let mut flags = [0_u8; 4096];
    let max_pages = ((16 * MIB) / pg).clamp(1, flags.len());
    let mut pages = len.div_ceil(pg);
    let mut dirty = 0;
    while pages != 0 {
        let n = pages.min(max_pages);
        if unsafe { mincore(base as Ptr, n * pg, flags.as_mut_ptr()) } != 0 {
            return None;
        }
        dirty += flags[..n].iter().filter(|&&x| x & 4 != 0).count(); // MINCORE_MODIFIED
        pages -= n;
        base += n * pg;
        if pages != 0 {
            unsafe {
                sched_yield();
            }
        }
    }
    Some(dirty)
}

impl State {
    fn ranges(&self, pg: usize) -> impl Iterator<Item = (usize, usize)> {
        self.main
            .iter()
            .flat_map(move |map| {
                svc::guest_file_spans()
                    .into_iter()
                    .filter_map(move |(base, len)| {
                        let offset = base.checked_sub(map.base)?;
                        let start = offset / pg;
                        let end = offset.saturating_add(len).div_ceil(pg).min(map.len / pg);
                        (end > start).then(|| (map.base + start * pg, (end - start) * pg))
                    })
            })
            .chain(self.bss.iter().map(|m| (m.base, m.len)))
    }

    fn dirty(&self, pg: usize) -> f64 {
        let total = self.ranges(pg).try_fold(0usize, |n, (base, len)| {
            Some(n + dirty_pages(base, len, pg)?)
        });
        total.map_or(-1.0, |n| n as f64 * pg as f64)
    }

    fn allocated(&self) -> f64 {
        self.mappings()
            .flat_map(|m| &m.files)
            .filter_map(|f| f.metadata().ok())
            .map(|s| s.blocks() as f64 * 512.0)
            .sum()
    }
}

struct Watcher {
    pg: usize,
    memory: usize,
    warned: bool,
    dirty: Option<f64>,
    count_ms: f64,
    dirty_at: u64,
    important: f64,
    sampled_avail: f64,
    important_at: u64,
}
impl Watcher {
    fn new() -> Self {
        let mut memory = 0_usize;
        let mut size = size_of::<usize>();
        if unsafe {
            sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut memory).cast(),
                &mut size,
                ptr::null_mut(),
                0,
            )
        } != 0
        {
            memory = 0;
        }
        Self {
            pg: unsafe { getpagesize() } as usize,
            memory,
            warned: false,
            dirty: None,
            count_ms: 0.0,
            dirty_at: 0,
            important: -1.0,
            sampled_avail: 0.0,
            important_at: 0,
        }
    }

    fn count(&mut self, files: &State, sec: u64) {
        let start = Instant::now();
        self.dirty = Some(files.dirty(self.pg));
        self.count_ms = start.elapsed().as_secs_f64() * 1000.0;
        self.dirty_at = sec;
    }
    fn sample(&mut self, cfg: &Config, sec: u64, avail: f64) {
        self.important = cfg.important();
        self.sampled_avail = avail;
        self.important_at = sec;
    }
    fn need(&self, upper: f64) -> f64 {
        // Preserve zero when all pages are clean. A failed mincore is
        // reported as -1 and adds nothing to the dirty reserve.
        self.dirty.unwrap_or(upper).max(0.0)
    }

    fn tick(&mut self, files: &State, cfg: &Config, sec: u64) -> bool {
        let avail = files
            .mappings()
            .next()
            .and_then(|m| StatFs::read(&m.files[0]).ok())
            .map_or(-1.0, |fs| fs.avail());
        let opened = files.ranges(self.pg).map(|(_, len)| len).sum::<usize>();
        let upper = if self.memory == 0 {
            opened
        } else {
            opened.min(self.memory)
        } as f64;
        let min = cfg.min_free as f64;
        let guard = avail >= 0.0 && min > 0.0;
        if sec % 10 == 1 {
            if guard && avail < min + upper + 2.0 * GIB {
                self.count(files, sec);
            } else {
                self.dirty = None;
            }
        }
        if guard && self.dirty.is_none() && avail - upper < min + GIB {
            self.count(files, sec);
        }
        let mut need = self.need(upper);
        let mut room = avail - need;
        if guard && room < min {
            if self.important < 0.0 || sec - self.important_at >= 10 {
                self.sample(cfg, sec, avail);
            }
            // Deduct any space lost since sampling purgeable capacity.
            // A stale dirty count can include pages already flushed. Take
            // fresh readings of both quantities before a fatal decision.
            let estimate = self.important - (self.sampled_avail - avail).max(0.0);
            let mut stop = room < min / 2.0 || estimate - need < min;
            if stop && (self.dirty_at != sec || self.important_at != sec) {
                if self.dirty_at != sec {
                    self.count(files, sec);
                    need = self.need(upper);
                    room = avail - need;
                }
                if room < min && self.important_at != sec {
                    self.sample(cfg, sec, avail);
                }
                stop = room < min / 2.0 || (room < min && self.important - need < min);
            }
            if stop {
                log!(c"[dm] [RED] [mem] guest file: %.1f GB free on its disk (%.1f with what the system can purge), %.1f GB of it still to be taken by dirty pages: under %.1f GB left, stopping the game",avail/GIB,self.important/GIB,need/GIB,min/GIB);
                return true;
            }
            if !self.warned && room < min {
                self.warned = true;
                log!(c"[dm] [mem] guest file: %.1f GB free on its disk, less %.1f GB for dirty pages, is under %.1f GB, but %.1f GB with what the system can purge: going on (stopping under %.1f GB of f_bavail)",avail/GIB,need/GIB,min/GIB,self.important/GIB,min/2.0/GIB);
            }
        }
        if sec.is_multiple_of(10) {
            if sec - self.important_at >= 10 {
                self.sample(cfg, sec, avail);
            }
            let red = guard && self.important.max(avail) - need < min + GIB;
            self.report(files, red, need, avail);
        }
        false
    }

    fn report(&self, files: &State, red: bool, need: f64, avail: f64) {
        let mut usage = UsageV4::default();
        let ok =
            unsafe { proc_pid_rusage(std::process::id() as i32, 4, (&raw mut usage).cast()) } == 0;
        let gb = |bytes: u64| if ok { bytes as f64 / GIB } else { -1.0 };
        let [footprint, internal, compressed, external] = crate::memstat::guest_file_vm();
        let note = if let Some(n) = self.dirty {
            format!(
                "{:.2} GB dirty in memory ({:.0} ms chunked, every 10 s)",
                n / GIB,
                self.count_ms
            )
        } else {
            format!("<={:.2} GB upper bound (mincore skipped)", need / GIB)
        };
        let prefix = if red { c"[RED] " } else { c"" };
        log!(c"[dm] %s[mem] guest file: %.2f GB allocated on disk, %s, %.2f GB given back as holes; process read %.2f GB, %llu page-ins, logical writes %.2f GB; footprint %.2f GB (internal %.2f, compressed %.2f, peak so far %.2f), file pages mapped (external) %.2f GB; %.1f GB free on its disk (%.1f with what the system can purge)",
            prefix.as_ptr(),files.allocated()/GIB,CString::new(note).unwrap().as_ptr(),PUNCHED.load(Ordering::Relaxed) as f64/GIB,
            gb(usage.read),if ok {usage.pageins} else {0},gb(usage.logical_writes),footprint as f64/GIB,internal as f64/GIB,compressed as f64/GIB,gb(usage.peak),external as f64/GIB,avail/GIB,self.important/GIB);
    }
}

pub(crate) fn guest_file_thread() {
    let mut watcher = Watcher::new();
    unsafe {
        pthread_set_qos_class_self_np(0x11, 0);
    } // QOS_CLASS_UTILITY
    for sec in 1_u64.. {
        if svc::bg_sleep(1) {
            return;
        }
        // The sweep takes SVC's map lock and calls guest_file_punch.
        // Never hold the descriptor lock while entering it.
        if backed() && sec.is_multiple_of(10) {
            svc::guest_file_sweep();
        }
        let state = STATE.read().unwrap();
        let Some(Some(cfg)) = state.config.get() else {
            return;
        };
        if watcher.tick(&state, cfg, sec) {
            drop(state);
            unsafe {
                dm_session_events_end_crash_exit(87);
                _exit(87);
            }
        }
    }
}
