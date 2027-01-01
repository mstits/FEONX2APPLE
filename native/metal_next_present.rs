// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Presentation completion, screen waits and queue diagnostics. The display
//! link, submitter and teardown all see the same queue and renderer counters.
use std::{
    ffi::{c_char, c_void},
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{
            AtomicI32, AtomicPtr, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

type Id = *mut c_void;
type Text = *const c_char;
type Slot = *const Id;
type Counter = *const AtomicU64;
type Flag = *const AtomicI32;
type Word = *const u64;
type Int = *mut i32;
type Crop = *const i32;
type Completed = unsafe extern "C" fn(Id, i32);
const NIL: Id = null_mut();

#[repr(C)]
struct Commands {
    lock: *mut u32,
    queue: Slot,
    event: Slot,
    readbacks: Slot,
    device: Slot,
    elapsed: unsafe extern "C" fn(*const Id, usize, Id) -> u64,
}
#[repr(C)]
struct Waits {
    mu: Id,
    link_mu: Id,
    cv: Id,
    link_cv: Id,
    event: Slot,
    history: Id,
    items: Id,
    screen: Int,
    depth: Int,
    classic: Int,
    mode: Flag,
    requested: Int,
    covered: Flag,
    discard: Flag,
    red: Flag,
    input: Word,
    done: Word,
    stall: Word,
    tick: Word,
    period: Counter,
}
#[repr(C)]
struct Stats {
    passes: Word,
    draws: Word,
    enc: Word,
    reuse: Word,
    patch: Word,
    resolve: Word,
    reused: Word,
    set: Word,
    skip: Word,
    copies: Word,
    bytes: Word,
    load: Word,
    store: Word,
    full: Word,
    saved: Word,
    shares: Word,
    waits: Word,
    grown: Word,
    allocs: Int,
    fence: Counter,
    done: Counter,
    feedback: Counter,
    queued: Counter,
    ubc_head: Counter,
    ubc_done: Counter,
    up_pending: Flag,
    up_busy: Flag,
    held: Flag,
    drain: Flag,
    suspended: Flag,
    sub_thread: Flag,
    sleeping: *const AtomicU32,
    waiting: *const AtomicU32,
    alloc_fence: Word,
    read: Word,
    seq: *const u32,
    up_cb: Slot,
    cb: Slot,
    head: Slot,
    started: Int,
    busy: Int,
    asleep: Int,
    inflight: Int,
    owns_layer: Int,
    report: unsafe extern "C" fn(u64),
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Timestamp {
    sec: i64,
    nsec: i64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Submission {
    ticket: u64,
    slot: usize,
    signal: u64,
    pin: u64,
    latch: f64,
    fx: i32,
}
#[repr(C)]
struct Range(usize, usize);

const _: () = {
    assert!(size_of::<Commands>() == 48);
    assert!(size_of::<Waits>() == 160);
    assert!(size_of::<Stats>() == 360);
    assert!(size_of::<Submission>() == 48);
    assert!(size_of::<Header<Id>>() == 32);
};

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn objc_getClass(name: Text) -> Id;
    fn sel_registerName(name: Text) -> Id;
    fn objc_retain(o: Id) -> Id;
    fn objc_release(o: Id);
    static _NSConcreteStackBlock: [Id; 32];
    fn _Block_copy(block: Id) -> Id;
    fn _Block_release(block: Id);
}
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}
unsafe extern "C" {
    #[link_name = "feo_next_commands"]
    static METAL: Commands;
    #[link_name = "feo_next_waits"]
    static WAIT: Waits;
    #[link_name = "feo_next_stats"]
    static STATS: Stats;
    fn dm_log(fmt: Text, ...);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_leave(group: Id);
    fn dispatch_semaphore_create(value: isize) -> Id;
    fn dispatch_semaphore_signal(sem: Id) -> isize;
    fn dispatch_semaphore_wait(sem: Id, deadline: u64) -> isize;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_release(obj: Id);
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn clock_gettime(clock: u32, ts: *mut Timestamp) -> i32;
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_cond_wait(cv: Id, m: Id) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn pthread_cond_timedwait(cv: Id, m: Id, ts: *const Timestamp) -> i32;
    fn pthread_cond_timedwait_relative_np(cv: Id, m: Id, delay: *const [i64; 2]) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
    fn now_ns() -> u64;
    fn mtl_sw_mode(name: Text, default: i32) -> i32;
    fn mtl_sw_on(mode: i32) -> i32;
    fn mtl_fps_target() -> i32;
    fn mtl_link_screen_slow(rate: i32) -> i32;
    fn period_screen_slow(period: f64) -> i32;
    fn mtl_snap_on() -> i32;
    fn mtl_link_active() -> i32;
    fn front_window_covered() -> i32;
    fn front_screen_max_fps() -> i32;
    fn front_screen_variable_refresh() -> i32;
    fn front_metal_layer() -> Id;
    fn mtl_present_wait(ticket: u64);
    fn feo_m8_retain_link() -> Id;
    fn link_watchdog_active() -> i32;
    fn link_probe_ns() -> u64;
    fn nvn_link_tick_period(rate: i32, period: f64, screen: i32, vrr: i32) -> f64;
    fn nvn_present_history_put(history: Id, ticket: u64, time: f64);
    fn pq_drop_item(item: Id);
    fn fg_owe_clear_locked();
    fn feo_m8_display_shown(ticket: u64, time: f64);
    fn feo_m8_display_luma(pixels: *const [u8; 4], w: usize, h: usize, frame: u64, ns: u64);
    fn feo_next_picture_flags(vi: Int, flipped: Int);
    fn feo_next_fg_gpu(duration: f64, w: usize, h: usize);
    fn q4_commit_slow(elapsed: u64, name: Text);
}
unsafe extern "C-unwind" {
    fn feo_m8_display_completed(job: Submission, feedback: Id, committed: f64);
    fn feo_m8_display_error(error: Id, signal: u64, copy: i32);
    fn feo_m8_offscreen(
        src: Id,
        crop: Crop,
        out: Id,
        fx: i32,
        block: Id,
        vi: i32,
        flipped: i32,
    ) -> i32;
    fn feo_m8_fx_remove(obj: Id);
    fn feo_m8_display_lost(error: Id, site: Text);
}

macro_rules! log {
    ($format:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$format,"\0").as_ptr().cast() $(,$arg)*)
    };
}
macro_rules! send {
    ($obj:expr, $method:literal $(,$ty:ty=>$arg:expr)* ; $ret:ty) => {{
        static SEL:OnceLock<usize>=OnceLock::new();
        let selector=*SEL.get_or_init(||sel_registerName($method.as_ptr()) as usize) as Id;
        let invoke:unsafe extern "C-unwind" fn(Id,Id $(,$ty)*)->$ret=
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($obj,selector $(,$arg)*)
    }}
}
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

// Apple's block ABI. Metal copies stack handlers when registering them.
// Plain data is copied by the runtime. Keep the captured Objective-C
// objects and nested completion block until the last heap copy goes away.
// No borrowed stack address may be stored in a callback payload.
#[repr(C)]
struct Header<A> {
    isa: Id,
    flags: u32,
    reserved: u32,
    invoke: unsafe extern "C-unwind" fn(Id, A),
    descriptor: *const Descriptor,
}
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(Id, Id),
    dispose: unsafe extern "C" fn(Id),
}
#[repr(C)]
struct Block<T: Copy, A, const N: usize> {
    header: Header<A>,
    objects: [Id; N],
    done: Id,
    data: T,
    value: AtomicU64,
}
impl<T: Copy, A, const N: usize> Block<T, A, N> {
    const DESCRIPTOR: Descriptor = Descriptor {
        reserved: 0,
        size: size_of::<Self>(),
        copy: Self::copy,
        dispose: Self::dispose,
    };
    unsafe extern "C" fn copy(dst: Id, src: Id) {
        unsafe {
            let block = &*src.cast::<Self>();
            for obj in block.objects {
                objc_retain(obj);
            }
            if !block.done.is_null() {
                (*dst.cast::<Self>()).done = _Block_copy(block.done);
            }
        }
    }
    unsafe extern "C" fn dispose(src: Id) {
        unsafe {
            let block = &*src.cast::<Self>();
            if !block.done.is_null() {
                _Block_release(block.done);
            }
            for obj in block.objects {
                objc_release(obj);
            }
        }
    }
    fn new(
        data: T,
        objects: [Id; N],
        done: Id,
        invoke: unsafe extern "C-unwind" fn(Id, A),
    ) -> Self {
        Self {
            header: Header {
                isa: (&raw const _NSConcreteStackBlock).cast_mut().cast(),
                flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
                reserved: 0,
                invoke,
                descriptor: &Self::DESCRIPTOR,
            },
            objects,
            done,
            data,
            value: AtomicU64::new(0),
        }
    }
    fn id(&self) -> Id {
        std::ptr::from_ref(self).cast_mut().cast()
    }
    // Heap copies of blocks share storage. This lets the submitter publish
    // the commit timestamp after taking the lock, and lets a timed-out
    // offscreen wait leave a valid result slot with the completion handler.
    unsafe fn shared(&self) -> Shared {
        let obj = unsafe { _Block_copy(self.id()) };
        assert!(!obj.is_null());
        Shared(obj, unsafe { &raw const (*obj.cast::<Self>()).value })
    }
}
struct Shared(Id, *const AtomicU64);
impl Drop for Shared {
    fn drop(&mut self) {
        unsafe { _Block_release(self.0) }
    }
}
unsafe fn invoke<A>(block: Id, arg: A) {
    unsafe {
        ((*block.cast::<Header<A>>()).invoke)(block, arg);
    }
}
struct CommitLock;
impl CommitLock {
    unsafe fn acquire() -> Self {
        unsafe { os_unfair_lock_lock(METAL.lock) };
        Self
    }
}
impl Drop for CommitLock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(METAL.lock) }
    }
}

unsafe fn options(block: Id) -> Owned {
    static CLASS: OnceLock<usize> = OnceLock::new();
    unsafe {
        let cls =
            *CLASS.get_or_init(|| objc_getClass(c"MTL4CommitOptions".as_ptr()) as usize) as Id;
        let options = Owned(send!(cls,c"new";Id));
        send!(options.0,c"addFeedbackHandler:",Id=>block;());
        options
    }
}
unsafe fn commit(q: Id, cb: Id, options: Id) {
    unsafe {
        send!(q,c"commit:count:options:",*const Id=>&cb,usize=>1,Id=>options;());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_submit(queue: Id, cb: Id, src: Id, job: Submission) {
    type Feedback = Block<Submission, Id, 1>;
    unsafe extern "C-unwind" fn complete(block: Id, feedback: Id) {
        unsafe {
            let b = &*block.cast::<Feedback>();
            feo_m8_display_completed(b.data, feedback, f64::from_bits(b.value.load(Acquire)));
        }
    }
    unsafe {
        let handler = Feedback::new(job, [src], NIL, complete).shared();
        let opts = options(handler.0);
        let _guard = CommitLock::acquire();
        (*handler.1).store(CACurrentMediaTime().to_bits(), Release);
        commit(queue, cb, opts.0);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_copy_commit(cb: Id, ticket: u64) {
    type Feedback = Block<u64, Id, 0>;
    unsafe extern "C-unwind" fn complete(block: Id, feedback: Id) {
        unsafe {
            let error = send!(feedback,c"error";Id);
            if !error.is_null() {
                feo_m8_display_error(error, (*block.cast::<Feedback>()).data, 1);
            }
        }
    }
    unsafe {
        let handler = Feedback::new(ticket, [], NIL, complete);
        let opts = options(handler.id());
        let elapsed = {
            let _guard = CommitLock::acquire();
            let elapsed = (METAL.elapsed)(&cb, 1, opts.0);
            send!(*METAL.queue,c"signalEvent:value:",Id=>*METAL.event,u64=>ticket;());
            elapsed
        };
        q4_commit_slow(elapsed, c"present_copy (present copy)".as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_receipt(dr: Id, ticket: u64) {
    type Receipt = Block<u64, Id, 0>;
    unsafe extern "C-unwind" fn shown(block: Id, drawable: Id) {
        unsafe {
            feo_m8_display_shown(
                (*block.cast::<Receipt>()).data,
                send!(drawable,c"presentedTime";f64),
            );
        }
    }
    let handler = Receipt::new(ticket, [], NIL, shown);
    unsafe {
        send!(dr,c"addPresentedHandler:",Id=>handler.id();());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_readback(
    cb: Id,
    buffer: Id,
    w: usize,
    h: usize,
    frame: u64,
) {
    type Readback = Block<(usize, usize, u64, u64), Id, 2>;
    unsafe extern "C-unwind" fn read(block: Id, _: Id) {
        unsafe {
            let b = &*block.cast::<Readback>();
            let (w, h, n, ns) = b.data;
            feo_m8_display_luma(send!(b.objects[0],c"contents";*const [u8;4]), w, h, n, ns);
            dispatch_group_leave(b.objects[1]);
        }
    }
    unsafe {
        let group = *METAL.readbacks;
        let handler = Readback::new(
            (w, h, frame, clock_gettime_nsec_np(8)),
            [buffer, group],
            NIL,
            read,
        );
        dispatch_group_enter(group);
        send!(cb,c"addCompletedHandler:",Id=>handler.id();());
    }
}

unsafe fn log_error(error: Id, site: Text) {
    unsafe {
        let description = send!(error,c"description";Id);
        log!("[RED] %s: %s", site, send!(description,c"UTF8String";Text));
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_feedback(options: Id, heap: Id, slot: i32, w: usize, h: usize) {
    type CounterRead = Block<(usize, usize, usize), Id, 1>;
    unsafe extern "C-unwind" fn finished(block: Id, feedback: Id) {
        unsafe {
            let error = send!(feedback,c"error";Id);
            if !error.is_null() {
                log_error(error, c"frame generation".as_ptr());
                return;
            }
            let b = &*block.cast::<CounterRead>();
            let (slot, w, h) = b.data;
            let data = send!(b.objects[0],c"resolveCounterRange:",Range=>Range(2*slot,2);Id);
            let bytes = send!(data,c"bytes";*const u64);
            if !bytes.is_null() {
                let start = bytes.read_unaligned();
                let end = bytes.add(1).read_unaligned();
                if end > start {
                    let frequency = send!(*METAL.device,c"queryTimestampFrequency";u64);
                    feo_next_fg_gpu((end - start) as f64 * (1. / frequency as f64), w, h);
                }
            }
        }
    }
    let handler = CounterRead::new((slot as usize, w, h), [heap], NIL, finished);
    unsafe {
        send!(options,c"addFeedbackHandler:",Id=>handler.id();());
    }
}

// Only the first three fields are captured from the scaler's state.
// The compiler verifies the object offsets in the installer adapter.
#[repr(C)]
struct Scaler {
    scaler: Id,
    input: Id,
    output: Id,
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_submit(
    cb: Id,
    al: Id,
    raw: Id,
    out: Id,
    uv: Id,
    state: *const Scaler,
    kind: i32,
    done: Id,
) {
    type Offscreen = Block<i32, Id, 8>;
    unsafe extern "C-unwind" fn finished(block: Id, feedback: Id) {
        unsafe {
            let b = &*block.cast::<Offscreen>();
            for &resource in &b.objects[4..] {
                feo_m8_fx_remove(resource);
            }
            let error = send!(feedback,c"error";Id);
            let result = if error.is_null() {
                b.data
            } else {
                let site = c"offscreen present".as_ptr();
                log_error(error, site);
                feo_m8_display_lost(error, site);
                0
            };
            invoke(b.done, result);
        }
    }
    unsafe {
        let fx = &*state;
        let handler = Offscreen::new(
            kind,
            [al, cb, raw, fx.scaler, out, uv, fx.input, fx.output],
            done,
            finished,
        );
        let opts = options(handler.id());
        let _guard = CommitLock::acquire();
        commit(*METAL.queue, cb, opts.0);
    }
}

unsafe fn offscreen(src: Id, crop: Crop, out: Id, fx: i32, done: Id) -> i32 {
    let (mut vi, mut flipped) = (0, 0);
    unsafe {
        feo_next_picture_flags(&mut vi, &mut flipped);
        feo_m8_offscreen(src, crop, out, fx, done, vi, flipped)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_offscreen_m4(src: Id, crop: Crop, out: Id, done: Id) -> i32 {
    unsafe { offscreen(src, crop, out, 1, done) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_offscreen_wait(src: Id, crop: Crop, out: Id) -> i32 {
    type ResultBlock = Block<(), i32, 1>;
    unsafe extern "C-unwind" fn signal(block: Id, kind: i32) {
        unsafe {
            let b = &*block.cast::<ResultBlock>();
            b.value.store(kind as u64, Release);
            dispatch_semaphore_signal(b.objects[0]);
        }
    }
    unsafe {
        let semaphore = dispatch_semaphore_create(0);
        let handler = ResultBlock::new((), [semaphore], NIL, signal).shared();
        dispatch_release(semaphore);
        if present_offscreen_m4(src, crop, out, handler.0) == 0 {
            return 0;
        }
        if dispatch_semaphore_wait(semaphore, dispatch_time(0, 10_000_000_000)) != 0 {
            log!("[RED] offscreen present: the GPU did not finish within 10 s");
            return 0;
        }
        (*handler.1).load(Acquire) as i32
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_capture_wait(src: Id, crop: Crop, out: Id) -> i32 {
    unsafe { present_offscreen_wait(src, crop, out) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_window_image(image: Id, ctx: Id) {
    let cb = Owned(ctx);
    unsafe {
        invoke(cb.0, image);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_capture_m4(
    src: Id,
    crop: Crop,
    out: Id,
    fx: i32,
    done: Completed,
    ctx: Id,
) -> i32 {
    type Request = Block<(Completed, Id), i32, 0>;
    unsafe extern "C-unwind" fn finish(block: Id, kind: i32) {
        unsafe {
            let (done, ctx) = (*block.cast::<Request>()).data;
            done(ctx, kind);
        }
    }
    let handler = Request::new((done, ctx), [], NIL, finish);
    unsafe { offscreen(src, crop, out, fx, handler.id()) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_capture_commit(cb: Id, done: Completed, ctx: Id) {
    type Request = Block<(Completed, Id), Id, 0>;
    unsafe extern "C-unwind" fn finish(block: Id, cb: Id) {
        unsafe {
            let (done, ctx) = (*block.cast::<Request>()).data;
            done(ctx, (send!(cb,c"status";usize) == 4) as i32);
        }
    }
    let handler = Request::new((done, ctx), [], NIL, finish);
    unsafe {
        send!(cb,c"addCompletedHandler:",Id=>handler.id();());
        send!(cb,c"commit";());
    }
}

const SECOND: u64 = 1_000_000_000;
const STALL_NS: u64 = 100_000_000;
const QUEUE_LEN: usize = 8;
const ITEM_SIZE: usize = 224;
const ENQUEUED: usize = 168;

// With no display link, the acquire side waits on actual screen receipts.
// Snapshots have their own ring limit. Do not charge those frames twice.
#[unsafe(no_mangle)]
unsafe extern "C" fn present_screen_init() {
    unsafe {
        if *WAIT.screen >= 0 {
            return;
        }
        let env = getenv(c"DM_PRESENT_DEPTH".as_ptr());
        let depth = if env.is_null() || *env == 0 {
            1
        } else {
            atoi(env).clamp(0, QUEUE_LEN as i32)
        };
        *WAIT.depth = depth;
        let mode = mtl_sw_mode(c"DM_PRESENT_SCREEN".as_ptr(), 1);
        *WAIT.screen = mode;
        let name = match mode {
            0 => c"off",
            1 => c"on",
            _ => c"ab",
        };
        log!(
            "present: without the display link the acquire waits until at most %d present(s) queued are not yet on screen (DM_PRESENT_DEPTH; DM_PRESENT_SCREEN %s)",
            depth,
            name.as_ptr()
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_screen_on(ready: i32, period: f64) -> i32 {
    unsafe {
        present_screen_init();
        let mode = *WAIT.screen;
        if mode == 0 || (mode >= 2 && mtl_sw_on(mode) == 0) || mtl_link_active() != 0 {
            return 0;
        }
        let slow = if ready != 0 {
            mtl_link_screen_slow(mtl_fps_target())
        } else {
            period_screen_slow(period)
        };
        i32::from(
            slow == 0
                && (*WAIT.covered).load(SeqCst) == 0
                && front_window_covered() == 0
                && *WAIT.classic == 0
                && mtl_snap_on() == 0
                && (*WAIT.discard).load(SeqCst) == 0,
        )
    }
}

fn relative(ns: u64) -> [i64; 2] {
    [(ns / SECOND) as i64, (ns % SECOND) as i64]
}
fn deadline(now: Timestamp, ns: u64) -> Timestamp {
    let [seconds, nanos] = relative(ns);
    let nsec = now.nsec + nanos;
    Timestamp {
        sec: now.sec + seconds + nsec / SECOND as i64,
        nsec: nsec % SECOND as i64,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_queue_wait(ns: u64) {
    unsafe {
        if ns == u64::MAX {
            pthread_cond_wait(WAIT.cv, WAIT.mu);
        } else {
            pthread_cond_timedwait_relative_np(WAIT.cv, WAIT.mu, &relative(ns));
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_deadline(ns: u64) -> Timestamp {
    let mut now = Timestamp::default();
    unsafe {
        clock_gettime(0, &mut now);
    }
    deadline(now, ns)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_expired(link: i32, ts: Timestamp) -> i32 {
    unsafe {
        let (cv, mu) = if link != 0 {
            (WAIT.link_cv, WAIT.link_mu)
        } else {
            (WAIT.cv, WAIT.mu)
        };
        (pthread_cond_timedwait(cv, mu, &ts) == 60) as i32
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_slow(hz: i32) -> i32 {
    unsafe { mtl_link_screen_slow(hz) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_watchdog() -> i32 {
    unsafe { link_watchdog_active() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_probe_ns() -> u64 {
    unsafe { link_probe_ns() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_tick_period() -> f64 {
    unsafe {
        nvn_link_tick_period(
            mtl_link_rate(),
            f64::from_bits((*WAIT.period).load(SeqCst)),
            front_screen_max_fps(),
            front_screen_variable_refresh(),
        )
    }
}
unsafe fn item(ticket: u64) -> Id {
    unsafe {
        WAIT.items
            .byte_add((ticket.wrapping_sub(1) as usize % QUEUE_LEN) * ITEM_SIZE)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_ticket_stalled(ticket: u64) -> i32 {
    unsafe {
        let t = *item(ticket).byte_add(ENQUEUED).cast::<f64>();
        i32::from(t > 0. && CACurrentMediaTime() - t >= STALL_NS as f64 / SECOND as f64)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_drop(ticket: u64) {
    unsafe {
        nvn_present_history_put(WAIT.history, ticket, -1.);
        pq_drop_item(item(ticket));
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_clear_owe() {
    unsafe { fg_owe_clear_locked() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_late_queue_wake() {
    unsafe {
        pthread_cond_broadcast(WAIT.cv);
    }
}

unsafe fn locked_ticket(slot: Word) -> u64 {
    unsafe {
        pthread_mutex_lock(WAIT.mu);
        let n = *slot;
        pthread_mutex_unlock(WAIT.mu);
        n
    }
}
// The swapchain texture can be reused after its snapshot copy completes.
// Without a snapshot it must stay pinned through the original present.
// A discard has no presenter to wake us, so stale tickets cannot block it.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mtl_present_wait_texture(ticket: u64, event: u64) {
    unsafe {
        if event == 0 {
            return mtl_present_wait(ticket);
        }
        if (*WAIT.discard).load(SeqCst) != 0 {
            return;
        }
        let ev = *WAIT.event;
        if send!(ev,c"signaledValue";u64) < event
            && !send!(ev,c"waitUntilSignaledValue:timeoutMS:",u64=>event,u64=>2000;bool)
            && (*WAIT.red.add(164)).fetch_add(1, Relaxed) == 0
        {
            log!(
                "[RED] present snapshots: a texture's copy did not finish within 2 s; the game draws into it again"
            );
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mtl_present_texture_ready(ticket: u64, event: u64) -> i32 {
    unsafe {
        if (*WAIT.discard).load(SeqCst) != 0 {
            return 1;
        }
        if event != 0 {
            return i32::from(send!(*WAIT.event,c"signaledValue";u64) >= event);
        }
        i32::from(ticket == 0 || locked_ticket(WAIT.done) >= ticket)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_flush() {
    unsafe {
        mtl_present_wait(locked_ticket(WAIT.input));
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_has_window() -> i32 {
    unsafe { i32::from(!front_metal_layer().is_null()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_stalled() -> i32 {
    unsafe { i32::from((*WAIT.stall.cast::<AtomicU64>()).load(Relaxed) != 0) }
}
fn silent(last: u64, now: u64) -> bool {
    last != 0 && now.saturating_sub(last) >= STALL_NS
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_silent() -> i32 {
    unsafe {
        i32::from(silent(
            (*WAIT.tick.cast::<AtomicU64>()).load(Relaxed),
            now_ns(),
        ))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mtl_link_pause(on: i32) {
    unsafe {
        let link = Owned(feo_m8_retain_link());
        if !link.0.is_null() {
            send!(link.0,c"setPaused:",bool=>on!=0;());
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_mode_set(mode: i32) {
    unsafe {
        pthread_mutex_lock(WAIT.mu);
        *WAIT.requested = mode;
        pthread_mutex_unlock(WAIT.mu);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_rate() -> i32 {
    match unsafe { (*WAIT.mode).load(SeqCst) } {
        3 => 30,
        2 => 120,
        _ => 60,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_stats(passes: *mut u64, draws: *mut u64) {
    unsafe {
        *passes = *STATS.passes;
        *draws = *STATS.draws;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_args_stats(enc: *mut u64, reuse: *mut u64, patch: *mut u64) {
    unsafe {
        *enc = *STATS.enc;
        *reuse = *STATS.reuse;
        *patch = *STATS.patch;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_vbuf_stats(
    resolve: *mut u64,
    reuse: *mut u64,
    set: *mut u64,
    skip: *mut u64,
    copies: *mut u64,
    bytes: *mut u64,
) {
    unsafe {
        *resolve = *STATS.resolve;
        *reuse = *STATS.reused;
        *set = *STATS.set;
        *skip = *STATS.skip;
        *copies = *STATS.copies;
        *bytes = *STATS.bytes;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_use_stats(call: *mut u64, skip: *mut u64) {
    unsafe {
        *call = 0;
        *skip = 0;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_bw(load: *mut u64, store: *mut u64, full: *mut u64) {
    unsafe {
        *load = *STATS.load;
        *store = *STATS.store;
        *full = *STATS.full;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_udc_saved_bytes() -> u64 {
    unsafe { *STATS.saved }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_alloc_shares() -> u64 {
    unsafe { *STATS.shares }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_alloc_stats(waits: *mut u64, grown: *mut u64, n: Int) {
    unsafe {
        *waits = *STATS.waits;
        *grown = *STATS.grown;
        *n = *STATS.allocs;
    }
}

// The watchdog must be able to report a thread stuck under its own lock.
// Read only scalar snapshots and never message or dereference an object.
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_wait_state_dump() {
    unsafe {
        let number = |p: Word| (*p.cast::<AtomicU64>()).load(Relaxed);
        let integer = |p: Int| (*p.cast::<AtomicI32>()).load(Relaxed);
        let active = |p: Slot| i32::from(!(*p.cast::<AtomicPtr<c_void>>()).load(Relaxed).is_null());
        let fence = (*STATS.fence).load(Relaxed);
        let done = (*STATS.done).load(Relaxed);
        log!(
            "wait points: main fence submitted %llu / completed %llu / fb %llu; main allocator fences [%llu %llu %llu]; uploads pending %d, allocators busy [%d %d %d], seq %u, unflushed batch %d; encode started %d head %d busy %d sleeping %d held %d drain %d queued %llu; ubc head %llu / done %llu sleeping %u waiting %u; present queue in %llu / read %llu / done %llu inflight %d link %d suspended %d discard %d; main command buffer encoding %d, submit thread set %d",
            fence,
            done,
            (*STATS.feedback).load(Relaxed),
            number(STATS.alloc_fence),
            number(STATS.alloc_fence.add(1)),
            number(STATS.alloc_fence.add(2)),
            (*STATS.up_pending).load(SeqCst),
            (*STATS.up_busy).load(SeqCst),
            (*STATS.up_busy.add(1)).load(SeqCst),
            (*STATS.up_busy.add(2)).load(SeqCst),
            (*STATS.seq.cast::<AtomicU32>()).load(Relaxed),
            active(STATS.up_cb),
            integer(STATS.started),
            active(STATS.head),
            integer(STATS.busy),
            integer(STATS.asleep),
            (*STATS.held).load(SeqCst),
            (*STATS.drain).load(SeqCst),
            (*STATS.queued).load(SeqCst),
            (*STATS.ubc_head).load(SeqCst),
            (*STATS.ubc_done).load(SeqCst),
            (*STATS.sleeping).load(SeqCst),
            (*STATS.waiting).load(SeqCst),
            number(WAIT.input),
            number(STATS.read),
            number(WAIT.done),
            integer(STATS.inflight),
            integer(STATS.owns_layer),
            (*STATS.suspended).load(SeqCst),
            (*WAIT.discard).load(SeqCst),
            active(STATS.cb),
            (*STATS.sub_thread).load(SeqCst)
        );
        if done < fence {
            (STATS.report)(done + 1);
        }
    }
}
