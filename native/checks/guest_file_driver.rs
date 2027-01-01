//! Compare the pinned SVC file backing and the Rust implementation in
//! separate processes. Only scratch mappings are real. Time, storage pressure,
//! memory statistics and the guest address spans are scripted here.
use std::{
    cell::RefCell,
    ffi::{CStr, c_char, c_void},
    fs::{self, File},
    io,
    os::{
        fd::BorrowedFd,
        unix::fs::{MetadataExt, symlink},
    },
    ptr,
};

#[cfg(not(reference))]
mod guest_file;
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;

type Ptr = *mut c_void;
type Text = *const c_char;
type CFRef = *const c_void;
const MIB: usize = 1 << 20;
const GIB: usize = 1 << 30;
const PROT_RW: i32 = 3;
const PRIVATE_ANON: i32 = 0x1002;
const F_GETFD: i32 = 1;
const MODIFIED: u8 = 4;
const MODIFIED_OTHER: u8 = 0x10;
const INCORE: u8 = 1;
const ENOMEM: i32 = 12;
const EIO: i32 = 5;

unsafe extern "C" {
    fn __error() -> *mut i32;
    fn getpagesize() -> i32;
    fn fcntl(fd: i32, op: i32, ...) -> i32;
    fn mmap(addr: Ptr, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> Ptr;
    fn mprotect(addr: Ptr, len: usize, prot: i32) -> i32;
    fn mincore(base: Ptr, len: usize, data: *mut u8) -> i32;
    fn mlock(addr: Ptr, len: usize) -> i32;
    fn munlock(addr: Ptr, len: usize) -> i32;
    fn munmap(addr: Ptr, len: usize) -> i32;
    fn dm_guest_file_map_bss(name: Text, base: Ptr, len: usize) -> i32;
    fn dm_guest_file_active() -> i32;
    fn gf_init(base: usize, len: usize);
    fn gf_teardown();
    fn gf_run();
    fn gf_punch(lo: usize, hi: usize);
    fn gf_punched() -> u64;
    fn gf_flags() -> i32;
    fn gf_dirty() -> f64;
    fn gf_opened() -> usize;
    fn gf_chunk(total: usize, pref: usize) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFURLVolumeAvailableCapacityForImportantUsageKey: CFRef;
    static kCFBooleanTrue: CFRef;
    fn CFRetain(value: CFRef) -> CFRef;
    fn CFNumberCreate(alloc: CFRef, kind: isize, value: *const i64) -> CFRef;
}

#[derive(Default)]
struct Script {
    id: Option<usize>,
    trial: usize,
    second: usize,
    sweeps: usize,
    capacities: usize,
    maps: usize,
    fail_map: usize,
    scans: usize,
    dirty_left: usize,
    spans: [(usize, usize); 3],
    touched: [usize; 2],
    observed_dirty: usize,
    observed_touched: usize,
}

// The watcher runs synchronously. Release each borrow before calling back
// into either implementation, which can make nested fixture requests.
thread_local! {
    static SCRIPT: RefCell<Script> = RefCell::new(Script::default());
    static PROFILE: profile::Game = const {
        // SAFETY: remaining profile fields are integers and nullable pointers.
        profile::Game { app_pool: 21 * GIB as u64, ..unsafe { std::mem::zeroed() } }
    };
}

fn state<T>(f: impl FnOnce(&mut Script) -> T) -> T {
    SCRIPT.with_borrow_mut(f)
}

fn page_size() -> usize {
    unsafe { getpagesize() as usize }
}

#[unsafe(no_mangle)]
extern "C" fn dm_game_cur() -> *const profile::Game {
    PROFILE.with(ptr::from_ref)
}

fn report(label: &str) {
    state(|s| {
        println!(
            "{label} {} cap {} scans {} sweeps {}",
            s.second, s.capacities, s.scans, s.sweeps
        );
    });
}

#[unsafe(no_mangle)]
extern "C" fn dm_session_events_end_crash_exit(code: i32) {
    assert_eq!(code, 87);
    report("stop");
}

mod memstat {
    pub(crate) fn guest_file_vm() -> [u64; 4] {
        [1 << 30, 2 << 30, 3 << 30, 4 << 30]
    }
}

#[cfg(reference)]
#[unsafe(no_mangle)]
unsafe extern "C" fn gf_task(task: u32, flavor: i32, out: *mut i32, count: *mut u32) -> i32 {
    unsafe extern "C" {
        static mach_task_self_: u32;
        static gf_task_count: u32;
    }
    let words = unsafe { *count };
    assert_eq!(task, unsafe { mach_task_self_ });
    assert_eq!(flavor, 22);
    assert_eq!(words, unsafe { gf_task_count });
    // Darwin task_vm_info uses four-byte packing and counts 32-bit words.
    assert!(words >= 38);
    unsafe { out.write_bytes(0, words as usize) };
    for (index, value) in [18, 6, 15, 8].into_iter().zip(memstat::guest_file_vm()) {
        unsafe { out.cast::<u64>().add(index).write_unaligned(value) };
    }
    0
}

#[cfg(not(reference))]
mod svc {
    pub(crate) fn bg_sleep(sec: u32) -> bool {
        super::gf_sleep(sec) != 0
    }
    pub(crate) fn guest_file_sweep() {
        super::gf_sweep();
    }
    pub(crate) fn guest_file_spans() -> [(usize, usize); 3] {
        super::state(|s| s.spans)
    }
}

#[cfg(reference)]
#[unsafe(no_mangle)]
unsafe extern "C" fn gf_spans(out: *mut usize) {
    for (i, (addr, len)) in state(|s| s.spans).into_iter().enumerate() {
        unsafe {
            *out.add(i * 2) = addr;
            *out.add(i * 2 + 1) = len;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn gf_sweep() {
    state(|s| s.sweeps += 1);
}

#[unsafe(no_mangle)]
extern "C" fn gf_sleep(sec: u32) -> i32 {
    assert_eq!(sec, 1);
    state(|s| {
        let id = s.id.unwrap();
        if s.second == 23 {
            return 1;
        }
        s.second += 1;
        let pg = page_size();
        s.dirty_left = match id {
            8 => 20 * MIB / pg,
            13 => (s.trial * 661 + s.second * 137) % (18 * MIB / pg),
            _ => match s.second {
                1 | 2 => 12 * MIB / pg,
                3 => 4 * MIB / pg,
                _ => 0,
            },
        };
        0
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gf_mmap(
    addr: Ptr,
    len: usize,
    prot: i32,
    flags: i32,
    fd: i32,
    off: i64,
) -> Ptr {
    if fd >= 0 {
        assert_eq!(unsafe { fcntl(fd, F_GETFD) } & 1, 1);
        // Inspect a duplicate without taking ownership of the guest descriptor.
        let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
        let meta = File::from(borrowed.try_clone_to_owned().unwrap())
            .metadata()
            .unwrap();
        assert_eq!(meta.nlink(), 0);
        assert_eq!(meta.len(), len as u64);
        if state(|s| {
            s.maps += 1;
            s.maps == s.fail_map
        }) {
            unsafe { *__error() = ENOMEM };
            return usize::MAX as Ptr;
        }
    }
    unsafe { mmap(addr, len, prot, flags, fd, off) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gf_mincore(base: Ptr, len: usize, data: *mut u8) -> i32 {
    let pg = page_size();
    assert!(len <= 16 * MIB && len.is_multiple_of(pg));
    let pages = len / pg;
    state(|s| {
        s.scans += 1;
        if s.id.is_none() {
            // Dirty bits can change during writeback. Record what the kernel
            // actually reported and verify that both locked pages were visited.
            let rc = unsafe { mincore(base, len, data) };
            if rc == 0 {
                let flags = unsafe { std::slice::from_raw_parts(data, pages) };
                s.observed_dirty += flags.iter().filter(|&&v| v & MODIFIED != 0).count();
                for addr in s.touched {
                    let offset = addr.wrapping_sub(base as usize);
                    if offset < len {
                        assert_ne!(flags[offset / pg] & INCORE, 0);
                        s.observed_touched += 1;
                    }
                }
            }
            return rc;
        }
        if s.id == Some(7) {
            unsafe { *__error() = ENOMEM };
            return -1;
        }
        let dirty = s.dirty_left.min(pages);
        unsafe {
            data.write_bytes(MODIFIED, dirty);
            data.add(dirty).write_bytes(MODIFIED_OTHER, pages - dirty);
        }
        s.dirty_left -= dirty;
        0
    })
}

impl Script {
    fn available(&self) -> Option<usize> {
        let sec = self.second;
        let Some(id) = self.id else {
            return match self.trial % 17 {
                2 => None,
                3 => Some(3 * GIB),
                4 => Some(32 * MIB),
                5 => Some(7 * GIB),
                _ => Some(20 * GIB),
            };
        };
        if sec == 0 {
            return Some(20 * GIB);
        }
        let mb = match id {
            0..=4 if sec <= 2 => 117,
            0 | 1 if sec == 3 => 109,
            0 => 105,
            1 if sec == 4 => 101,
            1 => 95,
            2..=4 if sec == 3 => 90,
            2 => 80,
            3 => 49,
            4 => 90 - 10 * (sec - 3),
            5 if sec >= 5 => 99,
            6 if !sec.is_multiple_of(3) => return None,
            7 | 8 => 112,
            9 => 55,
            10 => 0,
            11 => 2149,
            12 => 2200,
            13 => match (self.trial * 7 + sec * 13) % 17 {
                0 => return None,
                1..=3 => return Some(3 * GIB),
                4 | 5 => 2140 + self.trial % 75,
                _ => 72 + (self.trial * 23 + sec * 29) % 84,
            },
            _ => return Some(20 * GIB),
        };
        Some(mb * MIB)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gf_fstatfs(fd: i32, fs: *mut u8) -> i32 {
    assert!(unsafe { fcntl(fd, F_GETFD) } >= 0);
    let (available, trial) = state(|s| (s.available(), s.trial));
    let Some(available) = available else {
        unsafe { *__error() = EIO };
        return -1;
    };
    // Offsets and sizes for both Darwin records are asserted in guest_file.c.
    let name = if trial % 19 == 7 { c"hfs" } else { c"apfs" };
    let bytes = name.to_bytes_with_nul();
    unsafe {
        fs.write_bytes(0, 2168);
        fs.cast::<u32>().write(4096);
        fs.add(24)
            .cast::<u64>()
            .write_unaligned((available / 4096) as u64);
        fs.add(64)
            .cast::<u32>()
            .write(if trial % 19 == 8 { 0 } else { 0x1000 });
        fs.add(72)
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gf_capacity(
    url: CFRef,
    key: CFRef,
    value: *mut CFRef,
    error: *mut CFRef,
) -> u8 {
    assert!(!url.is_null() && !value.is_null() && error.is_null());
    assert_eq!(key, unsafe {
        kCFURLVolumeAvailableCapacityForImportantUsageKey
    });
    let (id, trial, second) = state(|s| {
        s.capacities += 1;
        (s.id, s.trial, s.second)
    });
    let bytes = if id.is_none() {
        match trial % 17 {
            5 => 7 * GIB as i64,
            6 => return 0,
            7 => -42,
            8 => {
                unsafe { *value = CFRetain(kCFBooleanTrue) };
                return 1;
            }
            _ => 20 * GIB as i64,
        }
    } else if second == 0 {
        20 * GIB as i64
    } else {
        let mb = match id {
            Some(2 | 3 | 9) => 500,
            Some(4) => 160 - 10 * second as i64,
            Some(13) => 120 + ((trial * 19 + second * 3) % 51) as i64,
            _ => 0,
        };
        mb * MIB as i64
    };
    unsafe { *value = CFNumberCreate(ptr::null(), 4, &bytes) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gf_sysctl(
    key: Text,
    buf: *mut u64,
    len: *mut usize,
    new: Ptr,
    newlen: usize,
) -> i32 {
    assert_eq!(unsafe { CStr::from_ptr(key) }, c"hw.memsize");
    assert!(unsafe { *len } == 8 && new.is_null() && newlen == 0);
    let (id, trial) = state(|s| (s.id, s.trial));
    let bytes = match id {
        Some(6) => return -1,
        Some(12) => 8 * MIB,
        Some(13) => (trial % 64) * MIB,
        _ => 64 * GIB,
    };
    unsafe { *buf = bytes as u64 };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gf_rusage(pid: i32, flavor: i32, out: *mut u8) -> i32 {
    assert_eq!(pid, std::process::id() as i32);
    assert_eq!(flavor, 4);
    if state(|s| s.id) == Some(6) {
        return -1;
    }
    unsafe {
        out.write_bytes(0, 296);
        out.add(48).cast::<u64>().write_unaligned(991);
        out.add(144).cast::<u64>().write_unaligned(5 * GIB as u64);
        out.add(232).cast::<u64>().write_unaligned(6 * GIB as u64);
        out.add(240).cast::<u64>().write_unaligned(7 * GIB as u64);
    }
    0
}

fn fds() -> usize {
    (0..256)
        .filter(|&fd| unsafe { fcntl(fd, F_GETFD) >= 0 })
        .count()
}

struct Mapping {
    base: *mut u8,
    len: usize,
}

impl Mapping {
    fn new(len: usize, prot: i32) -> Self {
        let base = unsafe { mmap(ptr::null_mut(), len, prot, PRIVATE_ANON, -1, 0) };
        assert_ne!(base.addr(), usize::MAX);
        Self {
            base: base.cast(),
            len,
        }
    }

    fn setup(&self) {
        let addr = self.base.addr();
        state(|s| {
            s.spans = [
                (addr, 18 * MIB + s.trial * 113),
                (addr + 20 * MIB + s.trial, 3 * MIB + s.trial * 7),
                (
                    addr + 40 * MIB,
                    if s.trial.is_multiple_of(3) {
                        s.trial * 37
                    } else {
                        26 * MIB
                    },
                ),
            ];
        });
        // SAFETY: this page-aligned reservation is owned until after teardown.
        unsafe { gf_init(addr, self.len) };
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        assert_eq!(unsafe { munmap(self.base.cast(), self.len) }, 0);
    }
}

fn configure(trial: usize) {
    let size = format!("{}M", 64 + trial % 5);
    let chunks = [&size, "0x4000000", "65536k", "64m", "", "1G"];
    let dir = if trial % 17 == 9 {
        "absent"
    } else if trial.is_multiple_of(2) {
        "sparse"
    } else {
        "sparse/"
    };
    // SAFETY: the standalone harness runs its watcher on the main thread.
    unsafe {
        std::env::set_var(
            "DM_GUEST_FILE",
            if trial.is_multiple_of(13) { "0" } else { "  2" },
        );
        if trial.is_multiple_of(26) {
            std::env::remove_var("DM_GUEST_FILE");
        }
        std::env::set_var("DM_GUEST_FILE_DIR", dir);
        std::env::set_var(
            "DM_GUEST_FILE_MIN_FREE",
            if trial.is_multiple_of(11) {
                "0"
            } else {
                "100M"
            },
        );
        std::env::set_var("DM_GUEST_FILE_CHUNK", chunks[trial % 6]);
        std::env::set_var(
            "DM_GUEST_FILE_PUNCH",
            if trial.is_multiple_of(7) { "0" } else { "1" },
        );
    }
    state(|s| {
        *s = Script {
            trial,
            fail_map: match trial % 17 {
                10 => 1,
                11 => 2,
                _ => 0,
            },
            ..Script::default()
        };
    });
}

fn roundtrip(trial: usize) {
    configure(trial);
    let pg = page_size();
    let len = 69 * MIB + (trial + 1) * pg;
    let total = (trial + 1) * GIB + trial % 2 * pg;
    let chunk = unsafe { gf_chunk(total, (64 + trial % 7) * MIB) };
    assert!((1..=1024).contains(&total.div_ceil(chunk)));
    println!("trial {trial} chunk {chunk}");
    let base = Mapping::new(len, 0);
    let image = Mapping::new(len + 12 * pg, PROT_RW);
    let img = image.base;
    // SAFETY: the image has a guard page on each side of the BSS and
    // additional room for nine single-page registrations. Never create a
    // Rust reference into a range the guest is permitted to remap.
    let bss = unsafe { img.add(pg) };
    unsafe {
        *img = 23;
        *img.add(len + pg) = 71;
        assert_eq!(
            dm_guest_file_map_bss(c"bad".as_ptr(), bss.add(1).cast(), pg),
            0
        );
        assert_eq!(
            dm_guest_file_map_bss(c"bad".as_ptr(), bss.cast(), pg + 1),
            0
        );
        assert_eq!(dm_guest_file_map_bss(ptr::null(), ptr::null_mut(), pg), 0);
        assert_eq!(dm_guest_file_map_bss(ptr::null(), bss.cast(), 0), 0);
        assert_eq!(dm_guest_file_active(), 0);
        assert_eq!(gf_flags(), 2);
    }
    let stale = format!("sparse/guest-{}-0.mem", std::process::id());
    symlink("missing-target", &stale).unwrap();
    let before = fds();
    if !trial.is_multiple_of(2) {
        base.setup();
    }
    let name = match trial % 4 {
        0 => ptr::null(),
        1 => c"".as_ptr(),
        _ => c"module".as_ptr(),
    };
    let mapped = unsafe { dm_guest_file_map_bss(name, bss.cast(), len) };
    println!(
        "bss {mapped} active {} flags {}",
        unsafe { dm_guest_file_active() },
        unsafe { gf_flags() }
    );
    if trial.is_multiple_of(2) {
        // Recheck the process-wide decision after changing the environment.
        unsafe {
            std::env::set_var(
                "DM_GUEST_FILE",
                if trial.is_multiple_of(13) { "1" } else { "0" },
            )
        };
        base.setup();
    }
    // SAFETY: both pages are inside the writable image reservation. Lock
    // them only while checking the dirty-page accounting.
    unsafe {
        let last = bss.add(len - pg);
        assert_eq!((*bss, *bss.add(len - 1)), (0, 0));
        assert_eq!(mlock(bss.cast(), pg), 0);
        assert_eq!(mlock(last.cast(), pg), 0);
        *bss = 55;
        *bss.add(len - 1) = 99;
        assert_eq!((*img, *img.add(len + pg)), (23, 71));
        state(|s| s.touched = [bss.addr(), last.addr()]);
        let dirty = gf_dirty();
        state(|s| {
            assert_eq!(dirty, (s.observed_dirty * pg) as f64);
            assert_eq!(s.observed_touched, if mapped != 0 { 2 } else { 0 });
        });
        assert_eq!(munlock(bss.cast(), pg), 0);
        assert_eq!(munlock(last.cast(), pg), 0);
        if trial % 12 == 1 {
            for j in 0..9 {
                let extra = img.add(len + (2 + j) * pg);
                println!(
                    "extra {}",
                    dm_guest_file_map_bss(c"extra".as_ptr(), extra.cast(), pg)
                );
            }
        }
        let (touched, scans) = state(|s| (s.observed_touched, s.scans));
        println!(
            "active {} flags {} opened {} touched {touched} scans {scans}",
            dm_guest_file_active(),
            gf_flags(),
            gf_opened()
        );
        if gf_flags() == 3 {
            let p = base.base.add(64 * MIB - pg);
            assert_eq!(mprotect(p.cast(), 2 * pg, PROT_RW), 0);
            *p = 71;
            *p.add(pg) = 92;
            gf_punch(p.addr(), p.addr() + 2 * pg);
            assert_eq!(gf_punched(), (2 * pg) as u64);
            assert_eq!((*p, *p.add(pg)), (0, 0));
        }
        let (maps, capacities) = state(|s| (s.maps, s.capacities));
        println!("maps {maps} punched {} capacity {capacities}", gf_punched());
        gf_teardown();
        assert_eq!(
            (dm_guest_file_active(), gf_flags(), gf_punched()),
            (0, 2, 0)
        );
    }
    drop(image);
    drop(base);
    if let Err(err) = fs::remove_file(stale) {
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
    if trial > 0 {
        assert_eq!(fds(), before);
    }
}

fn pressure(id: usize) {
    state(|s| s.id = Some(id));
    // SAFETY: configure once before the synchronous pressure trace.
    unsafe {
        std::env::set_var("DM_GUEST_FILE", "1");
        std::env::set_var("DM_GUEST_FILE_DIR", "sparse");
        std::env::set_var(
            "DM_GUEST_FILE_MIN_FREE",
            if id == 10 { "0" } else { "100M" },
        );
    }
    let mapping = Mapping::new(64 * MIB, PROT_RW);
    if id == 9 {
        let mapped =
            unsafe { dm_guest_file_map_bss(c"watch".as_ptr(), mapping.base.cast(), mapping.len) };
        assert_ne!(mapped, 0);
    } else {
        mapping.setup();
    }
    assert_ne!(unsafe { dm_guest_file_active() }, 0);
    let rounds = if id == 13 { 256 } else { 1 };
    for trial in 0..rounds {
        state(|s| {
            s.trial = trial;
            s.second = 0;
            s.sweeps = 0;
            s.scans = 0;
            s.capacities = 0;
        });
        unsafe { gf_run() };
        report("done");
    }
    unsafe { gf_teardown() };
}

fn main() {
    if let Some(id) = std::env::args().nth(1) {
        pressure(id.parse().unwrap());
    } else {
        for trial in 0..256 {
            roundtrip(trial);
        }
    }
}
