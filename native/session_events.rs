//! Opt-in DM_EVENTS lifecycle records. Derived from nxnative session_events.c
//! (see LICENSE and NOTICE). Only initialization and teardown take a lock.
//! The crash path uses pre-escaped metadata, a stack buffer and Darwin syscalls.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering},
};
use std::{
    ffi::OsStr,
    fs::File,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawFd},
    path::PathBuf,
    sync::Mutex,
};

type CFRef = *const c_void;
const UTF8: u32 = 0x0800_0100;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleGetMainBundle() -> CFRef;
    fn CFBundleGetValueForInfoDictionaryKey(bundle: CFRef, key: CFRef) -> CFRef;
    fn CFStringCreateWithCString(alloc: CFRef, value: *const c_char, encoding: u32) -> CFRef;
    fn CFGetTypeID(obj: CFRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetCString(s: CFRef, buf: *mut c_char, length: isize, encoding: u32) -> u8;
    fn CFRelease(obj: CFRef);
}

#[repr(C)]
#[derive(Default)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}
unsafe extern "C" {
    fn clock_gettime(clock: u32, ts: *mut Timespec) -> i32;
    fn write(fd: i32, buf: *const c_void, len: usize) -> isize;
    fn __error() -> *mut i32;
    fn atexit(handler: extern "C" fn()) -> i32;
}

struct Init {
    initialized: bool,
    registered: bool,
}
static INIT: Mutex<Init> = Mutex::new(Init {
    initialized: false,
    registered: false,
});
static ACTIVE: AtomicPtr<Session> = AtomicPtr::new(ptr::null_mut());
static READERS: AtomicUsize = AtomicUsize::new(0);

struct Session {
    file: File,
    pid: u32,
    metadata: Vec<u8>,
    quit_on_exit: bool,
    phase: AtomicU8,
}
const READY: u8 = 0;
const STARTED: u8 = 1;
const ENDED: u8 = 2;

#[derive(Clone, Copy)]
enum Event {
    Start,
    Quit,
    CrashSignal(i32),
    CrashExit(i32),
    GpuLost,
    BootFailed,
}

fn info(bundle: CFRef, key: &CStr) -> Vec<u8> {
    let mut buf = [0u8; 64];
    if bundle.is_null() {
        return Vec::new();
    }
    // SAFETY: bundle and value are borrowed from CoreFoundation. Only the
    // key is created here. The fixed-size result includes its trailing NUL.
    unsafe {
        let key = CFStringCreateWithCString(ptr::null(), key.as_ptr(), UTF8);
        if key.is_null() {
            return Vec::new();
        }
        let value = CFBundleGetValueForInfoDictionaryKey(bundle, key);
        CFRelease(key);
        if value.is_null()
            || CFGetTypeID(value) != CFStringGetTypeID()
            || CFStringGetCString(value, buf.as_mut_ptr().cast(), buf.len() as isize, UTF8) == 0
        {
            return Vec::new();
        }
    }
    buf.split(|b| *b == 0).next().unwrap_or_default().to_vec()
}

fn field(out: &mut Vec<u8>, key: &[u8], value: &[u8]) {
    out.extend_from_slice(key);
    if value.is_empty() {
        out.extend_from_slice(b"null");
        return;
    }
    out.push(b'"');
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in value {
        match b {
            b'"' | b'\\' => out.extend([b'\\', b]),
            8 => out.extend_from_slice(br"\b"),
            12 => out.extend_from_slice(br"\f"),
            b'\n' => out.extend_from_slice(br"\n"),
            b'\r' => out.extend_from_slice(br"\r"),
            b'\t' => out.extend_from_slice(br"\t"),
            0..=31 => out.extend([
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(b >> 4) as usize],
                HEX[(b & 15) as usize],
            ]),
            _ => out.push(b),
        }
    }
    out.push(b'"');
}

fn metadata(fallback: &[u8]) -> Vec<u8> {
    let bundle = unsafe { CFBundleGetMainBundle() };
    let mut title = info(bundle, c"DMTitleID");
    if title.is_empty() {
        // Bound the fallback like the bundle fields, preserving UTF-8.
        let s = String::from_utf8_lossy(&fallback[..fallback.len().min(63)]);
        title.extend_from_slice(&s.as_bytes()[..s.floor_char_boundary(63)]);
    }
    let mut data = Vec::with_capacity(256);
    field(&mut data, b",\"title_id\":", &title);
    field(
        &mut data,
        b",\"version\":",
        &info(bundle, c"CFBundleShortVersionString"),
    );
    field(&mut data, b",\"commit\":", &info(bundle, c"DMCommit"));
    field(&mut data, b",\"chain\":", &info(bundle, c"DMChain"));
    data
}

/// # Safety
/// Both parameters are nullable, otherwise they must be valid NUL-terminated
/// strings for the duration of this call. Only the first init takes effect.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn dm_session_events_init(
    base: *const c_char,
    fallback: *const c_char,
    register_atexit: i32,
) {
    let mut init = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if init.initialized {
        return;
    }
    init.initialized = true;
    let Some(raw) = std::env::var_os("DM_EVENTS").filter(|s| !s.is_empty()) else {
        return;
    };
    let mut path = PathBuf::from(raw);
    if path.is_relative() && !base.is_null() {
        let dir = unsafe { CStr::from_ptr(base) }.to_bytes();
        path = PathBuf::from(OsStr::from_bytes(dir)).join(path);
    }
    if path.as_os_str().as_bytes().len() >= 1024 {
        let _ = writeln!(std::io::stderr(), "[RED] events: DM_EVENTS path too long");
        return;
    }
    // std opens files close-on-exec on Darwin. O_APPEND keeps each event
    // together when launcher and host append to the same file.
    let file = match File::options()
        .create(true)
        .append(true)
        .mode(0o644)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "[RED] events: cannot open {}: {err}",
                path.display()
            );
            return;
        }
    };
    let fallback = if fallback.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(fallback) }.to_bytes()
    };
    let session = Box::new(Session {
        file,
        pid: std::process::id(),
        metadata: metadata(fallback),
        quit_on_exit: register_atexit != 0,
        phase: AtomicU8::new(READY),
    });
    if session.quit_on_exit && !init.registered {
        init.registered = unsafe { atexit(on_exit) } == 0;
    }
    ACTIVE.store(Box::into_raw(session), Ordering::SeqCst);
}

// Four escaped fields fit in 1,576 bytes even when every byte requires
// six JSON bytes. The fixed prefix, outcome and integer fields fit in 256.
struct Line {
    bytes: [u8; 2560],
    len: usize,
}
impl Line {
    fn put(&mut self, data: &[u8]) {
        let end = self.len + data.len();
        self.bytes[self.len..end].copy_from_slice(data);
        self.len = end;
    }
    fn number(&mut self, value: i64, width: usize) {
        if value < 0 {
            self.put(b"-");
        }
        let mut n = value.unsigned_abs();
        let mut digits = [0; 20];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 && digits.len() - i >= width {
                break;
            }
        }
        self.put(&digits[i..]);
    }
    fn send(&self, fd: i32) {
        let mut pos = 0;
        while pos < self.len {
            // SAFETY: the slice is live on this stack through the write.
            let n = unsafe { write(fd, self.bytes.as_ptr().add(pos).cast(), self.len - pos) };
            if n > 0 {
                pos += n as usize;
            } else if n == 0 || unsafe { *__error() } != 4 {
                // Darwin EINTR
                break;
            }
        }
    }
}

impl Session {
    fn emit(&self, event: Event) {
        let previous = match event {
            Event::Start => {
                self.phase
                    .compare_exchange(READY, STARTED, Ordering::AcqRel, Ordering::Acquire)
            }
            Event::Quit => {
                self.phase
                    .compare_exchange(STARTED, ENDED, Ordering::AcqRel, Ordering::Acquire)
            }
            _ => Ok(self.phase.swap(ENDED, Ordering::AcqRel)),
        };
        let Ok(phase) = previous else { return };
        if phase == ENDED {
            return;
        }

        let mut ts = Timespec::default();
        // Darwin CLOCK_REALTIME = 0.
        if unsafe { clock_gettime(0, &mut ts) } != 0 || ts.seconds < 0 {
            ts = Timespec::default();
        }
        let mut line = Line {
            bytes: [0; 2560],
            len: 0,
        };
        line.put(b"{\"schema\":1,\"ev\":\"");
        line.put(if matches!(event, Event::Start) {
            b"start"
        } else {
            b"end"
        });
        line.put(b"\",\"t\":");
        line.number(ts.seconds, 1);
        line.put(b".");
        line.number(ts.nanos / 1_000_000, 3);
        line.put(b",\"pid\":");
        line.number(i64::from(self.pid), 1);
        match event {
            Event::Start => {}
            Event::Quit => line.put(b",\"outcome\":\"quit\""),
            Event::GpuLost => line.put(b",\"outcome\":\"gpu_lost\""),
            Event::BootFailed => line.put(b",\"outcome\":\"boot_failed\""),
            Event::CrashSignal(sig) => {
                line.put(b",\"outcome\":\"crash\",\"sig\":");
                line.number(i64::from(sig), 1);
            }
            Event::CrashExit(exit) => {
                line.put(b",\"outcome\":\"crash\",\"exit_code\":");
                line.number(i64::from(exit), 1);
            }
        }
        if phase == READY {
            line.put(&self.metadata);
        }
        line.put(b"}\n");
        line.send(self.file.as_raw_fd());
    }
}

fn report(event: Event, from_exit: bool) {
    // Sequential consistency places each reader either before detachment
    // (teardown waits for it) or after (it observes a null pointer).
    READERS.fetch_add(1, Ordering::SeqCst);
    let ptr = ACTIVE.load(Ordering::SeqCst);
    // SAFETY: publication follows full initialization. The only mutation
    // is atomic, and neither the file nor the metadata can be reclaimed
    // until this reader has decremented READERS.
    if let Some(session) = unsafe { ptr.as_ref() }
        && (!from_exit || session.quit_on_exit)
    {
        let saved = unsafe { *__error() };
        session.emit(event);
        unsafe {
            *__error() = saved;
        }
    }
    READERS.fetch_sub(1, Ordering::SeqCst);
}

extern "C" fn on_exit() {
    report(Event::Quit, true);
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_start() {
    report(Event::Start, false);
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_end_quit() {
    report(Event::Quit, false);
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_end_crash_sig(sig: i32) {
    report(Event::CrashSignal(sig), false);
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_end_crash_exit(code: i32) {
    report(Event::CrashExit(code), false);
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_end_gpu_lost() {
    report(Event::GpuLost, false);
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_end_boot_failed() {
    report(Event::BootFailed, false);
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_session_events_teardown() {
    let mut init = INIT.lock().unwrap_or_else(|e| e.into_inner());
    let old = ACTIVE.swap(ptr::null_mut(), Ordering::SeqCst);
    if !old.is_null() {
        while READERS.load(Ordering::SeqCst) != 0 {
            std::thread::yield_now();
        }
        // SAFETY: the box was created in init. It is now unpublished and
        // all earlier readers have finished, so dropping it closes the file.
        let session = unsafe { Box::from_raw(old) };
        session.emit(Event::Quit);
    }
    init.initialized = false;
}
