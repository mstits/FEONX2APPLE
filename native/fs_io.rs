// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! File handles, positional I/O and optional read tracing from nxnative's hle_fs.c.
use super::*;
use std::{
    collections::HashMap,
    fs::OpenOptions,
    mem::transmute,
    os::fd::AsRawFd,
    sync::{
        OnceLock,
        atomic::{
            AtomicBool, AtomicU8,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

const READ: i32 = 1;
const WRITE_OR_APPEND: i32 = 2 | 4;
const MAX_FD: usize = 65536;
const EINTR: i32 = 4;
const EFAULT: i32 = 14;
const ENOSPC: i32 = 28;
const CLOSE_SYM: &CStr = c"_ZN2nn2fs9CloseFileENS0_10FileHandleE";

unsafe extern "C" {
    static mut g_is_arm32: i32;
    fn pread(fd: i32, buf: *mut c_void, len: usize, off: i64) -> isize;
    fn pwrite(fd: i32, buf: *const c_void, len: usize, off: i64) -> isize;
    fn ftruncate(fd: i32, size: i64) -> i32;
    fn _exit(status: i32) -> !;
    fn atoi(s: Text) -> i32;
    fn dm_guest_write_prepare(address: *mut c_void, len: usize);
    fn now_ns() -> u64;
    static mut g_t0_ns: u64;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn vm_region_64(
        task: u32,
        address: *mut usize,
        size: *mut usize,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        object: *mut u32,
    ) -> i32;
    fn fopen(name: Text, mode: Text) -> *mut c_void;
    fn fclose(stream: *mut c_void) -> i32;
    fn setvbuf(stream: *mut c_void, buf: *mut c_char, mode: i32, len: usize) -> i32;
    fn fprintf(stream: *mut c_void, fmt: Text, ...) -> i32;
}

fn seconds() -> f64 {
    unsafe { now_ns().wrapping_sub(g_t0_ns) as f64 / 1e9 }
}

fn image_handle(h: u64) -> bool {
    h >> 58 == 1
}
fn archive_handle(h: u64) -> bool {
    h >> 57 == 1
}
fn image_file(h: u64) -> Option<(Arc<Image>, ImageEntry)> {
    let image = image_at(((h >> 32) & 0x3ffffff) as usize)?;
    let entry = image.entry(h as u32 as usize)?;
    Some((image, entry))
}

// FileHandle has four guest tag bits. Below we work with the value before
// that shift. An integer matching a host descriptor is never proof of ownership.
// Pin the file and its transaction together before releasing the table lock.
// A concurrent CloseFile can then withdraw the ID immediately but cannot cause
// descriptor reuse midway through a read, write, truncate or size query.
struct OpenFile {
    file: File,
    mode: u8,
    txn: Option<usize>,
    work_gen: u64,
}
#[derive(Default)]
struct Files {
    live: HashMap<u64, Arc<OpenFile>>,
    issued: Vec<bool>,
    serial: u64,
}
static FILES: LazyLock<RwLock<Files>> = LazyLock::new(RwLock::default);
impl Files {
    fn register(&mut self, file: File, mode: i32, txn: Option<usize>) -> Option<u64> {
        let fd = file.as_raw_fd() as usize;
        if fd >= self.issued.len() {
            self.issued.resize(fd + 1, false);
        }
        let base = fd as u64 + 1;
        // Preserve the SDK-facing fd+1 value on first use, including fd 0.
        // Reusing it after close would make old and new handles indistinguishable.
        let id = if !self.issued[fd] {
            self.issued[fd] = true;
            base
        } else if unsafe { g_is_arm32 != 0 } {
            // arm32::intern passes these aligned, 32-bit IDs through. Avoid
            // 0x4xxxxxxx, whose bridge slots can be reassigned after close.
            self.serial += 1;
            if self.serial + MAX_FD as u64 == 0x0400_0000 {
                self.serial = 0x0500_0000 - MAX_FD as u64;
            }
            let id = self.serial + MAX_FD as u64;
            if id > (u32::MAX >> 4) as u64 {
                return None;
            }
            id
        } else {
            // Guest bit 59 marks reused host files. The directory, archive and
            // image namespaces use bits 60, 61 and 62. Never wrap a live ID.
            self.serial += 1;
            if self.serial >= 1 << 38 {
                return None;
            }
            (1 << 55) | (self.serial << 17) | base
        };
        let work_gen = txn.map_or(0, |i| TXNS[i].work_gen.load(SeqCst));
        self.live.insert(
            id,
            Arc::new(OpenFile {
                file,
                mode: mode as u8,
                txn,
                work_gen,
            }),
        );
        Some(id)
    }
}
fn host_file(h: u64) -> Option<Arc<OpenFile>> {
    FILES.read().unwrap().live.get(&h).cloned()
}
pub(super) fn count_open(txn: usize, generation: u64) -> (i32, i32) {
    let (mut n, mut writers) = (0, 0);
    for file in FILES.read().unwrap().live.values() {
        if file.txn == Some(txn) && file.work_gen == generation {
            n += 1;
            writers += i32::from(i32::from(file.mode) & WRITE_OR_APPEND != 0);
        }
    }
    (n, writers)
}
pub(super) fn teardown() {
    let mut log = LOG.lock().unwrap();
    *log = None;
    LOG_MODE.store(UNSET, Release);
    drop(log);
    // Keep issuance history across a teardown/remount in the same process.
    FILES.write().unwrap().live.clear();
}

// The log is initialized on the first successful open (including archives).
// A sparse map keeps the last spelling used for a shared image entry. Avoid
// taking a lock or allocating path buffers on the normal untraced read path.
struct ReadLog {
    file: *mut c_void,
    paths: HashMap<u64, CString>,
}
// SAFETY: LOG owns the stream. All access, including fclose, holds its mutex.
unsafe impl Send for ReadLog {}
impl Drop for ReadLog {
    fn drop(&mut self) {
        unsafe {
            fclose(self.file);
        }
    }
}
const UNSET: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;
static LOG_MODE: AtomicU8 = AtomicU8::new(UNSET);
static LOG: Mutex<Option<ReadLog>> = Mutex::new(None);
pub(super) fn fslog_init() {
    if LOG_MODE.load(Acquire) != UNSET {
        return;
    }
    let mut log = LOG.lock().unwrap();
    if LOG_MODE.load(Relaxed) != UNSET {
        return;
    }
    if let Some(p) = env("DM_FSLOG") {
        let name = CString::new(p).unwrap();
        let file = unsafe { fopen(name.as_ptr(), c"w".as_ptr()) };
        if file.is_null() {
            unsafe {
                dm_log(
                    c"[dm] FATAL cannot open DM_FSLOG %s".as_ptr(),
                    name.as_ptr(),
                );
            }
            std::process::abort();
        }
        // Darwin _IOLBF. A run can end without flushing streams.
        unsafe {
            setvbuf(file, std::ptr::null_mut(), 1, 0);
        }
        *log = Some(ReadLog {
            file,
            paths: HashMap::new(),
        });
        LOG_MODE.store(ON, Release);
    } else {
        LOG_MODE.store(OFF, Release);
    }
}
fn log_open(h: u64, p: &[u8]) {
    fslog_init();
    if LOG_MODE.load(Acquire) == ON
        && (image_handle(h) || h <= 4096)
        && let Some(log) = LOG.lock().unwrap().as_mut()
        && log.paths.get(&h).is_none_or(|s| s.as_bytes() != p)
    {
        log.paths.insert(h, CString::new(p).unwrap());
    }
}
unsafe fn log_read(h: u64, archive: Option<&CStr>, off: i64, buf: *mut c_void, got: usize) {
    static HASH: OnceLock<bool> = OnceLock::new();
    let guard = LOG.lock().unwrap();
    let Some(log) = guard.as_ref() else {
        return;
    };
    let name = archive
        .or_else(|| log.paths.get(&h).map(|s| s.as_c_str()))
        .unwrap_or(c"?");
    if *HASH.get_or_init(|| env("DM_FSLOG_HASH").is_some()) {
        let mut hash = 0xcbf29ce484222325u64;
        // Only the initialized prefix returned by the read can be hashed.
        for i in 0..got {
            hash = (hash ^ u64::from(unsafe { buf.cast::<u8>().add(i).read() }))
                .wrapping_mul(0x100000001b3);
        }
        unsafe {
            fprintf(
                log.file,
                c"%.4f\t%s\t%lld\t%zu\t%p\t%016llx\n".as_ptr(),
                seconds(),
                name.as_ptr(),
                off,
                got,
                buf,
                hash,
            );
        }
    } else {
        unsafe {
            fprintf(
                log.file,
                c"%.4f\t%s\t%lld\t%zu\t%p\n".as_ptr(),
                seconds(),
                name.as_ptr(),
                off,
                got,
                buf,
            );
        }
    }
}
fn meter(fd: i32, off: i64, got: usize) {
    const STEP: u64 = 64 << 20;
    static TOTALS: Mutex<(u64, u64, u64)> = Mutex::new((0, 0, STEP));
    let mut totals = TOTALS.lock().unwrap();
    let (reads, bytes, next) = &mut *totals;
    *reads = reads.wrapping_add(1);
    *bytes = bytes.wrapping_add(got as u64);
    if *bytes >= *next || reads.is_multiple_of(1000) {
        unsafe {
            dm_log(
                c"[dm] fs read total: %llu reads %.1f MiB (this one: fd %d offset %#llx length %#zx)"
                    .as_ptr(),
                *reads,
                *bytes as f64 / 1048576.0,
                fd,
                off as u64,
                got,
            );
        }
        if *bytes >= *next {
            *next = next.wrapping_add(STEP);
        }
    }
}

pub(super) unsafe extern "C" fn open_file(out: *mut u64, p: Text, mode: i32) -> u32 {
    unsafe {
        dm_thread_service_request();
    }
    let sdk = unsafe { sdk_path_call(p, c"_ZN2nn2fs8OpenFileEPNS0_10FileHandleEPKci") };
    if !sdk.is_null() {
        type Open = unsafe extern "C" fn(*mut u64, Text, i32) -> u32;
        return unsafe {
            sdk_opened(
                transmute::<*mut c_void, Open>(sdk)(out, p, mode),
                out,
                CLOSE_SYM,
            )
        };
    }
    let guest = unsafe { bytes(p) };
    if let Some(h) = archive::open(guest, mode) {
        unsafe {
            out.write_unaligned(h);
        }
        return 0;
    }
    let writing = mode & WRITE_OR_APPEND != 0;
    let ms = MOUNTS.lock().unwrap();
    if let Some(found) = image_path(&ms, guest) {
        let (mi, k) = match found {
            Ok(pair) => pair,
            Err(e) => return err_res("open", guest, e),
        };
        let Some(image) = ms[mi].img.as_ref() else {
            return FAIL;
        };
        if !image.entry(k).is_some_and(|x| x.file) {
            return NOT_FOUND;
        }
        if writing {
            log_ro_write(guest);
            return FAIL;
        }
        image.report(k, guest);
        let h = (1u64 << 58) | ((mi as u64) << 32) | k as u64;
        unsafe {
            out.write_unaligned(h << 4);
        }
        log_open(h, guest);
        if fs_trace() {
            unsafe {
                dm_log(
                    c"[dm] fs open [%.2fs] %s mode=%d → image entry %lld".as_ptr(),
                    seconds(),
                    p,
                    mode,
                    k as i64,
                );
            }
        }
        return 0;
    }
    let (mi, hp) = match host_path(&ms, guest, false) {
        Ok(pair) => pair,
        Err(e) if writing => return save_path_error(&ms, "path", guest, e),
        Err(e) => return err_res("path", guest, e),
    };
    let mount = &ms[mi];
    if writing && mount.ro {
        log_ro_write(&hp);
        return FAIL;
    }
    // MODE_APPEND allows extending a file, but the supplied offset always
    // controls placement. O_APPEND would break positional updates.
    let file = match OpenOptions::new()
        .read(!writing || mode & READ != 0)
        .write(writing)
        .open(path(&hp))
    {
        Ok(f) => f,
        Err(e) => {
            let e = code(e);
            return if writing {
                save_path_error(&ms, "open", guest, e)
            } else {
                err_res("open", &hp, e)
            };
        }
    };
    match file.metadata() {
        Ok(st) if st.is_dir() => return NOT_FOUND,
        Ok(_) => {}
        Err(e) => return err_res("fstat", b"fd", code(e)),
    }
    let fd = file.as_raw_fd() as usize;
    if fd >= MAX_FD {
        unsafe {
            dm_log(c"[dm] FATAL fd beyond the table".as_ptr());
        }
        std::process::abort();
    }
    let Some(h) = FILES.write().unwrap().register(file, mode, mount.txn_root) else {
        return err_res("file handle allocation", guest, 24);
    };
    // Keep the same bounded per-fd logging slots on each reopen.
    log_open(fd as u64 + 1, guest);
    unsafe { out.write_unaligned(h << 4) };
    if fs_trace() {
        unsafe {
            dm_log(
                c"[dm] fs open [%.2fs] %s mode=%d → fd %d".as_ptr(),
                seconds(),
                p,
                mode,
                fd as i32,
            );
        }
    }
    0
}

// Darwin VM_REGION_BASIC_INFO_64 consists of nine natural_t words.
fn log_fault(buf: *mut c_void, sz: usize, got: usize) {
    let mut addr = buf.wrapping_byte_add(got).addr();
    let (mut len, mut count, mut object) = (0, 9, 0);
    let mut info = [0i32; 9];
    unsafe {
        let task = mach_task_self_;
        let found = vm_region_64(
            task,
            &mut addr,
            &mut len,
            9,
            info.as_mut_ptr(),
            &mut count,
            &mut object,
        ) == 0;
        if found && object != 0 {
            mach_port_deallocate(task, object);
        }
        dm_log(c"[dm] [RED] fs ReadFile into %p+%#zx failed at +%#zx (EFAULT): VM region %#lx+%#lx protection %d%s".as_ptr(),
            buf,sz,got,addr,len,if found {info[0]} else {-1},if found {c""} else {c" (none)"}.as_ptr());
    }
}

// The graphics tracker may protect a page between write preparation and
// pread. Retry only the unread suffix, sharing a limit across ARD segments.
pub(super) unsafe fn read_at(
    fd: i32,
    off: i64,
    buf: *mut c_void,
    sz: usize,
    retries: &mut i32,
) -> Result<usize, u32> {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let mut got = 0;
    while got < sz {
        let dst = buf.wrapping_byte_add(got);
        let n = unsafe { pread(fd, dst, sz - got, off.wrapping_add(got as i64)) };
        if n == 0 {
            break;
        }
        if n > 0 {
            got += n as usize;
            continue;
        }
        let error = errno();
        if error == EINTR {
            continue;
        }
        if error == EFAULT {
            *retries += 1;
            if *retries <= 8 {
                if !WARNED.swap(true, Relaxed) {
                    unsafe {
                        dm_log(c"[dm] [fs] ReadFile into %p+%#zx: the destination was write-protected again during the read, prepared again at +%#zx (first case)".as_ptr(),buf,sz,got);
                    }
                }
                unsafe {
                    dm_guest_write_prepare(dst, sz - got);
                }
                continue;
            }
            log_fault(buf, sz, got);
            set_errno(error);
        }
        return Err(err_res("pread", b"fd", error));
    }
    Ok(got)
}

// An SDK handle points at a guest accessor. A missing guest definition
// must fail before the host tries interpreting that pointer as a file.
macro_rules! sdk_handle {
    ($h:expr,$sym:literal,$fail:expr,$ty:ty,$($arg:expr),+) => {
        if sdk_handle_known($h) {
            let f=sdk_handle_sym($h,$sym);
            if f.is_null() {return $fail;}
            return unsafe {transmute::<*mut c_void,$ty>(f)($($arg),+)};
        }
    };
}

fn bounded_size(len: u64, off: i64, sz: usize) -> usize {
    if off < 0 {
        0
    } else {
        sz.min(len.saturating_sub(off as u64) as usize)
    }
}

pub(super) unsafe extern "C" fn read_file(
    out: *mut usize,
    h: u64,
    off: i64,
    buf: *mut c_void,
    sz: usize,
) -> u32 {
    unsafe {
        dm_thread_service_request();
    }
    sdk_handle!(
        h,
        c"_ZN2nn2fs8ReadFileEPmNS0_10FileHandleElPvm",
        FAIL,
        unsafe extern "C" fn(*mut usize, u64, i64, *mut c_void, usize) -> u32,
        out,
        h,
        off,
        buf,
        sz
    );
    let h = h >> 4;
    let invalid = || {
        unsafe {
            out.write_unaligned(0);
        }
        FAIL
    };
    let mut fd = -1;
    let mut archive_path = None;
    let mut log_key = h;
    let pinned;
    let read = if archive_handle(h) {
        let Some(handle) = archive::pin(h) else {
            return invalid();
        };
        let sz = bounded_size(handle.size(), off, sz);
        if LOG_MODE.load(Acquire) == ON {
            archive_path = CString::new(handle.log_path()).ok();
        }
        unsafe {
            dm_guest_write_prepare(buf, sz);
            handle.read(off, buf, sz)
        }
    } else {
        // Keep the Arc alive for the syscall even if the mount is released.
        let image;
        let (pos, sz) = if image_handle(h) {
            let Some((img, entry)) = image_file(h) else {
                return invalid();
            };
            image = img;
            fd = image.file.as_raw_fd();
            (
                (entry.a as i64).wrapping_add(off),
                bounded_size(entry.b, off, sz),
            )
        } else {
            let Some(file) = host_file(h) else {
                return invalid();
            };
            pinned = file;
            fd = pinned.file.as_raw_fd();
            log_key = fd as u64 + 1;
            (off, sz)
        };
        unsafe {
            dm_guest_write_prepare(buf, sz);
            read_at(fd, pos, buf, sz, &mut 0)
        }
    };
    let got = match read {
        Ok(n) => n,
        Err(e) => return e,
    };
    unsafe {
        out.write_unaligned(got);
    }
    if LOG_MODE.load(Acquire) == ON {
        unsafe {
            log_read(log_key, archive_path.as_deref(), off, buf, got);
        }
    }
    if fs_trace() {
        meter(fd, off, got);
    }
    0
}

pub(super) unsafe extern "C" fn read_file_exact(
    h: u64,
    off: i64,
    buf: *mut c_void,
    sz: usize,
) -> u32 {
    let mut got = 0;
    let r = unsafe { read_file(&mut got, h, off, buf, sz) };
    if r != 0 {
        return r;
    }
    if got != sz {
        let fd = host_file(h >> 4).map_or(-1, |f| f.file.as_raw_fd());
        unsafe {
            dm_log(
                c"[dm] fs ReadFile short read: fd %d offset %lld wanted %zu got %zu".as_ptr(),
                fd,
                off,
                sz,
                got,
            );
        }
        return FAIL;
    }
    0
}
pub(super) unsafe extern "C" fn read_file_opt(
    out: *mut usize,
    h: u64,
    off: i64,
    buf: *mut c_void,
    sz: usize,
    _opt: *const c_void,
) -> u32 {
    unsafe { read_file(out, h, off, buf, sz) }
}
pub(super) unsafe extern "C" fn read_file_exact_opt(
    h: u64,
    off: i64,
    buf: *mut c_void,
    sz: usize,
    _opt: *const c_void,
) -> u32 {
    unsafe { read_file_exact(h, off, buf, sz) }
}

// Commit replaces the working tree while holding the transaction write
// lock. Check generation after acquiring our read lock, then keep it until
// the final write (or recording its failure). No path lock is taken here.
fn mutate(h: u64, op: &CStr, action: impl FnOnce(i32, Option<usize>) -> u32) -> u32 {
    static STALE: AtomicU8 = AtomicU8::new(0);
    let Some(opened) = host_file(h >> 4) else {
        return FAIL;
    };
    let fd = opened.file.as_raw_fd();
    let Some(txn) = opened.txn else {
        return action(fd, None);
    };
    let _guard = TXNS[txn].lock.read().unwrap();
    if opened.work_gen != TXNS[txn].work_gen.load(SeqCst) {
        if STALE.load(Relaxed) < 8 && STALE.fetch_add(1, Relaxed) < 8 {
            unsafe {
                dm_log(
                    c"[dm] [RED] fs %s on fd %d rejected: handle opened before save rollback"
                        .as_ptr(),
                    op.as_ptr(),
                    fd,
                );
            }
        }
        return FAIL;
    }
    action(fd, Some(txn))
}

struct Injection {
    kill: i32,
    fail: i32,
    error: i32,
}
fn injection(name: &str) -> (i32, i32) {
    let Some(value) = env(name) else {
        return (0, 0);
    };
    let Some(spec) = value.strip_prefix(b"write:") else {
        return (0, 0);
    };
    let spec = CString::new(spec).unwrap();
    let n = unsafe { atoi(spec.as_ptr()) };
    let error = spec
        .as_bytes()
        .iter()
        .position(|b| *b == b':')
        .map_or(ENOSPC, |i| unsafe { atoi(spec.as_ptr().add(i + 1)) });
    (n, error)
}
fn begin_save_write(txn: usize) -> Result<(), i32> {
    static INJECT: OnceLock<Injection> = OnceLock::new();
    let test = INJECT.get_or_init(|| {
        let (kill, _) = injection("DM_TEST_KILL_AT");
        let (fail, error) = injection("DM_TEST_FS_FAIL");
        Injection { kill, fail, error }
    });
    let n = SAVE_WRITES.fetch_add(1, SeqCst).wrapping_add(1);
    let _ = TXNS[txn].first_write_ns.compare_exchange(
        0,
        unsafe { clock_gettime_nsec_np(6) },
        SeqCst,
        Relaxed,
    );
    if test.kill != 0 && test.kill == n {
        unsafe {
            dm_log(c"[dm] DM_TEST_KILL_AT: save write #%d, calling _exit (simulates being killed mid-write)".as_ptr(),n);
            _exit(9);
        }
    }
    if test.fail != 0 && test.fail == n {
        unsafe {
            dm_log(
                c"[dm] DM_TEST_FS_FAIL: save write #%d returns failure errno=%d".as_ptr(),
                n,
                test.error,
            );
        }
        return Err(test.error);
    }
    Ok(())
}
fn write_error(txn: Option<usize>, op: &str, e: i32) -> u32 {
    if let Some(i) = txn {
        poison(i, e);
    }
    set_errno(e);
    err_res(op, b"fd", e)
}
pub(super) unsafe extern "C" fn write_file(
    h: u64,
    off: i64,
    buf: *const c_void,
    sz: usize,
    opt: *const c_void,
) -> u32 {
    unsafe {
        dm_thread_service_request();
    }
    sdk_handle!(
        h,
        c"_ZN2nn2fs9WriteFileENS0_10FileHandleElPKvmRKNS0_11WriteOptionE",
        FAIL,
        unsafe extern "C" fn(u64, i64, *const c_void, usize, *const c_void) -> u32,
        h,
        off,
        buf,
        sz,
        opt
    );
    mutate(h, c"WriteFile", |fd, txn| {
        if let Some(i) = txn
            && let Err(e) = begin_save_write(i)
        {
            return write_error(txn, "pwrite (injected)", e);
        }
        let mut put = 0;
        while put < sz {
            let n = unsafe {
                pwrite(
                    fd,
                    buf.wrapping_byte_add(put),
                    sz - put,
                    off.wrapping_add(put as i64),
                )
            };
            if n < 0 {
                let e = errno();
                if e == EINTR {
                    continue;
                }
                return write_error(txn, "pwrite", e);
            }
            if n == 0 {
                return write_error(txn, "pwrite (wrote 0 bytes)", ENOSPC);
            }
            put += n as usize;
        }
        0
    })
}
pub(super) unsafe extern "C" fn get_file_size(out: *mut i64, h: u64) -> u32 {
    unsafe {
        dm_thread_service_request();
    }
    sdk_handle!(
        h,
        c"_ZN2nn2fs11GetFileSizeEPlNS0_10FileHandleE",
        FAIL,
        unsafe extern "C" fn(*mut i64, u64) -> u32,
        out,
        h
    );
    let h = h >> 4;
    let size = if image_handle(h) {
        let Some((_, entry)) = image_file(h) else {
            return FAIL;
        };
        entry.b as i64
    } else if archive_handle(h) {
        let Some(handle) = archive::pin(h) else {
            return FAIL;
        };
        handle.size() as i64
    } else {
        let Some(opened) = host_file(h) else {
            return FAIL;
        };
        match opened.file.metadata() {
            Ok(st) => st.len() as i64,
            Err(e) => return err_res("fstat", b"fd", code(e)),
        }
    };
    unsafe {
        out.write_unaligned(size);
    }
    0
}
pub(super) unsafe extern "C" fn set_file_size(h: u64, sz: i64) -> u32 {
    unsafe {
        dm_thread_service_request();
    }
    sdk_handle!(
        h,
        c"_ZN2nn2fs11SetFileSizeENS0_10FileHandleEl",
        FAIL,
        unsafe extern "C" fn(u64, i64) -> u32,
        h,
        sz
    );
    mutate(h, c"SetFileSize", |fd, txn| {
        if unsafe { ftruncate(fd, sz) } == 0 {
            0
        } else {
            write_error(txn, "ftruncate", errno())
        }
    })
}
pub(super) unsafe extern "C" fn flush_file(h: u64) -> u32 {
    unsafe {
        dm_thread_service_request();
    }
    sdk_handle!(
        h,
        c"_ZN2nn2fs9FlushFileENS0_10FileHandleE",
        FAIL,
        unsafe extern "C" fn(u64) -> u32,
        h
    );
    // Host writes already reside in the page cache.
    0
}
pub(super) unsafe extern "C" fn close_file(h: u64) {
    unsafe {
        dm_thread_service_request();
    }
    if sdk_handle_known(h) {
        // The SDK may immediately reuse the accessor's address.
        sdk_handle_forget(h);
        let f = sdk_handle_sym(h, CLOSE_SYM);
        if !f.is_null() {
            unsafe {
                transmute::<*mut c_void, unsafe extern "C" fn(u64)>(f)(h);
            }
        }
        return;
    }
    let h = h >> 4;
    if archive_handle(h) {
        archive::close(h);
    } else if !image_handle(h) && h != 0 {
        let removed = FILES.write().unwrap().live.remove(&h);
        drop(removed);
    }
}
pub(super) unsafe extern "C" fn get_file_open_mode(h: u64) -> i32 {
    sdk_handle!(
        h,
        c"_ZN2nn2fs15GetFileOpenModeENS0_10FileHandleE",
        0,
        unsafe extern "C" fn(u64) -> i32,
        h
    );
    let h = h >> 4;
    if image_handle(h) || (archive_handle(h) && archive::pin(h).is_some()) {
        return READ;
    }
    host_file(h).map_or(0, |f| i32::from(f.mode))
}
