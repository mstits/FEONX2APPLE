// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! CAMetalDisplayLink and the classic presentation thread share the owner of
//! a layer. A link claims the layer under the queue lock before creating a
//! display link. Only invalidation on its run loop hands it back. The queue
//! can also change hands while the callback publishes a tick to an acquire.
//!
//! Queue entries carry two independent +1 texture references. Taking a slot
//! transfers both out of the ring. A generated frame leaves its own picture
//! for the halfway tick. Texture pins follow the initial submission only.

use core::{
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of, take},
    ptr::{null, null_mut},
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};
use std::sync::OnceLock;

type Id = *mut c_void;
type Counter = *const AtomicU64;
type Flag = *const AtomicI32;
type Word = *mut u64;
type Int = *mut i32;
type Name = &'static CStr;
const EXTERNAL: u64 = 1 << 62;
const GIVE_UP: u32 = 8;
const DRAIN_LATCH: i32 = 256;
const STEADY: i32 = 3;
const INTERACTIVE: u32 = 0x21; // Darwin QOS_CLASS_USER_INTERACTIVE

#[repr(C)]
struct Item {
    // Other tex_t fields may be uninitialized when presenting an external image.
    texture: [MaybeUninit<u64>; 15],
    serial: u64,
    source: Id,
    period: f64,
    frame: u64,
    crop: [i32; 4],
    queued: f64,
    event: u64,
    snapshot: u64,
    submit: u64,
    generated: u64,
    generated_source: Id,
    flags: u32,
}
#[repr(C)]
struct Drain {
    run: i32,
    since: f64,
    min_age: f64,
    early: i32,
    min_woke: i32,
    early_since: f64,
    backoff: u32,
    active: i32,
    standing: u32,
    held: u32,
    drains: u64,
    entries: u64,
}
#[derive(Default)]
#[repr(C)]
struct Health {
    prev: i32,
    skips: u32,
    clean: u32,
}
#[repr(C)]
struct LinkTime {
    ticket: u64,
    target: f64,
    lead: f64,
    gap: f64,
    ticks: i32,
}
#[repr(C)]
struct GpuTiming {
    tag: AtomicU64,
    elapsed: AtomicU64,
    first: AtomicU64,
    last: AtomicU64,
    commit: AtomicU64,
    samples: [[AtomicU64; 2]; 32],
    count: AtomicU32,
    pending: AtomicI32,
}
#[derive(Clone, Copy)]
#[repr(C)]
struct Deadline {
    sec: i64,
    nsec: i64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct RateRange {
    min: f32,
    max: f32,
    preferred: f32,
}
const _: () = {
    assert!(size_of::<Shared>() == 736 && offset_of!(Shared, pq_in) == 352);
    assert!(offset_of!(Shared, link_mode) == 472 && offset_of!(Shared, present) == 672);
    assert!(size_of::<Item>() == 224 && offset_of!(Item, serial) == 120);
    assert!(offset_of!(Item, source) == 128 && offset_of!(Item, generated_source) == 208);
    assert!(size_of::<Drain>() == 72 && offset_of!(Drain, held) == 52);
    assert!(size_of::<Health>() == 12 && size_of::<LinkTime>() == 40);
    assert!(size_of::<GpuTiming>() == 560 && offset_of!(GpuTiming, pending) == 556);
    assert!(size_of::<RateRange>() == 12 && size_of::<Deadline>() == 16);
};

// Immutable table of addresses, ordered as in the installer. The pointed-to
// fields can change while a condvar releases its lock. Never lend a reference
// to a slot or to those fields across a wait or an unlocked callback.
#[repr(C)]
struct Shared {
    pq_mu: Id,
    link_mu: Id,
    pq_cv: Id,
    link_cv: Id,
    pq: *mut Item,
    fg_owe: *mut Item,
    present_history: Id,
    link_drain: *mut Drain,
    link_latch_health: *mut Health,
    link_latch_misses: *mut u32,
    present_qos: *const AtomicU32,
    cur_frame: Counter,
    link_latch_late_gpu: Counter,
    link_blocked_ns: Counter,
    rescue_mode: Flag,
    covered: Flag,
    vrr_no_link: Flag,
    present_suspended: Flag,
    gfx_teardown: Flag,
    link_presenting: Flag,
    link_drain_req: Flag,
    present_link_env: Flag,
    fstep_fine: Flag,
    vrr_active_fps: Flag,
    present_cap_fps: Flag,
    test_link_hold: Flag,
    present_discard: Flag,
    link_vperiod: Counter,
    link_vhalf: Counter,
    link_hold_until: *mut f64,
    link_it_tin: *mut f64,
    present_gpu_s: *mut f64,
    fg_owe_at: *mut f64,
    link_tick_ns: Counter,
    link_tick_n: Word,
    link_waiter: Word,
    link_hold_tick: Word,
    link_latched: Word,
    link_latch_out: Word,
    link_latch_exits: Word,
    link_dropped: Word,
    link_empty: Word,
    link_held: Word,
    link_probe_at: Word,
    pq_in: Word,
    pq_read: Word,
    pq_done: Word,
    stall_t0: Word,
    stall_drop: Word,
    stall_n: Word,
    rescue_back_at: Word,
    fg_owe_tk: Word,
    fg_owe_tick: Word,
    fg_shown: Word,
    fg_late: Word,
    fg_paused_late: Word,
    fg_paused_behind: Word,
    present_alloc_wait_ns: Word,
    dm_present_link: Int,
    link_mode: Flag,
    link_drain_on: Flag,
    link_latch_on: Flag,
    link_owns_layer: Int,
    link_waiter_end: Int,
    link_probe_pending: Int,
    link_applied: Int,
    link_vrr_was: Int,
    link_gvrr_was: Int,
    link_hz_was: Int,
    link_waited: Int,
    link_started: Int,
    link_th_valid: Int,
    classic_busy: Int,
    pq_inflight: Int,
    fg_owed: Int,
    fg_owing: Int,
    fg_starved: Int,
    fg_steady: Int,
    present_latency: Int,
    present_started: Int,
    present_stop: Int,
    link_th: *mut Id,
    present_th: *mut Id,
    link_rl: *mut Id,
    present: unsafe extern "C" fn(
        Id,
        u64,
        f64,
        u64,
        u64,
        *const i32,
        u64,
        u32,
        Id,
        f64,
        f64,
        u64,
        u64,
        Int,
    ) -> i32,
    catchup: unsafe extern "C" fn(),
    seen: unsafe extern "C" fn(u64, f64),
    snap: unsafe extern "C" fn(u64),
    submit: unsafe extern "C" fn(u64),
    free_ring: unsafe extern "C" fn(),
    keep_wake: unsafe extern "C" fn(),
    framegen: unsafe extern "C" fn() -> i32,
}
unsafe extern "C" {
    static feo_m8_link: Shared;
    static feo_gpu_frames: [GpuTiming; 1024];
    fn feo_m8_external_wait(value: u64);
    fn feo_m8_has_present_queue() -> i32;
    fn feo_m8_create_link(layer: Id, delegate: *mut Id) -> Id;
    fn feo_m8_retain_link() -> Id;
    fn feo_m8_set_link(link: Id);
    fn feo_m8_invalidate_link(run_loop: Id, link: Id);
    fn feo_late_deadline(ns: u64) -> Deadline;
    fn feo_late_expired(link: i32, deadline: Deadline) -> i32;

    fn front_screen_max_fps() -> i32;
    fn front_screen_variable_refresh() -> i32;
    fn front_fullscreen() -> i32;
    fn front_screen_match(rate: i32);
    fn front_screen_settling() -> i32;
    fn front_window_covered() -> i32;
    fn front_metal_layer() -> Id;
    fn mtl_link_rate() -> i32;
    fn mtl_fps_target() -> i32;
    fn mtl_snap_on() -> i32;
    fn mtl_tex_unpin(serial: u64);
    fn dm_focus_now() -> i32;
    fn dm_focus_in_since() -> u64;
    fn now_ns() -> u64;
    fn dm_log(fmt: *const c_char, ...);
    fn nvn_screen_too_slow(rate: i32, hz: i32) -> i32;
    fn nvn_period_hz(period: f64) -> i32;
    fn nvn_link_tick_period(rate: i32, period: f64, screen: i32, vrr: i32) -> f64;
    fn nvn_link_latch_check(
        health: *mut Health,
        gap: f64,
        period: f64,
        missed: i32,
        fresh: i32,
    ) -> i32;
    fn nvn_link_latch_wait(
        cb: f64,
        target: f64,
        period: f64,
        misses: u32,
        woken: u64,
        end: i32,
    ) -> f64;
    fn nvn_link_drain_next(
        d: *mut Drain,
        cb: f64,
        age: f64,
        tick: f64,
        blocked: f64,
        ok: i32,
        lead: f64,
        gpu: f64,
        room: f64,
    ) -> i32;
    fn nvn_present_history_put(history: Id, ticket: u64, time: f64);
    fn nvn_link_history_put(history: Id, record: LinkTime);

    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn pthread_cond_broadcast(cond: Id) -> i32;
    fn pthread_cond_wait(cond: Id, lock: Id) -> i32;
    fn pthread_create(
        thread: *mut Id,
        attr: *const c_void,
        entry: unsafe extern "C" fn(Id) -> Id,
        arg: Id,
    ) -> i32;
    fn pthread_join(thread: Id, result: *mut Id) -> i32;
    fn pthread_self() -> Id;
    fn pthread_setname_np(name: *const c_char) -> i32;
    fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    fn pthread_get_qos_class_np(thread: Id, class: *mut u32, relative: Int) -> i32;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(value: *const c_char) -> i32;
    fn CACurrentMediaTime() -> f64;
    fn CFRunLoopGetCurrent() -> Id;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: Id);
    fn CFRunLoopWakeUp(run_loop: Id);
    fn CFRetain(obj: *const c_void) -> *const c_void;
    fn CFRelease(obj: *const c_void);
    static NSDefaultRunLoopMode: Id;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

// Each site has a fixed arm64 signature and caches its selector. In
// particular, preferredFrameLatency is a float and not a CGFloat.
macro_rules! send {
    ($receiver:expr, $name:literal $(, $ty:ty => $arg:expr)*; $result:ty) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        let sel = *SEL.get_or_init(|| sel_registerName($name.as_ptr()) as usize) as Id;
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($receiver, sel $(, $arg)*)
    }};
}
macro_rules! log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $fmt, "\0").as_ptr().cast() $(, $arg)*)
    };
}

struct Lock(Id);
impl Lock {
    unsafe fn take(lock: Id) -> Self {
        unsafe { pthread_mutex_lock(lock) };
        Self(lock)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

struct Pool(Id);
impl Pool {
    unsafe fn push() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

// A +1 reference supplied by CFBridgingRetain. Neither a dropped pin nor
// the release of the other picture can invalidate this reference.
struct Held(Id);
impl Drop for Held {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn enabled(name: Name) -> bool {
    unsafe {
        let value = getenv(name.as_ptr());
        value.is_null() || CStr::from_ptr(value) != c"0"
    }
}
unsafe fn option(slot: Flag, name: Name, yes: Name, no: Name) -> bool {
    // A 30 Hz startup can consult drain policy from the enqueue thread
    // while the callback reads it. Avoid a lock on the steady path.
    unsafe {
        let flag = &*slot;
        let old = flag.load(Relaxed);
        if old >= 0 {
            return old != 0;
        }
        let raw = getenv(name.as_ptr());
        let on = raw.is_null() || atoi(raw) != 0;
        match flag.compare_exchange(old, i32::from(on), Relaxed, Relaxed) {
            Ok(_) => {
                log!("display link: %s", if on { yes } else { no }.as_ptr());
                on
            }
            Err(value) => value != 0,
        }
    }
}

impl Shared {
    unsafe fn drain_on(&self) -> bool {
        unsafe {
            option(self.link_drain_on, c"DM_PRESENT_DRAIN",
            c"frames standing in the present queue are drained: the acquire waits them out once the game has kept up for 2 s (DM_PRESENT_DRAIN)",
            c"frames standing in the present queue are left standing (DM_PRESENT_DRAIN)")
        }
    }
    unsafe fn latch_on(&self) -> bool {
        unsafe {
            option(self.link_latch_on, c"DM_PRESENT_LATCH",
            c"the callback that woke the acquire waits briefly for its present and takes it (DM_PRESENT_LATCH)",
            c"each callback takes the frame already queued (DM_PRESENT_LATCH)")
        }
    }
    unsafe fn accepts(&self) -> bool {
        unsafe {
            *self.dm_present_link != 0
                && (*self.rescue_mode).load(SeqCst) == 0
                && (*self.covered).load(SeqCst) == 0
                && (*self.vrr_no_link).load(SeqCst) == 0
        }
    }
    unsafe fn suspended(&self) -> bool {
        unsafe { (*self.present_suspended).load(SeqCst) != 0 }
    }
    unsafe fn wake(&self) {
        unsafe { pthread_cond_broadcast(self.pq_cv) };
    }
    unsafe fn wait(&self) {
        unsafe { pthread_cond_wait(self.pq_cv, self.pq_mu) };
    }
    unsafe fn slot(&self, ticket: u64) -> *mut Item {
        unsafe { self.pq.add((ticket.wrapping_sub(1) & 7) as usize) }
    }
    unsafe fn take_slot(&self, ticket: u64) -> Item {
        unsafe {
            let slot = self.slot(ticket);
            let item = slot.read();
            (*slot).source = null_mut();
            (*slot).generated_source = null_mut();
            item
        }
    }
    unsafe fn drop_range(&self, first: u64, end: u64) {
        unsafe {
            *self.link_dropped += end - first;
            for ticket in first..end {
                nvn_present_history_put(self.present_history, ticket, -1.0);
                pq_drop_item(self.slot(ticket));
            }
        }
    }
    unsafe fn wait_source(&self, item: &Item) {
        unsafe {
            if item.event != 0 {
                feo_m8_external_wait(item.event);
            }
            (self.snap)(item.snapshot);
            (self.submit)(item.submit);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pq_drop_item(item: *mut Item) {
    unsafe {
        let item = &mut *item;
        let src = Held(take(&mut item.source));
        let generated = Held(take(&mut item.generated_source));
        if item.serial != 0 && item.serial < EXTERNAL {
            mtl_tex_unpin(item.serial);
        }
        drop(src);
        drop(generated);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fg_owe_clear_locked() {
    unsafe {
        let st = &feo_m8_link;
        let _source = Held(take(&mut (*st.fg_owe).source));
        *st.fg_owed = 0;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn drop_queued_presents_locked() -> u64 {
    unsafe {
        let st = &feo_m8_link;
        let input = *st.pq_in;
        let read = *st.pq_read;
        st.drop_range(read + 1, input + 1);
        *st.pq_read = input;
        input - read
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_screen_slow(rate: i32) -> i32 {
    unsafe { nvn_screen_too_slow(rate, front_screen_max_fps()) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn period_screen_slow(period: f64) -> i32 {
    unsafe {
        mtl_link_screen_slow(if period > 0.0 {
            nvn_period_hz(period)
        } else {
            mtl_fps_target()
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn slow_screen_note(slow: i32, rate: i32) {
    static WAS: AtomicI32 = AtomicI32::new(0);
    if WAS.swap(slow, SeqCst) == slow {
        return;
    }
    unsafe {
        let hz = front_screen_max_fps();
        if slow != 0 {
            log!(
                "present: screen %d Hz is slower than %d fps: the host paces the game at %d fps and shows the newest frame each refresh",
                hz,
                rate,
                rate
            );
        } else if hz > 0 {
            log!(
                "present: screen %d Hz keeps up with %d fps again: back to display-paced presentation",
                hz,
                rate
            );
        }
    }
}

fn rate(mode: i32) -> i32 {
    match mode {
        2 => 120,
        3 => 30,
        _ => 60,
    }
}

fn range(mode: i32, hz: i32) -> (RateRange, f64) {
    let wanted = rate(mode);
    // On a 165 Hz panel a requested 60 Hz link can run at 55 Hz. Instead
    // sample the native refresh and count the nearest slots of a 60 Hz clock.
    let virtual_ticks = hz > wanted && hz % wanted != 0;
    let preferred = if virtual_ticks { hz } else { wanted } as f32;
    let min = if virtual_ticks {
        wanted
    } else {
        wanted.min(60)
    } as f32;
    let period = if virtual_ticks {
        1.0 / f64::from(wanted)
    } else {
        0.0
    };
    (
        RateRange {
            min,
            max: preferred,
            preferred,
        },
        period,
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn link_range(mode: i32) -> RateRange {
    static VIRTUAL: OnceLock<bool> = OnceLock::new();
    unsafe {
        let st = &feo_m8_link;
        let hz = if *VIRTUAL.get_or_init(|| enabled(c"DM_LINK_VTICK")) {
            front_screen_max_fps()
        } else {
            0
        };
        let (r, period) = range(mode, hz);
        if period > 0.0 {
            if f64::from_bits((*st.link_vperiod).load(Relaxed)) != period {
                log!(
                    "display link at the screen's %d Hz, counting a tick every 1/%d s (the screen's rate is not a multiple of it)",
                    hz,
                    rate(mode)
                );
            }
            (*st.link_vhalf).store((0.5 / f64::from(hz)).to_bits(), Relaxed);
        }
        (*st.link_vperiod).store(period.to_bits(), Release);
        r
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_fstep_fine(on: i32) {
    unsafe { (*feo_m8_link.fstep_fine).store(i32::from(on != 0), SeqCst) }
}
fn set_rate(slot: &AtomicI32, fps: i32) {
    let value = fps.max(0);
    if slot.load(Relaxed) != value {
        slot.store(value, Relaxed);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_vrr_fps(fps: i32) {
    set_rate(unsafe { &*feo_m8_link.vrr_active_fps }, fps);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_present_cap_fps(fps: i32) {
    set_rate(unsafe { &*feo_m8_link.present_cap_fps }, fps);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_vrr_fps() -> i32 {
    unsafe { (*feo_m8_link.vrr_active_fps).load(Relaxed) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_cap_fps() -> i32 {
    unsafe { (*feo_m8_link.present_cap_fps).load(Relaxed) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_vrr_120_hz(hz: i32) -> i32 {
    i32::from(
        unsafe { (*feo_m8_link.present_link_env).load(SeqCst) == 0 } && hz >= 120 && hz % 120 == 0,
    )
}
#[unsafe(no_mangle)]
unsafe extern "C" fn link_latency() -> i32 {
    unsafe {
        let st = &feo_m8_link;
        if *st.present_latency > 0 {
            // The property accepts only 1 and 2. Compare with the supported
            // request to avoid setting the same value again on every frame.
            (*st.present_latency).min(2)
        } else if (front_fullscreen() != 0 && front_screen_variable_refresh() != 0)
            || st.fine_latency()
        {
            2
        } else {
            1
        }
    }
}

impl Shared {
    unsafe fn fine_latency(&self) -> bool {
        unsafe {
            (*self.present_link_env).load(SeqCst) == 0 && (*self.fstep_fine).load(SeqCst) != 0
        }
    }
    unsafe fn latency_reason(&self) -> Name {
        unsafe {
            if *self.present_latency > 0 {
                c"DM_PRESENT_LATENCY"
            } else if self.fine_latency() {
                c"late frames of a 30 fps cap at the next vsync"
            } else if front_fullscreen() == 0 {
                c"window"
            } else if front_screen_variable_refresh() != 0 {
                c"fullscreen, variable refresh"
            } else {
                c"fullscreen, fixed refresh"
            }
        }
    }
    unsafe fn allow_30hz(&self) -> bool {
        // A 30 fps cap on a fixed-rate fullscreen display uses two ticks
        // of the 60 Hz link. A window with drains saves one queued refresh.
        unsafe {
            if front_fullscreen() != 0 {
                front_screen_variable_refresh() != 0
            } else {
                !self.drain_on() || mtl_snap_on() != 0
            }
        }
    }
    unsafe fn reset_stall(&self) {
        unsafe {
            *self.stall_t0 = 0;
            (*self.link_tick_ns).store(now_ns(), Relaxed);
        }
    }
    unsafe fn cancel_probe(&self) {
        unsafe {
            *self.link_probe_pending = 0;
            *self.link_probe_at = 0;
        }
    }
    unsafe fn arm_probe(&self) {
        unsafe {
            *self.link_probe_pending = 0;
            *self.link_probe_at = now_ns();
            (*self.link_tick_ns).store(*self.link_probe_at, Relaxed);
        }
    }
    unsafe fn frame(&self) -> u64 {
        unsafe { (*self.cur_frame).load(SeqCst) }
    }
    unsafe fn note(&self, message: Name) {
        unsafe {
            log!(
                "display link: %s (frame %llu)",
                message.as_ptr(),
                self.frame()
            )
        };
    }

    // A silent or covered window falls back to the host clock. Resume with
    // a fresh stall clock. Probation starts after the link owns the layer.
    unsafe fn requested_mode(&self) -> Option<i32> {
        unsafe {
            let _queue = Lock::take(self.pq_mu);
            let want = *self.dm_present_link;
            if !(0..=2).contains(&want) {
                *self.dm_present_link = if *self.link_applied == 3 {
                    1
                } else {
                    *self.link_applied
                };
                return None;
            }
            let covered = front_window_covered() != 0;
            let rescue = (*self.rescue_mode).load(SeqCst);
            if rescue != 0 && (want != rescue || (!covered && now_ns() >= *self.rescue_back_at)) {
                (*self.rescue_mode).store(0, SeqCst);
                self.reset_stall();
                *self.link_probe_pending = i32::from(want != 0 && !covered);
                *self.link_probe_at = 0;
                if covered {
                    log!(
                        "display link: rescue ended (window covered; pacing mode %d waits, frame %llu)",
                        want,
                        self.frame()
                    );
                } else {
                    log!(
                        "display link: rescue ended, trying pacing mode %d (frame %llu)",
                        want,
                        self.frame()
                    );
                }
            }
            let rescued = (*self.rescue_mode).load(SeqCst) != 0;
            if (*self.covered).load(SeqCst) != i32::from(covered) {
                (*self.covered).store(i32::from(covered), SeqCst);
                if !covered {
                    self.reset_stall();
                }
                if want != 0 && !rescued {
                    self.note(if covered {
                        c"window covered, presents follow the host's clock"
                    } else {
                        c"window visible, back to the display link"
                    });
                }
            }
            if rescued || covered || want == 0 {
                self.cancel_probe();
                return Some(0);
            }
            Some(want)
        }
    }

    unsafe fn select_mode(&self, mut want: i32) -> i32 {
        unsafe {
            let target = mtl_fps_target();
            let vrr120 = front_fullscreen() != 0
                && front_screen_variable_refresh() != 0
                && mtl_link_vrr_120_hz(front_screen_max_fps()) != 0;
            if (*self.present_link_env).load(SeqCst) == 0 && want != 0 {
                if target == 30 && !vrr120 && self.allow_30hz() && (self.framegen)() == 0 {
                    want = 3;
                } else if matches!(target, 40 | 120) {
                    want = 2;
                }
            }
            if want != 0 {
                front_screen_match(rate(want));
            }

            // Fullscreen ProMotion can develop alternating 12.5/20.83 ms
            // presentation timestamps when every second refresh is used.
            // Use the host clock for 30/60 fps, keeping 120 Hz for VRR and FG.
            let keep = want == 1 && vrr120 && ((self.framegen)() != 0 || mtl_vrr_fps() > 0);
            let bypass = want == 1 && vrr120 && !keep;
            if i32::from(bypass) != (*self.vrr_no_link).load(SeqCst) {
                let queue = Lock::take(self.pq_mu);
                (*self.vrr_no_link).store(i32::from(bypass), SeqCst);
                if bypass {
                    self.cancel_probe();
                } else {
                    self.reset_stall();
                }
                drop(queue);
                if bypass || want != 0 {
                    self.note(if bypass { c"bypassed in fullscreen on a variable-refresh screen (presents follow the host's clock; DM_PRESENT_LINK=2 forces the 120 Hz link, DM_SCREEN_MATCH=1 switches to fixed 60 Hz)" } else { c"back to the display link (window, fixed-rate screen or another pacing mode)" });
                }
            }
            if bypass {
                want = 0;
            }
            if i32::from(keep) != *self.link_vrr_was {
                *self.link_vrr_was = i32::from(keep);
                self.note(if keep { c"120 Hz in fullscreen on a variable-refresh screen (framegen or VRR; DM_PRESENT_LINK=1 keeps 60 Hz)" } else { c"60 Hz again (window, fixed-rate screen or another frame rate)" });
            }
            if keep {
                want = 2;
            }
            let game_vrr = (*self.present_link_env).load(SeqCst) == 0
                && want == 1
                && mtl_vrr_fps() > 0
                && front_screen_max_fps() >= 120;
            if i32::from(game_vrr) != *self.link_gvrr_was {
                *self.link_gvrr_was = i32::from(game_vrr);
                self.note(if game_vrr {
                    c"120 Hz for the game's VRR rate (DM_PRESENT_LINK=1 keeps 60 Hz)"
                } else {
                    c"60 Hz again (game VRR cleared or screen below 120 Hz)"
                });
            }
            if game_vrr { 2 } else { want }
        }
    }

    unsafe fn start_link(&self, queue: Lock, want: i32) {
        unsafe {
            if want == 0 {
                *self.link_applied = 0;
                return;
            }
            if front_metal_layer().is_null() {
                return;
            }
            if front_screen_settling() != 0 {
                drop(queue);
                *self.link_waited += 1;
                if *self.link_waited == 1 {
                    self.note(c"waits for fullscreen and the screen's mode to settle");
                }
                return;
            }
            if *self.link_waited != 0 {
                log!(
                    "display link: the screen settled after %d frames",
                    *self.link_waited
                );
                *self.link_waited = 0;
            }
            let _queue = if *self.link_th_valid != 0 {
                let previous = *self.link_th;
                *self.link_th_valid = 0;
                drop(queue);
                pthread_join(previous, null_mut());
                Lock::take(self.pq_mu)
            } else {
                queue
            };
            *self.link_started = 1;
            if pthread_create(self.link_th, null(), link_main, null_mut()) != 0 {
                log!("FATAL cannot start the display link thread");
                std::process::abort();
            }
            *self.link_th_valid = 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn link_watchdog_active() -> i32 {
    unsafe {
        let st = &feo_m8_link;
        i32::from(
            dm_focus_now() == 1
                && (*st.covered).load(SeqCst) == 0
                && front_window_covered() == 0
                && (*st.vrr_no_link).load(SeqCst) == 0,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn link_probe_ns() -> u64 {
    // Four refreshes at 60 or 30 Hz. Keep the 67 ms floor on a 120 Hz link.
    if unsafe { (*feo_m8_link.link_mode).load(Acquire) } == 3 {
        134_000_000
    } else {
        67_000_000
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_return_layer(run_loop: Id, link: Id) {
    unsafe {
        let st = &feo_m8_link;
        send!(link, c"invalidate"; ());
        let queue = Lock::take(st.pq_mu);
        *st.link_owns_layer = 0;
        st.wake();
        drop(queue);
        CFRunLoopStop(run_loop);
    }
}

unsafe fn set_range(link: Id, mode: i32) {
    unsafe { send!(link, c"setPreferredFrameRateRange:", RateRange => link_range(mode); ()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn link_sync() {
    unsafe {
        let st = &feo_m8_link;
        let Some(request) = st.requested_mode() else {
            return;
        };
        let want = st.select_mode(request);
        let hz = front_screen_max_fps();
        let queue = Lock::take(st.pq_mu);
        let current = Held(feo_m8_retain_link());
        if !current.0.is_null() && want != 0 && *st.link_probe_pending != 0 {
            st.arm_probe();
            st.wake();
        }
        drop(queue);
        if !current.0.is_null() && hz != *st.link_hz_was {
            *st.link_hz_was = hz;
            if want != 0 && want == *st.link_applied {
                set_range(current.0, want);
                log!(
                    "display link: the screen runs at %d Hz now, range set again (frame %llu)",
                    hz,
                    st.frame()
                );
            }
        }
        let latency = link_latency();
        if !current.0.is_null() && send!(current.0, c"preferredFrameLatency"; f32) != latency as f32
        {
            send!(current.0, c"setPreferredFrameLatency:", f32 => latency as f32; ());
            log!(
                "display link: frame latency %d (%s; frame %llu)",
                latency,
                st.latency_reason().as_ptr(),
                st.frame()
            );
        }

        // Mode 0 can arrive before the first mode was applied, while the
        // layer is already attached. In that case still invalidate the link.
        if want == *st.link_applied && (want != 0 || current.0.is_null()) {
            return;
        }
        (*st.link_mode).store(want, Release);
        let queue = Lock::take(st.pq_mu);
        if *st.link_started == 0 {
            st.start_link(queue, want);
            return;
        }
        let link = Held(feo_m8_retain_link());
        if link.0.is_null() {
            return;
        }
        if want != 0 {
            drop(queue);
            set_range(link.0, want);
        } else {
            let run_loop = *st.link_rl;
            if !run_loop.is_null() {
                CFRetain(run_loop);
            }
            feo_m8_set_link(null_mut());
            drop(queue);
            if !run_loop.is_null() {
                feo_m8_invalidate_link(run_loop, link.0);
                CFRunLoopWakeUp(run_loop);
                CFRelease(run_loop);
            }
        }
        if want == *st.link_applied {
            st.note(c"returning the layer to the present thread during startup");
        } else {
            log!(
                "present pacing mode %d → %d (frame %llu)",
                *st.link_applied,
                want,
                st.frame()
            );
        }
        *st.link_applied = want;
        let _queue = Lock::take(st.pq_mu);
        st.wake();
    }
}

unsafe extern "C" fn link_main(_: Id) -> Id {
    unsafe {
        pthread_setname_np(c"nvn-present-link".as_ptr());
        pthread_set_qos_class_self_np(INTERACTIVE, 0);
        let st = &feo_m8_link;
        let _pool = Pool::push();
        let layer = front_metal_layer();
        let queue = Lock::take(st.pq_mu);
        *st.link_owns_layer = 1;
        while st.classic_busy.read() != 0 {
            st.wait();
        }
        drop(queue);
        let mut delegate = null_mut();
        let link = Held(feo_m8_create_link(layer, &mut delegate));
        let delegate = Held(delegate);
        set_range(link.0, (*st.link_mode).load(Acquire));
        let latency = link_latency();
        send!(link.0, c"setPreferredFrameLatency:", f32 => latency as f32; ());
        log!(
            "display link: frame latency %d (%s)",
            latency,
            st.latency_reason().as_ptr()
        );
        send!(link.0, c"setDelegate:", Id => delegate.0; ());
        if (*st.test_link_hold).load(SeqCst) != 0 {
            send!(link.0, c"setPaused:", bool => true; ());
        }
        let run_loop = send!(objc_getClass(c"NSRunLoop".as_ptr()), c"currentRunLoop"; Id);
        send!(link.0, c"addToRunLoop:forMode:", Id => run_loop, Id => NSDefaultRunLoopMode; ());
        let queue = Lock::take(st.pq_mu);
        *st.link_rl = CFRunLoopGetCurrent();
        feo_m8_set_link(link.0);
        if *st.link_probe_pending != 0 {
            *st.link_probe_pending = 0;
            if st.accepts() {
                *st.stall_t0 = 0;
                st.arm_probe();
            }
        }
        st.wake();
        drop(queue);
        CFRunLoopRun();
        let _queue = Lock::take(st.pq_mu);
        feo_m8_set_link(null_mut());
        *st.link_rl = null_mut();
        *st.link_started = 0;
        st.wake();
    }
    null_mut()
}

#[derive(Clone, Copy)]
struct Wake {
    at: f64,
    room: f64,
}
impl Wake {
    const NONE: Self = Self {
        at: -1.0,
        room: 0.0,
    };
}

// Callback-local history survives link restarts, as in the original driver.
// Only the run loop thread writes it. The next link joins its predecessor.
struct Clock {
    next: f64,
    period: f64,
    previous: f64,
    longest_gap: f64,
    ticks: i32,
    wakes: [Wake; 2],
    woken: u64,
    seen_late: u64,
    min_room: f64,
    room_sum: f64,
    samples: i32,
    slow: u64,
}
impl Clock {
    const NEW: Self = Self {
        next: 0.0,
        period: 0.0,
        previous: 0.0,
        longest_gap: 0.0,
        ticks: 0,
        wakes: [Wake::NONE; 2],
        woken: 0,
        seen_late: 0,
        min_room: 1e9,
        room_sum: 0.0,
        samples: 0,
        slow: 0,
    };

    fn count(&mut self, target: f64, period: f64, half: f64) -> Option<f64> {
        if period <= 0.0 {
            return Some(target);
        }
        if period != self.period || target > self.next + period {
            self.next = target;
            self.period = period;
        }
        if target < self.next - half {
            return None;
        }
        let time = self.next;
        self.next += period;
        Some(time)
    }

    fn note_tick(&mut self, cb: f64) -> f64 {
        let gap = if self.previous > 0.0 {
            cb - self.previous
        } else {
            0.0
        };
        self.longest_gap = self.longest_gap.max(gap);
        self.previous = cb;
        self.ticks += 1;
        gap
    }

    fn history(&mut self, ticket: u64, target: f64) -> LinkTime {
        LinkTime {
            ticket,
            target,
            lead: (target - self.previous) * 1e3,
            gap: take(&mut self.longest_gap) * 1e3,
            ticks: take(&mut self.ticks),
        }
    }

    fn before(&self, time: f64) -> Wake {
        self.wakes
            .iter()
            .copied()
            .find(|w| time >= w.at)
            .unwrap_or(Wake::NONE)
    }

    unsafe fn sample(&mut self, st: &Shared, room: f64) {
        self.min_room = self.min_room.min(room);
        self.room_sum += room;
        self.samples += 1;
        if self.samples == 300 {
            unsafe {
                let drain = &*st.link_drain;
                log!(
                    "display link: from the callback to its targetTimestamp over 300 ticks: min %.2f ms, mean %.2f ms (late latch: %llu presents taken, %llu timeouts, %llu exits (%llu late GPU), entered by %llu drains, the next needs %.0f s of early frames)",
                    self.min_room * 1e3,
                    self.room_sum / 300.0 * 1e3,
                    *st.link_latched,
                    *st.link_latch_out,
                    *st.link_latch_exits,
                    (*st.link_latch_late_gpu).load(SeqCst),
                    drain.entries,
                    2.0 * f64::from(1u32 << drain.backoff)
                );
            }
            self.min_room = 1e9;
            self.room_sum = 0.0;
            self.samples = 0;
        }
    }
    unsafe fn slow_note(&mut self, what: Name, snap: u64, presented: u64, alloc: u64) {
        if snap + presented < 50_000_000 {
            return;
        }
        self.slow += 1;
        if self.slow <= 20 || self.slow.is_multiple_of(100) {
            unsafe {
                log!(
                    "display link callback took %.1f ms showing %s: %.1f ms waiting for its snapshot's commit, %.1f ms presenting (%.1f ms of it for a present allocator; #%llu)",
                    (snap + presented) as f64 / 1e6,
                    what.as_ptr(),
                    snap as f64 / 1e6,
                    presented as f64 / 1e6,
                    alloc as f64 / 1e6,
                    self.slow
                );
            }
        }
    }
}

fn choose_ticket(first: u64, newest: u64, fifo: bool, slow: bool) -> u64 {
    // Two frames arriving during one refresh must both make it to screen.
    // With more waiting, stay at most one frame behind the newest.
    if fifo && !slow && newest > first {
        newest - 1
    } else {
        newest
    }
}
fn held(tick: u64, time: f64, until_tick: u64, until: f64) -> bool {
    until > 0.0 && tick < until_tick && time < until - 0.002
}

impl GpuTiming {
    fn lead(&self, tag: u64, queued: f64, cb: f64, wake: f64, present: f64) -> f64 {
        if self.tag.load(Acquire) != tag {
            return -1.0;
        }
        let pending = self.pending.load(Acquire);
        let end = self.last.load(Relaxed);
        if self.tag.load(Acquire) != tag {
            return -1.0;
        }
        let end = if pending != 0 {
            cb
        } else if end != 0 {
            end as f64 / 1e9
        } else {
            return -1.0;
        };
        end.max(queued) + present - wake
    }
}

struct Tick {
    cb: f64,
    gap: f64,
    number: u64,
    time: f64,
    target: f64,
    period: f64,
    woke: bool,
    drain_end: bool,
    hold: bool,
    update: Id,
}

impl Tick {
    // Run the bounded 60 Hz late latch only on an empty queue. A standing
    // frame goes out in order until an acquire drains the queue again.
    unsafe fn latch(&self, st: &Shared, clock: &mut Clock, active: bool) -> bool {
        unsafe {
            clock.woken += u64::from(self.woke);
            let late = (*st.link_latch_late_gpu).load(SeqCst);
            let missed = late != clock.seen_late;
            clock.seen_late = late;
            if !active {
                *st.link_latch_health = Health::default();
                return false;
            }
            let room = send!(self.update, c"targetTimestamp"; f64) - self.cb;
            let drain = &*st.link_drain;
            let fresh = drain.active != 0 && drain.held < GIVE_UP;
            let exit = nvn_link_latch_check(
                st.link_latch_health,
                self.gap,
                self.period,
                i32::from(missed),
                i32::from(fresh),
            ) != 0;
            if exit {
                *st.link_latch_misses = GIVE_UP;
                *st.link_latch_exits += 1;
            }
            clock.sample(st, room);
            if self.woke {
                clock.wakes[1] = clock.wakes[0];
                clock.wakes[0] = Wake { at: self.cb, room };
            }
            if exit || !self.woke || self.hold || *st.pq_read != *st.pq_in {
                return false;
            }
            let wait = nvn_link_latch_wait(
                self.cb,
                self.cb + room,
                self.period,
                *st.link_latch_misses,
                clock.woken,
                i32::from(self.drain_end),
            );
            if wait <= 0.0 {
                return false;
            }
            let input = *st.pq_in;
            let deadline = feo_late_deadline((wait * 1e9) as u64);
            while st.pq_in.read() == input {
                if feo_late_expired(0, deadline) != 0 {
                    break;
                }
            }
            if *st.pq_in > input {
                *st.link_latched += 1;
                *st.link_latch_misses = 0;
                true
            } else {
                *st.link_latch_out += 1;
                *st.link_latch_misses = (*st.link_latch_misses).wrapping_add(1);
                false
            }
        }
    }

    unsafe fn drain(&self, st: &Shared, item: &Item, dropped: bool, wake: Wake, present: f64) {
        unsafe {
            if !st.drain_on() {
                return;
            }
            let gpu = if item.event != 0 || wake.at < 0.0 {
                -1.0
            } else {
                feo_gpu_frames[(item.frame & 1023) as usize].lead(
                    item.frame.wrapping_add(1),
                    item.queued,
                    self.cb,
                    wake.at,
                    present,
                )
            };
            let lead = if wake.at < 0.0 {
                -1.0
            } else {
                item.queued - wake.at
            };
            let ok = !dropped && mtl_snap_on() == 0;
            let request = nvn_link_drain_next(
                st.link_drain,
                self.cb,
                self.cb - item.queued,
                self.period,
                (*st.link_blocked_ns).load(SeqCst) as f64 / 1e9,
                i32::from(ok),
                lead,
                gpu,
                wake.room,
            );
            if request != 0 {
                (*st.link_drain_req).store(request, SeqCst);
            }
            if request & DRAIN_LATCH != 0 {
                *st.link_latch_misses = 0;
            }
        }
    }

    unsafe fn display_owed(&self, st: &Shared, clock: &mut Clock, queue: Lock) -> Option<Lock> {
        unsafe {
            if *st.fg_owed == 0
                || (self.number < *st.fg_owe_tick && self.time < *st.fg_owe_at - 0.002)
            {
                return Some(queue);
            }
            let newer = !self.hold && *st.pq_read != *st.pq_in;
            let item = st.fg_owe.read();
            let ticket = *st.fg_owe_tk;
            (*st.fg_owe).source = null_mut();
            *st.fg_owed = 0;
            if newer || st.suspended() {
                drop(Held(item.source));
                *st.fg_late += 1;
                return Some(queue);
            }
            *st.fg_shown += 1;
            if (*st.fg_shown).is_multiple_of(1800) {
                log!(
                    "frame generation on the display link: %llu generated frames shown, each followed by its present's own picture; %llu of those skipped for a newer present; presents shown without theirs while frames dropped: %llu late or after a late one, %llu taken over dropped ones or after them",
                    *st.fg_shown,
                    *st.fg_late,
                    *st.fg_paused_late,
                    *st.fg_paused_behind
                );
            }
            (*st.link_presenting).fetch_add(1, SeqCst);
            drop(queue);
            *st.fg_owing = 1;
            let start = now_ns();
            let alloc = *st.present_alloc_wait_ns;
            {
                let _pool = Pool::push();
                let source = Held(item.source);
                if !st.suspended() && !source.0.is_null() {
                    let drawable = send!(self.update, c"drawable"; Id);
                    (st.present)(
                        source.0,
                        item.serial,
                        0.0,
                        item.frame,
                        ticket,
                        item.crop.as_ptr(),
                        item.event,
                        item.flags,
                        drawable,
                        self.target,
                        0.0,
                        item.snapshot,
                        0,
                        null_mut(),
                    );
                }
            }
            *st.fg_owing = 0;
            let queue = Lock::take(st.pq_mu);
            (*st.link_presenting).fetch_sub(1, SeqCst);
            (st.catchup)();
            if st.suspended() {
                st.wake();
            }
            drop(queue);
            clock.slow_note(
                c"a picture after its generated frame",
                0,
                now_ns() - start,
                *st.present_alloc_wait_ns - alloc,
            );
            None
        }
    }
}

impl Item {
    // Skipping a queued frame suppresses generation until three consecutive
    // takes are on time. The real picture is still presented immediately.
    unsafe fn check_steady(&mut self, st: &Shared, behind: bool) {
        unsafe {
            let late = take(&mut *st.fg_starved) != 0;
            *st.fg_steady = if behind || late {
                0
            } else {
                (*st.fg_steady).wrapping_add(1)
            };
            if self.generated != 0 && *st.fg_steady < STEADY {
                self.generated = 0;
                drop(Held(take(&mut self.generated_source)));
                if behind {
                    *st.fg_paused_behind += 1;
                } else {
                    *st.fg_paused_late += 1;
                }
            }
        }
    }

    unsafe fn display(
        &mut self,
        st: &Shared,
        ticket: u64,
        generated: bool,
        tick: Option<&Tick>,
        latched: bool,
    ) -> bool {
        unsafe {
            let _pool = Pool::push();
            let source = if generated {
                Held(take(&mut self.generated_source))
            } else {
                drop(Held(take(&mut self.generated_source)));
                Held(take(&mut self.source))
            };
            let pin = if self.serial < EXTERNAL {
                self.serial
            } else {
                0
            };
            let mut handed = 0;
            let submitted = !st.suspended()
                && (tick.is_some() || (*st.gfx_teardown).load(SeqCst) == 0)
                && !source.0.is_null()
                && {
                    let (drawable, target, latch) = if let Some(tick) = tick {
                        let drawable = send!(tick.update, c"drawable"; Id);
                        let latch = if latched {
                            send!(tick.update, c"targetTimestamp"; f64)
                        } else {
                            0.0
                        };
                        (drawable, tick.target, latch)
                    } else {
                        (null_mut(), 0.0, 0.0)
                    };
                    let serial = if generated {
                        self.generated
                    } else {
                        self.serial
                    };
                    (st.present)(
                        source.0,
                        serial,
                        self.period,
                        self.frame,
                        ticket,
                        self.crop.as_ptr(),
                        self.event,
                        self.flags,
                        drawable,
                        target,
                        latch,
                        self.snapshot,
                        pin,
                        &mut handed,
                    ) != 0
                };
            if pin != 0 && handed == 0 {
                mtl_tex_unpin(pin);
            }
            submitted
        }
    }
}

unsafe fn fifo() -> bool {
    static FIFO: OnceLock<bool> = OnceLock::new();
    *FIFO.get_or_init(|| unsafe {
        let on = enabled(c"DM_PRESENT_FIFO");
        log!(
            "display link: %s",
            if on {
                c"frames in order, at most one behind"
            } else {
                c"the newest frame each tick (DM_PRESENT_FIFO=0)"
            }
            .as_ptr()
        );
        on
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_link_update(update: Id) {
    static mut CLOCK: Clock = Clock::NEW;
    unsafe {
        let cb = CACurrentMediaTime();
        let st = &feo_m8_link;
        let queue = Lock::take(st.pq_mu);
        // A rejected tick must not reset the watchdog.
        if !st.accepts() {
            return;
        }
        *st.link_probe_at = 0;
        if *st.stall_t0 != 0 {
            let since = dm_focus_in_since();
            let now = now_ns();
            let start = take(&mut *st.stall_t0);
            log!(
                "display link recovered: stalled %.0f ms (%.0f ms of it active), fallback dropped %llu frames (stall #%llu)",
                now.wrapping_sub(start) as f64 / 1e6,
                now.wrapping_sub(start.max(since)) as f64 / 1e6,
                *st.stall_drop,
                *st.stall_n
            );
        }
        drop(queue);

        let state = &raw mut CLOCK;
        let clock = &mut *state;
        let vp = f64::from_bits((*st.link_vperiod).load(Acquire));
        let half = f64::from_bits((*st.link_vhalf).load(Relaxed));
        let target = send!(update, c"targetPresentationTimestamp"; f64);
        let Some(time) = clock.count(target, vp, half) else {
            return;
        };
        let rate = mtl_link_rate();
        let period = nvn_link_tick_period(
            rate,
            vp,
            front_screen_max_fps(),
            front_screen_variable_refresh(),
        );
        let gap = clock.note_tick(cb);
        let link = Lock::take(st.link_mu);
        (*st.link_tick_ns).store(now_ns(), Relaxed);
        *st.link_tick_n += 1;
        let number = *st.link_tick_n;
        let woke = *st.link_waiter != 0 && number >= *st.link_waiter;
        let drain_end = woke && *st.link_waiter_end != 0;
        pthread_cond_broadcast(st.link_cv);
        drop(link);

        // Publishing the tick released the queue lock. Rescue or a mode
        // change may have transferred ownership during that interval.
        let queue = Lock::take(st.pq_mu);
        if !st.accepts() {
            fg_owe_clear_locked();
            return;
        }
        let hold = held(number, time, *st.link_hold_tick, *st.link_hold_until);
        let tick = Tick {
            cb,
            gap,
            number,
            time,
            target,
            period,
            woke,
            drain_end,
            hold,
            update,
        };
        let Some(queue) = tick.display_owed(st, clock, queue) else {
            return;
        };
        let latch =
            st.latch_on() && rate == 60 && mtl_snap_on() == 0 && mtl_link_screen_slow(rate) == 0;
        let latched = tick.latch(st, clock, latch);
        if *st.pq_read == *st.pq_in || st.suspended() {
            (*st.link_latch_health).prev = 0;
            *st.link_empty += 1;
            if *st.pq_read == *st.pq_in && !hold {
                *st.fg_starved = 1;
            }
            return;
        }
        if hold {
            (*st.link_latch_health).prev = 0;
            *st.link_held += 1;
            return;
        }
        let first = *st.pq_read + 1;
        let newest = *st.pq_in;
        let fifo = fifo();
        let slow = period_screen_slow((*st.slot(newest)).period) != 0;
        let ticket = choose_ticket(first, newest, fifo, slow);
        let mut item = st.take_slot(ticket);
        *st.link_it_tin = item.queued;
        let present_gpu = *st.present_gpu_s;
        item.check_steady(st, ticket > first);
        *st.pq_read = ticket;
        (*st.link_presenting).fetch_add(1, SeqCst);
        st.drop_range(first, ticket);
        *st.pq_done = (*st.pq_done).max(ticket - 1);
        nvn_link_history_put(st.present_history, clock.history(ticket, target));
        st.wake();
        drop(queue);

        // The acquire distributes fractional ticks. Hold only the whole
        // ticks, accounting for the period's truncation to a nanosecond.
        let ticks = ((item.period + 1e-9) / period).floor();
        if !slow {
            let wake = if latch && ticks < 2.0 {
                clock.before(item.queued)
            } else {
                Wake::NONE
            };
            tick.drain(st, &item, ticket > first, wake, present_gpu);
        }
        let wait = now_ns();
        st.wait_source(&item);
        let start = now_ns();
        let alloc = *st.present_alloc_wait_ns;
        let generated = item.generated != 0 && !item.generated_source.is_null() && ticks >= 2.0;
        let submitted = item.display(st, ticket, generated, Some(&tick), latched);

        (*st.link_latch_health).prev = i32::from(submitted && latched);
        *st.link_hold_until = if submitted && ticks >= 2.0 {
            time + ticks * period
        } else {
            0.0
        };
        *st.link_hold_tick = if *st.link_hold_until > 0.0 {
            number.wrapping_add(ticks as u64)
        } else {
            0
        };
        let mut release = null_mut();
        let queue = Lock::take(st.pq_mu);
        (*st.link_presenting).fetch_sub(1, SeqCst);
        if generated {
            if submitted && !st.suspended() {
                fg_owe_clear_locked();
                st.fg_owe.write(item);
                *st.fg_owe_tk = ticket;
                *st.fg_owe_at = time + ticks * period / 2.0;
                *st.fg_owe_tick = number.wrapping_add((ticks / 2.0).ceil() as u64);
                *st.fg_owed = 1;
            } else {
                release = item.source;
            }
        }
        if !submitted {
            *st.pq_done = (*st.pq_done).max(ticket);
        }
        (st.catchup)();
        if !submitted || st.suspended() {
            st.wake();
        }
        drop(queue);
        drop(Held(release));
        clock.slow_note(
            if generated {
                c"a generated frame"
            } else {
                c"a present"
            },
            start - wait,
            now_ns() - start,
            *st.present_alloc_wait_ns - alloc,
        );
    }
}

// A backgrounded display link can stop calling back altogether. Drop the
// frames it has not taken, then wait for submitted GPU work only.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_drop_for_suspend() {
    unsafe {
        let st = &feo_m8_link;
        let _queue = Lock::take(st.pq_mu);
        fg_owe_clear_locked();
        if *st.link_owns_layer != 0 {
            let dropped = drop_queued_presents_locked();
            while st.pq_inflight.read() != 0 {
                st.wait();
            }
            *st.pq_done = (*st.pq_done).max(*st.pq_in);
            st.wake();
            if dropped != 0 {
                log!(
                    "entering the background: dropping %llu queued frames not yet displayed (the display link does not fire in the background)",
                    dropped
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_present_suspended(on: i32) {
    unsafe {
        let st = &feo_m8_link;
        (*st.present_suspended).store(i32::from(on != 0), SeqCst);
        if on != 0 {
            (st.keep_wake)();
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_drop_queued_presents() {
    unsafe {
        let st = &feo_m8_link;
        let _queue = Lock::take(st.pq_mu);
        fg_owe_clear_locked();
        drop_queued_presents_locked();
        st.wake();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_suspend_wait() {
    unsafe {
        let st = &feo_m8_link;
        let queue = Lock::take(st.pq_mu);
        while (*st.link_presenting).load(SeqCst) != 0
            || *st.classic_busy != 0
            || *st.pq_inflight != 0
        {
            st.wait();
        }
        *st.pq_done = *st.pq_in;
        st.wake();
        drop(queue);
        // Each copy precedes a counted present. Only now is the ring idle.
        if feo_m8_has_present_queue() != 0 && st.suspended() {
            (st.free_ring)();
        }
    }
}

unsafe extern "C" fn present_main(_: Id) -> Id {
    unsafe {
        let st = &feo_m8_link;
        pthread_setname_np(c"nvn-present".as_ptr());
        pthread_set_qos_class_self_np(INTERACTIVE, 0);
        let mut qos = 0;
        let mut relative = 0;
        pthread_get_qos_class_np(pthread_self(), &mut qos, &mut relative);
        (*st.present_qos).store(qos, SeqCst);
        loop {
            let queue = Lock::take(st.pq_mu);
            while (*st.pq_read == *st.pq_in || *st.link_owns_layer != 0 || st.suspended())
                && *st.present_stop == 0
            {
                st.wait();
            }
            if *st.present_stop != 0 {
                break;
            }
            let first = *st.pq_read + 1;
            let newest = *st.pq_in;
            let ticket = if newest > first && period_screen_slow((*st.slot(newest)).period) != 0 {
                st.drop_range(first, newest);
                newest
            } else {
                first
            };
            *st.pq_read = ticket;
            let mut item = st.take_slot(ticket);
            *st.classic_busy = 1;
            fg_owe_clear_locked();
            drop(queue);
            st.wait_source(&item);
            let submitted = item.display(st, ticket, false, None, false);
            let queue = Lock::take(st.pq_mu);
            *st.classic_busy = 0;
            if !submitted {
                *st.pq_done = (*st.pq_done).max(ticket);
            }
            (st.catchup)();
            st.wake();
            drop(queue);
            if !submitted {
                (st.seen)(ticket, -1.0);
            }
        }
    }
    null_mut()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_qos() -> u32 {
    unsafe { (*feo_m8_link.present_qos).load(SeqCst) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn present_start() {
    unsafe {
        let st = &feo_m8_link;
        if *st.present_started == 0 {
            if pthread_create(st.present_th, null(), present_main, null_mut()) != 0 {
                log!("FATAL cannot start the present thread");
                std::process::abort();
            }
            *st.present_started = 1;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_discard(on: i32) {
    unsafe {
        let st = &feo_m8_link;
        (*st.present_discard).store(i32::from(on != 0), SeqCst);
        if on != 0 {
            feo_m8_drop_for_suspend();
            (st.keep_wake)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_ticks_choose_nearest_physical_refresh() {
        for mode in 1..=3 {
            let wanted = rate(mode);
            for hz in 1..=360 {
                let (r, period) = range(mode, hz);
                if hz <= wanted || hz % wanted == 0 {
                    assert_eq!(period, 0.0);
                    assert_eq!(r.preferred, wanted as f32);
                    assert_eq!(r.min, wanted.min(60) as f32);
                    continue;
                }
                assert_eq!(
                    (r.min, r.max, r.preferred),
                    (wanted as f32, hz as f32, hz as f32)
                );
                let half = 0.5 / f64::from(hz);
                let mut clock = Clock::NEW;
                let mut n = 0;
                for refresh in 0..=hz {
                    let target = f64::from(refresh) / f64::from(hz);
                    if let Some(slot) = clock.count(target, period, half) {
                        assert!((target - slot).abs() <= half + 1e-12);
                        assert!((slot - f64::from(n) / f64::from(wanted)).abs() < 1e-12);
                        n += 1;
                    }
                }
                assert_eq!(n, wanted + 1);
                // A stall starts a fresh clock, without catching up.
                assert_eq!(clock.count(2.0, period, half), Some(2.0));
            }
        }
    }

    #[test]
    fn fifo_merges_only_older_backlog_and_hold_ends_on_either_clock() {
        for first in 1..=256 {
            for depth in 1..=8 {
                let last = first + depth - 1;
                let keep = choose_ticket(first, last, true, false);
                assert_eq!(keep - first, u64::saturating_sub(depth, 2));
                assert_eq!(choose_ticket(first, last, true, true), last);
                assert_eq!(choose_ticket(first, last, false, false), last);
                let end = first as f64 / 60.0;
                assert!(held(first - 1, end - 0.0021, first, end));
                assert!(!held(first - 1, end - 0.002, first, end));
                assert!(!held(first, end - 0.003, first, end));
            }
        }
    }

    #[test]
    fn gpu_lead_requires_matching_tag_and_accounts_for_pending_frames() {
        let timing = GpuTiming {
            tag: AtomicU64::new(0),
            elapsed: AtomicU64::new(0),
            first: AtomicU64::new(0),
            last: AtomicU64::new(0),
            commit: AtomicU64::new(0),
            samples: [const { [const { AtomicU64::new(0) }; 2] }; 32],
            count: AtomicU32::new(0),
            pending: AtomicI32::new(0),
        };
        for tag in 1..=512 {
            let lead = || timing.lead(tag, 0.5, 1.0, 0.25, 0.125);
            assert_eq!(lead(), -1.0);
            timing.tag.store(tag, Release);
            timing.last.store(0, Relaxed);
            assert_eq!(lead(), -1.0);
            timing.pending.store(1, Release);
            assert_eq!(lead(), 0.875);
            let end = tag * 2_000_000;
            timing.last.store(end, Relaxed);
            timing.pending.store(0, Release);
            assert_eq!(lead(), (end as f64 / 1e9).max(0.5) + 0.125 - 0.25);
        }
    }
}
