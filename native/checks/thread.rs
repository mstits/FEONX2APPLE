// SPDX-License-Identifier: MIT
//! One synthetic register and pthread fixture for both schedulers. The host
//! receives ordinary Darwin pthreads, without loading a guest executable.
use std::{
    arch::{asm, global_asm},
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::{
        OnceLock,
        atomic::{
            AtomicBool, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

type Ptr = *mut c_void;
type Entry = unsafe extern "C" fn(Ptr) -> Ptr;
type Registers = [u64; 32];
type Timespec = [i64; 2];
const BAD_HANDLE: u64 = 0xe401;
const BAD_STATE: u64 = 0xfa01;
const TIMEOUT: u64 = 0xea01;
const CANCEL: u64 = 0xec01;
const CURRENT: u32 = 0xffff8000;
const WAITERS: u32 = 0x40000000;

#[repr(C)]
struct ReadOnly {
    bytes: *const u32,
    size: usize,
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
#[repr(C)]
struct Transfer {
    address: usize,
    size: usize,
    owner_perm: u32,
}

#[repr(C)]
#[derive(Default)]
struct Context {
    r: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    state: u32,
    pad: u32,
    v: [u128; 32],
    fpcr: u32,
    fpsr: u32,
    tpidr: u64,
}
const _: () = assert!(size_of::<Context>() == 0x320);

unsafe extern "C" {
    fn alarm(secs: u32) -> u32;
    fn usleep(micros: u32) -> i32;
    fn sched_yield() -> i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn nanosleep(duration: *const Timespec, rem: *mut Timespec) -> i32;
    fn pthread_self() -> Ptr;
    fn pthread_key_create(key: *mut usize, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_key_delete(key: usize) -> i32;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn pthread_create(thread: *mut Ptr, attr: *const c_void, entry: Entry, arg: Ptr) -> i32;
    fn pthread_join(thread: Ptr, result: *mut Ptr) -> i32;
    fn pthread_mutex_lock(mutex: Ptr) -> i32;
    fn pthread_mutex_unlock(mutex: Ptr) -> i32;
    fn pthread_mutex_destroy(mutex: Ptr) -> i32;
    fn pthread_cond_destroy(cond: Ptr) -> i32;
    fn pthread_override_qos_class_start_np(thread: Ptr, qos: u32, relative: i32) -> Ptr;
    fn pthread_override_qos_class_end_np(loan: Ptr) -> i32;

    fn svc_thread(num: i32, regs: *mut u64) -> i32;
    fn svc_thread_main_init() -> u32;
    fn thr_svc_enter(regs: *mut u64, pc: u64);
    fn thr_svc_leave();
    fn thr_list(out: *mut Ptr, capacity: i32) -> i32;
    fn thr_counts(handles: *mut i32, live: *mut i32, objects: *mut i32);
    fn thr_limit_used() -> i32;
    fn thr_name_of(thread: Ptr, out: *mut c_char, capacity: usize) -> i32;
    fn thr_cur_handle() -> u32;
    fn thr_find_by_name(name: *const c_char, out: *mut Ptr) -> i32;
    fn dm_yield_top(out: *mut c_char, capacity: usize);
    fn dm_thread_cpu(out: *mut c_char, capacity: usize, secs: f64);
    fn dm_spin_wait(gate: u64, site: u64);
    fn dm_guest_sleep_ns(duration: i64);
    fn dm_guest_cond_wait_ns(cond: Ptr, mutex: Ptr, duration: i64);
    fn dm_main_yield_stats(calls: *mut u64, ns: *mut u64);
    fn dm_clock_poll(site: u64, regs: *const u64);
    fn dm_thread_native_wait(entering: i32);
    fn dm_thread_service_request();
    fn dm_thread_service_connect();
    fn dm_thread_register_host(priority: i32);
    fn dm_thread_exit_host();
    fn dm_threads_park_all();
    fn dm_qos_map_on() -> i32;
    fn dm_guest_work_qos(count: *mut u32) -> u32;
    fn dm_teardown_is_parking() -> i32;
    fn dm_teardown_is_guest_thread() -> i32;
    fn dm_teardown_check_current_thread();
    fn dm_thread_sig_teardown();

    fn hle_new_event(write: *mut u32) -> u32;
    fn hle_dup_readable_handle(h: u32) -> u32;
    fn hle_signal_event_handle(h: u32) -> i32;
    fn hle_bind_system_event(ev: Ptr, autoclear: i32);
    fn hle_destroy_system_event(ev: Ptr);
    fn hle_clear_system_event(ev: Ptr);
    fn hle_signal_bound_system_event(ev: Ptr) -> i32;
    fn hle_system_event_binding(ev: Ptr) -> u64;
    fn hle_signal_system_event_binding(id: u64) -> i32;
    fn hle_signal_system_event(ev: Ptr);
    fn hle_new_readonly_shmem(memory: *const ReadOnly) -> u32;
    fn hle_get_readonly_shmem(h: u32) -> *const ReadOnly;
    fn hle_new_transfer_memory(memory: Transfer) -> u32;
    fn hle_get_transfer_memory(h: u32, memory: *mut Transfer) -> i32;
}

#[unsafe(no_mangle)]
static mut g_flag: [i32; 6] = [0; 6];
#[unsafe(no_mangle)]
static mut g_key18: usize = 0;
#[unsafe(no_mangle)]
static mut g_t0_ns: u64 = 0;

thread_local! {
    static HANDLE: Cell<u32> = const { Cell::new(0) };
    // Read from the scheduler's pause signal handler.
    static GUEST: AtomicBool = const { AtomicBool::new(false) };
}

// The two schedulers share Darwin thread-local symbols with the fixture.
// Stable Rust's thread_local! does not export a C TLV descriptor.
global_asm!(
    ".tbss _dm_host_work$tlv$init, 4, 2",
    ".tbss _dm_clock_reads$tlv$init, 8, 3",
    ".tbss _dm_clock_ticks$tlv$init, 32, 3",
    ".section __DATA,__thread_vars,thread_local_variables",
    ".p2align 3",
    ".globl _dm_host_work",
    "_dm_host_work:",
    ".quad __tlv_bootstrap, 0, _dm_host_work$tlv$init",
    ".globl _dm_clock_reads",
    "_dm_clock_reads:",
    ".quad __tlv_bootstrap, 0, _dm_clock_reads$tlv$init",
    ".globl _dm_clock_ticks",
    "_dm_clock_ticks:",
    ".quad __tlv_bootstrap, 0, _dm_clock_ticks$tlv$init",
    ".text",
);

fn clock_read(tick: Option<u64>) {
    // SAFETY: The Darwin arm64 TLV thunk resolves one zero-filled slot
    // for this pthread, preserving all registers except the returned x0.
    macro_rules! slot {
        ($name:literal) => {{
            let ptr: *mut u64;
            asm!(
                concat!("adrp x0, _", $name, "@TLVPPAGE"),
                concat!("ldr x0, [x0, _", $name, "@TLVPPAGEOFF]"),
                "ldr x9, [x0]",
                "blr x9",
                lateout("x0") ptr,
                lateout("x9") _, lateout("x16") _, lateout("x17") _, lateout("x30") _,
            );
            ptr
        }};
    }
    unsafe {
        let reads = slot!("dm_clock_reads");
        *reads += 1;
        if let Some(value) = tick {
            slot!("dm_clock_ticks")
                .add(*reads as usize & 3)
                .write(value);
        }
    }
}

static NOW: AtomicU64 = AtomicU64::new(0);
static SLEPT: AtomicU64 = AtomicU64::new(0);
static NANOSLEEPS: AtomicU32 = AtomicU32::new(0);
static LOANS_STARTED: AtomicU32 = AtomicU32::new(0);
static LOANS_ENDED: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_override_start(thread: Ptr, qos: u32, relative: i32) -> Ptr {
    let loan = unsafe { pthread_override_qos_class_start_np(thread, qos, relative) };
    if !loan.is_null() {
        LOANS_STARTED.fetch_add(1, SeqCst);
    }
    loan
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_override_end(loan: Ptr) -> i32 {
    LOANS_ENDED.fetch_add(1, SeqCst);
    unsafe { pthread_override_qos_class_end_np(loan) }
}

#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    match NOW.load(Relaxed) {
        0 => unsafe { clock_gettime_nsec_np(4) }, // CLOCK_MONOTONIC_RAW
        now => now,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fixture_sleep(ts: *const Timespec, rem: *mut Timespec) -> i32 {
    if NOW.load(Relaxed) == 0 {
        return unsafe { nanosleep(ts, rem) };
    }
    let [secs, ns] = unsafe { *ts };
    let delta = secs as u64 * 1_000_000_000 + ns as u64;
    NOW.fetch_add(delta, Relaxed);
    SLEPT.fetch_add(delta, Relaxed);
    NANOSLEEPS.fetch_add(1, Relaxed);
    0
}

#[unsafe(no_mangle)]
extern "C" fn dm_detclock_enabled() -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn mtl_sw_mode(_: *const c_char, default: i32) -> i32 {
    default
}
#[unsafe(no_mangle)]
extern "C" fn mtl_sw_on(mode: i32) -> i32 {
    i32::from(mode == 1)
}
#[unsafe(no_mangle)]
extern "C" fn guest_thread_set_handle(h: u32) {
    HANDLE.set(h);
}
#[unsafe(no_mangle)]
extern "C" fn guest_gate_stack(own: i32) {
    assert_eq!(own, 1);
}
#[unsafe(no_mangle)]
extern "C" fn guest_gate_top_self() -> u64 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn guest_thread_init() {}
#[unsafe(no_mangle)]
extern "C" fn crash_thread_init() {}
#[unsafe(no_mangle)]
extern "C" fn dm_gl_thread_teardown_unlock() {}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_wake_teardown() {}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_clock_wake_teardown() {}
#[unsafe(no_mangle)]
extern "C" fn dm_web_wake_teardown() {}
#[unsafe(no_mangle)]
extern "C" fn dm_net_wake_teardown() {}
#[unsafe(no_mangle)]
extern "C" fn dm_oe_wake_teardown() {}

#[unsafe(no_mangle)]
extern "C" fn module_of(_: *const c_void) -> Ptr {
    // The scheduler reads only the immutable prefix of module_t. Keep
    // the whole aligned object available, checked against the pin by thread_abi.
    const WORDS: usize = 2616 / size_of::<u64>();
    static IMAGE: [u64; WORDS] = [0; WORDS];
    if GUEST.with(|g| g.load(SeqCst)) {
        IMAGE.as_ptr().cast_mut().cast()
    } else {
        null_mut()
    }
}

fn dispatch(num: i32, regs: &mut Registers) {
    // All calls below provide live storage for the duration of each wait.
    assert_eq!(unsafe { svc_thread(num, regs.as_mut_ptr()) }, 1);
}

// The SVC ABI accepts signed, unsigned and address registers as raw bits.
macro_rules! call {
    ($num:expr, $a:expr, $b:expr, $c:expr, $d:expr) => {{
        let mut registers = [0; 32];
        registers[..4].copy_from_slice(&[($a) as u64, ($b) as u64, ($c) as u64, ($d) as u64]);
        dispatch($num, &mut registers);
        registers[0]
    }};
}

fn check_counts(expected: i32) {
    let (mut handles, mut live, mut objects) = (0, 0, 0);
    unsafe {
        thr_counts(&mut handles, &mut live, &mut objects);
    }
    assert_eq!((handles, live, objects), (expected, expected, expected));
}

fn write_expected(buf: &mut [u8], capacity: usize, text: &str) {
    if capacity != 0 {
        let n = text.len().min(capacity - 1);
        buf[..n].copy_from_slice(&text.as_bytes()[..n]);
        buf[n] = 0;
    }
}

fn diagnostics() {
    check_counts(1);
    let mut workers = [null_mut(); 2];
    let mut out = [0_u8; 260];
    // SAFETY: Every capacity is bounded by the corresponding caller-owned
    // buffer. Verify the untouched tail after each abbreviated rendering.
    unsafe {
        assert_eq!(thr_limit_used(), 1);
        assert_eq!(thr_cur_handle(), 0x1001);
        assert_eq!(thr_list(null_mut(), -1), 0);
        assert_eq!(thr_list(null_mut(), 0), 0);
        assert_eq!(thr_list(workers.as_mut_ptr(), 2), 1);
        assert_eq!(workers, [pthread_self(), null_mut()]);
        assert_eq!(thr_find_by_name(c"missing".as_ptr(), &mut workers[1]), 0);
        assert!(workers[1].is_null());
        assert_ne!(
            thr_find_by_name(c"main thread".as_ptr(), &mut workers[1]),
            0
        );
        assert_eq!(workers[1], workers[0]);
        dm_thread_cpu(out.as_mut_ptr().cast(), out.len(), 1.0);
        assert_eq!(
            CStr::from_bytes_until_nul(&out).unwrap(),
            c"by guest priority ≤44 0 / 45–59 0 / ≥60 0 ms/s; top: none"
        );
        for cap in 0..256 {
            out.fill(0x5a);
            let mut expected = out;
            let ptr = out.as_mut_ptr().cast();
            assert_eq!(thr_name_of(null_mut(), ptr, cap), 0);
            assert_eq!(out, expected);
            assert_ne!(thr_name_of(pthread_self(), ptr, cap), 0);
            write_expected(&mut expected, cap, "0x1001 main thread");
            assert_eq!(out, expected);
            let mut regs = [0; 128];
            assert_eq!(svc_thread(0x10, regs.as_mut_ptr()), 1);
            let site = (cap as u64).wrapping_mul(0x9e3779b97f4a7c15);
            dm_spin_wait(0, site);
            dm_yield_top(ptr, cap);
            let addr = if site == 0 {
                "0".to_owned()
            } else {
                format!("{site:#x}")
            };
            let line = format!(
                "0x1001 'main thread' 0 times (back-off sleeps 0; spin passes 1, last at ?+{addr})"
            );
            write_expected(&mut expected, cap, &line);
            assert_eq!(out, expected);
            dm_yield_top(ptr, out.len());
            assert_eq!(CStr::from_bytes_until_nul(&out).unwrap(), c"none");
        }
    }
}

fn stats() -> (u64, u64) {
    let (mut n, mut ns) = (0, 0);
    unsafe {
        dm_main_yield_stats(&mut n, &mut ns);
    }
    (n, ns)
}

fn break_yield_run() {
    dispatch(0x10, &mut [0; 32]);
}

fn slept() -> u64 {
    SLEPT.load(Relaxed)
}

fn yield_tests() {
    let (n0, ns0) = stats();
    let initial_calls = NANOSLEEPS.load(Relaxed);
    let initial_time = slept();
    NOW.store(1_000_000_000, Relaxed);
    // The SDK checks cover the sizes and static initializer signatures.
    let mut mutex = [0u64; 8];
    let mut cond = [0u64; 6];
    mutex[0] = 0x32aaaba7;
    cond[0] = 0x3cb0b1bb;
    let m = mutex.as_mut_ptr().cast();
    let cv = cond.as_mut_ptr().cast();
    unsafe {
        dm_guest_sleep_ns(-1);
        dm_guest_sleep_ns(0);
        assert_eq!(NANOSLEEPS.load(Relaxed), initial_calls);
        assert_eq!(pthread_mutex_lock(m), 0);
        dm_guest_cond_wait_ns(cv, m, 0);
        assert_eq!(pthread_mutex_unlock(m), 0);
        assert_eq!(pthread_cond_destroy(cv), 0);
        assert_eq!(pthread_mutex_destroy(m), 0);
    }

    for i in 0..256u64 {
        let mut regs = [0; 32];
        let before = slept();
        let small = if i & 1 == 1 { 99_999 - i } else { 1 + i };
        let calls = NANOSLEEPS.load(Relaxed);
        unsafe {
            dm_guest_sleep_ns(small as i64);
        }
        assert_eq!(NANOSLEEPS.load(Relaxed), calls + 1);
        assert_eq!(slept() - before, small);
        let large = 100_000 + (16_777_619 * i % 3_000_000_000);
        let before = slept();
        unsafe {
            dm_guest_sleep_ns(large as i64);
        }
        let delta = slept() - before;
        assert!(delta <= large && large - delta <= 20_000);

        // Progress with unrelated clock reads must not be mistaken for
        // polling a live tick in a callee-saved register.
        let before = slept();
        let reg = 19 + (i % 10) as usize;
        break_yield_run();
        regs[0] = (i % 3).wrapping_neg();
        for j in 0..6 {
            regs[reg] = 0x8000 + i * 7 + j;
            clock_read(None);
            dispatch(0x0b, &mut regs);
            assert_eq!(slept(), before);
        }
        break_yield_run();
        for j in 0..6 {
            regs[reg] = 0x100000 + i * 11 + j;
            clock_read(Some(regs[reg]));
            dispatch(0x0b, &mut regs);
            assert_eq!(slept() - before, j * 10_000);
        }
        // A pure clock loop backs off after 16 matches. A new site,
        // changed frame pointer or a long gap must restart the count.
        let before = slept();
        for j in 0..17 {
            regs[reg] = 0x200000 + i * 19 + j;
            clock_read(Some(regs[reg]));
            unsafe {
                dm_clock_poll(0x400 + i, regs.as_ptr());
            }
            assert_eq!(slept() - before, if j == 16 { 10_000 } else { 0 });
            NOW.fetch_add(i + 1, Relaxed);
        }
        let before = slept();
        regs[29] += 1;
        unsafe {
            dm_clock_poll(0x400 + i, regs.as_ptr());
        }
        NOW.fetch_add(10_001, Relaxed);
        unsafe {
            dm_clock_poll(0x400 + i, regs.as_ptr());
        }
        assert_eq!(slept(), before);

        // Exactly 2 ms at the maximum allowed 20 us gap. Even a poll
        // that triggered back-off must still return TimedOut.
        let word = i as u32 + 17;
        break_yield_run();
        for j in 0..=100 {
            regs[..4].copy_from_slice(&[&raw const word as u64, 2, word as u64, 0]);
            regs[30] = i + 8;
            dispatch(0x34, &mut regs);
            assert_eq!(regs[0], TIMEOUT);
            assert_eq!(slept() - before, if j == 100 { 250_000 } else { 0 });
            NOW.fetch_add(20_000, Relaxed);
        }
        let before = slept();
        regs[0] = &raw const word as u64;
        regs[30] += 1;
        dispatch(0x34, &mut regs);
        assert_eq!(regs[0], TIMEOUT);
        assert_eq!(slept(), before);
        break_yield_run();
        for j in 0..=100 {
            unsafe {
                dm_spin_wait(0, 4 * i);
            }
            assert_eq!(slept() - before, if j == 100 { 250_000 } else { 0 });
            NOW.fetch_add(20_000, Relaxed);
        }
        NOW.fetch_add(1, Relaxed);
        unsafe {
            dm_spin_wait(0, 4 * i);
        }
        assert_eq!(slept() - before, 250_000);
    }
    let (n, ns) = stats();
    assert_eq!(n - n0, 256 * 12);
    assert!(ns - ns0 >= 256 * 50_000);

    // Change the predicted frame period twice on the same loop.
    let mut predictions = 0;
    let mut end = now_ns() + 2_000_000_000;
    for i in 0..256 {
        let period = if (64..160).contains(&i) {
            33_366_666
        } else {
            16_683_333
        };
        NOW.store(end + 3_000_000, Relaxed);
        break_yield_run();
        let mut regs = [0; 32];
        regs[19] = 0x11112222;
        clock_read(None);
        dispatch(0x0b, &mut regs);
        let before = slept();
        clock_read(None);
        dispatch(0x0b, &mut regs);
        if slept() - before > 250_000 {
            predictions += 1;
        }
        end += period;
        if now_ns() < end {
            NOW.store(end, Relaxed);
            clock_read(None);
            dispatch(0x0b, &mut regs);
        }
        end = now_ns();
    }
    assert!(predictions >= 220);
    let (n, ns) = stats();
    println!(
        "yield {} {} {} {} {predictions}",
        n - n0,
        ns - ns0,
        NANOSLEEPS.load(Relaxed) - initial_calls,
        slept() - initial_time
    );
    NOW.store(0, Relaxed);
}

fn close(h: u32) {
    assert_eq!(call!(0x16, h, 0, 0, 0), 0);
}

fn poll(h: u32) -> u64 {
    call!(0x18, 0, &raw const h, 1, 0)
}

#[repr(C)]
#[derive(Default)]
struct Event {
    read: u32,
    write: u32,
    mode: i32,
}

// The guest ABI treats SystemEvent as opaque. Only these three callbacks
// interpret the fixture's storage, and the binding never outlives it.
unsafe extern "C" fn create_event(ev: Ptr, mode: i32, interprocess: i32) -> u32 {
    assert_ne!(interprocess, 0);
    let e = unsafe { &mut *ev.cast::<Event>() };
    e.read = unsafe { hle_new_event(&mut e.write) };
    e.mode = mode;
    0
}
unsafe extern "C" fn write_handle(ev: *const c_void) -> u32 {
    unsafe { (*ev.cast::<Event>()).write }
}
unsafe extern "C" fn destroy_event(ev: Ptr) {
    let e = unsafe { &*ev.cast::<Event>() };
    close(e.write);
    close(e.read);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: *const c_char) -> Ptr {
    let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap();
    if s.contains("CreateSystemEvent") {
        create_event as Ptr
    } else if s.contains("DestroySystemEvent") {
        destroy_event as Ptr
    } else if s.contains("GetWritableHandleOfSystemEvent") {
        write_handle as Ptr
    } else {
        panic!("unexpected event symbol {s}")
    }
}

fn test_events(i: u32) {
    let mut regs = [0; 32];
    dispatch(0x45, &mut regs);
    assert_eq!(regs[0], 0);
    let (write, h) = (regs[1] as u32, regs[2] as u32);
    let copy = unsafe { hle_dup_readable_handle(h) };
    assert!(copy != 0 && copy != h);
    assert_eq!(unsafe { hle_dup_readable_handle(write) }, 0);
    assert_eq!(unsafe { hle_signal_event_handle(h) }, 0);
    assert_eq!(call!(0x11, h, 0, 0, 0), BAD_HANDLE);
    assert_eq!(call!(0x17, write, 0, 0, 0), BAD_HANDLE);
    assert_eq!(call!(0x17, h, 0, 0, 0), BAD_STATE);
    assert_eq!(poll(write), BAD_HANDLE);
    assert_eq!(poll(CURRENT), BAD_HANDLE);

    let n = i % 64 + 1;
    let index = (i * 17 + 7) % n;
    let mut ids = [HANDLE.get(); 64];
    ids[index as usize] = copy;
    assert_eq!(call!(0x19, CURRENT, 0, 0, 0), 0);
    assert_eq!(poll(copy), TIMEOUT);
    assert_ne!(unsafe { hle_signal_event_handle(write) }, 0);
    let last = n as usize - 1;
    let original = ids[last];
    ids[last] = write;
    assert_eq!(call!(0x18, 0, ids.as_ptr(), n, 0), BAD_HANDLE);
    ids[last] = original;
    regs[1] = ids.as_ptr() as u64;
    regs[2] = n as u64;
    regs[3] = u64::MAX;
    dispatch(0x18, &mut regs);
    assert_eq!((regs[0], regs[1]), (0, index as u64));
    let clear = if i & 1 == 1 { write } else { h };
    assert_eq!(call!(0x12, clear, 0, 0, 0), 0);
    assert_eq!(call!(0x18, 0, ids.as_ptr(), n, -1_i64), CANCEL);
    assert_eq!(call!(0x18, 0, 0, 65 + i, 0), 0xee01);
    assert_eq!(call!(0x18, 0, 0, -1_i64, 0), 0xee01);
    assert_eq!(call!(0x18, 0, 0, 0, 0), TIMEOUT);
    close(h);
    assert_eq!(call!(0x11, write, 0, 0, 0), 0);
    assert_eq!(poll(copy), 0);
    close(copy);
    close(write);

    let mut event = Event::default();
    let ptr = (&raw mut event).cast();
    let mode = (i & 1) as i32;
    unsafe {
        hle_bind_system_event(ptr, mode);
        let old = hle_system_event_binding(ptr);
        hle_bind_system_event(ptr, 1 - mode);
        assert_ne!(old, 0);
        assert_eq!(event.mode, mode);
        assert_ne!(hle_signal_system_event_binding(old), 0);
        assert_eq!(poll(event.read), 0);
        hle_clear_system_event(ptr);
        assert_eq!(poll(event.read), TIMEOUT);
        assert_ne!(hle_signal_bound_system_event(ptr), 0);
        hle_destroy_system_event(ptr);
        assert_eq!(hle_system_event_binding(ptr), 0);
        assert_eq!(hle_signal_bound_system_event(ptr), 0);
        hle_signal_system_event(ptr);
        assert_eq!(event.mode, 0);
        assert_eq!(poll(event.read), 0);
        assert_ne!(hle_system_event_binding(ptr), old);
        assert_eq!(call!(0x17, event.read, 0, 0, 0), 0);
        assert_eq!(hle_signal_system_event_binding(old), 0);
        assert_eq!(poll(event.read), TIMEOUT);
        hle_destroy_system_event(ptr);
    }

    let ro = ReadOnly {
        bytes: &n,
        size: size_of::<u32>(),
    };
    let input = Transfer {
        address: &raw const n as usize,
        size: i as usize * 4096,
        owner_perm: i & 7,
    };
    let mut out = Transfer::default();
    // Close both handles while the read-only backing is still in scope.
    unsafe {
        let a = hle_new_readonly_shmem(&ro);
        let b = hle_new_transfer_memory(input);
        assert!(a != 0 && b != 0);
        assert_eq!(hle_get_readonly_shmem(a), &raw const ro);
        assert!(hle_get_readonly_shmem(b).is_null());
        assert_eq!(hle_get_transfer_memory(a, &mut out), 0);
        assert_ne!(hle_get_transfer_memory(b, &mut out), 0);
        assert_eq!(out, input);
        close(a);
        close(b);
        assert!(hle_get_readonly_shmem(a).is_null());
        assert_eq!(hle_get_transfer_memory(b, &mut out), 0);
    }
}

fn test_words(i: u32) {
    let before = i.wrapping_mul(0x9e3779b9);
    let mut word = 0x3141592600000000_u64 | before as u64;
    let addr = &raw mut word;
    assert_eq!(call!(0x34, addr, 3, word, 0), TIMEOUT);
    assert_eq!(call!(0x34, addr, 3, before, 0), BAD_STATE);
    assert_eq!(call!(0x34, addr, 2, word, 0), TIMEOUT);
    assert_eq!(call!(0x34, addr, 1, before.wrapping_add(1), 0), TIMEOUT);
    assert_eq!(word as u32, before.wrapping_sub(1));
    assert_eq!(call!(0x35, addr, 2, before, 0), BAD_STATE);
    assert_eq!(
        call!(0x35, addr, 1 + i % 2, before.wrapping_sub(1), i % 3),
        0
    );
    assert_eq!(word as u32, before);
    let mut lock = (0x3000 + i) | WAITERS;
    let mut key = 0u32;
    let me = HANDLE.get();
    assert_eq!(
        call!(0x1a, lock & !WAITERS, &raw mut lock, me, 0),
        BAD_HANDLE
    );
    assert_eq!(call!(0x1a, me, &raw mut lock, me, 0), 0);
    assert_eq!(call!(0x1c, &raw mut lock, &raw mut key, me, 0), TIMEOUT);
    assert_eq!((lock, key), (0, 1));
    assert_eq!(call!(0x1d, &raw mut key, 0, 0, 0), 0);
    assert_eq!(key, 0);

    let mask = 1u64 << (i % 3);
    let mut regs = [0; 32];
    regs[2] = CURRENT as u64;
    assert_eq!(call!(0x0f, CURRENT, -3_i64, mask, 0), 0);
    dispatch(0x0e, &mut regs);
    assert_eq!(&regs[..3], &[0, (i % 3) as u64, mask]);
    assert_eq!(call!(0x10, 0, 0, 0, 0), (i % 3) as u64);
    assert_eq!(call!(0x0f, CURRENT, -2_i64, mask, 0), 0);
    assert_eq!(call!(0x10, 0, 0, 0, 0), 0);
    assert_eq!(call!(0x32, CURRENT, 1, 0, 0), 0xf401);
    assert_eq!(call!(0x32, CURRENT, 2, 0, 0), 0xf001);
    assert_eq!(call!(0x33, 0, CURRENT, 0, 0), 0xf401);
}

#[derive(Default)]
struct Work {
    kind: u32,
    round: u32,
    ids: [u32; 2],
    lock: AtomicU32,
    key: AtomicU32,
    owner: AtomicU32,
    word: AtomicU64,
    ready: AtomicBool,
    done: AtomicBool,
}

static PROGRESS: AtomicU32 = AtomicU32::new(0);
static QUEUE_WORD: AtomicU64 = AtomicU64::new(0);

fn finish() -> ! {
    call!(0x0a, 0, 0, 0, 0);
    panic!("ExitThread returned")
}

// SAFETY: The creator keeps each Work in place until the guest exit signal
// or the final park. Registers remain on the pthread stack until SVC leave.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_enter(entry: u64, arg: u64, sp: u64) {
    let w = unsafe { &*(arg as *const Work) };
    let me = HANDLE.get();
    assert_eq!(entry, w.round as u64 + 1);
    assert_eq!(sp, 0x70000000);
    assert_eq!(me, unsafe { thr_cur_handle() });
    let mut frame: [u64; 100] = std::array::from_fn(|i| w.round as u64 * 1024 + i as u64);
    let tls = (0xcafe + w.round) as usize as *const c_void;
    assert_eq!(unsafe { pthread_setspecific(g_key18, tls) }, 0);

    match w.kind {
        8 => {
            w.ready.store(true, SeqCst);
            while unsafe { dm_teardown_is_parking() } == 0 {
                unsafe {
                    sched_yield();
                }
            }
            unsafe {
                dm_teardown_check_current_thread();
            }
            panic!("parking returned");
        }
        5 => {
            GUEST.with(|g| g.store(true, SeqCst));
            w.ready.store(true, SeqCst);
            while !w.done.load(SeqCst) {
                PROGRESS.fetch_add(1, SeqCst);
            }
            GUEST.with(|g| g.store(false, SeqCst));
            finish();
        }
        6 => {
            unsafe {
                dm_thread_service_request();
            }
            w.done.store(true, SeqCst);
            finish();
        }
        _ => {}
    }

    unsafe {
        thr_svc_enter(frame.as_mut_ptr(), 0x45678 + w.round as u64);
    }
    w.ready.store(true, SeqCst);
    match w.kind {
        0 | 1 => {
            let mut sync = [0; 32];
            sync[1] = w.ids.as_ptr() as u64;
            sync[2] = 2;
            sync[3] = u64::MAX;
            dispatch(0x18, &mut sync);
            let expected = if w.kind == 0 { [0, 1] } else { [CANCEL, 0] };
            assert_eq!(&sync[..2], &expected);
        }
        2 | 4 => {
            if w.kind == 2 {
                w.lock.store(me, SeqCst);
                assert_eq!(call!(0x1c, w.lock.as_ptr(), w.key.as_ptr(), me, -1_i64), 0);
            } else {
                assert_eq!(call!(0x1a, w.owner.load(SeqCst), w.lock.as_ptr(), me, 0), 0);
            }
            assert_eq!(w.lock.load(SeqCst), me);
            assert_eq!(call!(0x1b, w.lock.as_ptr(), 0, 0, 0), 0);
        }
        3 | 7 => {
            let word = if w.kind == 3 { &w.word } else { &QUEUE_WORD };
            assert_eq!(call!(0x34, word.as_ptr(), 3, word.load(SeqCst), -1_i64), 0);
        }
        _ => panic!("unexpected worker mode"),
    }
    unsafe {
        thr_svc_leave();
    }
    w.done.store(true, SeqCst);
    finish()
}

fn spawn(w: &Work) -> u32 {
    let mut regs = [0; 32];
    regs[1] = w.round as u64 + 1;
    regs[2] = std::ptr::from_ref(w) as u64;
    regs[3] = 0x7000000f;
    regs[4] = (32 - w.round % 16) as u64;
    regs[5] = u64::from(w.kind == 5);
    dispatch(0x08, &mut regs);
    assert_eq!(regs[0], 0);
    regs[1] as u32
}

fn suspended_context(i: u32, h: u32) {
    assert_eq!(call!(0x32, h, 1, 0, 0), 0);
    assert_eq!(call!(0x32, h, 1, 0, 0), BAD_STATE);
    let mut ctx = Context::default();
    assert_eq!(call!(0x33, &raw mut ctx, h, 0, 0), 0);
    assert_eq!(ctx.pc, (0x45678 + i) as u64);
    assert_eq!(ctx.r[18], (0xcafe + i) as u64);
    let base = i as u64 * 1024;
    assert_eq!(ctx.sp, base + 99);
    assert_eq!(ctx.fp, base + 29);
    assert_eq!(ctx.lr, base + 30);
    assert_eq!(ctx.fpcr, base as u32 + 98);
    assert_eq!(ctx.fpsr, base as u32 + 97);
    assert_eq!(ctx.state, base as u32 + 96);
    assert_eq!(ctx.v[31] as u64, base + 94);
    assert_eq!((ctx.tpidr, ctx.pad), (0, 0));
    assert_eq!(call!(0x32, h, 0, 0, 0), 0);
    assert_eq!(call!(0x33, &raw mut ctx, h, 0, 0), BAD_STATE);
}

fn test_worker(i: u32) {
    let me = HANDLE.get();
    let mut write = 0;
    let w = Work {
        kind: i % 7,
        round: i,
        ids: [me, unsafe { hle_new_event(&mut write) }],
        owner: AtomicU32::new(me),
        lock: AtomicU32::new(WAITERS | me),
        word: AtomicU64::new(0x1234567800000000 + i as u64),
        ..Work::default()
    };
    let h = spawn(&w);
    assert_eq!(call!(0x32, h, 1, 0, 0), BAD_STATE);
    let priority = 16 + i % 24;
    assert_eq!(call!(0x0d, h, priority, 0, 0), 0);
    let mut regs = [0; 32];
    regs[1] = h as u64;
    dispatch(0x0c, &mut regs);
    assert_eq!(&regs[..2], &[0, priority as u64]);
    regs[1] = h as u64;
    dispatch(0x25, &mut regs);
    assert_eq!(regs[0], 0);
    assert!(regs[1] > 0x51);
    assert_eq!(call!(0x09, h, 0, 0, 0), 0);
    if w.kind < 5 {
        assert!(w.ready.load(SeqCst) && !w.done.load(SeqCst));
        suspended_context(i, h);
        match w.kind {
            0 => {
                let old = w.ids[1];
                close(old);
                let fresh = unsafe { hle_new_event(null_mut()) };
                assert_eq!(fresh, old);
                assert_eq!(poll(fresh), TIMEOUT);
                assert_eq!(call!(0x11, write, 0, 0, 0), 0);
                assert_eq!(poll(fresh), TIMEOUT);
            }
            1 => assert_eq!(call!(0x19, h, 0, 0, 0), 0),
            2 => {
                assert_eq!(w.lock.load(SeqCst), 0);
                assert_eq!(w.key.load(SeqCst), 1);
                w.lock.store(me, SeqCst);
                assert_eq!(call!(0x1d, w.key.as_ptr(), 1, 0, 0), 0);
                assert_eq!(w.key.load(SeqCst), 0);
                assert_eq!(w.lock.load(SeqCst), me | WAITERS);
                assert_eq!(call!(0x1b, w.lock.as_ptr(), 0, 0, 0), 0);
            }
            3 => {
                let value = w.word.load(SeqCst) as u32;
                assert_eq!(call!(0x35, w.word.as_ptr(), 2, value, 0), 0);
                assert_eq!(w.word.load(SeqCst) as u32, value.wrapping_sub(2));
            }
            _ => assert_eq!(call!(0x1b, w.lock.as_ptr(), 0, 0, 0), 0),
        }
        assert!(w.done.load(SeqCst));
    } else if w.kind == 5 {
        while !w.ready.load(SeqCst) {
            unsafe {
                sched_yield();
            }
        }
        for _ in 0..8 {
            assert_eq!(call!(0x32, h, 1, 0, 0), 0);
            let start = PROGRESS.load(SeqCst);
            let mut ctx = Context::default();
            assert_eq!(call!(0x33, &raw mut ctx, h, 0, 0), 0);
            assert!(ctx.pc != 0 && ctx.sp != 0);
            assert_eq!(ctx.r[18], (0xcafe + i) as u64);
            assert_eq!(start, PROGRESS.load(SeqCst));
            assert_eq!(call!(0x32, h, 0, 0, 0), 0);
        }
        w.done.store(true, SeqCst);
    }
    assert_eq!(call!(0x18, 0, &raw const h, 1, 1_000_000_000), 0);
    assert!(w.done.load(SeqCst));
    assert_eq!(call!(0x32, h, 1, 0, 0), BAD_STATE);
    close(write);
    close(w.ids[1]);
    close(h);
}

// StartThread returns on the pinned core once the higher-priority peer
// blocks, giving us a deterministic waiter order without timer sleeps.
fn test_queue(round: u32) {
    let n = if round.is_multiple_of(16) { 12 } else { 3 };
    let workers: [Work; 12] = std::array::from_fn(|i| Work {
        round: round + i as u32,
        kind: 7,
        ..Work::default()
    });
    let mut handles = [0u32; 12];
    let mut priority = [0u32; 12];
    let initial = 0x11000000 + round as u64;
    QUEUE_WORD.store(initial, SeqCst);
    for (i, w) in workers[..n].iter().enumerate() {
        priority[i] = 20 + ((round >> (i % 6)) & 3);
        handles[i] = spawn(w);
        assert_eq!(call!(0x0d, handles[i], priority[i], 0, 0), 0);
        assert_eq!(call!(0x09, handles[i], 0, 0, 0), 0);
        assert!(w.ready.load(SeqCst) && !w.done.load(SeqCst));
    }
    if n > 8 {
        // Both the deferred wake queue and the immediate overflow path.
        assert_eq!(call!(0x35, QUEUE_WORD.as_ptr(), 2, initial, 0), 0);
        assert_eq!(QUEUE_WORD.load(SeqCst), initial - 2);
    } else {
        for j in 0..n {
            let first = (0..n).min_by_key(|&k| priority[k]).unwrap();
            let before = QUEUE_WORD.load(SeqCst);
            assert_eq!(call!(0x35, QUEUE_WORD.as_ptr(), 2, before, 1), 0);
            assert_eq!(QUEUE_WORD.load(SeqCst), before - u64::from(j + 1 == n));
            assert!(workers[first].done.load(SeqCst));
            priority[first] = u32::MAX;
            for k in 0..n {
                assert_eq!(workers[k].done.load(SeqCst), priority[k] == u32::MAX);
            }
        }
    }
    for i in 0..n {
        assert!(workers[i].done.load(SeqCst));
        assert_eq!(poll(handles[i]), 0);
        close(handles[i]);
    }
}

// These callbacks can terminate through the scheduler's pthread_exit, so
// they run on actual Darwin pthreads rather than std::thread trampolines.
fn start(entry: Entry, arg: Ptr) -> Ptr {
    let mut thread = null_mut();
    assert_eq!(
        unsafe { pthread_create(&mut thread, null(), entry, arg) },
        0
    );
    thread
}
fn join(thread: Ptr) {
    assert_eq!(unsafe { pthread_join(thread, null_mut()) }, 0);
}
fn delay(micros: u32) {
    unsafe {
        usleep(micros);
    }
}

unsafe extern "C" fn host_test(_: Ptr) -> Ptr {
    unsafe {
        assert_eq!(dm_teardown_is_guest_thread(), 0);
        dm_thread_register_host(46);
        assert_eq!(HANDLE.get(), thr_cur_handle());
        assert_eq!(thr_limit_used(), 1);
        for entering in [1, 1, 0, 0] {
            dm_thread_native_wait(entering);
        }
        dm_thread_exit_host();
    }
    panic!("host exit returned")
}

unsafe extern "C" fn park_test(_: Ptr) -> Ptr {
    unsafe {
        assert_eq!(dm_teardown_is_guest_thread(), 0);
        dm_threads_park_all();
    }
    null_mut()
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static PARKED: OnceLock<Work> = OnceLock::new();

unsafe extern "C" fn main_test(_: Ptr) -> Ptr {
    assert_eq!(unsafe { svc_thread_main_init() }, 0x1001);
    assert_eq!(HANDLE.get(), 0x1001);
    let qos = unsafe { dm_qos_map_on() };
    assert_eq!(
        qos,
        std::env::var("DM_QOS_MAP").unwrap().parse::<i32>().unwrap()
    );
    diagnostics();
    yield_tests();
    for i in 0..256u32 {
        test_events(i);
        test_words(i);
        test_worker(i);
        test_queue(i);
        if i.is_multiple_of(8) {
            let unstarted = Work::default();
            close(spawn(&unstarted));
            while unsafe { thr_limit_used() } > 1 {
                delay(100);
            }
        }
    }
    let mut count = 1;
    unsafe {
        dm_thread_service_connect();
        assert_eq!(dm_guest_work_qos(&mut count), 0);
    }
    assert_eq!(count, 0);
    join(start(host_test, null_mut()));
    check_counts(1);
    println!(
        "threads 256, diagnostic capacities 256, events 256, words 256, priority queues 256, QoS map {qos}"
    );
    // Keep the final event backing alive while both guest pthreads park.
    let parked = PARKED.get_or_init(|| {
        let mut write = 0;
        Work {
            ids: [HANDLE.get(), unsafe { hle_new_event(&mut write) }],
            ..Work::default()
        }
    });
    assert_eq!(call!(0x09, spawn(parked), 0, 0, 0), 0);
    assert!(parked.ready.load(SeqCst));
    RUNNING.store(true, Release);
    call!(0x18, 0, 0, 0, -1_i64);
    panic!("parked guest returned")
}

// Interrupt StartThread while the lower-priority caller waits for its
// same-core peer. Both need the scheduler lock to exit cleanly.
unsafe extern "C" fn blocked_starter(arg: Ptr) -> Ptr {
    let w = unsafe { &*arg.cast::<Work>() };
    assert_eq!(unsafe { svc_thread_main_init() }, 0x1001);
    assert_eq!(call!(0x09, spawn(w), 0, 0, 0), 0);
    assert_ne!(unsafe { dm_teardown_is_parking() }, 0);
    unsafe {
        dm_teardown_check_current_thread();
    }
    panic!("parked starter returned")
}

unsafe extern "C" fn lock_owner(arg: Ptr) -> Ptr {
    let w = unsafe { &*arg.cast::<Work>() };
    let owner = unsafe { svc_thread_main_init() };
    w.owner.store(owner, SeqCst);
    assert_eq!(call!(0x0d, owner, 60 + w.round % 4, 0, 0), 0);
    w.lock.store(WAITERS | owner, SeqCst);
    // The higher-priority worker blocks in ArbitrateLock before we return.
    assert_eq!(call!(0x09, spawn(w), 0, 0, 0), 0);
    w.done.store(true, SeqCst);
    call!(0x18, 0, 0, 0, -1_i64);
    panic!("parked lock owner returned")
}

fn check_shutdown() {
    check_counts(0);
    assert_eq!(unsafe { dm_teardown_is_parking() }, 0);
}

fn interrupted_handoffs() {
    for i in 0..256u32 {
        let w = Work {
            round: i,
            kind: 8,
            ..Work::default()
        };
        let thread = start(blocked_starter, (&raw const w).cast_mut().cast());
        while !w.ready.load(SeqCst) {
            delay(50);
        }
        if !i.is_multiple_of(4) {
            delay((i * 317) % 600);
        }
        unsafe {
            dm_threads_park_all();
        }
        join(thread);
        check_shutdown();
        unsafe {
            dm_thread_sig_teardown();
        }
    }
    println!("256 shutdowns during handoff");
}

fn interrupted_overrides() {
    for i in 0..256u32 {
        let w = Work {
            round: i,
            kind: 4,
            ..Work::default()
        };
        let thread = start(lock_owner, (&raw const w).cast_mut().cast());
        while !w.done.load(SeqCst) {
            delay(50);
        }
        assert_eq!(LOANS_STARTED.load(SeqCst), i + 1);
        assert_eq!(LOANS_ENDED.load(SeqCst), i);
        unsafe {
            dm_threads_park_all();
        }
        join(thread);
        assert_eq!(LOANS_STARTED.load(SeqCst), LOANS_ENDED.load(SeqCst));
        unsafe {
            dm_thread_sig_teardown();
        }
    }
    println!("256 shutdowns during QoS override");
}

fn main() {
    // Retain the original per-process watchdog for all three entry modes.
    unsafe {
        alarm(30);
        assert_eq!(pthread_key_create(&raw mut g_key18, None), 0);
    }
    let mode = std::env::args().nth(1);
    match mode.as_deref() {
        Some("override") => interrupted_overrides(),
        Some("handoff") => interrupted_handoffs(),
        Some(name) => panic!("unexpected mode {name}"),
        None => {
            let worker = start(main_test, null_mut());
            while !RUNNING.load(Acquire) {
                delay(500);
            }
            join(start(park_test, null_mut()));
            join(worker);
            check_shutdown();
            unsafe {
                dm_thread_sig_teardown();
            }
        }
    }
    assert_eq!(unsafe { pthread_key_delete(g_key18) }, 0);
    if mode.is_none() {
        println!("thread teardown clean");
    }
}
