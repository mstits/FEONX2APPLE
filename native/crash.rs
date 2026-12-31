// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Apple silicon fault dispatch, crash reporting and progress watchdog.
//! Derived from dm/host/crash.c. Fatal signals wake a dedicated reporter.
//! Printing, symbol resolution and graphics callbacks stay off the signal stack.
use std::{
    ffi::{CStr, c_char, c_void},
    io::{self, Read},
    mem::{MaybeUninit, offset_of, transmute},
    os::fd::AsRawFd,
    ptr::{null, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering::*},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type Text = *const c_char;
type Ptr = *mut c_void;
type Fault = unsafe extern "C" fn(Ptr, i32, Ptr) -> i32;
type Prep = unsafe extern "C" fn(Ptr, usize);
type Report = unsafe extern "C" fn(u32, Text);
type Dump = unsafe extern "C" fn();
type Trap = unsafe extern "C" fn(Ptr) -> i32;

const SIGALRM: i32 = 14;
const SIGSEGV: i32 = 11;
const SIGBUS: i32 = 10;
const SIGTRAP: i32 = 5;
const SIGNALS: [i32; 6] = [SIGALRM, SIGSEGV, SIGBUS, 4, SIGTRAP, 6];
const SECOND: u64 = 1_000_000_000;
const MIN_ADDR: u64 = 1 << 32;

// Darwin arm64 ABI, checked against the SDK in checks/crash.c. Only the
// prefixes up through fields actually used by a signal callback are needed.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sigaction {
    handler: usize,
    mask: u32,
    flags: i32,
}

#[repr(C)]
struct Stack {
    base: Ptr,
    size: usize,
    flags: i32,
}

#[repr(C)]
struct Info {
    _prefix: MaybeUninit<[u8; 24]>,
    addr: Ptr,
}

#[repr(C)]
struct Context {
    _prefix: MaybeUninit<[u8; 48]>,
    machine: *const Machine,
}

#[repr(C)]
struct Machine {
    _far: u64,
    esr: u32,
    _exception: u32,
    x: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
}

#[repr(C)]
#[derive(Default)]
struct DlInfo {
    file: Text,
    base: Ptr,
    symbol: Text,
    address: Ptr,
}

// dm.h's stable module table. Never borrow the concurrently mutable tail.
#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: u64,
    size: u64,
    _rest: MaybeUninit<[u8; 2576]>,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && offset_of!(Module, base) == 24);
    assert!(offset_of!(Info, addr) == 24 && offset_of!(Context, machine) == 48);
    assert!(offset_of!(Machine, esr) == 8 && offset_of!(Machine, x) == 16);
    assert!(offset_of!(Machine, fp) == 248 && offset_of!(Machine, pc) == 272);
    assert!(size_of::<Machine>() == 280);
    assert!(size_of::<Sigaction>() == 16 && size_of::<Stack>() == 24);
};

#[repr(C)]
#[derive(Default)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    fn module_of(p: *const c_void) -> Ptr;
    fn dm_focus_seen() -> i32;
    fn guest_clock_frozen() -> i32;
    fn dm_session_events_end_crash_sig(sig: i32);
    fn dm_gfx_addr_note(address: u64, note: *mut c_char, len: usize);
    fn dm_vm_census(file: Ptr);
    fn dm_log(format: Text, ...);
    static mach_task_self_: u32;
    #[cfg_attr(test, link_name = "fixture_vm_read")]
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
    #[cfg_attr(test, link_name = "fixture_dladdr")]
    fn dladdr(function: Ptr, info: *mut DlInfo) -> i32;
    static __stderrp: Ptr;
    fn fprintf(file: Ptr, format: Text, ...) -> i32;
    fn fputc(byte: i32, stream: Ptr) -> i32;
    fn fputs(text: Text, stream: Ptr) -> i32;
    fn ftrylockfile(file: Ptr) -> i32;
    fn funlockfile(file: Ptr);
    fn snprintf(buf: *mut c_char, len: usize, fmt: Text, ...) -> i32;
    fn strtol(value: Text, end: *mut *mut c_char, base: i32) -> i64;
    fn strtoll(value: Text, end: *mut *mut c_char, base: i32) -> i64;
    fn atoi(value: Text) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn clock_gettime(clock: u32, ts: *mut Timespec) -> i32;
    fn write(fd: i32, buf: *const u8, len: usize) -> isize;
    fn __error() -> *mut i32;
    fn pthread_sigmask(how: i32, mask: *const u32, previous: *mut u32) -> i32;
    fn pause() -> i32;
    fn _exit(status: i32) -> !;
    #[cfg_attr(test, link_name = "fixture_alarm")]
    fn alarm(seconds: u32) -> u32;
    #[cfg_attr(test, link_name = "fixture_sigaction")]
    fn sigaction(signal: i32, action: *const Sigaction, previous: *mut Sigaction) -> i32;
    #[cfg_attr(test, link_name = "fixture_sigaltstack")]
    fn sigaltstack(action: *const Stack, previous: *mut Stack) -> i32;
    fn pthread_self() -> Ptr;
    fn pthread_key_create(key: *mut usize, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_getspecific(key: usize) -> Ptr;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn malloc(size: usize) -> *mut u8;
    fn free(p: Ptr);
}

#[cold]
fn fatal(message: &CStr) -> ! {
    unsafe { dm_log(c"[dm] FATAL %s".as_ptr(), message.as_ptr()) };
    std::process::abort()
}

// The ABI permits four callbacks in each table. Publish each complete
// function pointer in registration order, with no locks on fault dispatch.
static FAULTS: [AtomicPtr<c_void>; 4] = [const { AtomicPtr::new(null_mut()) }; 4];
static PREP: [AtomicPtr<c_void>; 4] = [const { AtomicPtr::new(null_mut()) }; 4];
static TRAP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static DUMP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static WAIT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REPORT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

fn register(slots: &[AtomicPtr<c_void>], callback: Ptr, error: &CStr) {
    for slot in slots {
        if slot
            .compare_exchange(null_mut(), callback, Release, Relaxed)
            .is_ok()
        {
            return;
        }
    }
    fatal(error)
}

#[unsafe(no_mangle)]
extern "C" fn dm_fault_hook_register(f: Fault) {
    register(&FAULTS, f as Ptr, c"too many page fault hooks");
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_write_prep_register(f: Prep) {
    register(&PREP, f as Ptr, c"too many host pre-write hooks");
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_write_prepare(addr: Ptr, len: usize) {
    for slot in &PREP {
        let Some(f) = (unsafe { transmute::<Ptr, Option<Prep>>(slot.load(Acquire)) }) else {
            break;
        };
        unsafe { f(addr, len) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_res_report_register(f: Option<Report>) {
    REPORT.store(f.map_or(null_mut(), |f| f as Ptr), Release);
}

#[unsafe(no_mangle)]
extern "C" fn dm_res_report_cb() -> Option<Report> {
    unsafe { transmute::<Ptr, Option<Report>>(REPORT.load(Acquire)) }
}

#[unsafe(no_mangle)]
extern "C" fn crash_set_trap_hook(f: Option<Trap>) {
    TRAP.store(f.map_or(null_mut(), |f| f as Ptr), Release);
}

#[unsafe(no_mangle)]
extern "C" fn crash_set_dump_hook(f: Option<Dump>) {
    DUMP.store(f.map_or(null_mut(), |f| f as Ptr), Release);
}

#[unsafe(no_mangle)]
extern "C" fn crash_set_wait_dump(f: Option<Dump>) {
    WAIT.store(f.map_or(null_mut(), |f| f as Ptr), Release);
}

fn dump(slot: &AtomicPtr<c_void>) {
    if let Some(f) = unsafe { transmute::<Ptr, Option<Dump>>(slot.load(Acquire)) } {
        unsafe { f() };
    }
}

static LAST: AtomicU64 = AtomicU64::new(0);
static COUNT: AtomicU64 = AtomicU64::new(0);
static FRAME_TIME: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static PREGAME: AtomicBool = AtomicBool::new(true);
static STALL_LOG: AtomicU64 = AtomicU64::new(0);
static LIMIT: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static WATCH: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

struct Stage {
    tick: u32,
    index: usize,
    names: [[c_char; 256]; 2],
}
impl Stage {
    const fn new() -> Self {
        let mut start = [0; 256];
        let mut i = 0;
        while i < 7 {
            start[i] = b"startup"[i] as c_char;
            i += 1;
        }
        Self {
            tick: 0,
            index: 0,
            names: [start; 2],
        }
    }

    fn snapshot() -> (u32, [c_char; 256]) {
        let stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        (stage.tick, stage.names[stage.index])
    }
}
static STAGE: Mutex<Stage> = Mutex::new(Stage::new());

fn now() -> u64 {
    let mut t = Timespec::default();
    unsafe { clock_gettime(6, &mut t) }; // CLOCK_MONOTONIC
    (t.seconds as u64)
        .wrapping_mul(SECOND)
        .wrapping_add(t.nanos as u64)
}

#[unsafe(no_mangle)]
extern "C" fn crash_watch_progress_count() -> u64 {
    COUNT.load(SeqCst)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn crash_watch_progress(tick: u32, name: Text) {
    let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
    // Keep the alternating buffers' prior contents for an empty stage.
    let next = 1 - stage.index;
    if !name.is_null() && unsafe { *name } != 0 {
        unsafe { snprintf(stage.names[next].as_mut_ptr(), 256, c"%s".as_ptr(), name) };
    }
    stage.tick = tick;
    stage.index = next;
    COUNT.fetch_add(1, SeqCst);
    LAST.store(now(), SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn crash_watch_pregame_done() {
    PREGAME.store(false, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn crash_watch_pregame_again() {
    PREGAME.store(true, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn crash_watch_frame() {
    FRAME_TIME.store(now(), Relaxed);
    FRAMES.fetch_add(1, Release);
    if STALL_LOG.load(Relaxed) != 0 && !RUNNING.load(Acquire) {
        start_watch();
    }
    if PREGAME.load(SeqCst) {
        unsafe { crash_watch_progress(0, c"present frame".as_ptr()) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn crash_dump_now(why: Text) {
    let (tick, stage) = Stage::snapshot();
    unsafe {
        fprintf(
            __stderrp,
            c"[dm] state dump (%s): tick %u / stage %s\n".as_ptr(),
            why,
            tick,
            stage.as_ptr(),
        );
    }
    dump(&DUMP);
    dump(&WAIT);
}

fn stall_threshold(value: Text) -> u64 {
    if value.is_null() {
        return 10 * SECOND;
    }
    let seconds = unsafe { strtol(value, null_mut(), 10) };
    seconds.clamp(0, 3600) as u64 * SECOND
}

#[derive(Default)]
struct Freeze {
    dumps: u32,
    active_since: u64,
    dumped_frame: u64,
    last_dump: u64,
}

impl Freeze {
    fn check(
        &mut self,
        frames: u64,
        last: u64,
        now: u64,
        threshold: u64,
        active: bool,
    ) -> Option<u64> {
        if threshold == 0 || frames == 0 || self.dumps >= 4 {
            return None;
        }
        if !active {
            self.active_since = 0;
            return None;
        }
        if self.active_since == 0 {
            self.active_since = now;
        }
        let elapsed = now.checked_sub(last.max(self.active_since))?;
        if elapsed < threshold
            || frames == self.dumped_frame
            || (self.last_dump != 0 && now >= self.last_dump && now - self.last_dump < threshold)
        {
            return None;
        }
        self.dumps += 1;
        self.dumped_frame = frames;
        self.last_dump = now;
        Some(elapsed)
    }
}

fn start_watch() {
    let mut worker = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    if worker.is_none() && (LIMIT.load(Acquire) != 0 || STALL_LOG.load(Relaxed) != 0) {
        STOP.store(false, Release);
        *worker = Some(
            thread::Builder::new()
                .name("dm-watchdog".into())
                .spawn(watchdog)
                .unwrap_or_else(|_| fatal(c"watchdog thread")),
        );
        RUNNING.store(true, Release);
    }
}

fn watchdog() {
    let mut freeze = Freeze::default();
    let (mut dumps, mut last_dump, mut dumped_for) = (0, 0, 0);
    while !STOP.load(Acquire) {
        let threshold = STALL_LOG.load(Relaxed);
        let limit = LIMIT.load(Acquire) as u64 * SECOND;
        let mut wait = if limit != 0 { 250_000 } else { 1_000_000 };
        if threshold != 0 {
            wait = wait.min(match threshold / 4000 {
                0 => 1000,
                t => t,
            });
        }
        thread::park_timeout(Duration::from_micros(wait));
        if STOP.load(Acquire) {
            break;
        }
        // Take the clock sample last. A newer progress sample or clock
        // rollback must never underflow into a spurious fatal timeout.
        let frames = FRAMES.load(Acquire);
        let frame_time = FRAME_TIME.load(Relaxed);
        let last = LAST.load(SeqCst);
        let t = now();
        let active = unsafe { dm_focus_seen() == 1 && guest_clock_frozen() == 0 };
        if let Some(elapsed) = freeze.check(frames, frame_time, t, threshold, active) {
            unsafe {
                dm_log(c"[dm] [RED] freeze: no frame presented for %.1f s while focused (frames %llu); dumping state".as_ptr(),
                    elapsed as f64 / 1e9, frames);
                crash_dump_now(c"no frame presented while focused".as_ptr());
            }
        }
        if limit == 0 || t < last {
            continue;
        }
        let elapsed = t - last;
        if elapsed >= limit {
            let (tick, name) = Stage::snapshot();
            unsafe {
                dm_log(c"[dm] [RED] watchdog: no progress since second %llu, stuck at tick %u / stage %s".as_ptr(),
                    elapsed / SECOND, tick, name.as_ptr());
            }
            dump(&DUMP);
            dump(&WAIT);
            unsafe {
                let path = getenv(c"DM_WATCH_SAMPLE".as_ptr());
                if !path.is_null() {
                    if sample(path) {
                        dm_log(c"[dm] watchdog: thread stacks written to %s".as_ptr(), path);
                    } else {
                        dm_log(c"[dm] watchdog: sampling failed".as_ptr());
                    }
                }
                dm_session_events_end_crash_sig(SIGALRM);
                _exit(128 + SIGALRM);
            }
        }
        if !PREGAME.load(SeqCst)
            && elapsed >= SECOND
            && dumps < 3
            && dumped_for != last
            && (last_dump == 0 || t.wrapping_sub(last_dump) >= 10 * SECOND)
            && Stage::snapshot().0 > 0
        {
            dumps += 1;
            last_dump = t;
            dumped_for = last;
            unsafe { crash_dump_now(c"progress stalled for over 1 second".as_ptr()) };
        }
    }
}

// macOS posix_spawn takes the output path as a single unmodified argument,
// including non-UTF-8, whitespace, quotes and shell metacharacters.
unsafe fn sample(path: Text) -> bool {
    unsafe extern "C" {
        fn _NSGetEnviron() -> *mut *mut *mut c_char;
        fn posix_spawn_file_actions_init(a: *mut Ptr) -> i32;
        fn posix_spawn_file_actions_addopen(
            a: *mut Ptr,
            fd: i32,
            path: Text,
            flags: i32,
            mode: u16,
        ) -> i32;
        fn posix_spawn_file_actions_adddup2(a: *mut Ptr, from: i32, to: i32) -> i32;
        fn posix_spawn_file_actions_destroy(a: *mut Ptr) -> i32;
        #[cfg_attr(test, link_name = "fixture_spawn")]
        fn posix_spawn(
            pid: *mut i32,
            file: Text,
            actions: *const Ptr,
            attr: *const Ptr,
            args: *const Text,
            env: *mut *mut c_char,
        ) -> i32;
        #[cfg_attr(test, link_name = "fixture_waitpid")]
        fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
    }
    let mut pid = [0; 32];
    let mut actions = null_mut();
    let mut child = 0;
    let mut status = 0;
    unsafe {
        snprintf(
            pid.as_mut_ptr(),
            pid.len(),
            c"%u".as_ptr(),
            std::process::id(),
        );
        let args = [
            c"/usr/bin/sample".as_ptr(),
            pid.as_ptr(),
            c"1".as_ptr(),
            c"-f".as_ptr(),
            path,
            null(),
        ];
        if posix_spawn_file_actions_init(&mut actions) != 0 {
            return false;
        }
        let started =
            posix_spawn_file_actions_addopen(&mut actions, 1, c"/dev/null".as_ptr(), 1, 0) == 0
                && posix_spawn_file_actions_adddup2(&mut actions, 1, 2) == 0
                && posix_spawn(
                    &mut child,
                    args[0],
                    &actions,
                    null(),
                    args.as_ptr(),
                    *_NSGetEnviron(),
                ) == 0;
        posix_spawn_file_actions_destroy(&mut actions);
        if started {
            loop {
                let waited = waitpid(child, &mut status, 0);
                if waited >= 0 || *__error() != 4 {
                    // EINTR
                    return waited == child && status & 0xff7f == 0;
                }
            }
        }
    }
    false
}

#[unsafe(no_mangle)]
unsafe extern "C" fn crash_fmt_addr(
    buf: *mut c_char,
    cap: usize,
    tag: Text,
    a: u64,
    module: *const Module,
    info: *const DlInfo,
) -> i32 {
    // Use Darwin's snprintf so capacity zero, truncation and return length
    // match the C ABI even for names containing arbitrary non-UTF-8 bytes.
    unsafe {
        let tag = if tag.is_null() { c"".as_ptr() } else { tag };
        let sep = if *tag == 0 { c"" } else { c"=" }.as_ptr();
        if !module.is_null() {
            return snprintf(
                buf,
                cap,
                c" %s%s%s+%#llx".as_ptr(),
                tag,
                sep,
                (*module).name.as_ptr(),
                a.wrapping_sub((*module).base),
            );
        }
        if let Some(info) = info.as_ref() {
            if !info.symbol.is_null() && CStr::from_ptr(info.symbol) != c"<redacted>" {
                return snprintf(
                    buf,
                    cap,
                    c" %s%s%s+%#lx".as_ptr(),
                    tag,
                    sep,
                    info.symbol,
                    a.wrapping_sub(info.address as u64),
                );
            }
            if !info.file.is_null() && *info.file != 0 {
                let file = CStr::from_ptr(info.file).to_bytes();
                let image = match file.iter().rposition(|&b| b == b'/') {
                    Some(i) if i + 1 < file.len() => info.file.add(i + 1),
                    _ => info.file,
                };
                return snprintf(
                    buf,
                    cap,
                    c" %s%s%s+%#lx(%#llx)".as_ptr(),
                    tag,
                    sep,
                    image,
                    a.wrapping_sub(info.base as u64),
                    a,
                );
            }
        }
        snprintf(buf, cap, c" %s%s%#llx".as_ptr(), tag, sep, a)
    }
}

unsafe fn offset(file: Ptr, tag: Text, addr: u64, return_addr: bool) {
    unsafe {
        let module = module_of(addr as *const c_void).cast::<Module>();
        let mut info = DlInfo::default();
        // A return PC at a symbol boundary belongs to the previous call.
        let lookup = addr.saturating_sub(u64::from(return_addr));
        let have = module.is_null() && dladdr(lookup as Ptr, &mut info) != 0;
        let mut buf = [0; 256];
        crash_fmt_addr(
            buf.as_mut_ptr(),
            buf.len(),
            tag,
            addr,
            module,
            if have { &info } else { null() },
        );
        fputs(buf.as_ptr(), file);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn crash_off(tag: Text, a: u64) {
    unsafe { offset(__stderrp, tag, a, false) };
}

// Read untrusted addresses through Mach. A page boundary, short read or
// invalid frame pointer must not trigger a second fault during the report.
fn words<const N: usize>(addr: u64) -> Option<[u64; N]> {
    let mut w = [0; N];
    let mut got = 0;
    let size = size_of_val(&w);
    let rc = unsafe {
        vm_read_overwrite(
            mach_task_self_,
            addr as usize,
            size,
            w.as_mut_ptr() as usize,
            &mut got,
        )
    };
    (rc == 0 && got == size).then_some(w)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_backtrace_to(file: Ptr, mut fp: u64) {
    unsafe { fputs(c"[dm] bt:".as_ptr(), file) };
    for _ in 0..32 {
        if fp == 0 || fp & 7 != 0 {
            break;
        }
        let Some([next, ra]) = words(fp) else { break };
        unsafe { offset(file, c"".as_ptr(), ra, true) };
        if next <= fp {
            break;
        }
        fp = next;
    }
    unsafe { fputc(10, file) };
}

#[unsafe(no_mangle)]
extern "C" fn dm_backtrace(fp: u64) {
    unsafe { dm_backtrace_to(__stderrp, fp) };
}

fn stack_symbol(value: u64) -> Option<(Text, u64)> {
    if value < MIN_ADDR || value & 3 != 0 {
        return None;
    }
    // Scan all modules, including inactive ones, as a popped return
    // address can outlive the module's participation in symbol lookup.
    unsafe {
        let modules = g_mod;
        if !modules.is_null() {
            for i in (0..g_nmod).rev() {
                let m = modules.add(i as usize);
                let base = (*m).base;
                if value >= base && value < base.wrapping_add((*m).size) {
                    return Some(((*m).name.as_ptr(), value - base));
                }
            }
        }
        let mut info = DlInfo::default();
        if dladdr(value as Ptr, &mut info) != 0
            && !info.symbol.is_null()
            && !info.file.is_null()
            && CStr::from_ptr(info.file)
                .to_bytes()
                .windows(6)
                .any(|w| w == b"dmhost")
        {
            return Some((info.symbol, value.wrapping_sub(info.address as u64)));
        }
    }
    None
}

#[unsafe(no_mangle)]
unsafe extern "C" fn crash_dump_stack(file: Ptr, fp: u64, sp: u64) {
    let aligned = sp != 0 && sp & 7 == 0;
    let read = |i: i32| {
        let addr = sp.checked_add_signed(i64::from(i) * 8)?;
        words::<1>(addr).map(|[v]| v)
    };
    unsafe {
        fprintf(file, c"[dm] fp=%#llx  0x100 bytes below sp:".as_ptr(), fp);
        if aligned {
            for i in -32..0 {
                let sep = if i % 4 == 0 { c"\n[dm]   " } else { c" " };
                fputs(sep.as_ptr(), file);
                match read(i) {
                    Some(value) => {
                        fprintf(file, c"%llx".as_ptr(), value);
                    }
                    None => {
                        fputc(b'?' as i32, file);
                    }
                }
            }
        }
        fprintf(file, c"\n[dm] stack scan sp=%#llx:".as_ptr(), sp);
        if aligned {
            let mut seen_above = false;
            let mut count = 0;
            for i in -32..512 {
                let Some(value) = read(i) else {
                    if i >= 0 && seen_above {
                        break;
                    }
                    continue;
                };
                seen_above |= i >= 0;
                if let Some((name, off)) = stack_symbol(value) {
                    fprintf(file, c" [%+d]%s+%#llx".as_ptr(), i * 8, name, off);
                    count += 1;
                    if count == 24 {
                        break;
                    }
                }
            }
        }
        fputc(10, file);
    }
}

fn note(addr: u64) -> [c_char; 512] {
    let mut buf = [0; 512];
    unsafe { dm_gfx_addr_note(addr, buf.as_mut_ptr(), buf.len()) };
    buf[511] = 0;
    buf
}

fn peek(file: Ptr, machine: &Machine) {
    unsafe {
        let raw = getenv(c"DM_CRASH_PEEK".as_ptr());
        if raw.is_null() {
            return;
        }
        let mut spec = [0u8; 512];
        snprintf(spec.as_mut_ptr().cast(), spec.len(), c"%s".as_ptr(), raw);
        // Replace commas in the private copy. strtol/strtoll can then
        // parse each token without strtok's global cursor.
        for b in &mut spec {
            if *b == b',' {
                *b = 0;
            }
        }
        for token in spec.split_inclusive(|&b| b == 0).filter(|t| t.len() > 1) {
            let name = token.as_ptr().cast::<c_char>();
            let mut end = null_mut();
            let mut addr = if token.starts_with(b"sp") {
                end = name.add(2).cast_mut();
                machine.sp
            } else if token[0] == b'x' {
                let index = strtol(name.add(1), &mut end, 10);
                let Some(&reg) = machine.x.get(index as usize) else {
                    continue;
                };
                reg
            } else {
                continue;
            };
            if matches!(*end as u8, b'+' | b'-') {
                addr = addr.wrapping_add_signed(strtoll(end, &mut end, 0));
            }
            let values = if *end as u8 == b'*' {
                words::<1>(addr).and_then(|[v]| {
                    addr = v;
                    words::<32>(addr)
                })
            } else {
                words::<32>(addr)
            };
            let Some(values) = values else {
                fprintf(
                    file,
                    c"[dm] peek %s: %#llx unreadable\n".as_ptr(),
                    name,
                    addr,
                );
                continue;
            };
            let description = note(addr);
            fprintf(
                file,
                c"[dm] peek %s = %#llx:%s".as_ptr(),
                name,
                addr,
                description.as_ptr(),
            );
            for (k, word) in values.into_iter().enumerate() {
                if k % 4 == 0 {
                    fprintf(file, c"\n[dm]   +%#04x".as_ptr(), (k * 8) as u32);
                }
                offset(file, c"".as_ptr(), word, false);
            }
            fputc(10, file);
        }
    }
}

fn brief_report(sig: i32, machine: &Machine) {
    // stderr may be held by the stopped thread. Skip stdio and dyld
    // symbolization, but retain module offsets when available.
    let mut pc = [0; 64];
    let mut lr = [0; 64];
    let mut buf = [0; 256];
    unsafe {
        for (dest, tag, a) in [(&mut pc, c"pc", machine.pc), (&mut lr, c"lr", machine.lr)] {
            crash_fmt_addr(
                dest.as_mut_ptr(),
                dest.len(),
                tag.as_ptr(),
                a,
                module_of(a as _).cast(),
                null(),
            );
        }
        let len = snprintf(
            buf.as_mut_ptr(),
            buf.len(),
            c"[dm] CRASH sig=%d (stderr held for 1 s, no dump)%s%s\n".as_ptr(),
            sig,
            pc.as_ptr(),
            lr.as_ptr(),
        );
        if len > 0 {
            write(2, buf.as_ptr().cast(), (len as usize).min(buf.len() - 1));
        }
    }
}

fn report(sig: i32, addr: u64, machine: &Machine) {
    unsafe {
        let file = __stderrp;
        for i in 0..=100 {
            if ftrylockfile(file) == 0 {
                funlockfile(file);
                break;
            }
            if i == 100 {
                brief_report(sig, machine);
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        fprintf(file, c"[dm] CRASH sig=%d".as_ptr(), sig);
        offset(file, c"addr".as_ptr(), addr, false);
        offset(file, c"pc".as_ptr(), machine.pc, false);
        offset(file, c"lr".as_ptr(), machine.lr, true);
        fprintf(file, c" sp=%#llx\n".as_ptr(), machine.sp);
        for (i, &a) in machine.x.iter().enumerate() {
            let sep = if i % 6 == 5 { c"\n" } else { c" " };
            fprintf(file, c"x%d=%#llx%s".as_ptr(), i as i32, a, sep.as_ptr());
        }
        fputc(10, file);
        for (i, &a) in machine.x.iter().enumerate() {
            if a < MIN_ADDR || a & 7 != 0 {
                continue;
            }
            let Some(values) = words::<6>(a) else {
                continue;
            };
            fprintf(file, c"[dm] *x%d:".as_ptr(), i as i32);
            for word in values {
                offset(file, c"".as_ptr(), word, false);
            }
            fputc(10, file);
        }
        for (i, &a) in machine.x.iter().enumerate() {
            if a < MIN_ADDR {
                continue;
            }
            let description = note(a);
            if description[0] != 0 {
                fprintf(
                    file,
                    c"[dm] x%d %#llx:%s\n".as_ptr(),
                    i as i32,
                    a,
                    description.as_ptr(),
                );
            }
        }
        peek(file, machine);
        dm_backtrace_to(file, machine.fp);
        crash_dump_stack(file, machine.fp, machine.sp);
        dm_vm_census(file);
    }
    dump(&DUMP);
}

// One thread owns the fatal report. Copy its kernel-supplied register
// prefix to the waiting reader in one write smaller than PIPE_BUF. No
// references into the interrupted thread's stack cross the thread boundary.
static OWNER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REPORTER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static WAKE: AtomicI32 = AtomicI32::new(-1);
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static ADDRESS: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn on_crash(sig: i32, info: *const Info, context: *mut Context) {
    // No Rust formatting, heap allocation, mutex, stdio or symbol lookup
    // here. Registered fault and trap callbacks must obey signal rules.
    unsafe {
        let errno = __error();
        let saved = *errno;
        if sig == SIGTRAP
            && let Some(f) = transmute::<Ptr, Option<Trap>>(TRAP.load(Acquire))
            && f(context.cast()) != 0
        {
            *errno = saved;
            return;
        }
        let addr = (*info).addr;
        if sig == SIGSEGV || sig == SIGBUS {
            let write = (((*(*context).machine).esr >> 6) & 1) as i32;
            for entry in &FAULTS {
                let Some(f) = transmute::<Ptr, Option<Fault>>(entry.load(Acquire)) else {
                    break;
                };
                if f(addr, write, context.cast()) != 0 {
                    *errno = saved;
                    return;
                }
            }
        }
        let me = pthread_self();
        if REPORTER.load(Acquire) == me {
            if OWNER.load(Acquire).is_null() {
                alarm(15);
                dm_session_events_end_crash_sig(sig);
                let line = b"[dm] CRASH in crash reporter\n";
                write(2, line.as_ptr(), line.len());
            }
            _exit(128 + sig);
        }
        match OWNER.compare_exchange(null_mut(), me, AcqRel, Acquire) {
            Ok(_) => {
                alarm(15);
                // session_events uses lock-free state, fixed buffers and
                // signal-safe syscalls. Record the event even if wakeup fails.
                dm_session_events_end_crash_sig(sig);
                ADDRESS.store(addr as u64, SeqCst);
                SIGNAL.store(sig, SeqCst);
                let size = size_of::<Machine>();
                let fd = WAKE.load(Acquire);
                loop {
                    let sent = write(fd, (*context).machine.cast(), size);
                    if sent == size as isize {
                        break;
                    }
                    if sent >= 0 || *errno != 4 {
                        // EINTR
                        _exit(128 + sig);
                    }
                }
            }
            // The process-wide timeout may arrive on another thread.
            Err(owner) if owner == me || sig == SIGALRM => _exit(128 + sig),
            Err(_) => {}
        }
        loop {
            pause();
        }
    }
}

struct Reporter {
    writer: io::PipeWriter,
    thread: JoinHandle<()>,
}

impl Reporter {
    fn start() -> Self {
        let (mut reader, writer) = io::pipe().unwrap_or_else(|_| fatal(c"crash pipe"));
        let (ready, started) = std::sync::mpsc::sync_channel(0);
        let thread = thread::Builder::new()
            .name("dm-crash".into())
            .spawn(move || {
                // A process alarm must wake the reporter through a different
                // thread. Once reporting, allow the 15 s failsafe here too.
                let alarm_mask = 1u32 << (SIGALRM - 1);
                if unsafe { pthread_sigmask(1, &alarm_mask, null_mut()) } != 0 {
                    fatal(c"crash reporter signal mask");
                }
                REPORTER.store(unsafe { pthread_self() }, Release);
                let _ = ready.send(());
                let mut bytes = [0; size_of::<Machine>()];
                if reader.read_exact(&mut bytes).is_ok() {
                    unsafe { pthread_sigmask(2, &alarm_mask, null_mut()) };
                    // SAFETY: the complete C-layout prefix contains only integers.
                    let machine = unsafe { bytes.as_ptr().cast::<Machine>().read_unaligned() };
                    let sig = SIGNAL.load(SeqCst);
                    report(sig, ADDRESS.load(SeqCst), &machine);
                    unsafe { _exit(128 + sig) };
                }
            })
            .unwrap_or_else(|_| fatal(c"crash reporter thread"));
        if started.recv().is_err() {
            fatal(c"crash reporter startup");
        }
        WAKE.store(writer.as_raw_fd(), Release);
        Self { writer, thread }
    }

    fn stop(self) {
        WAKE.store(-1, Release);
        drop(self.writer);
        let _ = self.thread.join();
        REPORTER.store(null_mut(), Release);
    }
}

// Alternate stacks are per-pthread. The key survives a game reset and
// deallocates the stack once the owning thread has disabled it.
#[unsafe(link_section = "__DATA,__dm_keep")]
static ALT_KEY: OnceLock<usize> = OnceLock::new();

unsafe extern "C" fn release_stack(base: Ptr) {
    let off = Stack {
        base: null_mut(),
        size: 0,
        flags: 4,
    }; // SS_DISABLE
    unsafe {
        if sigaltstack(&off, null_mut()) == 0 {
            free(base);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn crash_thread_init() {
    let key = *ALT_KEY.get_or_init(|| {
        let mut key = 0;
        if unsafe { pthread_key_create(&mut key, Some(release_stack)) } != 0 {
            fatal(c"altstack key");
        }
        key
    });
    unsafe {
        if !pthread_getspecific(key).is_null() {
            return;
        }
        let size = 65536;
        let base = malloc(size).cast();
        let stack = Stack {
            base,
            size,
            flags: 0,
        };
        if base.is_null() || sigaltstack(&stack, null_mut()) != 0 {
            free(base);
            fatal(c"altstack installation");
        }
        if pthread_setspecific(key, base) != 0 {
            release_stack(base);
            fatal(c"altstack ownership");
        }
    }
}

struct Installation {
    previous: [Option<Sigaction>; SIGNALS.len()],
    reporter: Reporter,
}

static INSTALLATION: Mutex<Option<Installation>> = Mutex::new(None);

#[unsafe(no_mangle)]
extern "C" fn crash_install() {
    crash_thread_init();
    let mut guard = INSTALLATION.lock().unwrap_or_else(|e| e.into_inner());
    let first = guard.is_none();
    let state = guard.get_or_insert_with(|| Installation {
        previous: [None; SIGNALS.len()],
        reporter: Reporter::start(),
    });
    let action = Sigaction {
        handler: on_crash as *const () as usize,
        mask: 0,
        flags: 0x41, // SA_SIGINFO | SA_ONSTACK
    };
    unsafe {
        STALL_LOG.store(stall_threshold(getenv(c"DM_STALL_LOG".as_ptr())), Relaxed);
        let watch = getenv(c"DM_WATCH".as_ptr());
        let stall = getenv(c"DM_WATCH_STALL".as_ptr());
        if !watch.is_null() {
            alarm(atoi(watch) as u32);
        }
        if (!watch.is_null() || !stall.is_null()) && !RUNNING.load(Acquire) {
            let seconds = if stall.is_null() { 0 } else { atoi(stall) };
            LIMIT.store(if seconds > 0 { seconds as u32 } else { 15 }, Release);
            LAST.store(now(), SeqCst);
            start_watch();
        }
        for (sig, slot) in SIGNALS.into_iter().zip(&mut state.previous) {
            if first {
                let mut old = Sigaction::default();
                if sigaction(sig, &action, &mut old) == 0 {
                    *slot = Some(old);
                }
            } else {
                sigaction(sig, &action, null_mut());
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_crash_teardown() {
    // The host has parked guest threads before dismantling callbacks.
    let mut state = INSTALLATION.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { alarm(0) };
    STALL_LOG.store(0, Relaxed);
    LIMIT.store(0, Release);
    let worker = WATCH.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(worker) = worker {
        STOP.store(true, Release);
        worker.thread().unpark();
        let _ = worker.join();
        RUNNING.store(false, Release);
    }
    if let Some(installed) = state.take() {
        for (sig, previous) in SIGNALS.into_iter().zip(installed.previous) {
            if let Some(old) = previous {
                unsafe { sigaction(sig, &old, null_mut()) };
            }
        }
        installed.reporter.stop();
    }
    for counter in [&LAST, &COUNT, &FRAMES, &FRAME_TIME, &ADDRESS] {
        counter.store(0, SeqCst);
    }
    PREGAME.store(true, SeqCst);
    *STAGE.lock().unwrap_or_else(|e| e.into_inner()) = Stage::new();
    for slot in FAULTS
        .iter()
        .chain(&PREP)
        .chain([&TRAP, &REPORT, &DUMP, &WAIT, &OWNER])
    {
        slot.store(null_mut(), Release);
    }
    SIGNAL.store(0, Relaxed);
}
