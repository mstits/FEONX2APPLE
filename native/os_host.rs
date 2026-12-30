// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Host object associations, guest system counters and SDK imports. The
//! scheduler and the guest read the same per-thread counter history.
use crate::{
    force::{Entry, service},
    profile::Game,
};
use core::{
    arch::{asm, global_asm},
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};
use std::sync::OnceLock;

type Ptr = *mut c_void;
type Text = *const c_char;
type Key = *const c_void;

unsafe extern "C" {
    fn dm_log(format: Text, ...);
    fn dm_sdk_ounce() -> i32;
    fn crash_watch_frame();
    fn dm_cheats_present();
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_check_current_thread();
    fn dm_thread_native_wait(entering: i32);
    fn dm_game_cur() -> *const Game;
    fn dm_sdk_modules(out: *mut Ptr, max: i32) -> i32;
    fn module_sym(module: Ptr, name: Text) -> Ptr;
    fn guest_sym(name: Text) -> Ptr;
    static mut g_is_arm32: i32;

    fn mach_timebase_info(info: *mut Timebase) -> i32;
    fn mach_absolute_time() -> u64;
    fn getenv(name: Text) -> *mut c_char;
    fn strtoull(value: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn arc4random() -> u32;
    fn arc4random_buf(buf: Ptr, len: usize);
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
    fn pthread_cond_wait(cv: Ptr, m: Ptr) -> i32;
    fn pthread_cond_broadcast(cv: Ptr) -> i32;
}

// Use Darwin's static PTHREAD_MUTEX_INITIALIZER and PTHREAD_COND_INITIALIZER
// on arm64. This avoids even a first-use heap allocation on host callbacks.
struct Lock(UnsafeCell<[u64; 8]>);
struct Condition(UnsafeCell<[u64; 6]>);
// SAFETY: These objects have static addresses and only pthreads access
// their storage. The calling thread drops the lock before a parking check.
unsafe impl Sync for Lock {}
unsafe impl Sync for Condition {}

impl Lock {
    const fn new() -> Self {
        Self(UnsafeCell::new([0x32aaaba7, 0, 0, 0, 0, 0, 0, 0]))
    }

    fn with<T>(&self, work: impl FnOnce() -> T) -> T {
        let mutex = self.0.get().cast();
        // All callbacks run on the acquiring thread and the host aborts
        // on panic. Never proceed without owning this lock.
        if unsafe { pthread_mutex_lock(mutex) } != 0 {
            std::process::abort();
        }
        let result = work();
        unsafe { pthread_mutex_unlock(mutex) };
        result
    }
}

const SLOTS: usize = 1 << 18;
const MASK: usize = SLOTS - 1;
#[derive(Clone, Copy)]
struct Slot {
    key: Key,
    value: Ptr,
}
const EMPTY: Slot = Slot {
    key: ptr::null(),
    value: ptr::null_mut(),
};
struct Table(UnsafeCell<[Slot; SLOTS]>);
// SAFETY: Only the locked operations below access slots. Their pointers
// are identity tokens, never dereferenced or freed by this table.
unsafe impl Sync for Table {}
static OBJECTS: Table = Table(UnsafeCell::new([EMPTY; SLOTS]));
static MAP_LOCK: Lock = Lock::new();

fn home(key: Key) -> usize {
    let x = key.addr();
    ((x ^ (x >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 40) & MASK
}

fn lookup<T>(key: Key, work: impl FnOnce(&mut [Slot; SLOTS], usize) -> T) -> T {
    MAP_LOCK.with(|| {
        let slots = unsafe { &mut *OBJECTS.0.get() };
        let start = home(key);
        let mut i = start;
        while !slots[i].key.is_null() && slots[i].key != key {
            i = (i + 1) & MASK;
            if i == start {
                unsafe { dm_log(c"[dm] FATAL guest object table full".as_ptr()) };
                std::process::abort();
            }
        }
        work(slots, i)
    })
}

#[unsafe(no_mangle)]
extern "C" fn objmap_get(key: Key) -> Ptr {
    lookup(key, |slots, i| slots[i].value)
}

#[unsafe(no_mangle)]
extern "C" fn objmap_put(key: Key, value: Ptr) {
    if !key.is_null() {
        lookup(key, |slots, i| slots[i] = Slot { key, value });
    }
}

#[unsafe(no_mangle)]
extern "C" fn objmap_del(key: Key) -> Ptr {
    lookup(key, |slots, mut hole| {
        let result = slots[hole];
        if !result.key.is_null() {
            // A probing run can wrap past slot zero. Move only keys whose
            // path from home passes through the hole, leaving no tombstone.
            slots[hole] = EMPTY;
            let mut j = (hole + 1) & MASK;
            while !slots[j].key.is_null() {
                if j.wrapping_sub(home(slots[j].key)) & MASK >= j.wrapping_sub(hole) & MASK {
                    slots[hole] = slots[j];
                    slots[j] = EMPTY;
                    hole = j;
                }
                j = (j + 1) & MASK;
            }
        }
        result.value
    })
}

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    enum Scale {
        Apple,
        Identity,
        Other(u32, u32),
    }
    static RATE: OnceLock<Scale> = OnceLock::new();
    let rate = RATE.get_or_init(|| {
        let mut rate = Timebase { numer: 0, denom: 0 };
        unsafe { mach_timebase_info(&mut rate) };
        match (rate.numer, rate.denom.max(1)) {
            (125, 3) => Scale::Apple,
            (n, d) if n == d => Scale::Identity,
            (n, d) => Scale::Other(n, d),
        }
    });
    let ticks = unsafe { mach_absolute_time() };
    match *rate {
        // Keep the 24 MHz path distinct from the variable divisor. For
        // unsigned x, x / 3 = (x * ceil(2^65 / 3)) >> 65.
        Scale::Apple => {
            let x = ticks.wrapping_mul(125);
            ((x as u128 * 0xaaaa_aaaa_aaaa_aaab) >> 65) as u64
        }
        Scale::Identity => ticks,
        Scale::Other(n, d) => ticks.wrapping_mul(n as u64) / d as u64,
    }
}

static FRAME: AtomicU64 = AtomicU64::new(0);
static FROZEN: AtomicBool = AtomicBool::new(false);
static STOPPED_AT: AtomicU64 = AtomicU64::new(0);
static LAG: AtomicU64 = AtomicU64::new(0);
static STEPPING: AtomicBool = AtomicBool::new(false);
static STEPPED_NS: AtomicU64 = AtomicU64::new(0);

fn fixed_step() -> u64 {
    static STEP: OnceLock<u64> = OnceLock::new();
    *STEP.get_or_init(|| {
        let value = unsafe { getenv(c"DM_DETCLOCK".as_ptr()) };
        if value.is_null() {
            0
        } else {
            unsafe { strtoull(value, ptr::null_mut(), 0) }
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_frame() -> u64 {
    FRAME.load(SeqCst)
}

fn wall_guest_ns() -> u64 {
    if FROZEN.load(SeqCst) {
        STOPPED_AT.load(SeqCst)
    } else {
        now_ns().wrapping_sub(LAG.load(SeqCst))
    }
}

#[unsafe(no_mangle)]
extern "C" fn guest_ns() -> u64 {
    if STEPPING.load(SeqCst) {
        STEPPED_NS.load(SeqCst)
    } else {
        wall_guest_ns()
    }
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_pinned() -> i32 {
    (STEPPING.load(SeqCst) || FROZEN.load(SeqCst)).into()
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_frozen() -> i32 {
    FROZEN.load(SeqCst).into()
}

#[unsafe(no_mangle)]
extern "C" fn guest_ns_at_host_time(host_ns: u64) -> u64 {
    if STEPPING.load(SeqCst) {
        STEPPED_NS.load(SeqCst)
    } else if FROZEN.load(SeqCst) {
        STOPPED_AT.load(SeqCst)
    } else {
        host_ns.saturating_sub(LAG.load(SeqCst))
    }
}

// Stable Rust thread_local! cannot expose the __thread ABI used by the C
// scheduler. Give it the same Mach-O TLV descriptors and zero-filled slots
// as clang. The graphics host supplies a third TLV, dm_host_work.
global_asm!(
    ".tbss _dm_clock_reads$tlv$init, 8, 3",
    ".tbss _dm_clock_ticks$tlv$init, 32, 3",
    ".section __DATA,__thread_vars,thread_local_variables",
    ".p2align 3",
    ".globl _dm_clock_reads",
    "_dm_clock_reads:",
    ".quad __tlv_bootstrap, 0, _dm_clock_reads$tlv$init",
    ".globl _dm_clock_ticks",
    "_dm_clock_ticks:",
    ".quad __tlv_bootstrap, 0, _dm_clock_ticks$tlv$init",
    ".text",
);

// SAFETY: On arm64 Darwin the TLV descriptor's first word resolves its
// address for this thread and preserves registers other than the result.
// List our scratch register, the link register and veneer scratch as well.
// The result must never escape the current thread.
macro_rules! tlv {
    ($name:literal, $ty:ty) => {{
        let address: *mut $ty;
        asm!(
            concat!("adrp x0, _", $name, "@TLVPPAGE"),
            concat!("ldr x0, [x0, _", $name, "@TLVPPAGEOFF]"),
            "ldr x9, [x0]",
            "blr x9",
            lateout("x0") address,
            lateout("x9") _,
            lateout("x16") _,
            lateout("x17") _,
            lateout("x30") _,
        );
        address
    }};
}

#[unsafe(no_mangle)]
extern "C" fn guest_ticks() -> u64 {
    let ounce = unsafe { dm_sdk_ounce() } != 0;
    let ns = guest_ns();
    let ticks = if ounce {
        ns / 32 // 31.25 MHz
    } else {
        ns.wrapping_mul(12) / 625 // 19.2 MHz
    };
    unsafe {
        let index = *tlv!("dm_clock_reads", u64) as usize & 3;
        tlv!("dm_clock_ticks", u64).add(index).write(ticks);
    }
    ticks
}

#[unsafe(no_mangle)]
extern "C" fn dm_detclock_enabled() -> i32 {
    (fixed_step() != 0 && STEPPING.load(SeqCst)).into()
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_frame_tick() {
    unsafe { crash_watch_frame() };
    FRAME.fetch_add(1, SeqCst);
    unsafe { dm_cheats_present() };
    let step = fixed_step();
    if step == 0 {
        return;
    }
    // Guest boot polls the live clock. Switch to frame time only at the
    // first present and preserve its value across that transition.
    if !STEPPING.load(SeqCst) {
        STEPPED_NS.store(wall_guest_ns(), SeqCst);
        STEPPING.store(true, SeqCst);
        unsafe {
            dm_log(
                c"[dm] DM_DETCLOCK: from the first present on, the guest clock advances by presents, step %llu ns".as_ptr(),
                step,
            )
        };
    } else if !FROZEN.load(SeqCst) {
        STEPPED_NS.fetch_add(step, SeqCst);
    }
}

const APPLET: u32 = 1 << 5;
const PARK: u32 = APPLET | (1 << 6); // AlwaysSuspend and Mac focus
const WAIT: u32 = PARK | (1 << 1) | (1 << 3) | (1 << 4); // background, prepare, archive
static PAUSE_LOCK: Lock = Lock::new();
static RESUME: Condition = Condition(UnsafeCell::new([0x3cb0b1bb, 0, 0, 0, 0, 0]));
static REASONS: AtomicU32 = AtomicU32::new(0);

fn parking() -> bool {
    if unsafe { dm_teardown_is_parking() } != 0 {
        unsafe { dm_teardown_check_current_thread() };
        true
    } else {
        false
    }
}

fn wait_for(mask: u32) {
    if parking() {
        return;
    }
    PAUSE_LOCK.with(|| {
        while REASONS.load(Relaxed) & mask != 0 && unsafe { dm_teardown_is_parking() } == 0 {
            unsafe { pthread_cond_wait(RESUME.0.get().cast(), PAUSE_LOCK.0.get().cast()) };
        }
    });
    // Teardown can exit the thread, so this must happen outside the lock.
    parking();
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_wait() {
    if parking() || REASONS.load(SeqCst) & WAIT == 0 {
        return;
    }
    // Graphics work must be able to drain while the guest stays frozen.
    let host = unsafe { (*tlv!("dm_host_work", AtomicI32)).load(SeqCst) };
    wait_for(if host != 0 { APPLET } else { WAIT });
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_read_wait() {
    unsafe {
        let count = tlv!("dm_clock_reads", u64);
        count.write(count.read().wrapping_add(1));
    }
    guest_clock_wait();
}

#[unsafe(no_mangle)]
extern "C" fn guest_applet_wait() {
    if parking() {
        return;
    }
    let host = unsafe { (*tlv!("dm_host_work", AtomicI32)).load(Relaxed) };
    let mask = if host != 0 { APPLET } else { PARK };
    if REASONS.load(Relaxed) & mask != 0 {
        unsafe { dm_thread_native_wait(1) };
        wait_for(mask);
        unsafe { dm_thread_native_wait(0) };
    }
}

// Only called under PAUSE_LOCK. Each reason can be released independently:
// a focus transition must not unpause an active applet or cold preparation.
fn set_reasons(reasons: u32, teardown: bool) {
    if (reasons != 0) != FROZEN.load(SeqCst) {
        if reasons != 0 {
            STOPPED_AT.store(now_ns().wrapping_sub(LAG.load(SeqCst)), SeqCst);
        } else {
            LAG.store(now_ns().wrapping_sub(STOPPED_AT.load(SeqCst)), SeqCst);
        }
        FROZEN.store(reasons != 0, SeqCst);
    }
    let old = REASONS.swap(reasons, SeqCst);
    if teardown || old & !reasons & WAIT != 0 {
        unsafe { pthread_cond_broadcast(RESUME.0.get().cast()) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_freeze_for(reason: i32, on: i32) {
    let Some(bit) = 1u32.checked_shl(reason as u32) else {
        return;
    };
    PAUSE_LOCK.with(|| {
        let old = REASONS.load(Relaxed);
        set_reasons(if on != 0 { old | bit } else { old & !bit }, false);
    });
}

#[unsafe(no_mangle)]
extern "C" fn dm_guest_clock_wake_teardown() {
    PAUSE_LOCK.with(|| set_reasons(0, true));
}

#[unsafe(no_mangle)]
extern "C" fn guest_clock_freeze(on: i32) {
    guest_clock_freeze_for(0, on);
}

// The two guest APIs and GetInfo(RandomEntropy) draw from the same stream.
// Only deterministic replay opts in to SplitMix64. Normal sessions always
// use libSystem's random source, including before the first presentation.
#[unsafe(no_mangle)]
extern "C" fn dm_entropy64() -> u64 {
    if fixed_step() == 0 {
        return unsafe { ((arc4random() as u64) << 32) | arc4random() as u64 };
    }
    const STEP: u64 = 0x9e37_79b9_7f4a_7c15;
    static STATE: AtomicU64 = AtomicU64::new(0x5357_4445_5452_4e47);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let mut z = STATE.fetch_add(STEP, SeqCst).wrapping_add(STEP);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let n = CALLS.fetch_add(1, SeqCst).wrapping_add(1);
    if n == 1 || n.is_multiple_of(1000) {
        unsafe {
            dm_log(
                c"[dm] DM_DETCLOCK: deterministic entropy call %llu".as_ptr(),
                n,
            )
        };
    }
    z ^ (z >> 31)
}

unsafe extern "C" fn getentropy(out: Ptr, len: usize) -> i32 {
    if fixed_step() == 0 {
        if len != 0 {
            unsafe { arc4random_buf(out, len) };
        }
    } else {
        for i in (0..len).step_by(8) {
            let bytes = dm_entropy64().to_ne_bytes();
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>().add(i), (len - i).min(8));
            }
        }
    }
    0
}

unsafe extern "C" fn csrng(out: Ptr, len: usize) {
    unsafe { getentropy(out, len) };
}

#[repr(C)]
struct Import {
    name: Text,
    function: *const c_void,
}
// SAFETY: Both addresses are static, immutable data or executable code.
unsafe impl Sync for Import {}
const _: () = assert!(size_of::<Import>() == 16 && align_of::<Import>() == 8);

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swhle")]
static feo_entropy_services: [Import; 1] = [Import {
    name: c"getentropy".as_ptr(),
    function: getentropy as *const c_void,
}];

// Store all entries in one allocation. Returned values must stay valid on
// later calls, including when the engine releases its original profile.
fn game_env() -> &'static [u8] {
    static ENV: OnceLock<Vec<u8>> = OnceLock::new();
    ENV.get_or_init(|| {
        let override_env = unsafe { getenv(c"DM_GAME_ENV".as_ptr()) };
        let (source, label) = if override_env.is_null() {
            (unsafe { (*dm_game_cur()).env }, c"game profile game_env")
        } else {
            (override_env.cast_const(), c"DM_GAME_ENV")
        };
        if source.is_null() {
            return Vec::new();
        }
        let text = unsafe { CStr::from_ptr(source) }.to_bytes();
        let mut entries = Vec::with_capacity(text.len() + 1);
        for pair in text.split(|&b| b == b' ') {
            if pair.contains(&b'=') {
                entries.extend_from_slice(pair);
                entries.push(0);
            }
        }
        if !entries.is_empty() {
            unsafe {
                dm_log(
                    c"[dm] game environment (%s): %s".as_ptr(),
                    label.as_ptr(),
                    source,
                )
            };
        }
        entries
    })
}

unsafe extern "C" fn game_getenv(name: Text) -> *mut c_char {
    type Lookup = unsafe extern "C" fn(Text) -> *mut c_char;
    static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
    let key = if name.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(name) }.to_bytes()
    };
    let env = game_env();
    if !key.is_empty() {
        for pair in env.split(|&b| b == 0) {
            if pair.get(key.len()) == Some(&b'=') && pair.starts_with(key) {
                // As with libc getenv, callers must not modify this string.
                return pair[key.len() + 1..].as_ptr().cast_mut().cast();
            }
        }
    }
    if unsafe { g_is_arm32 != 0 } {
        return ptr::null_mut();
    }
    let mut original = ORIGINAL.load(Acquire);
    if original.is_null() {
        original = unsafe { guest_sym(c"getenv".as_ptr()) };
        if original.is_null() {
            return ptr::null_mut();
        }
        ORIGINAL.store(original, Release);
    }
    // SAFETY: Only the guest's own getenv can be the fallback here.
    unsafe { core::mem::transmute::<Ptr, Lookup>(original)(name) }
}

const ALLOCATE: &CStr = c"_ZN2nn3mem17StandardAllocator8AllocateEm";
const ALIGNED: &CStr = c"_ZN2nn3mem17StandardAllocator8AllocateEmm";
type Allocate = unsafe extern "C" fn(Ptr, usize) -> Ptr;
type Aligned = unsafe extern "C" fn(Ptr, usize, usize) -> Ptr;

#[cold]
fn sdk_allocators() -> (Allocate, Aligned) {
    let mut modules = [ptr::null_mut(); 16];
    let count = unsafe { dm_sdk_modules(modules.as_mut_ptr(), 16) };
    let mut plain: Ptr = ptr::null_mut();
    let mut aligned: Ptr = ptr::null_mut();
    for module in modules.into_iter().take(count.max(0) as usize) {
        if plain.is_null() {
            plain = unsafe { module_sym(module, ALLOCATE.as_ptr()) };
        }
        if aligned.is_null() {
            aligned = unsafe { module_sym(module, ALIGNED.as_ptr()) };
        }
        if !plain.is_null() && !aligned.is_null() {
            // SAFETY: The two C++ names select overloads with distinct
            // register arguments. Both handles stay live for this session.
            return unsafe {
                (
                    core::mem::transmute::<Ptr, Allocate>(plain),
                    core::mem::transmute::<Ptr, Aligned>(aligned),
                )
            };
        }
    }
    unsafe { dm_log(c"[dm] FATAL StandardAllocator::Allocate not found in the SDK".as_ptr()) };
    std::process::abort()
}

// Direct calls keep the original stack. A large block may become a GPU
// pool, whose first byte must already be aligned in shared address space.
unsafe extern "C" fn allocate(this: Ptr, size: usize) -> Ptr {
    const PAGE: usize = 0x10000;
    static SDK: OnceLock<(Allocate, Aligned)> = OnceLock::new();
    let (plain, aligned) = SDK.get_or_init(sdk_allocators);
    if size >= PAGE {
        unsafe { aligned(this, size, PAGE) }
    } else {
        unsafe { plain(this, size) }
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_os_services: [Entry; 3] = [
    service!(
        c"_ZN2nn6crypto36GenerateCryptographicallyRandomBytesEPvm",
        c"csrng service; host entropy (the getentropy stream)",
        csrng(Ptr, usize)
    ),
    service!(
        c"getenv",
        c"the game profile's game_env answers its names; the SDK's own getenv (an empty environ on Horizon) the rest",
        game_getenv(Text) -> *mut c_char
    ),
    Entry::new(
        ALLOCATE,
        allocate as *const c_void,
        c"passed to the SDK; allocations ≥ 64 KB are 64 KB aligned (memory pool start on the single address space)",
    ),
];
