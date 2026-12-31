// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Horizon SVC dispatch and guest address-space management on macOS.
//! Derived from nxnative hle_svc.c and hle_svc_teardown.inc. Guest pages
//! are 4 KiB, but protection changes always cover whole native pages.
//! MAPS serializes validation, protection, copying and publication. The
//! lock-free range helpers only provide bounds hints to the host.
use crate::{
    guest_file,
    profile::Game,
    regions,
    service::{ReadOnlyShmem, TransferMapping, dm_log},
};
use std::{
    ffi::{CStr, c_char, c_void},
    fmt::Write,
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicI32, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    thread::{Builder, JoinHandle},
    time::Duration,
};

type Ptr = *mut c_void;
type Text = *const c_char;
const PAGE: usize = 4096;
const GIB: f64 = 1073741824.0;
const MAX_MAP: usize = 4096;
const MAX_PENDING: usize = 64;
const SHARED: u32 = 6;
const STACK: u32 = 11;
const PROCESS: u32 = 15;
const BAD: u64 = 0xd401;
const BAD_SIZE: u64 = 0xca01;
const BAD_ADDRESS: u64 = 0xcc01;
const NO_SLOTS: u64 = 0xce01;
const BAD_REGION: u64 = 0xdc01;
const BAD_HANDLE: u64 = 0xe401;
const BAD_PERM: u64 = 0xd801;
const LIMIT: u64 = 0x10801;
// Darwin arm64 mach/vm_param.h and sys/mman.h.
const VM_MAX: usize = 0x0000_7fff_fe00_0000;
const PRIVATE_ANON: i32 = 0x1002;
const FIXED: i32 = 0x10;
const RW: i32 = 3;

#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
    size: usize,
    _span: MaybeUninit<[u8; 24]>,
    text_end: usize,
    ro: usize,
    data: usize,
    key: usize,
    key_size: usize,
    _tables: MaybeUninit<[u8; 2168]>,
    patch: isize,
    _image: MaybeUninit<usize>,
    file_len: usize,
    patch_len: usize,
    back: usize,
    back_len: usize,
    _dynamic: MaybeUninit<[u8; 136]>,
    nro: i32,
    loaded: AtomicI32,
    _rest: MaybeUninit<[u8; 152]>,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Transfer {
    address: usize,
    size: usize,
    owner_perm: u32,
}
#[derive(Default)]
#[repr(C)]
struct MemoryInfo {
    base: usize,
    size: usize,
    state: u32,
    attr: u32,
    perm: u32,
    ipc: u32,
    device: u32,
    reserved: u32,
}
const _: () = {
    assert!(size_of::<Module>() == 2616 && offset_of!(Module, base) == 24);
    assert!(offset_of!(Module, key_size) == 96 && offset_of!(Module, patch) == 2272);
    assert!(offset_of!(Module, file_len) == 2288 && offset_of!(Module, back) == 2304);
    assert!(offset_of!(Module, loaded) == 2460 && size_of::<Transfer>() == 24);
    assert!(size_of::<MemoryInfo>() == 40);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    static mut g_flag: [i32; 6];
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    static dm_exl_process_handle: u32;
    fn dm_game_cur() -> *const Game;
    fn module_of(p: *const c_void) -> Ptr;
    fn arm32_alloc_aux(size: usize, align: usize) -> u32;
    fn dm_sdk_ounce() -> i32;
    fn dm_guest_write_prepare(address: Ptr, len: usize);
    fn dm_ue_heap_owns(a: u64, n: u64) -> i32;
    fn dm_exl_rtld_base() -> usize;
    fn dm_exl_rtld_size() -> usize;
    fn dm_exl_rtld_query(
        a: usize,
        b: *mut usize,
        n: *mut usize,
        state: *mut usize,
        perm: *mut usize,
    ) -> i32;
    fn dm_exl_view_source_ok(src: usize, size: usize) -> i32;
    fn dm_exl_code_prepare(src: usize);
    fn dm_exl_view_add(dst: usize, src: usize, size: usize) -> i32;
    fn dm_exl_view_remove(dst: usize, src: usize, size: usize) -> i32;
    fn hle_get_readonly_shmem(handle: u32) -> *const ReadOnlyShmem;
    fn hle_new_transfer_memory(memory: Transfer) -> u32;
    fn hle_get_transfer_memory(handle: u32, memory: *mut Transfer) -> i32;
    fn hlecount_svc(num: i32);
    fn svc_thread(num: i32, regs: *mut u64) -> i32;
    fn thr_limit_used() -> i32;
    fn guest_clock_read_wait();
    fn dm_clock_poll(site: u64, regs: *const u64);
    fn guest_ticks() -> u64;
    fn dm_entropy64() -> u64;
    fn dm_session_events_end_crash_exit(code: i32);
    fn dm_backtrace(fp: u64);
    fn dm_host_has_shell_quit() -> i32;
    fn dm_host_shutdown(why: Text);
    fn dm_teardown_park_self();
    fn getpagesize() -> i32;
    fn __error() -> *mut i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
    fn strtoull(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn mmap(address: Ptr, n: usize, protection: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn mprotect(address: Ptr, n: usize, protection: i32) -> i32;
    fn munmap(address: Ptr, n: usize) -> i32;
    fn msync(address: Ptr, n: usize, flags: i32) -> i32;
    fn madvise(address: Ptr, n: usize, advice: i32) -> i32;
    fn pthread_self() -> Ptr;
    fn pthread_get_stackaddr_np(thread: Ptr) -> Ptr;
    fn pthread_get_stacksize_np(thread: Ptr) -> usize;
    static __stderrp: Ptr;
    fn fprintf(stream: Ptr, format: Text, ...) -> i32;
    fn pause() -> i32;
    fn _exit(status: i32) -> !;
}
macro_rules! log {
    ($fmt:expr $(,$arg:expr)* $(,)?) => { unsafe { dm_log($fmt.as_ptr() $(,$arg)*); } };
}
fn fatal(what: &CStr) -> ! {
    log!(c"[dm] FATAL %s (errno %d)", what.as_ptr(), *__error());
    std::process::abort()
}
macro_rules! limited {
    ($n:expr) => {{
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        COUNT.fetch_add(1, Relaxed) < $n
    }};
}
fn game() -> &'static Game {
    // The host retains the selected profile until every guest and worker stops.
    unsafe { &*dm_game_cur() }
}
fn trace() -> bool {
    unsafe { g_flag[1] != 0 }
}
fn page() -> usize {
    unsafe { getpagesize() as usize }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// Only initialization and teardown write the fixed layout. The map lock
// protects resize and unmap while observers holding no locks get atomic
// hints. No pointers to unowned backing escape with Rust lifetimes.
static BASE: AtomicUsize = AtomicUsize::new(0);
static RESERVE: AtomicUsize = AtomicUsize::new(0);
static HEAP: AtomicUsize = AtomicUsize::new(0);
static HEAP_CAP: AtomicUsize = AtomicUsize::new(0);
static HEAP_OPEN: AtomicUsize = AtomicUsize::new(0);
static HEAP_SEEN: AtomicUsize = AtomicUsize::new(0);
static STACK_BASE: AtomicUsize = AtomicUsize::new(0);
static STACK_CAP: AtomicUsize = AtomicUsize::new(0);
static ALIAS: AtomicUsize = AtomicUsize::new(0);
static ALIAS_CAP: AtomicUsize = AtomicUsize::new(0);
static ALIAS_HIGH: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicBool = AtomicBool::new(false);
static INIT: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
static STOP: Mutex<bool> = Mutex::new(false);
static WAKE: Condvar = Condvar::new();

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Span {
    base: usize,
    size: usize,
}
impl Span {
    fn new(base: usize, size: usize) -> Self {
        Self { base, size }
    }
    fn end(self) -> usize {
        self.base.wrapping_add(self.size)
    }
    fn contains(self, a: usize, n: usize) -> bool {
        a >= self.base && n <= self.size && a - self.base <= self.size - n
    }
    fn overlaps(self, a: usize, n: usize) -> bool {
        a < self.end() && self.base < a.wrapping_add(n)
    }
    fn pages(self) -> Self {
        let m = page() - 1;
        let base = self.base & !m;
        Self::new(base, ((self.end() + m) & !m) - base)
    }
}
fn guest() -> Span {
    Span::new(BASE.load(Acquire), RESERVE.load(Relaxed))
}
fn heap() -> Span {
    Span::new(HEAP.load(Acquire), HEAP_OPEN.load(Acquire))
}
fn stack() -> Span {
    Span::new(STACK_BASE.load(Acquire), STACK_CAP.load(Relaxed))
}
fn alias() -> Span {
    Span::new(ALIAS.load(Acquire), ALIAS_CAP.load(Relaxed))
}

pub(crate) fn guest_file_spans() -> [(usize, usize); 3] {
    let g = guest();
    let s = stack();
    [
        (g.base, heap().base - g.base + HEAP_SEEN.load(Relaxed)),
        (s.base, s.size),
        (alias().base, ALIAS_HIGH.load(Relaxed)),
    ]
}
pub(crate) fn with_alias<T>(f: impl FnOnce(usize, usize, &[u64], &[u64]) -> T) -> T {
    let m = lock(&MAPS);
    let a = alias();
    f(a.base, a.size, &m.bits, &m.exposed)
}
pub(crate) fn bg_sleep(sec: u32) -> bool {
    *WAKE
        .wait_timeout_while(lock(&STOP), Duration::from_secs(sec.into()), |stop| !*stop)
        .unwrap_or_else(|e| e.into_inner())
        .0
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(a: usize) -> i32 {
    let g = guest();
    i32::from(g.base != 0 && g.contains(a, 1))
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_heap_readable(a: u64, n: usize) -> i32 {
    let h = heap();
    i32::from(h.base != 0 && h.contains(a as usize, n))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_heap_range(base: *mut u64, len: *mut usize) {
    let h = heap();
    unsafe {
        if !base.is_null() {
            base.write(h.base as u64)
        }
        if !len.is_null() {
            len.write(if h.base == 0 { 0 } else { h.size })
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_guest_range(base: *mut *mut u8, len: *mut usize) {
    let g = guest();
    unsafe {
        base.write(g.base as *mut u8);
        len.write(g.size);
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn svc_alias_range(base: *mut *mut u8, len: *mut usize) {
    let a = alias();
    unsafe {
        base.write(a.base as *mut u8);
        len.write(a.size);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_regions(base: *mut u64, len: *mut u64, sb: *mut u64, cap: *mut u64) {
    mem_init();
    let g = guest();
    let s = stack();
    for (p, v) in [(base, g.base), (len, g.size), (sb, s.base), (cap, s.size)] {
        if !p.is_null() {
            unsafe { p.write(v as u64) }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_heap_read(a: u64, out: Ptr, n: usize) -> i32 {
    let _guard = lock(&MAPS);
    if dm_guest_heap_readable(a, n) == 0 {
        return 1;
    }
    if n != 0 {
        unsafe { ptr::copy(a as *const u8, out.cast(), n) }
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_heap_write(a: u64, src: *const c_void, n: usize) -> i32 {
    let _guard = lock(&MAPS);
    if dm_guest_heap_readable(a, n) == 0 {
        return 1;
    }
    unsafe {
        dm_guest_write_prepare(a as Ptr, n);
        if n != 0 {
            ptr::copy(src.cast::<u8>(), a as *mut u8, n)
        }
    }
    0
}

fn size_override(key: &CStr, min: usize) -> Option<usize> {
    let s = unsafe { getenv(key.as_ptr()) };
    if s.is_null() || unsafe { *s } == 0 {
        return None;
    }
    let n = unsafe { strtoull(s, ptr::null_mut(), 0) as usize };
    if n < min || !n.is_multiple_of(page()) {
        log!(
            c"[dm] FATAL %s %s: at least %zu MB, in whole host pages",
            key.as_ptr(),
            s,
            min >> 20
        );
        std::process::abort()
    }
    Some(n)
}

fn reserve_low(front: usize, pad: usize, want: usize, min: usize) -> Option<(usize, usize)> {
    const TOP: usize = 1 << 39;
    const HINT: usize = 4 << 30;
    let mut tried = 0;
    for size in [want, 32 << 30, 16 << 30, 8 << 30, 4 << 30, 2 << 30, min] {
        if size > want || size < min || (tried > 0 && size >= tried) {
            continue;
        }
        tried = size;
        let Some(total) = front.checked_add(size).and_then(|n| n.checked_add(pad)) else {
            continue;
        };
        if total > TOP - HINT {
            continue;
        }
        // A nonfixed hint probes the lowest fitting gap without replacing existing mappings.
        let p = unsafe { mmap(HINT as Ptr, total, 0, PRIVATE_ANON, -1, 0) };
        if p.addr() == usize::MAX {
            continue;
        }
        if p.addr() <= TOP - total {
            return Some((p.addr(), size));
        }
        unsafe {
            munmap(p, total);
        }
    }
    None
}
fn reserve_layout() -> [Span; 4] {
    if unsafe { g_is_arm32 != 0 } {
        let base = unsafe { g_guest32_base.addr() };
        log!(c"[dm] guest32 AS %p +4GiB  heap +0x30000000 (+0xce000000) alias +0x20000000 (+0x10000000) stack +0x10000000 (+0x10000000)",base as Ptr);
        return [
            Span::new(base, 1 << 32),
            Span::new(base + 0x3000_0000, 0xce00_0000),
            Span::new(base + 0x1000_0000, 0x1000_0000),
            Span::new(base + 0x2000_0000, 0x1000_0000),
        ];
    }
    let p = game();
    let (r, a, s, align) = (
        p.mem_reserve as usize,
        p.mem_alias as usize,
        p.mem_stack as usize,
        p.mem_alias_align as usize,
    );
    const PREFIX: usize = 256 << 20;
    let Some(heap_cap) = r
        .checked_sub(PREFIX)
        .and_then(|n| n.checked_sub(a))
        .and_then(|n| n.checked_sub(s))
    else {
        fatal(c"guest address-space profile has invalid native boundaries")
    };
    if (align != 0 && !align.is_power_of_two()) || (r | a | s | align) & (page() - 1) != 0 {
        fatal(c"guest address-space profile has invalid native boundaries")
    }
    let stack_override = size_override(c"DM_STACK_SIZE", 16 << 20);
    let alias_override = size_override(c"DM_ALIAS_SIZE", 256 << 20);
    let mut stack = stack_override.unwrap_or(s.max(2 << 30));
    let mut alias = alias_override.unwrap_or(a.max(if unsafe { dm_sdk_ounce() } != 0 {
        128 << 30
    } else {
        64 << 30
    }));
    let offset = PREFIX + heap_cap;
    let pad = align.saturating_sub(page());
    let mut low = None;
    if p.mem_39bit != 0 {
        let floor = alias_override.unwrap_or(a.min(alias));
        let mut trial = stack;
        while let Some(front) = offset.checked_add(trial) {
            if let Some((base, n)) = reserve_low(
                front,
                pad,
                if trial == stack { alias } else { floor },
                floor,
            ) {
                log!(c"[dm] [mem] mem_39bit: the heap, stacks and a %.2f GB alias region (of %.2f GB) stay below 2^39",n as f64/GIB,alias as f64/GIB);
                stack = trial;
                alias = n;
                low = Some(base);
                break;
            }
            if stack_override.is_some() || trial <= s {
                break;
            }
            trial = s.max(trial / 2);
        }
        if low.is_none() {
            log!(c"[dm] [RED] [mem] mem_39bit: no room below 2^39 for the heap, stacks and a %.2f GB alias region; the block may cross the game's address limit",floor as f64/GIB);
        }
    }
    let Some(total) = offset
        .checked_add(stack)
        .and_then(|n| n.checked_add(alias))
        .and_then(|n| n.checked_add(pad))
    else {
        fatal(c"guest address-space reservation is too large")
    };
    let mut base = low
        .unwrap_or_else(|| unsafe { mmap(ptr::null_mut(), total, 0, PRIVATE_ANON, -1, 0).addr() });
    if base == usize::MAX {
        fatal(c"reserve guest AS")
    }
    let len = total - pad;
    if pad != 0 {
        let before = (base + offset + stack).wrapping_neg() & (align - 1);
        let after = pad - before;
        if (before != 0 && unsafe { munmap(base as Ptr, before) } != 0)
            || (after != 0 && unsafe { munmap((base + before + len) as Ptr, after) } != 0)
        {
            fatal(c"trim aligned guest address-space reservation")
        }
        base += before;
    }
    [
        Span::new(base, len),
        Span::new(base + PREFIX, heap_cap),
        Span::new(base + offset, stack),
        Span::new(base + offset + stack, alias),
    ]
}
pub(crate) fn mem_init() {
    if READY.load(Acquire) {
        return;
    }
    initialize()
}
#[cold]
fn initialize() {
    let mut workers = lock(&INIT);
    if READY.load(Relaxed) {
        return;
    }
    *lock(&STOP) = false;
    let [g, h, s, a] = reserve_layout();
    let arm = unsafe { g_is_arm32 != 0 };
    if !arm {
        unsafe { guest_file::guest_file_init(g.base, g.size) }
    }
    {
        let mut m = lock(&MAPS);
        m.pending.resize(MAX_PENDING, None);
        m.bits.resize((a.size >> 18) + 1, 0);
        let words = a.size / page() / 64 + 1;
        m.exposed.resize(words, 0);
        m.released.resize(words, 0);
        m.aged.resize(words, 0);
        RESERVE.store(g.size, Relaxed);
        HEAP_CAP.store(h.size, Relaxed);
        STACK_CAP.store(s.size, Relaxed);
        ALIAS_CAP.store(a.size, Relaxed);
        BASE.store(g.base, Release);
        HEAP.store(h.base, Release);
        STACK_BASE.store(s.base, Release);
        ALIAS.store(a.base, Release);
    }
    if !arm {
        if guest_file::dm_guest_file_active() != 0 {
            match Builder::new().spawn(guest_file::guest_file_thread){
                Ok(t)=>workers.push(t),
                Err(e)=>log!(c"[dm] [RED] [mem] guest file: no thread to watch it (error %d): no 10-s line, and nothing stops the game when its disk fills",e.raw_os_error().unwrap_or(-1))
            }
        }
        log!(c"[dm] guest AS %p +%#zx  heap %p +%#zx alias %p +%#zx (%.2f GB) stack %p +%#zx (%.2f GB)",g.base as Ptr,g.size,h.base as Ptr,h.size,a.base as Ptr,a.size,a.size as f64/GIB,s.base as Ptr,s.size,s.size as f64/GIB);
        if a.base > 1 << 39 {
            log!(c"[dm] [mem] the heap and stacks reach past 2^39, which a Switch's addresses never do: a crash on a cut-off pointer points here (DM_ALIAS_SIZE=<profile's mem_alias> keeps them lower)");
        }
        let aw = unsafe { getenv(c"DM_ALIAS_WINDOWS".as_ptr()) };
        if !aw.is_null() && unsafe { atoi(aw) } > 0 {
            let win = (unsafe { atoi(aw) } as usize) << 20;
            if let Ok(t) = Builder::new().spawn(move || alias_windows(win)) {
                workers.push(t)
            }
        }
        if let Some(path) = std::env::var_os("DM_REGIONS").filter(|s| !s.is_empty())
            && let Ok(t) = Builder::new().spawn(move || regions::regions_thread(path))
        {
            workers.push(t)
        }
    }
    READY.store(true, Release);
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_memory_release(unmap_as: i32) {
    let mut workers = lock(&INIT);
    let g = guest();
    if g.base == 0 || g.size == 0 {
        // The loader may already have mapped file-backed module BSS before
        // the first SVC reserves the guest address space.
        if unmap_as != 0 {
            guest_file::guest_file_teardown();
        }
        return;
    }
    {
        let _guard = lock(&MAPS);
        if unmap_as == 0 {
            if guest_file::backed() {
                unsafe {
                    msync(g.base as Ptr, g.size, 1); // MS_ASYNC
                    madvise(g.base as Ptr, g.size, 4); // MADV_DONTNEED
                }
            }
            return;
        }
        READY.store(false, Release);
    }
    *lock(&STOP) = true;
    WAKE.notify_all();
    for worker in workers.drain(..) {
        let _ = worker.join();
    }
    let mut m = lock(&MAPS);
    if g.base != unsafe { g_guest32_base.addr() } {
        unsafe {
            madvise(g.base as Ptr, g.size, 5);
            munmap(g.base as Ptr, g.size);
        }
    }
    for v in [
        &BASE,
        &RESERVE,
        &HEAP,
        &HEAP_OPEN,
        &HEAP_SEEN,
        &HEAP_CAP,
        &STACK_BASE,
        &STACK_CAP,
        &ALIAS,
        &ALIAS_CAP,
        &ALIAS_HIGH,
    ] {
        v.store(0, Release)
    }
    // Each caller keeps its transfer node alive until unmap or teardown.
    while !m.transfers.is_null() {
        let node = m.transfers;
        unsafe {
            m.transfers = (*node).next;
            node.write(TransferMapping::EMPTY);
        }
    }
    *m = Maps::new();
    *lock(&SHARES) = Vec::new();
    drop(m);
    regions::region_table_clear();
    guest_file::guest_file_teardown();
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Mapping {
    dst: Span,
    src: usize,
    state: u32,
}
#[derive(Clone, Copy)]
struct Pending {
    thread: usize,
    span: Span,
}
struct Maps {
    entries: Vec<Mapping>,
    pending: Vec<Option<Pending>>,
    scratch: Vec<(usize, usize)>,
    replace: usize,
    transfers: *mut TransferMapping,
    // Guest page occupancy and native page exposure/reclamation history.
    bits: Vec<u64>,
    exposed: Vec<u64>,
    released: Vec<u64>,
    aged: Vec<u64>,
    mapped: usize,
    exc32: u32,
}
// SAFETY: transfer nodes are owned by services and stay at stable addresses
// through unmap. Their linkage is accessed exclusively while MAPS is held.
unsafe impl Send for Maps {}
static MAPS: Mutex<Maps> = Mutex::new(Maps::new());
impl Maps {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            pending: Vec::new(),
            scratch: Vec::new(),
            replace: 0,
            transfers: ptr::null_mut(),
            bits: Vec::new(),
            exposed: Vec::new(),
            released: Vec::new(),
            aged: Vec::new(),
            mapped: 0,
            exc32: 0,
        }
    }
    fn find(&self, addr: usize, size: usize) -> Option<usize> {
        self.entries.iter().position(|e| e.dst.overlaps(addr, size))
    }
    fn sources(&self) -> impl Iterator<Item = Span> + '_ {
        self.entries
            .iter()
            .filter(|e| e.state == STACK)
            .map(|e| Span::new(e.src, e.dst.size))
    }
    fn borrowed(&self, addr: usize, size: usize) -> bool {
        self.sources().any(|s| s.overlaps(addr, size))
    }
    fn busy(&self, addr: usize, size: usize) -> bool {
        let mut t = self.transfers;
        while !t.is_null() {
            unsafe {
                if Span::new((*t).address, (*t).size).overlaps(addr, size) {
                    return true;
                }
                t = (*t).next;
            }
        }
        self.borrowed(addr, size)
    }
    fn backed(&self, addr: usize, size: usize) -> bool {
        if heap().contains(addr, size) || unsafe { dm_ue_heap_owns(addr as u64, size as u64) } != 0
        {
            return true;
        }
        let a = alias();
        if a.contains(addr, size) {
            return self.unmapped(addr - a.base, size) == 0;
        }
        let m = module_at(addr);
        if m.is_null() {
            return false;
        }
        // SAFETY: published loader attributes stay fixed while guest threads
        // run. Activation and deactivation synchronize through loaded.
        unsafe {
            if (*m).loaded.load(Acquire) == 0
                || !Span::new((*m).base, (*m).size).contains(addr, size)
            {
                return false;
            }
            let data = module_info(m, addr);
            data.state == 4 && data.perm == 3 && data.span().contains(addr, size)
        }
    }
    fn used_beside_heap(&self) -> u64 {
        let mut used = game().mem_used.wrapping_add(self.mapped as u64);
        for p in modules() {
            unsafe {
                if (*p).nro == 0 && (*p).patch < 0 {
                    let bss = (*p)
                        .size
                        .wrapping_sub((*p).back_len)
                        .wrapping_sub((*p).file_len);
                    used = used.wrapping_add(bss as u64);
                }
            }
        }
        used
    }
}

fn modules() -> impl Iterator<Item = *const Module> {
    let (base, n) = unsafe { (g_mod, g_nmod) };
    (0..if base.is_null() { 0 } else { n }).map(move |i| unsafe { base.add(i as usize) })
}
fn module_at(a: usize) -> *mut Module {
    unsafe { module_of(a as *const c_void).cast() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_nro_deactivate(p: Ptr) -> i32 {
    let m = lock(&MAPS);
    let p = p.cast::<Module>();
    unsafe {
        if m.busy((*p).base, (*p).size) {
            return 0;
        }
        (*p).loaded.store(0, Release);
    }
    1
}

// Device ranges can be registered concurrently by the renderer without
// taking MAPS. SHARES is always the innermost lock.
static SHARES: Mutex<Vec<(Span, u32)>> = Mutex::new(Vec::new());
#[unsafe(no_mangle)]
extern "C" fn dm_device_share(p: *const c_void, size: u64, share: i32) {
    let s = Span::new(p.addr(), size as usize);
    if s.end() <= s.base {
        return;
    }
    let mut table = lock(&SHARES);
    if let Some(i) = table.iter().position(|(span, _)| *span == s) {
        if share != 0 {
            table[i].1 += 1
        } else if table[i].1 > 1 {
            table[i].1 -= 1
        } else {
            table.swap_remove(i);
        }
    } else if share != 0 {
        table.push((s, 1))
    } else if limited!(8) {
        log!(
            c"[dm] [RED] device-shared memory %#zx+%#zx removed but never registered",
            s.base,
            s.size
        );
    }
}
fn device_shared(addr: usize, size: usize, what: &CStr) -> bool {
    let found = lock(&SHARES)
        .iter()
        .find(|(s, _)| s.overlaps(addr, size))
        .copied();
    if let Some((s, _)) = found {
        if limited!(8) {
            log!(c"[dm] [mem] %s %#zx+%#zx refused: it holds device-shared memory (an NVN memory pool's storage %#zx..%#zx), ResultInvalidCurrentMemory as on Horizon",what.as_ptr(),addr,size,s.base,s.end());
        }
        return true;
    }
    false
}

#[unsafe(no_mangle)]
extern "C" fn dm_stack_region_matches(start: u64, end: u64) -> i32 {
    mem_init();
    let s = stack();
    i32::from(s.base != 0 && s.base == start as usize && s.end() == end as usize)
}

struct StackRequest {
    size: usize,
    offset: usize,
    guard: usize,
}
impl StackRequest {
    // Try big stacks at the top, leaving low gaps for short-lived small
    // stacks. Alignment offsets are absolute lower bounds, not just residues.
    fn find(&self, occupied: &[(usize, usize)], align: usize) -> Option<usize> {
        let s = stack();
        let lo = s.base.checked_add(self.guard)?.max(self.offset);
        let hi = s.end().checked_sub(self.guard)?;
        if hi.checked_sub(lo)? < self.size {
            return None;
        }
        if self.size >= 2 << 20 {
            let mut cursor = hi;
            for (a, b) in occupied.iter().copied().rev().chain([(0, 0)]) {
                let lower = lo.max(b.saturating_add(self.guard));
                if let Some(end) = cursor.checked_sub(self.size).filter(|&e| e >= lower) {
                    let start = end - (end - self.offset) % align;
                    if start >= lower {
                        return Some(start);
                    }
                }
                cursor = cursor.min(a.saturating_sub(self.guard));
            }
        } else {
            let mut cursor = lo;
            for (a, b) in occupied.iter().copied().chain([(usize::MAX, 0)]) {
                let upper = hi.min(a.saturating_sub(self.guard));
                let rem = (cursor - self.offset) % align;
                let start = cursor.checked_add(if rem == 0 { 0 } else { align - rem })?;
                if start <= upper && self.size <= upper - start {
                    return Some(start);
                }
                cursor = cursor.max(b.saturating_add(self.guard));
            }
        }
        None
    }
    fn place(&self, spans: &mut [(usize, usize)], align: usize) -> Option<usize> {
        spans.sort_unstable();
        let mut len = 0;
        for i in 0..spans.len() {
            let (lo, hi) = spans[i];
            if len > 0 && spans[len - 1].1 >= lo {
                spans[len - 1].1 = spans[len - 1].1.max(hi)
            } else {
                spans[len] = (lo, hi);
                len += 1
            }
        }
        let occupied = &spans[..len];
        let pg = page();
        if self.offset == 0
            && align < pg
            && pg.is_multiple_of(align)
            && let Some(dst) = self.find(occupied, pg)
        {
            return Some(dst);
        }
        self.find(occupied, align)
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_stack_alloc(size: usize, align: usize, offset: usize, guard: usize) -> u64 {
    mem_init();
    if size == 0 || align == 0 || (align | offset) & (PAGE - 1) != 0 {
        return 0;
    }
    let (Some(size), Some(guard)) = (
        size.checked_next_multiple_of(PAGE),
        guard.checked_next_multiple_of(PAGE),
    ) else {
        return 0;
    };
    let req = StackRequest {
        size,
        offset,
        guard,
    };
    let tid = unsafe { pthread_self().addr() };
    let mut m = lock(&MAPS);
    let s = stack();
    // Keep reusable scratch off the caller's potentially small guest stack.
    let mut spans = std::mem::take(&mut m.scratch);
    spans.clear();
    let live = || {
        m.entries.iter().filter_map(|e| {
            let (lo, hi) = (e.dst.base.max(s.base), e.dst.end().min(s.end()));
            (lo < hi).then_some((lo, hi))
        })
    };
    spans.extend(live());
    let count = spans.len();
    spans.extend(
        m.pending
            .iter()
            .flatten()
            .filter(|e| e.thread != tid)
            .map(|e| (e.span.base, e.span.end())),
    );
    // Reservations awaiting MapMemory are hints only. Never report OOM
    // before retrying against just the committed mappings.
    let mut dst = req.place(&mut spans, align);
    if dst.is_none() && spans.len() > count {
        spans.clear();
        spans.extend(live());
        dst = req.place(&mut spans, align)
    }
    let Some(dst) = dst else {
        if limited!(8) {
            let used: usize = live().map(|(a, b)| b - a).sum();
            log!(c"[dm] [RED] [mem] stack region full: request %#zx bytes (align %#zx, guard %#zx) in %.1f MB stack region (%zu live stacks, %.1f MB mapped)",size,align,guard,s.size as f64/1048576.,count,used as f64/1048576.);
        }
        m.scratch = spans;
        return 0;
    };
    m.scratch = spans;
    let p = Pending {
        thread: tid,
        span: Span::new(dst, size),
    };
    // Reuse a thread's own slot, then the first hole. When the table is
    // full the oldest round-robin slot is only an uncommitted hint.
    let free = m
        .pending
        .iter()
        .position(|p| p.is_some_and(|p| p.thread == tid))
        .or_else(|| m.pending.iter().position(Option::is_none));
    let slot = free.unwrap_or_else(|| {
        let slot = m.replace;
        m.replace = (slot + 1) % MAX_PENDING;
        slot
    });
    m.pending[slot] = Some(p);
    dst as u64
}

// All page counters use maximal runs in a word. Large contiguous ranges
// take one population count per 256 KiB rather than one lookup per page.
fn masks(mut first: usize, end: usize) -> impl Iterator<Item = (usize, u64)> {
    std::iter::from_fn(move || {
        if first >= end {
            return None;
        }
        let word = first / 64;
        let stop = end.min((word + 1) * 64);
        let mask = (u64::MAX << (first % 64)) & (u64::MAX >> (64 - (stop - word * 64)));
        first = stop;
        Some((word, mask))
    })
}
fn test(bits: &[u64], i: usize) -> bool {
    bits[i / 64] & (1 << (i % 64)) != 0
}
fn update(bits: &mut [u64], first: usize, end: usize, on: bool) {
    for (i, mask) in masks(first, end) {
        if on {
            bits[i] |= mask
        } else {
            bits[i] &= !mask
        }
    }
}
impl Maps {
    fn unmapped(&self, off: usize, len: usize) -> usize {
        masks(off / PAGE, (off + len).div_ceil(PAGE))
            .map(|(i, mask)| (!self.bits[i] & mask).count_ones() as usize)
            .sum()
    }
    fn run_end(&self, p: usize, end: usize, mapped: bool) -> usize {
        for (i, mask) in masks(p + 1, end) {
            let different = if mapped { !self.bits[i] } else { self.bits[i] } & mask;
            if different != 0 {
                return i * 64 + different.trailing_zeros() as usize;
            }
        }
        end
    }
    fn alias_run(&self, addr: usize) -> (Span, bool) {
        let a = alias();
        let p = (addr - a.base) / PAGE;
        let mapped = test(&self.bits, p);
        let mut lo = p;
        while lo != 0 {
            let i = (lo - 1) / 64;
            let mask = u64::MAX >> (64 - (lo - i * 64));
            let different = if mapped { !self.bits[i] } else { self.bits[i] } & mask;
            if different != 0 {
                lo = (i + 1) * 64 - different.leading_zeros() as usize;
                break;
            }
            lo = i * 64;
        }
        let hi = self.run_end(p, a.size / PAGE, mapped);
        (Span::new(a.base + lo * PAGE, (hi - lo) * PAGE), mapped)
    }
    fn release(&mut self, lo: usize, hi: usize, is_alias: bool) -> bool {
        let n = hi - lo;
        let files = guest_file::backed();
        if !files {
            // MAP_FIXED is confined to the page-aligned part of our
            // reservation. Replacing an anonymous span yields fresh zeros.
            if unsafe { mmap(lo as Ptr, n, 0, PRIVATE_ANON | FIXED, -1, 0) }.addr() != usize::MAX {
                return true;
            }
            if limited!(8) {
                log!(c"[dm] [RED] guest memory %#zx+%#zx not given back (errno %d): it stays resident",lo,n,*__error());
            }
        }
        protect(Span::new(lo, n), 0, c"guest_release mprotect");
        if files && guest_file::punching() {
            if is_alias {
                let base = alias().base;
                let pg = page();
                update(&mut self.released, (lo - base) / pg, (hi - base) / pg, true)
            } else {
                guest_file::guest_file_punch(lo, hi)
            }
        }
        false
    }
    fn discard_whole_pages(&mut self, dst: Span) {
        if !guest_file::backed() {
            let pg = page();
            let lo = dst.base.next_multiple_of(pg);
            let hi = dst.end() & !(pg - 1);
            if hi > lo {
                self.release(lo, hi, false);
            }
        }
    }
    fn initialize_alias(&mut self, off: usize, size: usize) {
        let pg = page();
        let ratio = pg / PAGE;
        let base = alias().base;
        let files = guest_file::backed();
        let mut p = off / PAGE;
        let end = (off + size) / PAGE;
        while p < end {
            let mapped = test(&self.bits, p);
            let next = self.run_end(p, end, mapped);
            if !mapped {
                let mut clear = p;
                let mut q = p;
                while q < next {
                    let host = q / ratio;
                    let stop = ((host + 1) * ratio).min(next);
                    if !test(&self.exposed, host) {
                        if clear < q {
                            zero(base + clear * PAGE, (q - clear) * PAGE, files)
                        }
                        clear = stop
                    }
                    q = stop;
                }
                if clear < next {
                    zero(base + clear * PAGE, (next - clear) * PAGE, files)
                }
            }
            p = next;
        }
        update(&mut self.exposed, off / pg, (off + size).div_ceil(pg), true);
    }
    fn physical(&mut self, addr: usize, size: usize, commit: bool) -> u64 {
        let a = alias();
        if size == 0 || (addr | size) & (PAGE - 1) != 0 || !a.contains(addr, size) {
            log!(
                c"[dm] SVC %#x outside the alias region %p+%#zx",
                if commit { 0x2c } else { 0x2d },
                addr as Ptr,
                size
            );
            return BAD;
        }
        if !commit && (self.busy(addr, size) || device_shared(addr, size, c"UnmapPhysicalMemory")) {
            return BAD;
        }
        let off = addr - a.base;
        let need = self.unmapped(off, size) * PAGE;
        if commit
            && need != 0
            && need as u64
                > game()
                    .app_pool
                    .saturating_sub(self.used_beside_heap().saturating_add(heap().size as u64))
        {
            if limited!(8) {
                log!(c"[dm] [mem] MapPhysicalMemory +%#zx refused: %.2f GB mapped, the application pool is full (ResultLimitReached, the SDK frees cached pages and retries)",size,self.mapped as f64/GIB);
            }
            return LIMIT;
        }
        let changed = if commit { need } else { size - need };
        if changed != 0 {
            let pg = page();
            let rounded = Span::new(addr, size).pages();
            let (mut lo, mut hi) = (rounded.base, rounded.end());
            if !commit {
                // Keep either edge native page if it still holds a live
                // guest page outside this request.
                if (addr - lo) / PAGE != self.unmapped(lo - a.base, addr - lo) {
                    lo += pg
                }
                if (hi - addr - size) / PAGE != self.unmapped(off + size, hi - addr - size) {
                    hi -= pg
                }
            }
            if hi > lo {
                let (first, end) = ((lo - a.base) / pg, (hi - a.base) / pg);
                if commit {
                    writable(rounded, c"MapPhysicalMemory mprotect");
                    if guest_file::backed() {
                        update(&mut self.released, first, end, false);
                        update(&mut self.aged, first, end, false);
                    }
                } else if self.release(lo, hi, true) {
                    update(&mut self.exposed, first, end, false)
                }
            }
            if commit {
                self.initialize_alias(off, size)
            }
            update(&mut self.bits, off / PAGE, (off + size) / PAGE, commit);
        }
        if trace() {
            log!(
                c"[dm] %sPhysicalMemory %p+%#zx",
                if commit { c"Map" } else { c"Unmap" }.as_ptr(),
                addr as Ptr,
                size
            );
        }
        if commit {
            let end = off + size;
            let old = ALIAS_HIGH.fetch_max(end, Relaxed);
            if end >> 28 > old >> 28 {
                log!(
                    c"[dm] [mem] alias region mapped up to +%.2f GB (alias region %.2f GB)",
                    end as f64 / GIB,
                    a.size as f64 / GIB
                );
            }
        }
        let before = self.mapped;
        self.mapped = if commit {
            before + changed
        } else {
            before - changed
        };
        if before >> 28 != self.mapped >> 28 {
            log!(
                c"[dm] [mem] alias region mapped %.2f GB (application pool %.2f GB)",
                self.mapped as f64 / GIB,
                game().app_pool as f64 / GIB
            );
        }
        0
    }
    fn resize(&mut self, size: usize) -> u64 {
        let cap = HEAP_CAP.load(Relaxed);
        if size > cap {
            log!(c"[dm] SetHeapSize OOM: req %#zx > cap %#zx", size, cap);
            return 0xd001;
        }
        let h = heap();
        let end = h.base + size;
        if size < h.size
            && (self.busy(end, h.size - size)
                || device_shared(end, h.size - size, c"SetHeapSize shrinking over"))
        {
            return BAD;
        }
        let used = self.used_beside_heap();
        let pool = game().app_pool;
        if used > pool || size as u64 > pool - used {
            if limited!(1) {
                log!(
                    c"[dm] [mem] SetHeapSize %#zx > app pool %#llx less used memory %#llx",
                    size,
                    pool,
                    used
                );
            }
            return LIMIT;
        }
        if size > h.size {
            protect(
                Span::new(h.end(), size - h.size),
                RW,
                c"SetHeapSize mprotect failed",
            );
            let seen = HEAP_SEEN.load(Relaxed);
            if seen > h.size && guest_file::backed() {
                zero(h.end(), size.min(seen) - h.size, true)
            }
            if size > seen {
                HEAP_SEEN.store(size, Relaxed)
            }
        } else if size < h.size {
            self.release(end, h.end(), false);
        }
        if trace() {
            log!(
                c"[dm] SetHeapSize %#zx -> base %p mprotect=0 errno=%d",
                size,
                h.base as Ptr,
                *__error()
            );
        } else if size > h.size {
            log!(
                c"[dm] [mem] heap %.2f GB (heap region %.2f GB)",
                size as f64 / GIB,
                cap as f64 / GIB
            );
        }
        HEAP_OPEN.store(size, Release);
        0
    }
}

fn protect(span: Span, bits: i32, what: &CStr) {
    if unsafe { mprotect(span.base as Ptr, span.size, bits) } != 0 {
        fatal(what)
    }
}
fn writable(span: Span, what: &CStr) {
    protect(span, RW, what);
    unsafe { dm_guest_write_prepare(span.base as Ptr, span.size) }
}
fn zero(addr: usize, size: usize, files: bool) {
    // Reopened sparse files may still hold wired pages. Avoid dirtying
    // already clean pages. These ranges have just been made writable and
    // are unpublished under MAPS.
    unsafe {
        let p = addr as *mut u8;
        if !files {
            p.write_bytes(0, size);
            return;
        }
        for off in (0..size).step_by(PAGE) {
            let n = PAGE.min(size - off);
            let page = std::slice::from_raw_parts(p.add(off), n);
            let (blocks, tail) = page.as_chunks::<64>();
            if blocks.iter().any(|b| *b != [0; 64]) || tail.iter().any(|&b| b != 0) {
                p.add(off).write_bytes(0, n)
            }
        }
    }
}

pub(crate) fn guest_file_sweep() {
    if !guest_file::punching() {
        return;
    }
    let mut m = lock(&MAPS);
    let pg = page();
    let base = alias().base;
    for i in 0..m.aged.len() {
        let mut word = m.aged[i];
        while word != 0 {
            let first = word.trailing_zeros() as usize;
            let last = first + (word >> first).trailing_ones() as usize;
            guest_file::guest_file_punch(base + (i * 64 + first) * pg, base + (i * 64 + last) * pg);
            word &= u64::MAX.checked_shl(last as u32).unwrap_or(0);
        }
        m.released[i] &= !m.aged[i];
        m.aged[i] = m.released[i];
    }
}
fn alias_windows(win: usize) {
    while !bg_sleep(30) {
        let mut line = String::new();
        let mut total = 0;
        with_alias(|base, size, bits, _| {
            let start = base & !(win - 1);
            for w in (start..base + size).step_by(win) {
                if line.len() >= 8192 - 64 {
                    break;
                }
                let p = w.saturating_sub(base) / PAGE;
                let end = ((w + win).min(base + size) - base) / PAGE;
                let count: usize = masks(p, end)
                    .map(|(i, mask)| (bits[i] & mask).count_ones() as usize)
                    .sum();
                if count != 0 {
                    total += count;
                    let _ = write!(line, " +{:#x}:{:.1}", w - start, count as f64 / 256.);
                }
            }
        });
        line.push('\0');
        log!(
            c"[dm] [mem] alias windows of %zu MB (window offset:MB mapped), %.1f MB in all:%s",
            win >> 20,
            total as f64 / 256.,
            line.as_ptr()
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_resolve_36(a36: u64, size: u64) -> u64 {
    if a36 == 0 || a36 >> 36 != 0 {
        return a36;
    }
    let m = lock(&MAPS);
    let g = guest();
    if g.base == 0 || g.size == 0 {
        return a36;
    }
    let n = size.max(1) as usize;
    let a = alias();
    for high in g.base >> 36..=(g.end() - 1) >> 36 {
        let addr = a36 as usize | high << 36;
        if !g.contains(addr, n) {
            continue;
        }
        if heap().contains(addr, n)
            || m.find(addr, n)
                .is_some_and(|i| m.entries[i].dst.contains(addr, n))
            || (a.contains(addr, n) && m.unmapped(addr - a.base, n) == 0)
        {
            return addr as u64;
        }
    }
    a36
}

fn create_transfer(address: usize, size: usize, owner_perm: u32) -> Result<u64, u64> {
    if address & (PAGE - 1) != 0 {
        return Err(BAD_ADDRESS);
    }
    if size == 0 || size & (PAGE - 1) != 0 {
        return Err(BAD_SIZE);
    }
    if address == 0 || address.checked_add(size).is_none() {
        return Err(BAD);
    }
    if !matches!(owner_perm, 0 | 1 | 3) {
        return Err(BAD_PERM);
    }
    {
        let m = lock(&MAPS);
        if !m.backed(address, size) || m.busy(address, size) {
            return Err(BAD);
        }
    }
    // Never nest the kernel's handle lock inside the mapping lock.
    let h = unsafe {
        hle_new_transfer_memory(Transfer {
            address,
            size,
            owner_perm,
        })
    };
    if h == 0 { Err(NO_SLOTS) } else { Ok(h as u64) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_map_transfer_memory(
    node: *mut TransferMapping,
    handle: u32,
    size: u64,
    owner_perm: u32,
) -> i32 {
    let mut t = Transfer::default();
    if size == 0
        || unsafe { hle_get_transfer_memory(handle, &mut t) } == 0
        || t.size != size as usize
        || t.owner_perm != owner_perm
    {
        return 0;
    }
    let mut m = lock(&MAPS);
    if !m.backed(t.address, t.size) || m.borrowed(t.address, t.size) {
        return 0;
    }
    unsafe {
        if (*node).size == 0 {
            (*node).next = m.transfers;
            m.transfers = node;
        }
        (*node).address = t.address;
        (*node).size = t.size;
    }
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_unmap_transfer_memory(node: *mut TransferMapping) {
    let mut m = lock(&MAPS);
    unsafe {
        if (*node).size == 0 {
            return;
        }
        let mut link = &raw mut m.transfers;
        while !(*link).is_null() {
            if *link == node {
                *link = (*node).next;
                node.write(TransferMapping::EMPTY);
                return;
            }
            link = &raw mut (**link).next;
        }
    }
}

fn stack_mapping(add: bool, dst: Span, src: usize) -> u64 {
    let Span { base: addr, size } = dst;
    if (addr | src) & (PAGE - 1) != 0 {
        return BAD_ADDRESS;
    }
    if size == 0 || size & (PAGE - 1) != 0 {
        return BAD_SIZE;
    }
    if src.checked_add(size).is_none() || addr.checked_add(size).is_none() {
        return BAD;
    }
    if !stack().contains(addr, size) {
        return BAD_REGION;
    }
    let mut m = lock(&MAPS);
    let found = m.find(addr, size);
    if add {
        let result = if found.is_some() || m.busy(src, size) || !m.backed(src, size) {
            BAD
        } else if m.entries.len() == MAX_MAP {
            NO_SLOTS
        } else {
            0
        };
        let tid = unsafe { pthread_self().addr() };
        for slot in &mut m.pending {
            if slot.is_some_and(|p| p.thread == tid || (result == 0 && p.span.overlaps(addr, size)))
            {
                *slot = None;
            }
        }
        if result != 0 {
            drop(m);
            log!(
                c"[dm] [RED] MapMemory refused (%#x): %#zx <- %#zx +%#zx",
                result as u32,
                addr,
                src,
                size
            );
            return result;
        }
        writable(dst.pages(), c"MapMemory mprotect");
        // Stack backing has been validated and is not available for reuse
        // until contents have been copied back on UnmapMemory.
        unsafe { ptr::copy(src as *const u8, addr as *mut u8, size) }
        m.entries.push(Mapping {
            dst,
            src,
            state: STACK,
        });
        if trace() {
            log!(c"[dm] MapMemory %#zx <- %#zx +%#zx", addr, src, size);
        }
    } else {
        let Some(i) = found.filter(|&i| m.entries[i].dst == dst && m.entries[i].src == src) else {
            log!(
                c"[dm] UnmapMemory does not match a mapping %#zx+%#zx",
                addr,
                size
            );
            return BAD;
        };
        if device_shared(addr, size, c"UnmapMemory") {
            return BAD;
        }
        unsafe {
            dm_guest_write_prepare(src as Ptr, size);
            ptr::copy(addr as *const u8, src as *mut u8, size);
        }
        m.entries.swap_remove(i);
        m.discard_whole_pages(dst);
    }
    0
}

fn process_mapping(add: bool, dst: Span, handle: u32, src: usize) -> u64 {
    let Span { base: addr, size } = dst;
    if handle != unsafe { dm_exl_process_handle } {
        return BAD_HANDLE;
    }
    if (addr | src) & (PAGE - 1) != 0 {
        return BAD_ADDRESS;
    }
    if size == 0
        || size & (PAGE - 1) != 0
        || addr.checked_add(size).is_none()
        || src.checked_add(size).is_none()
    {
        return BAD_SIZE;
    }
    if !guest().contains(addr, size)
        || Span::new(heap().base, HEAP_CAP.load(Relaxed)).overlaps(addr, size)
        || stack().overlaps(addr, size)
        || alias().overlaps(addr, size)
    {
        return BAD_REGION;
    }
    if unsafe { dm_exl_view_source_ok(src, size) } == 0 {
        log!(
            c"[dm] [RED] %s of %#zx+%#zx: not guest image of one loaded module",
            if add {
                c"MapProcessMemory"
            } else {
                c"UnmapProcessMemory"
            }
            .as_ptr(),
            src,
            size
        );
        return BAD;
    }
    if add {
        unsafe { dm_exl_code_prepare(src) }
    }
    let mut m = lock(&MAPS);
    let found = m.find(addr, size);
    let entry = Mapping {
        dst,
        src,
        state: PROCESS,
    };
    if add {
        if found.is_some() {
            return BAD;
        }
        if m.entries.len() == MAX_MAP {
            return NO_SLOTS;
        }
        writable(dst.pages(), c"MapProcessMemory mprotect");
        unsafe { ptr::copy(src as *const u8, addr as *mut u8, size) }
        if unsafe { dm_exl_view_add(addr, src, size) } != 0 {
            m.discard_whole_pages(dst);
            return NO_SLOTS;
        }
        m.entries.push(entry);
        if trace() {
            log!(c"[dm] MapProcessMemory %#zx <- %#zx +%#zx", addr, src, size);
        }
    } else {
        let Some(i) = found.filter(|&i| m.entries[i] == entry) else {
            return BAD;
        };
        unsafe {
            dm_exl_view_remove(addr, src, size);
        }
        m.entries.swap_remove(i);
        m.discard_whole_pages(dst);
    }
    0
}

fn shared_mapping(add: bool, handle: u32, dst: Span, perm: u64) -> u64 {
    let mem = unsafe { hle_get_readonly_shmem(handle) };
    let Span { base: addr, size } = dst;
    let pg = page();
    if trace() {
        log!(
            c"[dm] %s handle %#x at %#zx +%#zx",
            if add {
                c"MapSharedMemory"
            } else {
                c"UnmapSharedMemory"
            }
            .as_ptr(),
            handle,
            addr,
            size
        );
    }
    if mem.is_null() {
        return BAD_HANDLE;
    }
    if !addr.is_multiple_of(pg) {
        return BAD_ADDRESS;
    }
    if size != unsafe { (*mem).size } || size == 0 || !size.is_multiple_of(pg) {
        return BAD_SIZE;
    }
    if add && perm != 1 {
        return BAD_PERM;
    }
    let prefix = Span::new(guest().base, heap().base - guest().base);
    if !prefix.contains(addr, size) && !stack().contains(addr, size) {
        return BAD_REGION;
    }
    let mut m = lock(&MAPS);
    let found = m.find(addr, size);
    let entry = Mapping {
        dst,
        src: mem.addr(),
        state: SHARED,
    };
    if add {
        if found.is_some() || m.entries.len() >= MAX_MAP {
            return BAD;
        }
        writable(dst, c"MapSharedMemory writable mapping");
        // The descriptor and its backing are immutable for the host lifetime.
        unsafe { ptr::copy_nonoverlapping((*mem).bytes, addr as *mut u8, size) }
        protect(dst, 1, c"MapSharedMemory read-only protection");
        m.entries.push(entry);
    } else {
        let Some(i) = found.filter(|&i| m.entries[i] == entry) else {
            return BAD;
        };
        m.release(addr, dst.end(), false);
        m.entries.swap_remove(i);
    }
    0
}

impl MemoryInfo {
    fn new(span: Span, state: u32, perm: u32) -> Self {
        Self {
            base: span.base,
            size: span.size,
            state,
            perm,
            ..Self::default()
        }
    }
    fn span(&self) -> Span {
        Span::new(self.base, self.size)
    }
    fn free(lo: usize, hi: usize) -> Self {
        Self::new(Span::new(lo, hi.wrapping_sub(lo)), 0, 0)
    }
    fn split_borrow(&mut self, addr: usize, s: Span) {
        // Keep size as a distance: the last invalid range ends at 2^64.
        let mut base = self.base;
        if s.contains(addr, 1) {
            base = base.max(s.base);
            self.size = self.size.min(s.end() - self.base);
            self.attr = 1;
            self.perm = 0;
        } else if s.end() <= addr {
            base = base.max(s.end())
        } else if s.base > addr {
            self.size = self.size.min(s.base - self.base)
        }
        self.size -= base - self.base;
        self.base = base;
    }
}
unsafe fn module_info(m: *const Module, addr: usize) -> MemoryInfo {
    // Read only stable module fields. Other parts of the module table may
    // be updated by the loader while this query runs.
    let (b, size, text, ro, data, patch, back, back_len, key, key_size) = unsafe {
        (
            (*m).base,
            (*m).size,
            (*m).text_end,
            (*m).ro,
            (*m).data,
            (*m).patch,
            (*m).back,
            (*m).back_len,
            (*m).key,
            (*m).key_size,
        )
    };
    if addr < b {
        return MemoryInfo::new(
            Span::new(b.wrapping_add_signed(patch), unsafe { (*m).patch_len }),
            4,
            5,
        );
    }
    let off = addr - b;
    let ro = if ro == 0 { text } else { ro };
    let data = if data == 0 { ro } else { data };
    let stop = if patch > 0 {
        patch as usize
    } else if back_len != 0 {
        back
    } else {
        size
    };
    if off < ro {
        return MemoryInfo::new(Span::new(b, ro), 3, 5);
    }
    if off < data {
        return MemoryInfo::new(Span::new(b + ro, data - ro), 3, 1);
    }
    if off >= stop {
        return MemoryInfo::new(Span::new(b + stop, size - stop), 4, 5);
    }
    let (mut lo, mut hi, mut perm) = (data, stop, 3);
    for (start, end) in [
        (0, text.next_multiple_of(0x4000)),
        ((patch as usize) & !0x3fff, if patch > 0 { size } else { 0 }),
        (back, back + back_len),
        (key, key + key_size),
    ] {
        if start >= end {
            continue;
        }
        if off < start {
            hi = hi.min(start)
        } else if off >= end {
            lo = lo.max(end)
        } else {
            lo = lo.max(start);
            hi = hi.min(end);
            perm &= !2
        }
    }
    MemoryInfo::new(Span::new(b + lo, hi - lo), 4, perm)
}
fn bound_gap(addr: usize, s: Span, lo: &mut usize, hi: &mut usize) {
    if s.end() <= addr {
        *lo = (*lo).max(s.end())
    }
    if s.base > addr {
        *hi = (*hi).min(s.base)
    }
}

fn external_info(addr: usize) -> MemoryInfo {
    let (mut b, mut n, mut state, mut perm) = (0, 0, 0, 0);
    if unsafe { dm_exl_rtld_query(addr, &mut b, &mut n, &mut state, &mut perm) } != 0 {
        return MemoryInfo::new(Span::new(b, n), state as u32, perm as u32);
    }
    let mm = module_at(addr);
    if !mm.is_null() && unsafe { (*mm).loaded.load(Acquire) } != 0 {
        return unsafe { module_info(mm, addr) };
    }
    if addr >= VM_MAX {
        return MemoryInfo::new(Span::new(VM_MAX, VM_MAX.wrapping_neg()), 0x10, 0);
    }
    let thread = unsafe { pthread_self() };
    let top = unsafe { pthread_get_stackaddr_np(thread) }.addr();
    let len = unsafe { pthread_get_stacksize_np(thread) };
    let stack = Span::new(top - len, len);
    if stack.contains(addr, 1) {
        return MemoryInfo::new(stack, STACK, 3);
    }
    let (mut lo, mut hi) = (0, VM_MAX);
    let mut check = |s| bound_gap(addr, s, &mut lo, &mut hi);
    check(guest());
    check(stack);
    let rtld = unsafe { dm_exl_rtld_base() };
    if rtld != 0 {
        check(Span::new(rtld, unsafe { dm_exl_rtld_size() }))
    }
    for p in modules() {
        unsafe {
            if ptr::eq(p, mm) || (*p).loaded.load(Acquire) == 0 {
                continue;
            }
            check(Span::new((*p).base, (*p).size));
            if (*p).patch < 0 && (*p).patch_len != 0 {
                check(Span::new(
                    (*p).base.wrapping_add_signed((*p).patch),
                    (*p).patch_len,
                ))
            }
        }
    }
    MemoryInfo::free(lo, hi)
}
impl Maps {
    fn describe(&self, addr: usize) -> MemoryInfo {
        let h = heap();
        if h.contains(addr, 1) {
            return MemoryInfo::new(h, 5, 3);
        }
        if let Some(i) = self.find(addr, 1) {
            let e = self.entries[i];
            return MemoryInfo::new(e.dst, e.state, if e.state == SHARED { 1 } else { 3 });
        }
        let g = guest();
        if !g.contains(addr, 1) {
            return external_info(addr);
        }
        let (mut lo, mut hi) = (g.base, g.end());
        if addr >= h.base {
            lo = h.end()
        } else {
            hi = hi.min(h.base)
        }
        let a = alias();
        if a.contains(addr, 1) {
            let (run, mapped) = self.alias_run(addr);
            if mapped {
                return MemoryInfo::new(run, 5, 3);
            }
            if run.base > a.base {
                lo = lo.max(run.base)
            }
            if run.end() < a.end() {
                hi = hi.min(run.end())
            }
        } else if a.size != 0 && addr < a.base {
            let (run, mapped) = self.alias_run(a.base);
            if mapped {
                hi = hi.min(a.base)
            } else if run.end() < a.end() {
                hi = hi.min(run.end())
            }
        } else if a.size != 0 {
            let (run, mapped) = self.alias_run(a.end() - 1);
            if mapped {
                lo = lo.max(a.end())
            } else if run.base > a.base {
                lo = lo.max(run.base)
            }
        }
        for e in &self.entries {
            bound_gap(addr, e.dst, &mut lo, &mut hi)
        }
        MemoryInfo::free(lo, hi)
    }
    fn query(&self, addr: usize) -> MemoryInfo {
        let mut info = self.describe(addr);
        for s in self.sources() {
            info.split_borrow(addr, s)
        }
        info
    }
}

fn get_info(id: u32) -> Result<u64, u64> {
    let value = match id {
        0 => {
            if unsafe { dm_sdk_ounce() } != 0 {
                0x3f
            } else {
                7
            }
        }
        1 | 8 | 25..=32 | 0xf000_0002 => 0,
        2 => alias().base as u64,
        3 => alias().size as u64,
        4 => heap().base as u64,
        5 => HEAP_CAP.load(Relaxed) as u64,
        6 | 21 => game().app_pool,
        7 | 22 => {
            let m = lock(&MAPS);
            (heap().size as u64).wrapping_add(m.used_beside_heap())
        }
        11 => unsafe { dm_entropy64() },
        12 => guest().base as u64,
        13 => guest().size as u64,
        14 => stack().base as u64,
        15 => stack().size as u64,
        16 => game().sys_resource,
        17 => {
            if game().sys_resource != 0 {
                0x40_0000
            } else {
                0
            }
        }
        18 => {
            static PID: AtomicUsize = AtomicUsize::new(0);
            let mut v = PID.load(Relaxed);
            if v == 0 {
                let p = unsafe { getenv(c"DM_PROGRAM_ID".as_ptr()) };
                v = if p.is_null() {
                    game().program_id as usize
                } else {
                    (unsafe { strtoull(p, ptr::null_mut(), 16) }) as usize
                };
                PID.store(v, Relaxed);
            }
            v as u64
        }
        20 => {
            if unsafe { g_is_arm32 != 0 } {
                let mut m = lock(&MAPS);
                if m.exc32 == 0 {
                    m.exc32 = unsafe { arm32_alloc_aux(PAGE, PAGE) }
                }
                let p = unsafe { g_guest32_base };
                if m.exc32 == 0 || p.is_null() {
                    0
                } else {
                    p.addr() as u64 + m.exc32 as u64
                }
            } else {
                #[repr(align(4096))]
                struct Context([u8; PAGE]);
                static mut CTX: Context = Context([0; PAGE]);
                unsafe { (&raw mut CTX.0).addr() as u64 }
            }
        }
        23 => 1,
        24 => (96i64 - i64::from(unsafe { thr_limit_used() })).max(0) as u64,
        33 => PAGE as u64,
        65001 => unsafe { dm_exl_process_handle as u64 },
        9 | 10 | 19 | 34 | 36..=38 => {
            static SEEN: [AtomicBool; 39] = [const { AtomicBool::new(false) }; 39];
            if !SEEN[id as usize].swap(true, Relaxed) {
                log!(
                    c"[dm] [RED] svc GetInfo: unimplemented info type %u (answered 0)",
                    id
                );
            }
            0
        }
        _ => return Err(0xf001),
    };
    Ok(value)
}

unsafe fn guest_break(regs: *const u64, orig: u64) {
    static COUNT: AtomicI32 = AtomicI32::new(0);
    unsafe {
        let reason = *regs;
        let arg = *regs.add(1);
        let result = if arg != 0 && *regs.add(2) >= 4 {
            (arg as *const u32).read_unaligned()
        } else {
            0
        };
        let mm = module_at(*regs.add(30) as usize);
        let name = if mm.is_null() {
            c"?".as_ptr()
        } else {
            (&raw const (*mm).name).cast::<c_char>()
        };
        let count = COUNT.fetch_add(1, Relaxed) + 1;
        dm_log(
            c"[dm] Break#%d reason=%#llx Result=%#x svc at %s+%#llx".as_ptr(),
            count,
            reason,
            result,
            name,
            orig,
        );
        dm_backtrace(*regs.add(29));
        if reason & 0x8000_0000 == 0 {
            dm_session_events_end_crash_exit(42);
            if dm_host_has_shell_quit() == 0 {
                _exit(42)
            }
            dm_host_shutdown(c"svcBreak".as_ptr());
            dm_teardown_park_self();
        }
    }
}

// The gate frame belongs to the caller. Avoid holding a Rust slice across
// guest callbacks, which are free to inspect or update the same frame.
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_dispatch(num: i32, regs: *mut u64, orig: u64) -> u64 {
    unsafe { hlecount_svc(num) }
    mem_init();
    if unsafe { svc_thread(num, regs) } != 0 {
        return unsafe { *regs };
    }
    let reg = |i| unsafe { *regs.add(i) };
    let arg = |i| reg(i) as usize;
    let save = |value: Result<u64, u64>| match value {
        Ok(v) => {
            unsafe { *regs.add(1) = v };
            0
        }
        Err(rc) => rc,
    };
    let result = match num {
        1 => {
            let rc = lock(&MAPS).resize(arg(1));
            if rc == 0 {
                unsafe { *regs.add(1) = heap().base as u64 }
            }
            rc
        }
        2 | 3 => {
            let (a, n) = (arg(0), arg(1));
            if a.checked_add(n).is_none() || (n != 0 && lock(&MAPS).busy(a, n)) {
                BAD
            } else {
                0
            }
        }
        4 | 5 => stack_mapping(num == 4, Span::new(arg(0), arg(2)), arg(1)),
        6 => {
            let out = arg(0) as *mut MemoryInfo;
            let info = lock(&MAPS).query(arg(2));
            if !out.is_null() {
                unsafe { out.write_unaligned(info) }
            }
            save(Ok(0))
        }
        7 => {
            log!(c"[dm] svcExitProcess: the guest ended the process");
            unsafe {
                dm_host_shutdown(c"svcExitProcess".as_ptr());
                dm_teardown_park_self();
                loop {
                    pause();
                }
            }
        }
        0x13 | 0x14 => shared_mapping(
            num == 0x13,
            reg(0) as u32,
            Span::new(arg(1), arg(2)),
            reg(3),
        ),
        0x15 => save(create_transfer(arg(1), arg(2), reg(3) as u32)),
        0x1e => unsafe {
            guest_clock_read_wait();
            dm_clock_poll(orig, regs);
            guest_ticks()
        },
        0x26 => {
            unsafe { guest_break(regs, orig) };
            return 0;
        }
        0x27 => {
            unsafe {
                if g_flag[3] != 0 {
                    fprintf(
                        __stderrp,
                        c"[guest] %.*s\n".as_ptr(),
                        reg(1) as i32,
                        reg(0) as Text,
                    );
                }
            }
            0
        }
        0x29 => save(get_info(reg(1) as u32)),
        0x2c | 0x2d => lock(&MAPS).physical(arg(0), arg(1), num == 0x2c),
        0x74 | 0x75 => process_mapping(
            num == 0x74,
            Span::new(arg(0), arg(3)),
            reg(1) as u32,
            arg(2),
        ),
        _ => {
            static SEEN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
            if !SEEN[num as usize & 255].swap(true, Relaxed) {
                log!(
                    c"[dm] [RED] SVC %#x x0=%#llx x1=%#llx x2=%#llx (placeholder returns success)",
                    num,
                    reg(0),
                    reg(1),
                    reg(2)
                );
            }
            0
        }
    };
    unsafe { *regs = result }
    0
}
