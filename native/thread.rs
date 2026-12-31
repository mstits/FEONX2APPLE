// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Horizon thread and wait services for Apple silicon, derived from
//! dm/host/hle_thread.c and hle_thread_teardown.inc.
//!
//! One Darwin mutex serializes handle lifetime, wait queues, pause requests
//! and priority handoffs. Pointers remain stable from allocation through exit,
//! close and the last retained reference. Never keep a Rust borrow of the
//! thread across a pthread wait, a signal callback or a guest call.
use crate::profile::Game;
use core::{
    arch::asm,
    ffi::{c_char, c_void},
    ptr::{self, null, null_mut},
    sync::atomic::{
        AtomicI32, AtomicPtr, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};
type Ptr = *mut c_void;
type Text = *const c_char;
type T = *mut Thread;
type Cond = [u64; 6];
const R_TIMEOUT: i64 = 0xea01;
const R_CANCELLED: i64 = 0xec01;
const R_OUT_OF_RANGE: i64 = 0xee01;
const R_BAD_ENUM: i64 = 0xf001;
const R_BUSY: i64 = 0xf401;
const R_BAD_HANDLE: i64 = 0xe401;
const R_BAD_STATE: i64 = 0xfa01;
const WAITERS_BIT: u32 = 0x40000000;
const H_CUR_THREAD: u32 = 0xffff8000;
const O_FREE: i32 = 0;
const O_THREAD: i32 = 1;
const O_EVENT_R: i32 = 2;
const O_EVENT_W: i32 = 3;
const O_READONLY_SHMEM: i32 = 4;
const O_TRANSFER_MEMORY: i32 = 5;
const MAX_H: usize = 4096;
const MAX_SYNC_OBJECTS: usize = 64;
const ETIMEDOUT: i32 = 60;
const SIGUSR2: i32 = 31;
#[derive(Copy, Clone)]
struct Slot {
    kind: i32,
    obj: Ptr,
}
const EMPTY: Slot = Slot {
    kind: O_FREE,
    obj: null_mut(),
};
#[derive(Copy, Clone)]
struct Hand {
    by: T,
    epoch: u64,
}
#[derive(Copy, Clone)]
struct Lspin {
    owner: u32,
    lost: u8,
    skip: u8,
    epoch: u64,
}
#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: usize,
    base: u64,
}
#[repr(C)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}
#[repr(C)]
struct Sigaction {
    handler: usize,
    mask: u32,
    flags: i32,
}
#[repr(C)]
struct Context {
    r: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    pstate: u32,
    pad: u32,
    v: [u128; 32],
    fpcr: u32,
    fpsr: u32,
    tpidr: u64,
}
const _: () = assert!(size_of::<Context>() == 0x320);
struct Thread {
    handle: u32,
    id: u64,
    entry: u64,
    arg: u64,
    stack_top: u64,
    prio: i32,
    core: AtomicI32,
    mask: AtomicU64,
    init_fpcr: u32,
    init_fpsr: u32,
    born_ns: u64,
    exit_ns: u64,
    born_tick: u32,
    exit_tick: u32,
    started: i32,
    entered: i32,
    exited: i32,
    cancel: i32,
    pt: Ptr,
    cv: Cond,
    wkind: i32,
    woke: i32,
    waddr: u64,
    wkey: u64,
    wtag: u32,
    wres: i64,
    sleeping: AtomicI32,
    yield_pending: i32,
    hand_dirty: i32,
    hand_epoch: AtomicU64,
    start_by: T,
    start_epoch: u64,
    hcv: Cond,
    hwait: i32,
    hand: [Hand; 4],
    // SleepThread can skip G when no handoff needs releasing. Entries
    // themselves are read and changed only under G.
    nhand: AtomicUsize,
    host_work: *mut AtomicI32,
    native_wait: i32,
    host_owned: AtomicI32,
    wseq: u64,
    wb_next: T,
    wb_prev: T,
    whead: *mut T,
    all: T,
    last_svc: AtomicI32,
    last_lr: AtomicU64,
    closed: i32,
    refs: i32,
    nsvc: AtomicU64,
    lspin: [[Lspin; 2]; 8],
    lspin_next: [u8; 8],
    nlspin: AtomicU64,
    nlspin_lost: AtomicU64,
    nlspin_seen: u64,
    nlspin_lost_seen: u64,
    nyield: AtomicU64,
    nyield_seen: u64,
    nbackoff: AtomicU64,
    nbackoff_seen: u64,
    nclkyield: AtomicU64,
    nclkyield_seen: u64,
    nspin: AtomicU64,
    nspin_seen: u64,
    spin_site: AtomicU64,
    spin_mod: AtomicPtr<c_char>,
    srun_svc: u64,
    srun_t0: u64,
    spin_ret: u64,
    clk_site: u64,
    clk_svc: u64,
    clk_sig: u64,
    clk_t0: u64,
    clk_ret: u64,
    clk_run: u32,
    cpu_seen_us: u64,
    yrun_svc: u64,
    yrun_yield: u64,
    yrun_t0: u64,
    yrun_sigs: [u64; 4],
    yrun_tsigs: [u64; 4],
    poll_ret: u64,
    yrun_nsig: u8,
    yrun_ntsig: u8,
    yrun_clk: u64,
    cw_sig: u64,
    cw_run: u64,
    cw_last: u64,
    cw_end: u64,
    cw_per: u64,
    cw_per2: u64,
    cw_wake: u64,
    ncwpred: AtomicU64,
    ncwpred_seen: u64,
    cw_ok: i32,
    cw_pred: i32,
    cw_after: i32,
    cw_trip: i32,
    mport: u32,
    qos_pending: AtomicI32,
    qos: u32,
    qos_override: Ptr,
    pause_req: AtomicI32,
    paused: i32,
    act_busy: i32,
    act_waiters: i32,
    svc_regs: AtomicPtr<u64>,
    svc_pc: u64,
    svc_x18: u64,
    svc_state: AtomicI32,
    wobjs: [Slot; MAX_SYNC_OBJECTS],
    wn: usize,
    widx: i32,
    ctx_ok: i32,
    ctx: Context,
    pcv: Cond,
    sig_pend: AtomicI32,
}
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut KEYTHR: usize = 0;
static mut ALL: T = null_mut();
static mut HANDLES: [Slot; MAX_H] = [EMPTY; MAX_H];
static mut NEXT_ID: u64 = 0x51;
static mut CORE_PREEMPT: i32 = 0;
static mut QOS_MAP: i32 = 0;
static mut QOS_E1: i32 = 44;
static mut QOS_E2: i32 = 59;
static PREEMPT_N: AtomicU64 = AtomicU64::new(0);
static PREEMPT_NS: AtomicU64 = AtomicU64::new(0);
static HAND_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static THR_EPOCH: AtomicU64 = AtomicU64::new(1);
static TEARDOWN_PARK: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
static mut dm_thread_tick_fn: Option<unsafe extern "C" fn() -> u32> = None;
unsafe extern "C" {
    static mut g_flag: [i32; 6];
    static mut g_guest32_base: *mut u8;
    static mut g_is_arm32: i32;
    static mut g_key18: usize;
    fn dm_game_cur() -> *const Game;
    fn dm_log(fmt: Text, ...);
    fn now_ns() -> u64;
    fn module_of(p: *const c_void) -> Ptr;
    fn guest_sym(name: Text) -> Ptr;
    fn guest_thread_init();
    fn guest_thread_set_handle(handle: u32);
    fn guest_gate_stack(own_stack: i32);
    fn guest_gate_top_self() -> u64;
    fn arm32_call(f: u32, a: u32, b: u32, c: u32, d: u32) -> u32;
    fn arm32_thread_init(top: u32);
    fn crash_thread_init();
    fn dm_thread_enter(entry: u64, arg: u64, sp: u64);
    fn dm_guest_clock_wake_teardown();
    fn dm_oe_wake_teardown();
    fn dm_gfx_wake_teardown();
    fn dm_net_wake_teardown();
    fn dm_web_wake_teardown();
    fn dm_gl_thread_teardown_unlock();
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn sscanf(text: Text, fmt: Text, ...) -> i32;
    fn snprintf(out: *mut c_char, len: usize, fmt: Text, ...) -> i32;
    fn strerror(code: i32) -> *mut c_char;
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn malloc(size: usize) -> Ptr;
    fn free(p: Ptr);
    fn pthread_getspecific(key: usize) -> Ptr;
    fn pthread_setspecific(key: usize, p: *const c_void) -> i32;
    fn pthread_key_create(key: *mut usize, dtor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_self() -> Ptr;
    fn pthread_create(
        thread: *mut Ptr,
        attr: *const c_void,
        entry: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_attr_init(attr: Ptr) -> i32;
    fn pthread_attr_setstacksize(attr: Ptr, size: usize) -> i32;
    fn pthread_attr_setdetachstate(attr: Ptr, state: i32) -> i32;
    fn pthread_attr_destroy(attr: Ptr) -> i32;
    fn pthread_exit(value: Ptr) -> !;
    fn pthread_setname_np(name: Text) -> i32;
    fn pthread_mach_thread_np(thread: Ptr) -> u32;
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_trylock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
    fn pthread_cond_init(cv: Ptr, attr: *const c_void) -> i32;
    fn pthread_cond_destroy(cv: Ptr) -> i32;
    fn pthread_cond_wait(cv: Ptr, m: Ptr) -> i32;
    fn pthread_cond_timedwait(cv: Ptr, m: Ptr, deadline: *const Timespec) -> i32;
    fn pthread_cond_signal(cv: Ptr) -> i32;
    fn pthread_cond_broadcast(cv: Ptr) -> i32;
    fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    fn pthread_get_qos_class_np(thread: Ptr, class: *mut u32, relative: *mut i32) -> i32;
    fn pthread_override_qos_class_start_np(thread: Ptr, class: u32, relative: i32) -> Ptr;
    fn pthread_override_qos_class_end_np(handle: Ptr) -> i32;
    fn pthread_kill(thread: Ptr, sig: i32) -> i32;
    fn sigaction(signal: i32, action: *const Sigaction, previous: *mut Sigaction) -> i32;
    fn thread_suspend(thread: u32) -> i32;
    fn thread_resume(thread: u32) -> i32;
    fn thread_info(thread: u32, flavor: i32, info: Ptr, count: *mut u32) -> i32;
    fn thread_get_state(thread: u32, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
    fn sched_yield() -> i32;
    fn clock_gettime(clock: u32, ts: *mut Timespec) -> i32;
    fn usleep(microseconds: u32) -> i32;
    fn nanosleep(duration: *const [i64; 2], left: *mut [i64; 2]) -> i32;
}
// Darwin arm64 TLV descriptor, shared with os_host and graphics.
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
#[path = "thread_yield.rs"]
mod backoff;
#[path = "thread_diag.rs"]
mod diag;

macro_rules! fatal {
    ($msg:expr $(,$arg:expr)*) => {{
        dm_log($msg.as_ptr() $(,$arg)*);
        std::process::abort()
    }};
}
unsafe fn current() -> T {
    unsafe {
        if KEYTHR == 0 {
            null_mut()
        } else {
            pthread_getspecific(KEYTHR).cast()
        }
    }
}
unsafe fn require(t: T) -> T {
    if t.is_null() {
        unsafe { fatal!(c"[dm] FATAL thread SVC called from a non-guest thread") }
    }
    t
}

// Darwin PTHREAD_MUTEX_INITIALIZER. The pending list belongs to the current
// hold of G. Detach it before unlocking so the resumed peer needn't block
// behind its own signaller. sig_pend pins the target through the last signal.
static mut G: [u64; 8] = [0x32aaaba7, 0, 0, 0, 0, 0, 0, 0];
static mut PENDING: [T; 8] = [null_mut(); 8];
static mut NPENDING: usize = 0;
static mut HAND_CV: Cond = [0x3cb0b1bb, 0, 0, 0, 0, 0];
static mut HAND_WAITERS: i32 = 0;
unsafe fn g_lock() {
    unsafe {
        if pthread_mutex_lock((&raw mut G).cast()) != 0 {
            std::process::abort()
        }
    }
}
unsafe fn g_unlock() {
    unsafe {
        let count = NPENDING;
        if count == 0 {
            pthread_mutex_unlock((&raw mut G).cast());
            return;
        }
        let pending = PENDING;
        NPENDING = 0;
        pthread_mutex_unlock((&raw mut G).cast());
        for &t in &pending[..count] {
            pthread_cond_signal((&raw mut (*t).cv).cast());
            (*t).sig_pend.fetch_sub(1, Release);
        }
    }
}
unsafe fn g_wait(cv: *mut Cond, dl: *const Timespec) -> i32 {
    unsafe {
        if NPENDING != 0 {
            g_unlock();
            g_lock();
            return 0;
        }
        if dl.is_null() {
            pthread_cond_wait(cv.cast(), (&raw mut G).cast())
        } else {
            pthread_cond_timedwait(cv.cast(), (&raw mut G).cast(), dl)
        }
    }
}
unsafe fn locked<R>(work: impl FnOnce() -> R) -> R {
    unsafe {
        g_lock();
        let result = work();
        g_unlock();
        result
    }
}
unsafe fn deadline(ns: i64) -> Timespec {
    unsafe {
        let mut ts = Timespec {
            seconds: 0,
            nanos: 0,
        };
        clock_gettime(0, &mut ts);
        ts.seconds += ns / 1_000_000_000;
        ts.nanos += ns % 1_000_000_000;
        if ts.nanos >= 1_000_000_000 {
            ts.seconds += 1;
            ts.nanos -= 1_000_000_000;
        }
        ts
    }
}
unsafe fn wake_queue(t: T) {
    unsafe {
        if NPENDING < 8 {
            (*t).sig_pend.fetch_add(1, Relaxed);
            PENDING[NPENDING] = t;
            NPENDING += 1;
        } else {
            pthread_cond_signal((&raw mut (*t).cv).cast());
        }
    }
}
fn bump_epoch() {
    THR_EPOCH.store(THR_EPOCH.load(Relaxed).wrapping_add(1), Release);
}
unsafe fn try_new(kind: i32, obj: Ptr) -> u32 {
    unsafe {
        let handles = (&raw mut HANDLES).cast::<Slot>();
        for i in 1..MAX_H {
            let s = handles.add(i);
            if (*s).kind == O_FREE {
                s.write(Slot { kind, obj });
                if kind == O_THREAD {
                    bump_epoch();
                }
                return 0x1000 + i as u32;
            }
        }
        0
    }
}
unsafe fn new_handle(kind: i32, obj: Ptr) -> u32 {
    unsafe {
        let h = try_new(kind, obj);
        if h == 0 {
            fatal!(c"[dm] FATAL handle table full")
        }
        h
    }
}
unsafe fn slot(h: u32) -> Slot {
    unsafe {
        let i = h.wrapping_sub(0x1000) as usize;
        if i < MAX_H { HANDLES[i] } else { EMPTY }
    }
}
unsafe fn thread_by_handle(h: u32) -> T {
    unsafe {
        if h == H_CUR_THREAD {
            return current();
        }
        let s = slot(h);
        if s.kind == O_THREAD {
            s.obj.cast()
        } else {
            null_mut()
        }
    }
}
unsafe fn lookup(h: u32) -> T {
    unsafe {
        let t = thread_by_handle(h);
        if t.is_null() {
            dm_log(c"[dm] invalid handle %#x (wanted type 1)".as_ptr(), h);
        }
        t
    }
}

// Each handoff tracks the threads made runnable by one SVC, including
// transitive wakes. The caller may run on another core if its mask allows.
unsafe fn hand_signal(t: T) {
    unsafe {
        for i in 0..(*t).nhand.load(Relaxed) {
            let Hand { by, epoch } = (*t).hand[i];
            if (*by).hwait != 0 && (*by).hand_epoch.load(Acquire) == epoch {
                pthread_cond_signal((&raw mut (*by).hcv).cast());
            }
        }
        if HAND_WAITERS > 0 {
            pthread_cond_broadcast((&raw mut HAND_CV).cast());
        }
    }
}
unsafe fn hand_leave(t: T) {
    unsafe {
        hand_signal(t);
        (*t).nhand.store(0, Relaxed);
        (*t).start_by = null_mut();
    }
}
unsafe fn note_runnable(t: T) {
    unsafe {
        let me = current();
        if me.is_null() || me == t || (*t).host_owned.load(Relaxed) != 0 {
            (*t).nhand.store(0, Relaxed);
            return;
        }
        (*t).hand[0] = Hand {
            by: me,
            epoch: (*me).hand_epoch.load(Relaxed),
        };
        let mut count = 1;
        (*me).hand_dirty = 1;
        for i in 0..(*me).nhand.load(Relaxed) {
            let h = (*me).hand[i];
            if h.by != t && (*h.by).hand_epoch.load(Acquire) == h.epoch {
                (*t).hand[count] = h;
                count += 1;
                if count == 4 {
                    break;
                }
            }
        }
        (*t).nhand.store(count, Relaxed);
        let bit = 1u64.wrapping_shl((*me).core.load(Relaxed) as u32);
        if (*t).prio < (*me).prio
            && (*t).mask.load(Relaxed) == bit
            && (*me).mask.load(Relaxed) & !bit == 0
        {
            (*me).yield_pending = 1;
        }
    }
}
unsafe fn busy_peer(me: T, bit: u64, all: bool) -> bool {
    unsafe {
        let mut t = ALL;
        while !t.is_null() {
            if t != me
                && (*t).started != 0
                && (*t).exited == 0
                && (*t).host_owned.load(Relaxed) == 0
                && (*t).mask.load(Relaxed) == bit
                && (*t).prio < (*me).prio
                && (*t).wkind == 0
                && (*t).sleeping.load(SeqCst) == 0
                && (*t).native_wait == 0
                && (*t).pause_req.load(SeqCst) == 0
                && ((*t).host_work.is_null() || (*(*t).host_work).load(SeqCst) == 0)
            {
                if all {
                    return true;
                }
                let epoch = (*me).hand_epoch.load(Acquire);
                for i in 0..(*t).nhand.load(Relaxed) {
                    let h = (*t).hand[i];
                    if h.by == me && h.epoch == epoch {
                        return true;
                    }
                }
            }
            t = (*t).all;
        }
        false
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_yield_to_core_peers(all: i32) -> i32 {
    unsafe {
        let me = current();
        if me.is_null() {
            return 0;
        }
        let bit = 1u64.wrapping_shl((*me).core.load(Relaxed) as u32);
        if (*me).mask.load(Relaxed) & !bit != 0 {
            return 0;
        }
        locked(|| {
            let mut waited = 0;
            // Parking must release G even if it interrupts a timed recheck.
            while !parking() && busy_peer(me, bit, all != 0) {
                waited = 1;
                let dl = deadline(50_000);
                let rc = if all != 0 {
                    HAND_WAITERS += 1;
                    let rc = g_wait(&raw mut HAND_CV, &dl);
                    HAND_WAITERS -= 1;
                    rc
                } else {
                    (*me).hwait = 1;
                    let rc = g_wait(&raw mut (*me).hcv, &dl);
                    (*me).hwait = 0;
                    rc
                };
                if rc == ETIMEDOUT {
                    HAND_TIMEOUTS.fetch_add(1, Relaxed);
                }
            }
            waited
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_mark_host() {
    unsafe {
        let t = current();
        if !t.is_null() {
            (*t).host_owned.store(1, Relaxed);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_native_wait(entering: i32) {
    unsafe {
        let t = current();
        if t.is_null() {
            return;
        }
        locked(|| {
            if entering != 0 {
                (*t).native_wait += 1;
                hand_leave(t);
            } else if (*t).native_wait == 0 {
                fatal!(c"[dm] FATAL unbalanced native HLE wait")
            } else {
                (*t).native_wait -= 1;
            }
        });
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_host_lock(m: Ptr) {
    unsafe {
        if pthread_mutex_trylock(m) != 0 {
            dm_thread_native_wait(1);
            pthread_mutex_lock(m);
            dm_thread_native_wait(0);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_service_connect() {
    unsafe {
        let start = now_ns();
        loop {
            if parking() {
                return;
            }
            let waiting = locked(|| {
                let mut t = ALL;
                while !t.is_null() {
                    if (*t).started != 0
                        && (*t).entered == 0
                        && (*t).exited == 0
                        && (*t).host_owned.load(Relaxed) == 0
                    {
                        return true;
                    }
                    t = (*t).all;
                }
                false
            });
            if !waiting || now_ns().wrapping_sub(start) >= 50_000_000 {
                break;
            }
            usleep(50);
        }
        usleep(200);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_service_request() {
    unsafe {
        let t = current();
        if t.is_null() || parking() {
            return;
        }
        let returned = locked(|| {
            if (*t).nhand.load(Relaxed) == 0 {
                return false;
            }
            let by = (*t).start_by;
            hand_leave(t);
            if by.is_null() {
                return false;
            }
            (*t).start_by = by;
            (*t).native_wait += 1;
            let start = now_ns();
            let mut back = false;
            // Only use start_by while holding G. The starter can exit at any wait.
            while !(*t).start_by.is_null() && !parking() && now_ns().wrapping_sub(start) < 5_000_000
            {
                if (*(*t).start_by).hand_epoch.load(Acquire) != (*t).start_epoch {
                    back = true;
                    break;
                }
                g_unlock();
                nanosleep(&[0, 50_000], null_mut());
                g_lock();
            }
            (*t).native_wait -= 1;
            (*t).start_by = null_mut();
            back
        });
        if returned && !parking() {
            nanosleep(&[0, 200_000], null_mut());
        }
    }
}

// Intrusive, hashed wait queues. The registration sequence breaks ties
// after priority. A condition waiter re-enters at the tail of a lock queue.
static mut WAIT_BUCKETS: [T; 64] = [null_mut(); 64];
static mut WAIT_SYNC: T = null_mut();
static mut WSEQ: u64 = 0;
unsafe fn head(kind: i32, addr: u64) -> *mut T {
    if kind == 4 {
        return &raw mut WAIT_SYNC;
    }
    let x = addr >> 2;
    let index = (x ^ (x >> 6) ^ (x >> 12)) & 63;
    unsafe { (&raw mut WAIT_BUCKETS).cast::<T>().add(index as usize) }
}
unsafe fn key(t: T) -> u64 {
    unsafe {
        if (*t).wkind == 2 {
            (*t).wkey
        } else {
            (*t).waddr
        }
    }
}
unsafe fn link(t: T, kind: i32) {
    unsafe {
        WSEQ = WSEQ.wrapping_add(1);
        (*t).wseq = WSEQ;
        (*t).wkind = kind;
        let h = head(kind, key(t));
        (*t).whead = h;
        (*t).wb_prev = null_mut();
        (*t).wb_next = *h;
        if !(*h).is_null() {
            (**h).wb_prev = t;
        }
        *h = t;
    }
}
unsafe fn unlink(t: T) {
    unsafe {
        if (*t).whead.is_null() {
            return;
        }
        let (prev, next) = ((*t).wb_prev, (*t).wb_next);
        if prev.is_null() {
            *(*t).whead = next;
        } else {
            (*prev).wb_next = next;
        }
        if !next.is_null() {
            (*next).wb_prev = prev;
        }
        (*t).whead = null_mut();
        (*t).wb_next = null_mut();
        (*t).wb_prev = null_mut();
        (*t).wkind = 0;
    }
}
unsafe fn waiters(kind: i32, addr: u64) -> (T, i32) {
    unsafe {
        let mut t = *head(kind, addr);
        let mut best: T = null_mut();
        let mut count = 0;
        while !t.is_null() {
            if (*t).wkind == kind && key(t) == addr {
                count += 1;
                if best.is_null() || ((*t).prio, (*t).wseq) < ((*best).prio, (*best).wseq) {
                    best = t;
                }
            }
            t = (*t).wb_next;
        }
        (best, count)
    }
}
unsafe fn wake(t: T, result: i64) {
    unsafe {
        unlink(t);
        (*t).woke = 1;
        (*t).wres = result;
        wake_queue(t);
        note_runnable(t);
    }
}
unsafe fn block(t: T, kind: i32, ns: i64) -> i64 {
    unsafe {
        (*t).woke = 0;
        link(t, kind);
        if ns == 0 {
            unlink(t);
            return R_TIMEOUT;
        }
        hand_leave(t);
        let dl = (ns > 0).then(|| deadline(ns));
        while (*t).woke == 0 {
            if parking() {
                teardown_exit(t);
            }
            let rc = g_wait(&raw mut (*t).cv, dl.as_ref().map_or(null(), ptr::from_ref));
            if parking() {
                teardown_exit(t);
            }
            if rc == ETIMEDOUT && (*t).woke == 0 {
                unlink(t);
                return R_TIMEOUT;
            }
        }
        (*t).wres
    }
}
unsafe fn ld32(addr: u64) -> u32 {
    unsafe { (*(addr as *const core::sync::atomic::AtomicU32)).load(SeqCst) }
}
unsafe fn st32(addr: u64, v: u32) {
    unsafe { (*(addr as *const core::sync::atomic::AtomicU32)).store(v, SeqCst) }
}
unsafe fn cas32(addr: u64, v: u32, n: u32) -> Result<u32, u32> {
    unsafe {
        (*(addr as *const core::sync::atomic::AtomicU32)).compare_exchange(v, n, SeqCst, SeqCst)
    }
}
unsafe fn lock_handoff(addr: u64) {
    unsafe {
        let (w, n) = waiters(1, addr);
        if w.is_null() {
            st32(addr, 0);
            return;
        }
        st32(addr, (*w).wtag | if n > 1 { WAITERS_BIT } else { 0 });
        wake(w, 0);
    }
}
unsafe fn lock_acquire_for(t: T) -> u32 {
    unsafe {
        let addr = (*t).waddr;
        let mut v = ld32(addr);
        loop {
            let next = if v == 0 { (*t).wtag } else { v | WAITERS_BIT };
            match cas32(addr, v, next) {
                Ok(0) => {
                    wake(t, 0);
                    return 0;
                }
                Ok(_) => break,
                Err(found) => v = found,
            }
        }
        if thread_by_handle(v & !WAITERS_BIT).is_null() {
            wake(t, R_BAD_STATE);
            return v;
        }
        unlink(t);
        link(t, 1);
        0
    }
}

// The main pthread owns initialization. All setters of guest storage run
// before the thread is published as entered or can execute an SVC.
unsafe fn qos(prio: i32) -> u32 {
    unsafe {
        if QOS_MAP == 0 || prio <= QOS_E1 {
            0x21
        } else if prio <= QOS_E2 {
            0x19
        } else {
            0x11
        }
    }
}
unsafe fn qos_apply(t: T) {
    unsafe {
        let q = qos((*t).prio);
        if q != (*t).qos && pthread_set_qos_class_self_np(q, 0) == 0 {
            (*t).qos = q;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_qos_map_on() -> i32 {
    unsafe { QOS_MAP }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_host_helper_qos(q: u32) {
    unsafe {
        if QOS_MAP != 0 {
            pthread_set_qos_class_self_np(q, 0);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_guest_work_qos(count: *mut u32) -> u32 {
    unsafe {
        let mut n = 0;
        let q = locked(|| {
            let mut q = 0;
            let mut t = ALL;
            while !t.is_null() {
                if (*t).handle != 0x1001 {
                    if n == 0 {
                        q = (*t).qos;
                    } else if q != (*t).qos {
                        q = u32::MAX;
                    }
                    n += 1;
                }
                t = (*t).all;
            }
            q
        });
        if !count.is_null() {
            *count = n;
        }
        q
    }
}
unsafe fn alloc_thread(prio: i32, core: i32) -> T {
    unsafe {
        // Every field has a valid all-zero value. No allocation moves after
        // pthread_cond_init. All condition variables are destroyed on final put.
        let t = calloc(1, size_of::<Thread>()).cast::<Thread>();
        if t.is_null() {
            fatal!(c"[dm] FATAL thread calloc")
        }
        for cv in [&raw mut (*t).cv, &raw mut (*t).pcv, &raw mut (*t).hcv] {
            if pthread_cond_init(cv.cast(), null()) != 0 {
                fatal!(c"[dm] FATAL thread condition variable")
            }
        }
        (*t).prio = prio;
        (*t).core.store(core, Relaxed);
        (*t).mask.store(1u64.wrapping_shl(core as u32), Relaxed);
        t
    }
}
unsafe fn register(t: T) {
    unsafe {
        (*t).handle = new_handle(O_THREAD, t.cast());
        (*t).id = NEXT_ID;
        NEXT_ID = NEXT_ID.wrapping_add(1);
        (*t).all = ALL;
        ALL = t;
    }
}
unsafe fn attach(t: T, host: bool) {
    unsafe {
        if pthread_setspecific(KEYTHR, t.cast()) != 0 {
            fatal!(c"[dm] FATAL cannot install thread key")
        }
        (*t).mport = pthread_mach_thread_np(pthread_self());
        (*t).host_work = tlv!("dm_host_work", AtomicI32);
        if !host {
            qos_apply(t);
            let (mut q, mut rel) = (0, 0);
            pthread_get_qos_class_np(pthread_self(), &mut q, &mut rel);
            (*t).qos = q;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_thread_main_init() -> u32 {
    unsafe {
        if KEYTHR == 0 && pthread_key_create(&raw mut KEYTHR, None) != 0 {
            fatal!(c"[dm] FATAL thread key")
        }
        let map = getenv(c"DM_QOS_MAP".as_ptr());
        QOS_MAP = i32::from(!map.is_null() && atoi(map) != 0);
        let edges = getenv(c"DM_QOS_EDGES".as_ptr());
        if !edges.is_null() {
            sscanf(edges, c"%d,%d".as_ptr(), &raw mut QOS_E1, &raw mut QOS_E2);
        }
        if QOS_MAP != 0 {
            dm_log(c"[dm] DM_QOS_MAP=1: guest threads get QoS by priority (≤%d interactive, ≤%d user-initiated, the rest utility)".as_ptr(),QOS_E1,QOS_E2);
        }
        backoff::yield_spin_init();
        backoff::lock_spin_init();
        let mode = getenv(c"DM_PREEMPT".as_ptr());
        CORE_PREEMPT = if mode.is_null() {
            (*dm_game_cur()).core_preempt
        } else {
            i32::from(atoi(mode) != 0)
        };
        pause_install();
        diag::hitch_init();
        let t = alloc_thread(44, 0);
        (*t).started = 1;
        (*t).entered = 1;
        (*t).pt = pthread_self();
        attach(t, false);
        locked(|| register(t));
        guest_thread_set_handle((*t).handle);
        pthread_setname_np(c"0x1001 main thread".as_ptr());
        dm_log(
            c"[dm] main guest thread QoS %#x (priority %d)".as_ptr(),
            (*t).qos,
            (*t).prio,
        );
        (*t).handle
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_register_host(priority: i32) {
    unsafe {
        let t = alloc_thread(priority, 0);
        (*t).started = 1;
        (*t).entered = 1;
        (*t).host_owned.store(1, Relaxed);
        (*t).pt = pthread_self();
        (*t).born_ns = now_ns();
        attach(t, true);
        locked(|| register(t));
        guest_thread_init();
        guest_thread_set_handle((*t).handle);
    }
}
unsafe fn tick() -> u32 {
    unsafe { dm_thread_tick_fn.map_or(0, |read| read()) }
}
unsafe fn create_thread(r: *const u64) -> u32 {
    unsafe {
        let (fpcr, fpsr): (u64, u64);
        asm!("mrs {}, fpcr","mrs {}, fpsr",out(reg) fpcr,out(reg) fpsr,options(nostack,preserves_flags));
        let t = alloc_thread(*r.add(4) as i32, (*r.add(5) as i32).max(0));
        (*t).entry = *r.add(1);
        (*t).arg = *r.add(2);
        (*t).stack_top = *r.add(3) & !15;
        (*t).init_fpcr = fpcr as u32;
        (*t).init_fpsr = fpsr as u32;
        (*t).born_ns = now_ns();
        (*t).born_tick = tick();
        let mut attr = [0u64; 8];
        let a = attr.as_mut_ptr().cast();
        if pthread_attr_init(a) != 0
            || pthread_attr_setstacksize(a, 1 << 20) != 0
            || pthread_attr_setdetachstate(a, 2) != 0
        {
            fatal!(c"[dm] FATAL cannot configure guest pthread")
        }
        // Publish pt, handle and list entry atomically. thread_main takes G
        // before reading any of these, including on close-before-start.
        let h = locked(|| {
            register(t);
            let rc = pthread_create(&raw mut (*t).pt, a, thread_main, t.cast());
            if rc != 0 {
                fatal!(
                    c"[dm] FATAL pthread_create for guest thread %#x: %s",
                    (*t).handle,
                    strerror(rc)
                )
            }
            if g_flag[0] != 0 {
                dm_log(
                    c"[dm] CreateThread h=%#x entry=%#llx arg=%#llx sp=%#llx prio=%d core=%d"
                        .as_ptr(),
                    (*t).handle,
                    (*t).entry,
                    (*t).arg,
                    (*t).stack_top,
                    (*t).prio,
                    (*t).core.load(Relaxed),
                );
            }
            (*t).handle
        });
        pthread_attr_destroy(a);
        h
    }
}
unsafe extern "C" fn thread_main(p: Ptr) -> Ptr {
    unsafe {
        let t = p.cast::<Thread>();
        locked(|| attach(t, false));
        crash_thread_init();
        guest_thread_init();
        guest_thread_set_handle((*t).handle);
        guest_gate_stack(1);
        let run = locked(|| {
            while (*t).started == 0 && (*t).closed == 0 && !parking() {
                g_wait(&raw mut (*t).cv, null());
            }
            if parking() {
                teardown_exit(t);
            }
            (*t).entered = (*t).started;
            (*t).entered != 0
        });
        if !run {
            thread_exit(t);
        }
        let mut name = [0; 48];
        let mut full = [0; 64];
        let label = diag::thr_name(t, name.as_mut_ptr(), name.len());
        snprintf(
            full.as_mut_ptr(),
            full.len(),
            c"%#x %s".as_ptr(),
            (*t).handle,
            label,
        );
        pthread_setname_np(full.as_ptr());
        asm!("msr fpcr, {}","msr fpsr, {}",in(reg) u64::from((*t).init_fpcr),in(reg) u64::from((*t).init_fpsr),options(nostack,preserves_flags));
        if g_is_arm32 != 0 {
            arm32_thread_init(offset32((*t).stack_top));
            arm32_call(offset32((*t).entry), (*t).arg as u32, 0, 0, 0);
            fatal!(c"[dm] FATAL guest32 thread entry returned")
        }
        dm_thread_enter((*t).entry, (*t).arg, (*t).stack_top);
        fatal!(c"[dm] FATAL guest thread entry returned")
    }
}
unsafe fn free_thread(t: T) {
    unsafe {
        let mut i = 0;
        while i < NPENDING {
            if PENDING[i] == t {
                (*t).sig_pend.fetch_sub(1, Relaxed);
                NPENDING -= 1;
                PENDING[i] = PENDING[NPENDING];
            } else {
                i += 1;
            }
        }
        while (*t).sig_pend.load(Acquire) != 0 {
            sched_yield();
        }
        let mut link = &raw mut ALL;
        while !(*link).is_null() {
            let u = *link;
            if u == t {
                *link = (*t).all;
                continue;
            }
            let mut j = 0;
            let mut count = (*u).nhand.load(Relaxed);
            while j < count {
                if (*u).hand[j].by == t {
                    count -= 1;
                    (*u).hand[j] = (*u).hand[count];
                    (*u).nhand.store(count, Relaxed);
                } else {
                    j += 1;
                }
            }
            if (*u).start_by == t {
                (*u).start_by = null_mut();
            }
            link = &raw mut (*u).all;
        }
        for cv in [&raw mut (*t).cv, &raw mut (*t).pcv, &raw mut (*t).hcv] {
            pthread_cond_destroy(cv.cast());
        }
        free(t.cast());
    }
}
unsafe fn reap(t: T) {
    unsafe {
        if (*t).closed != 0 && (*t).exited != 0 && (*t).refs == 0 {
            free_thread(t);
        }
    }
}
unsafe fn put_thread(t: T) {
    unsafe {
        (*t).refs -= 1;
        reap(t);
    }
}
unsafe fn thread_exit(t: T) -> ! {
    unsafe {
        let (time, frame) = (now_ns(), tick());
        locked(|| {
            (*t).exit_ns = time;
            (*t).exit_tick = frame;
            (*t).exited = 1;
            bump_epoch();
            (*t).svc_regs.store(null_mut(), SeqCst);
            (*t).ctx_ok = 0;
            if (*t).pause_req.load(SeqCst) != 0 {
                pthread_cond_broadcast((&raw mut (*t).pcv).cast());
            }
            hand_signal(t);
            wake_sync(t.cast());
            pthread_setspecific(KEYTHR, null());
            reap(t);
        });
        pthread_exit(null_mut())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_exit_host() {
    unsafe {
        let t = require(current());
        locked(|| {
            let s = slot((*t).handle);
            if s.kind == O_THREAD && s.obj == t.cast() {
                close_handle((*t).handle);
            }
        });
        thread_exit(t)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_returned() {
    unsafe {
        fatal!(c"[dm] FATAL guest thread entry function returned (Horizon requires ExitThread)")
    }
}

// A pause arriving during an SVC pins its gate frame by setting bit 1.
// With no such request, SVC exit clears bit 0 without taking G. Otherwise
// the requester and the gate serialize on G until resume.
#[unsafe(no_mangle)]
unsafe extern "C" fn thr_svc_enter(regs: *mut u64, pc: u64) {
    unsafe {
        let t = current();
        if t.is_null() {
            return;
        }
        (*t).svc_pc = pc;
        (*t).svc_x18 = pthread_getspecific(g_key18) as u64;
        (*t).svc_regs.store(regs, SeqCst);
        (*t).svc_state.fetch_or(1, SeqCst);
        if (*t).qos_pending.load(Relaxed) != 0 && (*t).qos_pending.swap(0, SeqCst) != 0 {
            locked(|| qos_apply(t));
        }
        if (*t).pause_req.load(SeqCst) != 0 {
            locked(|| {
                if (*t).pause_req.load(SeqCst) != 0 && (*t).paused == 0 {
                    ack_pause(t);
                }
            });
        }
    }
}
unsafe fn ack_pause(t: T) {
    unsafe {
        (*t).paused = 1;
        pthread_cond_broadcast((&raw mut (*t).pcv).cast());
    }
}
unsafe fn wait_resume(t: T) {
    unsafe {
        while (*t).pause_req.load(SeqCst) != 0 {
            if parking() {
                teardown_exit(t);
            }
            ack_pause(t);
            g_wait(&raw mut (*t).pcv, null());
        }
        (*t).paused = 0;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn thr_svc_leave() {
    unsafe {
        let t = current();
        if t.is_null() {
            return;
        }
        if !parking()
            && (*t)
                .svc_state
                .compare_exchange(1, 0, SeqCst, SeqCst)
                .is_ok()
        {
            (*t).svc_regs.store(null_mut(), SeqCst);
            return;
        }
        locked(|| {
            if parking() {
                teardown_exit(t);
            }
            wait_resume(t);
            (*t).svc_state.fetch_and(!1, SeqCst);
            (*t).svc_regs.store(null_mut(), SeqCst);
        });
    }
}

// Darwin arm64 mcontext (including exception prefix and NEON state).
#[repr(C)]
struct Machine {
    _except: [u64; 2],
    x: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    cpsr: u32,
    _flags: u32,
    v: [u128; 32],
    fpsr: u32,
    fpcr: u32,
}
const _: () =
    assert!(core::mem::offset_of!(Machine, v) == 288 && core::mem::offset_of!(Machine, pc) == 272);
unsafe extern "C" fn pause_signal(_: i32, _: Ptr, uc: Ptr) {
    unsafe {
        let t = current();
        if t.is_null() || (*t).pause_req.load(SeqCst) == 0 || !(*t).svc_regs.load(SeqCst).is_null()
        {
            return;
        }
        let state = *uc.byte_add(48).cast::<*mut Machine>();
        if module_of((*state).pc as *const c_void).is_null() {
            return;
        }
        if parking() {
            let sp = guest_gate_top_self();
            if sp != 0 {
                (*state).sp = sp & !15;
                (*state).pc = teardown_from_signal as *const () as u64;
                return;
            }
        }
        locked(|| {
            if (*t).pause_req.load(SeqCst) == 0 {
                return;
            }
            let c = &raw mut (*t).ctx;
            (*c).r = (*state).x;
            // x18 belongs to Darwin. Include the guest spill slots below SP.
            (*c).r[18] = pthread_getspecific(g_key18) as u64;
            (*c).fp = (*state).fp;
            (*c).lr = (*state).lr;
            (*c).pc = (*state).pc;
            (*c).sp = (*state).sp.wrapping_sub(32);
            (*c).pstate = (*state).cpsr;
            (*c).v = (*state).v;
            (*c).fpsr = (*state).fpsr;
            (*c).fpcr = (*state).fpcr;
            (*t).ctx_ok = 1;
            wait_resume(t);
            (*t).ctx_ok = 0;
        });
    }
}
static mut OLD_ACTION: Sigaction = Sigaction {
    handler: 0,
    mask: 0,
    flags: 0,
};
static INSTALLED: AtomicI32 = AtomicI32::new(0);
unsafe fn pause_install() {
    unsafe {
        if INSTALLED.swap(1, SeqCst) != 0 {
            return;
        }
        let action = Sigaction {
            handler: pause_signal as *const () as usize,
            mask: 0,
            flags: 0x43,
        };
        if sigaction(SIGUSR2, &action, &raw mut OLD_ACTION) != 0 {
            INSTALLED.store(0, SeqCst);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_thread_sig_teardown() {
    unsafe {
        if INSTALLED.swap(0, SeqCst) != 0 {
            sigaction(SIGUSR2, &raw const OLD_ACTION, null_mut());
        }
    }
}
unsafe fn fill_context(t: T, out: *mut Context) {
    unsafe {
        let mut c: Context = core::mem::zeroed();
        let r = (*t).svc_regs.load(SeqCst);
        if (*t).exited == 0 && !r.is_null() {
            ptr::copy_nonoverlapping(r, c.r.as_mut_ptr(), 29);
            c.r[18] = (*t).svc_x18;
            c.fp = *r.add(29);
            c.lr = *r.add(30);
            c.pc = (*t).svc_pc;
            c.sp = *r.add(99);
            c.pstate = *r.add(96) as u32;
            c.fpsr = *r.add(97) as u32;
            c.fpcr = *r.add(98) as u32;
            ptr::copy_nonoverlapping(r.add(32), c.v.as_mut_ptr().cast(), 64);
        } else if (*t).exited == 0 && (*t).ctx_ok != 0 {
            c = (&raw const (*t).ctx).read();
        }
        out.write_unaligned(c);
    }
}
unsafe fn pause(t: T) {
    unsafe {
        (*t).pause_req.store(1, SeqCst);
        hand_signal(t);
        if (*t).svc_state.fetch_or(2, SeqCst) & 1 != 0 {
            (*t).paused = 1;
        }
        (*t).act_busy = 1;
        let start = now_ns();
        let mut warned = false;
        while (*t).paused == 0 && (*t).exited == 0 && !parking() {
            let pt = (*t).pt;
            g_unlock();
            pthread_kill(pt, SIGUSR2);
            g_lock();
            if (*t).paused != 0 || (*t).exited != 0 || parking() {
                break;
            }
            g_wait(&raw mut (*t).pcv, &deadline(100_000));
            if !warned && now_ns().wrapping_sub(start) > 1_000_000_000 {
                dm_log(c"[dm] [RED] thread %#x still not suspended after more than 1 second (stuck in host code?)".as_ptr(),(*t).handle);
                warned = true;
            }
        }
        (*t).act_busy = 0;
        if (*t).act_waiters != 0 {
            pthread_cond_broadcast((&raw mut (*t).pcv).cast());
        }
    }
}
unsafe fn activity(me: T, h: u32, act: i32, out: Option<*mut Context>) -> i64 {
    unsafe {
        if out.is_none() && !matches!(act, 0 | 1) {
            return R_BAD_ENUM;
        }
        let result = locked(|| {
            let t = lookup(h);
            if t.is_null() {
                return R_BAD_HANDLE;
            }
            if t == me {
                return R_BUSY;
            }
            (*t).refs += 1;
            if (*t).act_busy != 0 {
                (*t).act_waiters += 1;
                while (*t).act_busy != 0 && !parking() {
                    g_wait(&raw mut (*t).pcv, null());
                }
                (*t).act_waiters -= 1;
            }
            if parking() {
                put_thread(t);
                teardown_exit(me);
            }
            let requested = (*t).pause_req.load(SeqCst) != 0;
            let result = if let Some(out) = out {
                if !requested || ((*t).exited == 0 && (*t).paused == 0) {
                    R_BAD_STATE
                } else {
                    fill_context(t, out);
                    0
                }
            } else if (*t).started == 0 || (*t).exited != 0 || requested == (act == 1) {
                R_BAD_STATE
            } else if act == 1 {
                pause(t);
                0
            } else {
                (*t).pause_req.store(0, SeqCst);
                (*t).svc_state.fetch_and(!2, SeqCst);
                (*t).paused = 0;
                pthread_cond_broadcast((&raw mut (*t).pcv).cast());
                0
            };
            put_thread(t);
            if parking() {
                teardown_exit(me);
            }
            result
        });
        static LOGGED: AtomicI32 = AtomicI32::new(0);
        if out.is_none() && LOGGED.fetch_add(1, Relaxed) < 4 {
            dm_log(
                c"[dm] SetThreadActivity %#x → %s (%s)".as_ptr(),
                h,
                if act != 0 { c"pause" } else { c"resume" }.as_ptr(),
                if result != 0 { c"failed" } else { c"ok" }.as_ptr(),
            );
        }
        result
    }
}

// WaitSynchronization retains each original object. The handle itself may
// close and be reused while asleep. A matching signal records the index
// before waking, so an immediate ClearEvent cannot erase a completed wait.
struct Event {
    signaled: bool,
    refs: i32,
}
unsafe fn event(refs: i32) -> Ptr {
    unsafe {
        let p = calloc(1, size_of::<Event>()).cast::<Event>();
        if p.is_null() {
            fatal!(c"[dm] FATAL event calloc")
        }
        (*p).refs = refs;
        p.cast()
    }
}
unsafe fn put(s: Slot) {
    unsafe {
        if s.kind == O_THREAD {
            put_thread(s.obj.cast());
        } else {
            let e = s.obj.cast::<Event>();
            (*e).refs -= 1;
            if (*e).refs == 0 {
                free(s.obj);
            }
        }
    }
}
unsafe fn wake_sync(obj: Ptr) {
    unsafe {
        let mut w = WAIT_SYNC;
        while !w.is_null() {
            let next = (*w).wb_next;
            for i in 0..(*w).wn {
                if (*w).wobjs[i].obj == obj {
                    (*w).widx = i as i32;
                    wake(w, 0);
                    break;
                }
            }
            w = next;
        }
    }
}
unsafe fn wait_sync(t: T, r: *mut u64) -> i64 {
    unsafe {
        let n = *r.add(2) as i32;
        if !(0..=MAX_SYNC_OBJECTS as i32).contains(&n) {
            *r.add(1) = 0;
            return R_OUT_OF_RANGE;
        }
        let n = n as usize;
        let ns = *r.add(3) as i64;
        let timeout = backoff::poll_wait_begin(t, ns);
        let mut ids = [0u32; MAX_SYNC_OBJECTS];
        if n != 0 {
            ptr::copy_nonoverlapping(*r.add(1) as *const u8, ids.as_mut_ptr().cast(), n * 4);
        }
        let mut index = -1;
        let result = locked(|| {
            let mut held = 0;
            for &h in &ids[..n] {
                let s = slot(h);
                match s.kind {
                    O_THREAD => (*s.obj.cast::<Thread>()).refs += 1,
                    O_EVENT_R => (*s.obj.cast::<Event>()).refs += 1,
                    _ => break,
                }
                (*t).wobjs[held] = s;
                held += 1;
            }
            let mut result = R_BAD_HANDLE;
            if held == n {
                for i in 0..n {
                    let s = (*t).wobjs[i];
                    let ready = if s.kind == O_THREAD {
                        (*s.obj.cast::<Thread>()).exited != 0
                    } else {
                        (*s.obj.cast::<Event>()).signaled
                    };
                    if ready {
                        index = i as i32;
                        break;
                    }
                }
                result = if index >= 0 {
                    0
                } else if ns == 0 {
                    R_TIMEOUT
                } else if (*t).cancel != 0 {
                    (*t).cancel = 0;
                    R_CANCELLED
                } else {
                    (*t).wn = n;
                    (*t).widx = -1;
                    let result = block(t, 4, timeout);
                    index = (*t).widx;
                    (*t).wn = 0;
                    result
                };
            }
            for i in 0..held {
                put((*t).wobjs[i]);
            }
            result
        });
        let mut sig = 0;
        if ns == 0 && result == R_TIMEOUT {
            sig = mix(mix(0x18, n as u64), *r.add(30));
            for &h in &ids[..n] {
                sig = mix(sig, u64::from(h));
            }
        }
        backoff::poll_wait_end(t, ns, result, r, sig);
        *r.add(1) = index.max(0) as u64;
        result
    }
}
unsafe fn close_handle(h: u32) {
    unsafe {
        let s = slot(h);
        if s.kind == O_FREE {
            return;
        }
        HANDLES[(h - 0x1000) as usize] = EMPTY;
        match s.kind {
            O_EVENT_W | O_EVENT_R => {
                if s.kind == O_EVENT_W {
                    let mut i = 0;
                    while i < BOUND_COUNT {
                        if BOUND[i].write == h {
                            BOUND_COUNT -= 1;
                            BOUND[i] = BOUND[BOUND_COUNT];
                        } else {
                            i += 1;
                        }
                    }
                }
                put(s);
            }
            O_THREAD => {
                bump_epoch();
                let t = s.obj.cast::<Thread>();
                (*t).closed = 1;
                if (*t).started == 0 {
                    pthread_cond_broadcast((&raw mut (*t).cv).cast());
                }
                reap(t);
            }
            O_TRANSFER_MEMORY => free(s.obj),
            _ => {}
        }
    }
}
unsafe fn event_op(num: i32, h: u32) -> i64 {
    unsafe {
        let s = slot(h);
        if !matches!(
            (s.kind, num),
            (O_EVENT_R, 0x12 | 0x17) | (O_EVENT_W, 0x11 | 0x12)
        ) {
            dm_log(c"[dm] event SVC %#x invalid handle %#x".as_ptr(), num, h);
            return R_BAD_HANDLE;
        }
        let e = s.obj.cast::<Event>();
        if num == 0x17 && !(*e).signaled {
            return R_BAD_STATE;
        }
        (*e).signaled = num == 0x11;
        if num == 0x11 {
            wake_sync(s.obj);
        }
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_new_readonly_shmem(memory: *const crate::service::ReadOnlyShmem) -> u32 {
    unsafe { locked(|| new_handle(O_READONLY_SHMEM, memory.cast_mut().cast())) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_get_readonly_shmem(h: u32) -> *const crate::service::ReadOnlyShmem {
    unsafe {
        locked(|| {
            let s = slot(h);
            if s.kind == O_READONLY_SHMEM {
                s.obj.cast_const().cast()
            } else {
                null()
            }
        })
    }
}
#[repr(C)]
#[derive(Copy, Clone)]
struct Transfer {
    address: usize,
    size: usize,
    owner_perm: u32,
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_new_transfer_memory(memory: Transfer) -> u32 {
    unsafe {
        let p = malloc(size_of::<Transfer>());
        if p.is_null() {
            return 0;
        }
        p.cast::<Transfer>().write(memory);
        let h = locked(|| try_new(O_TRANSFER_MEMORY, p));
        if h == 0 {
            free(p);
        }
        h
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_get_transfer_memory(h: u32, memory: *mut Transfer) -> i32 {
    unsafe {
        locked(|| {
            let s = slot(h);
            if s.kind != O_TRANSFER_MEMORY {
                return 0;
            }
            memory.write(*s.obj.cast());
            1
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_new_event(write: *mut u32) -> u32 {
    unsafe {
        let e = event(if write.is_null() { 1 } else { 2 });
        locked(|| {
            let read = new_handle(O_EVENT_R, e);
            if !write.is_null() {
                *write = new_handle(O_EVENT_W, e);
            }
            read
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_dup_readable_handle(h: u32) -> u32 {
    unsafe {
        locked(|| {
            let s = slot(h);
            if s.kind != O_EVENT_R {
                dm_log(c"[dm] invalid handle %#x (wanted type 2)".as_ptr(), h);
                return 0;
            }
            (*s.obj.cast::<Event>()).refs += 1;
            new_handle(O_EVENT_R, s.obj)
        })
    }
}
unsafe fn signal_write(h: u32) -> i32 {
    unsafe {
        let s = slot(h);
        if s.kind != O_EVENT_W {
            dm_log(c"[dm] invalid handle %#x (wanted type 3)".as_ptr(), h);
            return 0;
        }
        (*s.obj.cast::<Event>()).signaled = true;
        wake_sync(s.obj);
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_event_handle(h: u32) -> i32 {
    unsafe { locked(|| signal_write(h)) }
}

// G covers binding identity as well as the kernel handle. The SDK may
// re-enter the scheduler, so all guest callbacks execute outside G.
#[derive(Clone, Copy)]
struct Binding {
    event: Ptr,
    write: u32,
    id: u64,
}
const UNBOUND: Binding = Binding {
    event: null_mut(),
    write: 0,
    id: 0,
};
static mut BOUND: [Binding; 512] = [UNBOUND; 512];
static mut BOUND_COUNT: usize = 0;
static mut NEXT_BINDING: u64 = 1;
unsafe fn binding(test: impl Fn(Binding) -> bool) -> Binding {
    unsafe {
        let list = (&raw const BOUND).cast::<Binding>();
        for i in 0..BOUND_COUNT {
            let b = *list.add(i);
            if test(b) {
                return b;
            }
        }
        UNBOUND
    }
}
unsafe fn offset32(addr: u64) -> u32 {
    unsafe { addr.wrapping_sub(g_guest32_base as u64) as u32 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_bind_system_event(ev: Ptr, auto: i32) {
    unsafe {
        if locked(|| binding(|b| b.event == ev).write) != 0 {
            return;
        }
        if current().is_null() {
            fatal!(c"[dm] FATAL hle_bind_system_event must be called on a guest thread")
        }
        let create = guest_sym(
            c"_ZN2nn2os17CreateSystemEventEPNS0_15SystemEventTypeENS0_14EventClearModeEb".as_ptr(),
        );
        let handle = guest_sym(
            c"_ZN2nn2os30GetWritableHandleOfSystemEventEPKNS0_15SystemEventTypeE".as_ptr(),
        );
        if create.is_null() || handle.is_null() {
            fatal!(c"[dm] FATAL CreateSystemEvent/GetWritableHandleOfSystemEvent missing")
        }
        let code = if g_is_arm32 != 0 {
            arm32_call(
                offset32(create as u64),
                offset32(ev as u64),
                auto as u32,
                1,
                0,
            )
        } else {
            let f: unsafe extern "C" fn(Ptr, i32, i32) -> u32 = core::mem::transmute(create);
            f(ev, auto, 1)
        };
        if code != 0 {
            fatal!(c"[dm] FATAL CreateSystemEvent failed %#x", code)
        }
        let write = if g_is_arm32 != 0 {
            arm32_call(offset32(handle as u64), offset32(ev as u64), 0, 0, 0)
        } else {
            let f: unsafe extern "C" fn(*const c_void) -> u32 = core::mem::transmute(handle);
            f(ev)
        };
        locked(|| {
            if BOUND_COUNT == 512 {
                fatal!(c"[dm] FATAL SystemEvent binding table full")
            }
            BOUND[BOUND_COUNT] = Binding {
                event: ev,
                write,
                id: NEXT_BINDING,
            };
            BOUND_COUNT += 1;
            NEXT_BINDING = NEXT_BINDING.wrapping_add(1);
        });
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_destroy_system_event(ev: Ptr) {
    unsafe {
        if ev.is_null() {
            return;
        }
        if current().is_null() {
            fatal!(c"[dm] FATAL hle_destroy_system_event must be called on a guest thread")
        }
        let ptr = guest_sym(c"_ZN2nn2os18DestroySystemEventEPNS0_15SystemEventTypeE".as_ptr());
        if ptr.is_null() {
            fatal!(c"[dm] FATAL nn::os::DestroySystemEvent missing")
        }
        if g_is_arm32 != 0 {
            arm32_call(offset32(ptr as u64), offset32(ev as u64), 0, 0, 0);
        } else {
            let f: unsafe extern "C" fn(Ptr) = core::mem::transmute(ptr);
            f(ev);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_system_event_binding(ev: Ptr) -> u64 {
    unsafe { locked(|| binding(|b| b.event == ev).id) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_system_event_binding(id: u64) -> i32 {
    unsafe {
        locked(|| {
            let h = binding(|b| b.id == id).write;
            if h != 0 { signal_write(h) } else { 0 }
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_bound_system_event(ev: Ptr) -> i32 {
    unsafe {
        locked(|| {
            let h = binding(|b| b.event == ev).write;
            if h != 0 { signal_write(h) } else { 0 }
        })
    }
}
unsafe fn system_event(ev: Ptr, signal: bool) -> bool {
    unsafe {
        locked(|| {
            let h = binding(|b| b.event == ev).write;
            if h == 0 {
                return false;
            }
            let s = slot(h);
            if s.kind != O_EVENT_W {
                fatal!(c"[dm] FATAL SystemEvent write-end handle invalid %#x", h)
            }
            (*s.obj.cast::<Event>()).signaled = signal;
            if signal {
                wake_sync(s.obj);
            }
            true
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_signal_system_event(ev: Ptr) {
    unsafe {
        if system_event(ev, true) {
            return;
        }
        if current().is_null() {
            static WARNED: AtomicI32 = AtomicI32::new(0);
            if WARNED.swap(1, Relaxed) == 0 {
                dm_log(c"[dm] [RED] SystemEvent %p signalled off a guest thread after the game destroyed it: skipped".as_ptr(),ev);
            }
            return;
        }
        hle_bind_system_event(ev, 0);
        if !system_event(ev, true) {
            fatal!(
                c"[dm] FATAL SystemEvent %p still not found after binding",
                ev
            )
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hle_clear_system_event(ev: Ptr) {
    unsafe {
        system_event(ev, false);
    }
}

use backoff::fnv_mix as mix;
unsafe fn owner_error(cond: bool, addr: u64, word: u32, owner: u32, thread: u32, lr: u64) {
    unsafe {
        static N: AtomicI32 = AtomicI32::new(0);
        if N.load(Relaxed) >= 8 {
            return;
        }
        let k = N.fetch_add(1, Relaxed);
        if k >= 8 {
            return;
        }
        let m = module_of(lr as *const c_void).cast::<Module>();
        let mut at = [0; 48];
        if m.is_null() {
            snprintf(at.as_mut_ptr(), 48, c"%#llx".as_ptr(), lr);
        } else {
            snprintf(
                at.as_mut_ptr(),
                48,
                c"%s+%#llx".as_ptr(),
                (*m).name.as_ptr(),
                lr.wrapping_sub((*m).base),
            );
        }
        let (svc, role, answer, from) = if cond {
            (
                c"SignalProcessWideKey",
                c"waiter",
                c"InvalidState to the waiter",
                c"signalled from",
            )
        } else {
            (
                c"ArbitrateLock",
                c"thread",
                c"InvalidHandle",
                c"called from",
            )
        };
        dm_log(c"[dm] [RED] %s: the lock word %#x at %#llx names no thread (owner handle %#x, %s %#x): answered %s, as Horizon does; %s %s%s".as_ptr(),
        svc.as_ptr(),word,addr,owner,role.as_ptr(),thread,answer.as_ptr(),from.as_ptr(),at.as_ptr(),
        if k==7 {c" (no more of these lines are logged)"} else {c""}.as_ptr());
    }
}
// The waiter owns the override. A shutdown can terminate it inside block()
// without returning to ArbitrateLock, so both exit paths must release it.
unsafe fn end_qos_override(t: T) {
    unsafe {
        if !(*t).qos_override.is_null() {
            pthread_override_qos_class_end_np((*t).qos_override);
            (*t).qos_override = null_mut();
        }
    }
}
unsafe fn arbitrate(t: T, r: *mut u64) -> i64 {
    unsafe {
        let (owner, addr) = (*r as u32, *r.add(1));
        if backoff::try_spin(t, addr, owner) {
            return 0;
        }
        let word = owner | WAITERS_BIT;
        let result = locked(|| {
            if ld32(addr) != word {
                return 0;
            }
            let o = thread_by_handle(owner);
            if owner == H_CUR_THREAD || o.is_null() {
                return R_BAD_HANDLE;
            }
            (*t).waddr = addr;
            (*t).wtag = *r.add(2) as u32;
            backoff::lock_spin_note(t, o, owner);
            if QOS_MAP != 0 && !(*o).pt.is_null() && (*o).exited == 0 && (*t).qos > (*o).qos {
                (*t).qos_override = pthread_override_qos_class_start_np((*o).pt, (*t).qos, 0);
            }
            let result = block(t, 1, -1);
            end_qos_override(t);
            result
        });
        if result == R_BAD_HANDLE {
            owner_error(false, addr, word, owner, (*t).handle, *r.add(30));
        }
        result
    }
}
unsafe fn wait_key(t: T, r: *mut u64) -> i64 {
    unsafe {
        let (addr, key, ns) = (*r, *r.add(1), *r.add(3) as i64);
        let result = locked(|| {
            // The SDK reads key without G. Publish it before releasing the
            // mutex or a signaller can acquire, observe zero and skip its SVC.
            st32(key, 1);
            (*t).wkey = key;
            (*t).waddr = addr;
            (*t).wtag = *r.add(2) as u32;
            lock_handoff(addr);
            block(t, 2, backoff::poll_wait_begin(t, ns))
        });
        let sig = if ns == 0 && result == R_TIMEOUT {
            mix(mix(mix(0x1c, addr), key), *r.add(30))
        } else {
            0
        };
        backoff::poll_wait_end(t, ns, result, r, sig);
        result
    }
}
unsafe fn signal_key(r: *mut u64) -> i64 {
    unsafe {
        let (key, count) = (*r, *r.add(1) as i32);
        let mut bad = None;
        locked(|| {
            let mut n = 0;
            while count <= 0 || n < count {
                let w = waiters(2, key).0;
                if w.is_null() {
                    break;
                }
                let word = lock_acquire_for(w);
                if word != 0 && bad.is_none() {
                    bad = Some((word, (*w).handle, (*w).waddr));
                }
                n += 1;
            }
            if waiters(2, key).1 == 0 {
                st32(key, 0);
            }
        });
        if let Some((word, h, addr)) = bad {
            owner_error(true, addr, word, word & !WAITERS_BIT, h, *r.add(30));
        }
        0
    }
}
unsafe fn wait_address(t: T, r: *mut u64) -> i64 {
    unsafe {
        let (addr, kind, value, ns) = (*r, *r.add(1) as i32, *r.add(2), *r.add(3) as i64);
        let result = locked(|| {
            let matches = match kind {
                3 => (*(addr as *const AtomicU64)).load(SeqCst) == value,
                2 => ld32(addr) == value as u32,
                1 => {
                    let mut v = ld32(addr);
                    loop {
                        if v as i32 >= value as i32 {
                            break false;
                        }
                        match cas32(addr, v, v.wrapping_sub(1)) {
                            Ok(_) => break true,
                            Err(n) => v = n,
                        }
                    }
                }
                _ => (ld32(addr) as i32) < value as i32,
            };
            if !matches {
                return R_BAD_STATE;
            }
            (*t).waddr = addr;
            block(t, 3, backoff::poll_wait_begin(t, ns))
        });
        if result != R_BAD_STATE {
            let sig = if ns == 0 && result == R_TIMEOUT {
                mix(mix(mix(mix(0x34, addr), kind as u64), value), *r.add(30))
            } else {
                0
            };
            backoff::poll_wait_end(t, ns, result, r, sig);
        }
        result
    }
}
unsafe fn signal_address(r: *mut u64) -> i64 {
    unsafe {
        let (addr, kind, value, count) = (*r, *r.add(1) as i32, *r.add(2) as u32, *r.add(3) as i32);
        locked(|| {
            let (mut w, n) = waiters(3, addr);
            if kind != 0 {
                let delta = if kind != 2 || n == 0 {
                    1
                } else if count <= 0 {
                    -2
                } else if n <= count {
                    -1
                } else {
                    0
                };
                if cas32(addr, value, value.wrapping_add_signed(delta)).is_err() {
                    return R_BAD_STATE;
                }
            }
            let take = if count <= 0 { n } else { count.min(n) };
            for i in 0..take {
                if i > 0 {
                    w = waiters(3, addr).0;
                }
                wake(w, 0);
            }
            0
        })
    }
}
unsafe fn set_mask(t: T, ideal: i32, requested: u64) {
    unsafe {
        let old_core = (*t).core.load(Relaxed);
        let old_mask = (*t).mask.load(Relaxed);
        let mut core = if ideal >= 0 { ideal } else { old_core };
        let mask = if ideal == -2 {
            core = 0;
            1
        } else if requested != 0 {
            requested
        } else {
            old_mask
        };
        if mask != 0 && (core < 0 || mask.wrapping_shr(core as u32) & 1 == 0) {
            core = mask.trailing_zeros() as i32;
        }
        if old_mask != mask || old_core != core {
            bump_epoch();
        }
        (*t).mask.store(mask, Relaxed);
        (*t).core.store(core, Relaxed);
    }
}
unsafe fn thread_op(num: i32, r: *mut u64, me: T) -> i64 {
    unsafe {
        let h = match num {
            0x0c | 0x25 => *r.add(1),
            0x0e => *r.add(2),
            _ => *r,
        } as u32;
        locked(|| {
            let t = lookup(h);
            if t.is_null() {
                match num {
                    0x0e => {
                        *r.add(1) = 0;
                        *r.add(2) = 0;
                    }
                    0x0c | 0x25 => *r.add(1) = 0,
                    _ => {}
                }
                return R_BAD_HANDLE;
            }
            match num {
                0x09 => {
                    (*t).started = 1;
                    wake_queue(t);
                    note_runnable(t);
                    if !me.is_null() && (*me).yield_pending != 0 {
                        (*t).start_by = me;
                        (*t).start_epoch = (*me).hand_epoch.load(Relaxed);
                        (*me).hand_dirty = 1;
                    }
                }
                0x0c => *r.add(1) = (*t).prio as u64,
                0x0d => {
                    let priority = *r.add(1) as i32;
                    if (*t).prio != priority {
                        bump_epoch();
                    }
                    (*t).prio = priority;
                    if QOS_MAP != 0 {
                        if t == me {
                            qos_apply(t);
                        } else {
                            (*t).qos_pending.store(1, SeqCst);
                        }
                    }
                }
                0x0e => {
                    *r.add(1) = (*t).core.load(Relaxed) as u32 as u64;
                    *r.add(2) = (*t).mask.load(Relaxed);
                }
                0x0f => set_mask(t, *r.add(1) as i32, *r.add(2)),
                0x19 => {
                    if (*t).wkind == 4 {
                        wake(t, R_CANCELLED);
                    } else {
                        (*t).cancel = 1;
                    }
                }
                0x25 => *r.add(1) = (*t).id,
                _ => unreachable!(),
            }
            0
        })
    }
}
unsafe fn dispatch(num: i32, r: *mut u64, me: T) -> i32 {
    unsafe {
        if !me.is_null() {
            (*me).last_svc.store(num, Relaxed);
            (*me).last_lr.store(*r.add(30), Relaxed);
            (*me)
                .nsvc
                .store((*me).nsvc.load(Relaxed).wrapping_add(1), Relaxed);
        }
        if g_flag[0] != 0 && num != 0x0b {
            dm_log(
                c"[dm] [%#x] svc %#x x0=%#llx x1=%#llx x2=%#llx x3=%#llx".as_ptr(),
                if me.is_null() { 0 } else { (*me).handle },
                num,
                *r,
                *r.add(1),
                *r.add(2),
                *r.add(3),
            );
        }
        let result = match num {
            0x08 => {
                *r.add(1) = u64::from(create_thread(r));
                0
            }
            0x09 | 0x0c..=0x0f | 0x19 | 0x25 => thread_op(num, r, me),
            0x0a => thread_exit(require(me)),
            0x0b => {
                let ns = *r as i64;
                if (ns > 0 || ns == -2) && !me.is_null() && (*me).nhand.load(Relaxed) != 0 {
                    locked(|| hand_leave(me));
                }
                if ns < 20_000 {
                    backoff::thr_yield(me, r);
                } else if !me.is_null() && (ns as u64) < backoff::yield_backoff_cap() {
                    backoff::poll_sleep(me, ns);
                } else {
                    backoff::dm_guest_sleep_ns(ns);
                }
                return 1;
            }
            0x10 => {
                let t = require(me);
                let c = (*t).core.load(Relaxed);
                let m = (*t).mask.load(Relaxed);
                if c >= 0 {
                    i64::from(c)
                } else if m != 0 {
                    i64::from(m.trailing_zeros())
                } else {
                    0
                }
            }
            0x11 | 0x12 | 0x17 => locked(|| event_op(num, *r as u32)),
            0x16 => {
                locked(|| close_handle(*r as u32));
                0
            }
            0x18 => wait_sync(require(me), r),
            0x1a => arbitrate(require(me), r),
            0x1b => {
                locked(|| lock_handoff(*r));
                0
            }
            0x1c => wait_key(require(me), r),
            0x1d => signal_key(r),
            0x32 => activity(require(me), *r as u32, *r.add(1) as i32, None),
            0x33 => activity(require(me), *r.add(1) as u32, 0, Some(*r as *mut Context)),
            0x34 => wait_address(require(me), r),
            0x35 => signal_address(r),
            0x45 => {
                let e = event(2);
                locked(|| {
                    *r.add(1) = u64::from(new_handle(O_EVENT_W, e));
                    *r.add(2) = u64::from(new_handle(O_EVENT_R, e));
                });
                0
            }
            _ => return 0,
        };
        *r = result as u64;
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn svc_thread(num: i32, r: *mut u64) -> i32 {
    unsafe {
        let me = current();
        if !me.is_null() && parking() {
            g_lock();
            teardown_exit(me);
        }
        let result = dispatch(num, r, me);
        if !me.is_null() {
            if parking() {
                g_lock();
                teardown_exit(me);
            }
            if CORE_PREEMPT != 0 || (*me).yield_pending != 0 {
                let start = now_ns();
                if dm_yield_to_core_peers(CORE_PREEMPT) != 0 {
                    PREEMPT_N.fetch_add(1, Relaxed);
                    PREEMPT_NS.fetch_add(now_ns().wrapping_sub(start), Relaxed);
                }
            }
            (*me).yield_pending = 0;
            if (*me).hand_dirty != 0 {
                (*me).hand_dirty = 0;
                let ep = (*me).hand_epoch.load(Relaxed);
                (*me).hand_epoch.store(ep.wrapping_add(1), Release);
            }
        }
        result
    }
}

fn parking() -> bool {
    TEARDOWN_PARK.load(SeqCst) != 0
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    TEARDOWN_PARK.load(SeqCst)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_teardown_is_guest_thread() -> i32 {
    unsafe { i32::from(!current().is_null()) }
}
unsafe fn teardown_exit(t: T) -> ! {
    unsafe {
        dm_gl_thread_teardown_unlock();
        unlink(t);
        end_qos_override(t);
        // An interrupted wait never returns to wait_sync's normal release loop.
        for i in 0..(*t).wn {
            put((*t).wobjs[i]);
        }
        (*t).wn = 0;
        (*t).paused = 1;
        (*t).exited = 1;
        (*t).svc_regs.store(null_mut(), SeqCst);
        pthread_cond_broadcast((&raw mut (*t).pcv).cast());
        pthread_setspecific(KEYTHR, null());
        g_unlock();
        pthread_exit(null_mut())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_teardown_check_current_thread() {
    unsafe {
        if parking() {
            let t = current();
            if !t.is_null() {
                g_lock();
                teardown_exit(t);
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_teardown_park_self() {
    unsafe {
        while !current().is_null() {
            dm_teardown_check_current_thread();
            nanosleep(&[0, 1_000_000], null_mut());
        }
    }
}
unsafe extern "C" fn teardown_from_signal() -> ! {
    unsafe {
        let t = current();
        g_lock();
        if !t.is_null() {
            teardown_exit(t);
        }
        dm_gl_thread_teardown_unlock();
        g_unlock();
        pthread_exit(null_mut())
    }
}
unsafe fn suspend_guest(t: T) -> bool {
    unsafe {
        let port = (*t).mport;
        if (*t).started == 0
            || port == 0
            || !(*t).svc_regs.load(SeqCst).is_null()
            || thread_suspend(port) != 0
        {
            return false;
        }
        let mut state = [0u64; 34];
        let mut count = 68;
        if thread_get_state(port, 6, state.as_mut_ptr().cast(), &mut count) == 0
            && (*t).svc_regs.load(SeqCst).is_null()
            && !module_of(state[32] as *const c_void).is_null()
        {
            (*t).paused = 1;
            return true;
        }
        thread_resume(port);
        false
    }
}
unsafe fn parking_round(me: T, round: i32) -> bool {
    unsafe {
        let mut wait: T = null_mut();
        let mut t = ALL;
        while !t.is_null() {
            if t != me && (*t).exited == 0 && (*t).paused == 0 && !(round >= 50 && suspend_guest(t))
            {
                if wait.is_null() {
                    wait = t;
                }
                pthread_cond_signal((&raw mut (*t).cv).cast());
                if !(*t).pt.is_null() {
                    pthread_kill((*t).pt, SIGUSR2);
                }
            }
            t = (*t).all;
        }
        if wait.is_null() {
            return false;
        }
        (*wait).refs += 1;
        g_wait(&raw mut (*wait).pcv, &deadline(1_000_000));
        put_thread(wait);
        true
    }
}
unsafe fn exiting_threads(me: T) -> bool {
    unsafe {
        let mut t = ALL;
        while !t.is_null() {
            if t != me && (*t).exited != 0 && (*t).mport != 0 {
                let mut info = [0u32; 10];
                let mut count = 10;
                if thread_info((*t).mport, 3, info.as_mut_ptr().cast(), &mut count) == 0 {
                    return true;
                }
            }
            t = (*t).all;
        }
        false
    }
}
unsafe fn sweep(me: T) {
    unsafe {
        if me.is_null() {
            let handles = (&raw mut HANDLES).cast::<Slot>();
            for i in 1..MAX_H {
                let s = handles.add(i).replace(EMPTY);
                match s.kind {
                    O_EVENT_R | O_EVENT_W => put(s),
                    O_TRANSFER_MEMORY => free(s.obj),
                    _ => {}
                }
            }
            BOUND_COUNT = 0;
        }
        let mut t = ALL;
        while !t.is_null() {
            let next = (*t).all;
            if t != me && (*t).exited != 0 {
                let s = slot((*t).handle);
                if s.kind == O_THREAD && s.obj == t.cast() {
                    HANDLES[((*t).handle - 0x1000) as usize] = EMPTY;
                }
                (*t).closed = 1;
                reap(t);
            }
            t = next;
        }
        if me.is_null() {
            WAIT_BUCKETS = [null_mut(); 64];
            WAIT_SYNC = null_mut();
            TEARDOWN_PARK.store(0, SeqCst);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_threads_park_all() {
    unsafe {
        let me = current();
        TEARDOWN_PARK.store(1, SeqCst);
        dm_guest_clock_wake_teardown();
        dm_oe_wake_teardown();
        dm_gfx_wake_teardown();
        dm_net_wake_teardown();
        dm_web_wake_teardown();
        locked(|| {
            let mut t = ALL;
            while !t.is_null() {
                if t != me && (*t).exited == 0 {
                    (*t).pause_req.store(1, SeqCst);
                    (*t).svc_state.fetch_or(2, SeqCst);
                    pthread_cond_signal((&raw mut (*t).cv).cast());
                    pthread_cond_broadcast((&raw mut (*t).pcv).cast());
                }
                t = (*t).all;
            }
            for round in 0..500 {
                if matches!(round, 5 | 25 | 100 | 250) {
                    g_unlock();
                    dm_gfx_wake_teardown();
                    g_lock();
                }
                if !parking_round(me, round) {
                    break;
                }
            }
        });
        for _ in 0..50 {
            if !locked(|| exiting_threads(me)) {
                break;
            }
            usleep(1000);
        }
        locked(|| sweep(me));
    }
}
