// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The presenting thread and display link take turns owning the drawable.
//! Queue state is shared with the display link, the GPU feedback thread and
//! teardown. Never borrow it across a condition wait or an asynchronous call.
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{addr_of_mut, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{
            AtomicBool, AtomicI32, AtomicU64,
            Ordering::{Acquire, Relaxed, SeqCst},
        },
    },
};

type Id = *mut c_void;
type Text = *const c_char;
type Slot = *mut Id;
type Word = *mut u64;
type Int = *mut i32;
type Flag = *const AtomicI32;
type Counter = *const AtomicU64;
type Crop = *const i32;
const RING: usize = 1024;
const AUTO: i32 = -1;
const EXTERNAL: u64 = 1 << 62;
const CLOCK_UPTIME_RAW: u32 = 8;
const NS: f64 = 1e9;
const MS: f64 = 1e6;
const MIB: f64 = 1048576.0;

#[repr(C)]
struct CopySlot {
    texture: Id,
    view: Id,
    cb: Id,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Shot {
    frame: u64,
    path: [c_char; 1024],
}

#[repr(C)]
struct State {
    mu: Id,
    cv: Id,
    red: Flag,
    history: Id,
    recorded: Counter,
    shown: Counter,
    seen: Counter,
    waits: Counter,
    wait_ns: Counter,
    timeouts: Counter,
    drawable: Counter,
    stall: Counter,
    hold_v: Counter,
    drained: Counter,
    late: Counter,
    frame: Counter,
    suspended: Flag,
    lost: Flag,
    presenting: Flag,
    capture: Flag,
    depth: Int,
    classic: Int,
    inflight: Int,
    owing: Int,
    used_q4: Int,
    tin: *mut f64,
    duration: *mut f64,
    enqueue: *mut f64,
    frames: Word,
    count: Word,
    serial: Word,
    done: Word,
    read: Word,
    fences: Word,
    completed: Word,
    alloc_wait: Word,
    fg_shown: Word,
    tick: Word,
    empty: Word,
    held: Word,
    dropped: Word,
    latched: Word,
    latch_out: Word,
    dev: Slot,
    q4: Slot,
    pq4: Slot,
    snap: Slot,
    ext: Slot,
    hold: Slot,
    pring_ev: Slot,
    pres_ev: Slot,
    ring: *mut CopySlot,
    alloc: Slot,
    cb: Slot,
    uv: Slot,
    retire: Slot,
    shot_mu: Id,
    shots: *mut Shot,
    shot_count: Int,
    start: Word,
    first: Word,
    libs: Word,
    lib_ns: Word,
    psos: Word,
    pso_ns: Word,
    shaders: Word,
    rps: Word,
    cps: Word,
    bytes: Word,
    uploads: Word,
    reuploads: Word,
    up_ns: Word,
}

#[repr(C)]
#[derive(Default)]
struct LinkTime {
    n: u64,
    target: f64,
    lead: f64,
    gap: f64,
    ticks: i32,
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

#[link(name = "objc")]
unsafe extern "C" {
    #[link_name = "feo_m8_display_present"]
    static S: State;
    fn objc_msgSend();
    fn sel_registerName(name: Text) -> Id;
    fn objc_getClass(name: Text) -> Id;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn objc_storeStrong(slot: Slot, obj: Id);
    fn pthread_mutex_lock(m: Id) -> i32;
    fn pthread_mutex_unlock(m: Id) -> i32;
    fn pthread_cond_wait(cv: Id, m: Id) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn now_ns() -> u64;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn nanosleep(ts: *const [i64; 2], rem: *mut [i64; 2]) -> i32;
}
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayCopyDisplayMode(id: u32) -> *const c_void;
    fn CGDisplayModeGetRefreshRate(mode: *const c_void) -> f64;
    fn CGDisplayModeRelease(mode: *const c_void);
    fn getenv(key: Text) -> *mut c_char;
    fn dlsym(handle: Id, key: Text) -> Id;
    fn atoi(s: Text) -> i32;
    fn atol(s: Text) -> i64;
    fn snprintf(out: *mut c_char, size: usize, fmt: Text, ...) -> i32;
    fn sscanf(s: Text, fmt: Text, ...) -> i32;
    fn fopen(s: Text, mode: Text) -> Id;
    fn fprintf(file: Id, fmt: Text, ...) -> i32;
    fn fflush(file: Id) -> i32;
    fn dm_log(fmt: Text, ...);
    fn nvn_present_history_get(h: Id, n: u64) -> f64;
    fn nvn_present_history_put(h: Id, n: u64, t: f64);
    fn nvn_present_history_pacing(h: Id, n: u64, since: u64, a: *mut f64, b: *mut f64);
    fn nvn_queue_history_get(h: Id, n: u64, ms: *mut f64) -> i32;
    fn nvn_queue_history_put(h: Id, n: u64, ms: f64);
    fn nvn_link_history_get(h: Id, n: u64, out: *mut LinkTime) -> i32;
    fn front_metal_layer() -> Id;
    fn front_screen_builtin() -> i32;
    fn front_fullscreen() -> i32;
    fn front_picture_shape(w: i32, h: i32);
    fn front_mac_present_queue_want(
        mode: i32,
        mac: i32,
        full: i32,
        builtin: i32,
        opaque: i32,
        external: i32,
        ab: i32,
    ) -> i32;
    fn gpu_time_valid(start: f64, end: f64) -> i32;
    fn mtl_tex_unpin(serial: u64);
    fn feo_present_shape(w: *mut f64, h: *mut f64);
    fn feo_present_crop(w: usize, h: usize, crop: Crop, rect: *mut usize) -> i32;
    fn feo_present_raw_pf(format: usize) -> usize;
}
unsafe extern "C-unwind" {
    fn feo_m8_display_flags(flags: u32);
    fn feo_m8_display_pass(serial: u64);
    fn feo_m8_display_boot() -> i32;
    fn feo_m8_display_keep(period: f64);
    fn feo_m8_display_add(obj: Id);
    fn feo_m8_display_remove(obj: Id);
    fn feo_m8_display_res_commit();
    fn feo_m8_display_order(cb: Id);
    fn feo_m8_display_end(cb: Id, set: Id);
    fn feo_m8_display_retire(objects: Id);
    fn feo_m8_display_lost(error: Id, site: Text);
    fn feo_m8_display_mode() -> i32;
    fn feo_m8_display_sw(m: i32) -> i32;
    fn feo_m8_display_ensure() -> i32;
    fn feo_m8_display_snap(snapshot: u64, seq: u64);
    fn feo_m8_display_visibility() -> usize;
    fn feo_m8_display_fg() -> i32;
    fn feo_m8_display_finish();
    fn feo_m8_display_shot(src: Id, path: Text, crop: Crop);
    fn feo_m8_display_grab(src: Id, crop: Crop, layer: Id);
    fn feo_m8_display_capture(src: Id, crop: Crop);
    fn feo_m8_display_layer(pf: usize);
    fn feo_m8_display_pso(src: usize, dst: usize);
    fn feo_m8_display_encode(cb: Id, src: Id, dst: Id, crop: Crop, uv: Id) -> i32;
    fn feo_m8_display_read_cb() -> Id;
    fn feo_m8_display_readback(cb: Id, rb: Id, w: usize, h: usize, n: u64);
    fn feo_m8_display_copy_commit(cb: Id, ticket: u64);
    fn feo_m8_display_submit(queue: Id, cb: Id, src: Id, job: Submission);
    fn feo_m8_display_receipt(drawable: Id, ticket: u64);
}

// On arm64, NSUInteger and Metal options are machine words, BOOL is a
// byte and the message send ABI passes large structs by address.
macro_rules! send {
    ($obj:expr, $name:literal $(, $ty:ty => $arg:expr)*; $ret:ty) => {{
        static SELECTOR: OnceLock<usize> = OnceLock::new();
        let sel = *SELECTOR.get_or_init(|| sel_registerName($name.as_ptr()) as usize) as Id;
        let invoke: unsafe extern "C-unwind" fn(Id, Id $(,$ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($obj,sel $(,$arg)*)
    }}
}
macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$fmt,"\0").as_ptr().cast() $(,$arg)*)
    };
}
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}
struct Lock(Id);
impl Lock {
    unsafe fn take(mu: Id) -> Self {
        unsafe {
            pthread_mutex_lock(mu);
        }
        Self(mu)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_presented_time(n: u64) -> f64 {
    unsafe { nvn_present_history_get(S.history, n) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_frame_pacing_times(n: u64, since: u64, a: *mut f64, b: *mut f64) {
    unsafe { nvn_present_history_pacing(S.history, n, since, a, b) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_recorded(frame: u64) {
    unsafe {
        (*S.recorded).fetch_max(frame, SeqCst);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_link_tick(
    n: u64,
    target: *mut f64,
    lead: *mut f64,
    ticks: Int,
    gap: *mut f64,
) -> i32 {
    let mut entry = LinkTime::default();
    unsafe {
        if nvn_link_history_get(S.history, n, &mut entry) == 0 {
            return 0;
        }
        *target = entry.target;
        *lead = entry.lead;
        *ticks = entry.ticks;
        *gap = entry.gap;
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_queue_ms(n: u64, ms: *mut f64) -> i32 {
    unsafe { nvn_queue_history_get(S.history, n, ms) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_drawable_ns_take() -> u64 {
    unsafe { (*S.drawable).swap(0, SeqCst) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_display_hz() -> i32 {
    unsafe {
        if front_metal_layer().is_null() {
            return 0;
        }
        let mode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if mode.is_null() {
            return 0;
        }
        let hz = CGDisplayModeGetRefreshRate(mode);
        CGDisplayModeRelease(mode);
        (hz + 0.5) as i32
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_test_stall(ns: u64) {
    unsafe { (*S.stall).store(ns, SeqCst) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_test_hold(ev: Id, value: u64) {
    unsafe {
        if ev.is_null() {
            (*S.hold_v).store(0, SeqCst);
        }
        objc_storeStrong(S.hold, ev);
        if !ev.is_null() {
            (*S.hold_v).store(value, SeqCst);
        }
    }
}

// Sort in place in O(n log n) once per window. The previous insertion sort
// on the GPU feedback path ran while the queue lock was held.
struct Window<const N: usize> {
    samples: [f64; N],
    next: usize,
}
impl<const N: usize> Window<N> {
    const fn new() -> Self {
        Self {
            samples: [0.; N],
            next: 0,
        }
    }
    fn push(&mut self, sample: f64) -> bool {
        self.samples[self.next] = sample;
        self.next += 1;
        if self.next != N {
            return false;
        }
        self.next = 0;
        self.samples.sort_unstable_by(f64::total_cmp);
        true
    }
}
struct ScreenStats {
    latency: Window<300>,
    lag: Window<300>,
    waits: u64,
    ns: u64,
    timeouts: u64,
}
static SCREEN: Mutex<ScreenStats> = Mutex::new(ScreenStats {
    latency: Window::new(),
    lag: Window::new(),
    waits: 0,
    ns: 0,
    timeouts: 0,
});
#[unsafe(no_mangle)]
unsafe extern "C" fn pres_seen_frame(frame: u64) {
    unsafe {
        (*S.shown).fetch_max(frame, SeqCst);
        let _lock = Lock::take(S.mu);
        pthread_cond_broadcast(S.cv);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pres_seen(ticket: u64, time: f64) {
    unsafe {
        (*S.seen).fetch_max(ticket, SeqCst);
        let i = ticket as usize % RING;
        pres_seen_frame(*S.frames.add(i));
        let start = *S.tin.add(i);
        if !(time > 0. && start > 0. && time >= start) {
            return;
        }
        let lag = (CACurrentMediaTime() - time) * 1e3;
        let mut s = SCREEN.lock().unwrap();
        s.lag.push(lag);
        if !s.latency.push((time - start) * 1e3) {
            return;
        }
        let n = (*S.waits).load(SeqCst);
        let ns = (*S.wait_ns).load(SeqCst);
        let to = (*S.timeouts).load(SeqCst);
        let lat = &s.latency.samples;
        log!(
            "present: game enqueue to screen p50 %.1f ms, p95 %.1f, max %.1f over 300 frames shown (ticket %llu); waits for the screen at acquire (DM_PRESENT_DEPTH %d): %llu, %.2f ms a frame, %llu timed out; presented handlers run %.1f ms (p50) / %.1f (p95) after the frame reached the screen",
            lat[149],
            lat[284],
            lat[299],
            ticket,
            *S.depth,
            n.wrapping_sub(s.waits),
            ns.wrapping_sub(s.ns) as f64 / MS / 300.,
            to.wrapping_sub(s.timeouts),
            s.lag.samples[149],
            s.lag.samples[284]
        );
        s.waits = n;
        s.ns = ns;
        s.timeouts = to;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_display_shown(ticket: u64, time: f64) {
    unsafe {
        nvn_present_history_put(S.history, ticket, if time > 0. { time } else { -2. });
        pres_seen(ticket, time);
    }
}
unsafe fn lead_stats(target: f64) {
    static WINDOWS: Mutex<(Window<300>, Window<300>)> = Mutex::new((Window::new(), Window::new()));
    unsafe {
        let now = CACurrentMediaTime();
        let start = *S.enqueue;
        let mut w = WINDOWS.lock().unwrap();
        w.0.push((target - now) * 1e3);
        if !w.1.push(if start > 0. {
            (target - start) * 1e3
        } else {
            0.
        }) {
            return;
        }
        let (a, b) = (&w.0.samples, &w.1.samples);
        log!(
            "display link up to tick %llu: ticks 300, presents %llu, empty ticks %llu (held for the present interval %llu), old frames dropped by merging %llu; submission ahead of target display p50 %.3f ms / min %.3f ms; game enqueue to target display p50 %.3f ms / min %.3f / max %.3f ms; standing frames drained %llu times; late latch took %llu presents, timed out %llu times",
            *S.tick,
            *S.count,
            *S.empty,
            *S.held,
            *S.dropped,
            a[149],
            a[0],
            b[149],
            b[0],
            b[299],
            (*S.drained).load(SeqCst),
            *S.latched,
            *S.latch_out
        );
    }
}
fn update_gpu(duration: &mut f64, samples: &mut Window<600>, seconds: f64) -> bool {
    if !(seconds > 0. && seconds < 1.) {
        return false;
    }
    *duration = if *duration > 0. {
        *duration * 0.75 + seconds * 0.25
    } else {
        seconds
    };
    samples.push(seconds * 1e3)
}
unsafe fn gpu_note(seconds: f64, fx: usize) {
    // Only touched under the renderer queue mutex.
    static mut TIMES: [Window<600>; 2] = [Window::new(), Window::new()];
    unsafe {
        let windows = &raw mut TIMES;
        let window = &mut (*windows)[fx];
        if update_gpu(&mut *S.duration, window, seconds) {
            let a = &window.samples;
            let path = if fx != 0 {
                c"through MetalFX"
            } else {
                c"through the bilinear pass"
            };
            log!(
                "present command buffer GPU time over 600 presents %s: p50 %.3f ms, p95 %.3f ms, max %.3f ms",
                path.as_ptr(),
                a[299],
                a[569],
                a[599]
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_display_drain() {
    unsafe {
        let _lock = Lock::take(S.mu);
        while S.inflight.read() != 0 {
            pthread_cond_wait(S.cv, S.mu);
        }
    }
}
fn can_catch_up(inflight: i32, classic: i32, presenting: i32, done: u64, read: u64) -> bool {
    inflight == 0 && classic == 0 && presenting == 0 && done < read
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pq_done_catchup_locked() {
    unsafe {
        if can_catch_up(
            *S.inflight,
            *S.classic,
            (*S.presenting).load(SeqCst),
            *S.done,
            *S.read,
        ) {
            *S.done = *S.read;
            pthread_cond_broadcast(S.cv);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_error(error: Id, signal: u64, copy: i32) {
    static LOCKS: [Mutex<()>; 2] = [Mutex::new(()), Mutex::new(())];
    unsafe {
        let site = if copy != 0 {
            c"present copy"
        } else {
            c"display"
        };
        let desc = send!(error,c"description";Id);
        log!(
            "[RED] %s command buffer error: %s",
            site.as_ptr(),
            send!(desc,c"UTF8String";Text)
        );
        feo_m8_display_lost(error, site.as_ptr());
        // Failed command buffers can lose their GPU signal. Only raise
        // the event after failure so earlier GPU signals cannot lower it.
        let event = if copy != 0 { *S.pring_ev } else { *S.pres_ev };
        if signal != 0 && !event.is_null() {
            let _lock = LOCKS[usize::from(copy != 0)].lock().unwrap();
            if send!(event,c"signaledValue";u64) < signal {
                send!(event,c"setSignaledValue:",u64=>signal;());
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_display_completed(
    job: Submission,
    feedback: Id,
    committed: f64,
) {
    unsafe {
        let error = send!(feedback,c"error";Id);
        let start = send!(feedback,c"GPUStartTime";f64);
        let end = send!(feedback,c"GPUEndTime";f64);
        if job.fx >= 0 {
            if error.is_null() && gpu_time_valid(start, end) != 0 && start >= committed {
                nvn_queue_history_put(S.history, job.ticket, (start - committed) * 1e3);
            }
            if job.latch > 0. && end > job.latch {
                (*S.late).fetch_add(1, SeqCst);
            }
        }
        if !error.is_null() {
            feo_m8_display_error(error, job.signal, 0);
        }
        // Release the texture before publishing completion. Waiters may
        // immediately retire or overwrite its storage.
        if job.pin != 0 {
            mtl_tex_unpin(job.pin);
        }
        let retire = {
            let _lock = Lock::take(S.mu);
            *S.done = (*S.done).max(job.ticket);
            let completed = S.completed.add(job.slot);
            *completed = (*completed).max(job.ticket);
            *S.inflight -= 1;
            pq_done_catchup_locked();
            pthread_cond_broadcast(S.cv);
            let retire = if *S.inflight == 0 && send!(*S.retire,c"count";usize) != 0 {
                // Transfer the ARC slot's ownership to the local value.
                Some(Owned(S.retire.replace(null_mut())))
            } else {
                None
            };
            if job.fx >= 0 {
                gpu_note(end - start, job.fx as usize);
            }
            retire
        };
        if let Some(array) = retire {
            feo_m8_display_retire(array.0);
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Extent(usize, usize, usize);
#[repr(C)]
#[derive(Clone, Copy)]
struct Range(usize, usize);
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Swizzle([u8; 4]);
const ORIGIN: Extent = Extent(0, 0, 0);
const LEVEL: Range = Range(0, 1);
const BLIT: usize = 1 << 28;
const ALL: usize = isize::MAX as usize;
const VIEW: usize = 16;

unsafe fn ns_string(text: Text) -> Id {
    unsafe { send!(objc_getClass(c"NSString".as_ptr()),c"stringWithUTF8String:", Text=>text;Id) }
}
unsafe fn allocate(slot: usize) {
    unsafe {
        let descriptor =
            Owned(send!(objc_getClass(c"MTL4CommandAllocatorDescriptor".as_ptr()),c"new";Id));
        let label = CString::new(format!(
            "nvn-mtl present allocator {slot} (frame generation)"
        ))
        .unwrap();
        send!(descriptor.0,c"setLabel:",Id=>ns_string(label.as_ptr());());
        let dev = *S.dev;
        let mut error = null_mut();
        let alloc = Owned(
            send!(dev,c"newCommandAllocatorWithDescriptor:error:",Id=>descriptor.0,Slot=>&mut error;Id),
        );
        let cb = Owned(send!(dev,c"newCommandBuffer";Id));
        let uv = Owned(send!(dev,c"newBufferWithLength:options:",usize=>64,usize=>0;Id));
        if alloc.0.is_null() || cb.0.is_null() || uv.0.is_null() {
            let desc = send!(error,c"localizedDescription";Id);
            log!(
                "FATAL failed to create present allocator %d: %s",
                slot as i32,
                send!(desc,c"UTF8String";Text)
            );
            std::process::abort()
        }
        objc_storeStrong(S.alloc.add(slot), alloc.0);
        objc_storeStrong(S.cb.add(slot), cb.0);
        objc_storeStrong(S.uv.add(slot), uv.0);
        feo_m8_display_add(uv.0);
        feo_m8_display_res_commit();
    }
}
fn allocator_slot(ticket: u64, owed: bool, shown: u64) -> usize {
    if owed {
        3 + (shown % 3) as usize
    } else {
        (ticket % 3) as usize
    }
}
unsafe fn reset_slot(slot: usize) -> bool {
    unsafe {
        let alloc = S.alloc.add(slot);
        if (*alloc).is_null() {
            allocate(slot);
        }
        let fence = *S.fences.add(slot);
        if fence != 0 {
            let start = now_ns();
            {
                let _lock = Lock::take(S.mu);
                while *S.completed.add(slot) < fence {
                    pthread_cond_wait(S.cv, S.mu);
                }
            }
            *S.alloc_wait = (*S.alloc_wait).wrapping_add(now_ns().wrapping_sub(start));
        }
        if (*S.suspended).load(SeqCst) != 0 {
            return false;
        }
        send!(*alloc,c"reset";());
        true
    }
}

unsafe fn clear_copy(slot: *mut CopySlot) {
    unsafe {
        feo_m8_display_remove((*slot).texture);
        objc_storeStrong(addr_of_mut!((*slot).view), null_mut());
        objc_storeStrong(addr_of_mut!((*slot).texture), null_mut());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_ring_free() {
    // All readers and writers of these three slots have drained.
    unsafe {
        let mut freed = false;
        for i in 0..3 {
            let slot = S.ring.add(i);
            if !(*slot).texture.is_null() {
                clear_copy(slot);
                freed = true;
            }
        }
        if freed {
            feo_m8_display_res_commit();
        }
    }
}
unsafe fn copy_texture(src: Id, k: usize, ticket: u64) -> Id {
    static UNUSUAL: AtomicBool = AtomicBool::new(false);
    unsafe {
        let ty = send!(src,c"textureType";usize);
        let samples = send!(src,c"sampleCount";usize);
        if ty != 2 || samples != 1 || k >= 3 {
            if !UNUSUAL.swap(true, Relaxed) {
                log!(
                    "present: a source of texture type %lu with %lu samples is presented on the game's queue",
                    ty,
                    samples
                );
            }
            return null_mut();
        }
        let sw = send!(src,c"swizzle";Swizzle);
        let pf = send!(src,c"pixelFormat";usize);
        let width = send!(src,c"width";usize);
        let height = send!(src,c"height";usize);
        let raw = feo_present_raw_pf(pf);
        let need_view = raw != 0 || sw != Swizzle([2, 3, 4, 5]);
        let view_format = if raw == 0 { pf } else { raw };
        let slot = S.ring.add(k);
        let mut texture = (*slot).texture;
        if texture.is_null()
            || send!(texture,c"width";usize) != width
            || send!(texture,c"height";usize) != height
            || send!(texture,c"pixelFormat";usize) != pf
            || (send!(texture,c"usage";usize) & VIEW != 0) != need_view
        {
            if !texture.is_null() {
                clear_copy(slot);
            }
            let d = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",usize=>pf,usize=>width,usize=>height,bool=>false;Id);
            send!(d,c"setStorageMode:",usize=>2;());
            send!(d,c"setUsage:",usize=>1|if need_view{VIEW}else{0};());
            texture = send!(*S.dev,c"newTextureWithDescriptor:",Id=>d;Id);
            if texture.is_null() {
                if (*S.red.add(180)).fetch_add(1, Relaxed) == 0 {
                    log!(
                        "[RED] present: no texture for the copy's ring slot %d (%lux%lu format %lu); presented on the game's queue",
                        k as i32,
                        width,
                        height,
                        pf
                    );
                }
                return null_mut();
            }
            // The empty ARC slot takes the +1 returned by newTexture.
            (*slot).texture = texture;
            send!(texture,c"setLabel:",Id=>ns_string(c"present copy".as_ptr());());
            feo_m8_display_add(texture);
            feo_m8_display_res_commit();
            log!(
                "present: copy ring slot %d %lux%lu format %lu",
                k as i32,
                width,
                height,
                pf
            );
        }
        let mut view = (*slot).view;
        if !need_view {
            view = texture;
            objc_storeStrong(addr_of_mut!((*slot).view), view);
        } else if view.is_null()
            || view == texture
            || send!(view,c"pixelFormat";usize) != view_format
            || send!(view,c"swizzle";Swizzle) != sw
        {
            let fresh = Owned(
                send!(texture,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",usize=>view_format,usize=>2,Range=>LEVEL,Range=>LEVEL,Swizzle=>sw;Id),
            );
            view = fresh.0;
            if view.is_null() {
                if (*S.red.add(181)).fetch_add(1, Relaxed) == 0 {
                    log!(
                        "[RED] present: no view of the copy's ring slot %d (format %lu); presented on the game's queue",
                        k as i32,
                        view_format
                    );
                }
                return null_mut();
            }
            objc_storeStrong(addr_of_mut!((*slot).view), view);
        }

        let cb = (*slot).cb;
        send!(cb,c"beginCommandBufferWithAllocator:",Id=>*S.alloc.add(k);());
        let encoder = send!(cb,c"computeCommandEncoder";Id);
        send!(encoder,c"barrierAfterQueueStages:beforeStages:visibilityOptions:",usize=>ALL,usize=>BLIT,usize=>feo_m8_display_visibility();());
        send!(encoder,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
            Id=>src,usize=>0,usize=>0,Extent=>ORIGIN,Extent=>Extent(width,height,1),Id=>texture,usize=>0,usize=>0,Extent=>ORIGIN;());
        send!(encoder,c"barrierAfterStages:beforeQueueStages:visibilityOptions:",usize=>BLIT,usize=>ALL,usize=>feo_m8_display_visibility();());
        send!(encoder,c"endEncoding";());
        feo_m8_display_end(cb, null_mut());
        feo_m8_display_copy_commit(cb, ticket);
        view
    }
}

struct Region {
    bounds: [f32; 4],
    output: Mutex<usize>,
}
static LUMA: OnceLock<Option<Region>> = OnceLock::new();
unsafe fn load_region() -> Option<Region> {
    unsafe {
        let value = getenv(c"DM_NVN_REGLUM".as_ptr());
        if value.is_null() {
            return None;
        }
        let bytes = CStr::from_ptr(value).to_bytes();
        let mut bounds = [0f32; 4];
        let b = bounds.as_mut_ptr();
        if let Some(i) = bytes.iter().position(|c| *c == b':')
            && sscanf(
                value,
                c"%f,%f,%f,%f".as_ptr(),
                b,
                b.add(1),
                b.add(2),
                b.add(3),
            ) == 4
        {
            let file = fopen(value.add(i + 1), c"w".as_ptr());
            if !file.is_null() {
                return Some(Region {
                    bounds,
                    output: Mutex::new(file as usize),
                });
            }
        }
        log!("[RED] DM_NVN_REGLUM argument or file invalid: %s", value);
        None
    }
}

fn luma_box(bounds: [f32; 4], width: usize, height: usize) -> Option<(Extent, Extent, usize)> {
    let [x0, y0, x1, y1] = bounds;
    let x = (x0 * width as f32) as usize;
    let y = (y0 * height as f32) as usize;
    let end_x = (x1 * width as f32) as usize;
    let end_y = (y1 * height as f32) as usize;
    if x >= end_x || y >= end_y || end_x > width || end_y > height {
        return None;
    }
    let (w, h) = (end_x - x, end_y - y);
    Some((
        Extent(x, y, 0),
        Extent(w, h, 1),
        w.checked_mul(h)?.checked_mul(4)?,
    ))
}
unsafe fn read_luma(src: Id, frame: u64) {
    unsafe {
        let Some(region) = LUMA.get_or_init(|| load_region()) else {
            return;
        };
        if !matches!(send!(src,c"pixelFormat";usize), 70 | 71 | 80 | 81) {
            return;
        }
        let Some((origin, size, bytes)) = luma_box(
            region.bounds,
            send!(src,c"width";usize),
            send!(src,c"height";usize),
        ) else {
            return;
        };
        let rb = Owned(send!(*S.dev,c"newBufferWithLength:options:",usize=>bytes,usize=>0;Id));
        if rb.0.is_null() {
            log!("[RED] DM_NVN_REGLUM: cannot create a readback buffer");
            return;
        }
        let cb = feo_m8_display_read_cb();
        if cb.is_null() {
            return;
        }
        let blit = send!(cb,c"blitCommandEncoder";Id);
        send!(blit,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:",
            Id=>src,usize=>0,usize=>0,Extent=>origin,Extent=>size,Id=>rb.0,usize=>0,usize=>size.0*4,usize=>bytes;());
        send!(blit,c"endEncoding";());
        feo_m8_display_readback(cb, rb.0, size.0, size.1, frame);
        send!(cb,c"commit";());
    }
}
fn luminance(pixels: &[[u8; 4]], w: usize, thumb: &mut [u8; 8193]) -> u64 {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (i, p) in pixels
        .chunks_exact(w)
        .step_by(4)
        .flat_map(|row| row.iter().step_by(4))
        .take(4096)
        .enumerate()
    {
        let grey = (p[0] as usize + p[1] as usize + p[2] as usize) / 3;
        thumb[2 * i] = HEX[grey >> 4];
        thumb[2 * i + 1] = HEX[grey & 15];
    }
    pixels
        .iter()
        .map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64)
        .sum()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_display_luma(
    data: *const [u8; 4],
    w: usize,
    h: usize,
    n: u64,
    ns: u64,
) {
    if data.is_null() {
        return;
    }
    unsafe {
        let pixels = std::slice::from_raw_parts(data, w * h);
        let mut thumb = [0; 8193];
        let sum = luminance(pixels, w, &mut thumb);
        if let Some(Some(region)) = LUMA.get() {
            let file = region.output.lock().unwrap();
            fprintf(
                *file as Id,
                c"%llu\t%llu\t%.4f\t%s\n".as_ptr(),
                n,
                ns,
                sum as f64 / (3.0 * w as f64 * h as f64),
                thumb.as_ptr(),
            );
            fflush(*file as Id);
        }
    }
}

struct Schedule {
    frames: Vec<i64>,
    path: CString,
}
impl Schedule {
    fn load(value: &CStr) -> Option<Self> {
        let bytes = value.to_bytes();
        let end = bytes.iter().position(|x| *x == b':')?;
        let mut frames = Vec::new();
        let mut start = 0;
        while start < end && frames.len() < 4096 {
            frames.push(unsafe { atol(value.as_ptr().add(start)) });
            start += bytes[start..end]
                .iter()
                .position(|c| *c == b',')
                .map_or(end - start, |x| x + 1);
        }
        frames.sort_unstable();
        Some(Self {
            frames,
            path: CString::new(&bytes[end + 1..]).unwrap(),
        })
    }
    fn count(&self, frame: i64) -> usize {
        self.frames.partition_point(|n| *n <= frame) - self.frames.partition_point(|n| *n < frame)
    }
}
struct Capture {
    src: Id,
    crop: Crop,
    event: u64,
    ready: Option<bool>,
}
impl Capture {
    unsafe fn save(&mut self, path: Text) {
        unsafe {
            let ready=self.ready.get_or_insert_with(||{
                let producer=*S.ext;
                if self.event==0 || (!producer.is_null() && send!(producer,c"waitUntilSignaledValue:timeoutMS:",u64=>self.event,u64=>5000;bool)){
                    feo_m8_display_finish();
                    true
                }else{
                    log!("[RED] screenshot skipped: the frame producer did not signal event %llu within 5 s",self.event);
                    false
                }
            });
            if *ready {
                feo_m8_display_shot(self.src, path, self.crop);
            }
        }
    }
    unsafe fn run(&mut self, n: u64, serial: u64) {
        static SHOTS: OnceLock<Option<Schedule>> = OnceLock::new();
        unsafe {
            let schedule = SHOTS.get_or_init(|| {
                let s = getenv(c"DM_NVN_SHOT".as_ptr());
                if s.is_null() {
                    None
                } else {
                    Schedule::load(CStr::from_ptr(s))
                }
            });
            if let Some(burst) = schedule {
                for _ in 0..burst.count(n as i64) {
                    let mut path = [0; 1024];
                    snprintf(path.as_mut_ptr(), path.len(), burst.path.as_ptr(), n as i32);
                    self.save(path.as_ptr());
                    if feo_m8_display_fg() != 0 {
                        let picture = if serial >> 61 == 1 && serial & (1 << 40) != 0 {
                            c"a generated frame"
                        } else if *S.owing != 0 {
                            c"its present's own picture, after its generated frame"
                        } else {
                            c"a present's own picture"
                        };
                        log!(
                            "frame generation: present %llu shot: %s",
                            n,
                            picture.as_ptr()
                        );
                    }
                }
            }
            let _lock = Lock::take(S.shot_mu);
            let mut i = 0;
            while i < *S.shot_count {
                let request = S.shots.add(i as usize);
                if n >= (*request).frame {
                    self.save((*request).path.as_ptr());
                    *S.shot_count -= 1;
                    *request = *S.shots.add(*S.shot_count as usize);
                } else {
                    i += 1;
                }
            }
        }
    }
}

// The classic queue is only used when Steam needs to hook command-buffer
// presentation. Both objects have process lifetime, matching the overlay.
struct Overlay {
    queue: usize,
    event: usize,
    seq: AtomicU64,
}
impl Overlay {
    unsafe fn new() -> Option<Self> {
        unsafe {
            let env = getenv(c"DM_STEAM_OVERLAY_PRESENT".as_ptr());
            let enabled = if env.is_null() || *env == 0 {
                !dlsym((-2isize) as Id, c"IsOverlayEnabled".as_ptr()).is_null()
            } else {
                atoi(env) != 0
            };
            if !enabled {
                return None;
            }
            let queue = send!(*S.dev,c"newCommandQueue";Id);
            let event = send!(*S.dev,c"newSharedEvent";Id);
            if queue.is_null() || event.is_null() {
                log!("FATAL cannot create Steam overlay presentation queue");
                std::process::abort()
            }
            log!("Steam overlay: presenting through a classic Metal command buffer");
            Some(Self {
                queue: queue as usize,
                event: event as usize,
                seq: AtomicU64::new(0),
            })
        }
    }
}
unsafe fn show(queue: Id, dr: Id, target: f64, period: f64) {
    static OVERLAY: OnceLock<Option<Overlay>> = OnceLock::new();
    unsafe {
        if let Some(steam) = OVERLAY.get_or_init(|| Overlay::new()) {
            let cb = send!(steam.queue as Id,c"commandBuffer";Id);
            if !cb.is_null() {
                let event = steam.event as Id;
                let seq = steam.seq.fetch_add(1, Relaxed).wrapping_add(1);
                send!(queue,c"signalEvent:value:",Id=>event,u64=>seq;());
                send!(cb,c"encodeWaitForEvent:value:",Id=>event,u64=>seq;());
                if target <= 0. && period > 0. {
                    send!(cb,c"presentDrawable:afterMinimumDuration:",Id=>dr,f64=>period;());
                } else {
                    send!(cb,c"presentDrawable:",Id=>dr;());
                }
                send!(cb,c"commit";());
                return;
            }
        }
        send!(queue,c"signalDrawable:",Id=>dr;());
        if target > 0. || period <= 0. || period.is_nan() {
            send!(dr,c"present";());
        } else {
            send!(dr,c"presentAfterMinimumDuration:",f64=>period;());
        }
    }
}
unsafe fn profile(n: u64) {
    unsafe {
        if feo_m8_display_boot() == 0 || (n != 1 && !n.is_multiple_of(120)) {
            return;
        }
        let elapsed = || clock_gettime_nsec_np(CLOCK_UPTIME_RAW).wrapping_sub(*S.start);
        if n == 1 {
            *S.first = elapsed();
        }
        log!(
            "[bootprof] t=%.3f s present #%llu: metallibs loaded %llu / %.1f ms; pipelines created %llu / %.1f ms (all synchronous on the submit thread); prewarmed and used: shaders %llu / render pipelines %llu / compute pipelines %llu; texture uploads %.1f MB / %llu first uploads + %llu re-uploads / %.1f ms; first present t=%.3f s",
            elapsed() as f64 / NS,
            n,
            *S.libs,
            *S.lib_ns as f64 / MS,
            *S.psos,
            *S.pso_ns as f64 / MS,
            *S.shaders,
            *S.rps,
            *S.cps,
            *S.bytes as f64 / MIB,
            *S.uploads,
            *S.reuploads,
            *S.up_ns as f64 / MS,
            *S.first as f64 / NS
        );
    }
}
unsafe fn report_shape() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    unsafe {
        let (mut w, mut h) = (0., 0.);
        feo_present_shape(&mut w, &mut h);
        let ratio = w / h;
        let last = f64::from_bits(LAST.load(Relaxed));
        if (ratio - last).abs() > last * 0.001 {
            LAST.store(ratio.to_bits(), Relaxed);
            log!(
                "present: picture shape %.0fx%.0f (%.3f:1) for the front end's layout",
                w,
                h,
                ratio
            );
            front_picture_shape(w as i32, h as i32);
        }
    }
}
struct Frame {
    src: Id,
    crop: Crop,
    serial: u64,
    ticket: u64,
    snapshot: u64,
    slot: usize,
}
struct Route {
    queue: Id,
    image: Id,
    copied: bool,
}
impl Frame {
    unsafe fn route(&self, layer: Id) -> Option<Route> {
        static AUTO_WAS: AtomicBool = AtomicBool::new(false);
        unsafe {
            let mode = feo_m8_display_mode();
            let external = self.serial >= EXTERNAL;
            let want = front_mac_present_queue_want(
                mode,
                1,
                front_fullscreen(),
                front_screen_builtin(),
                send!(layer,c"isOpaque";bool) as i32,
                external as i32,
                if mode >= 2 {
                    feo_m8_display_sw(mode)
                } else {
                    0
                },
            ) != 0
                && feo_m8_display_ensure() != 0;
            if mode == AUTO && !external && AUTO_WAS.swap(want, Relaxed) != want {
                let message = if want {
                    c"external opaque fullscreen uses a queue of its own"
                } else {
                    c"back to the game's queue"
                };
                log!(
                    "present: %s (DM_PRESENT_QUEUE=auto; frame %llu)",
                    message.as_ptr(),
                    (*S.frame).load(SeqCst)
                );
            }
            if want {
                let mut rect = [0; 4];
                if feo_present_crop(
                    send!(self.src,c"width";usize),
                    send!(self.src,c"height";usize),
                    self.crop,
                    rect.as_mut_ptr(),
                ) == 0
                {
                    return None;
                }
                // Snapshot events order the original copy. A second copy
                // would waste bandwidth and introduce another recycle wait.
                if self.snapshot != 0 {
                    if *S.used_q4 != 0 {
                        feo_m8_display_drain();
                    }
                    let event = *S.snap;
                    if !event.is_null() && send!(event,c"signaledValue";u64) < self.snapshot {
                        send!(*S.pq4,c"waitForEvent:value:",Id=>event,u64=>self.snapshot;());
                    }
                    return Some(Route {
                        queue: *S.pq4,
                        image: self.src,
                        copied: false,
                    });
                }
                let copy = copy_texture(self.src, self.slot, self.ticket);
                if !copy.is_null() {
                    send!(*S.pq4,c"waitForEvent:value:",Id=>*S.pring_ev,u64=>self.ticket;());
                    return Some(Route {
                        queue: *S.pq4,
                        image: copy,
                        copied: true,
                    });
                }
            }
            // The scaler textures belong to both queues. Drain readers
            // before switching back, including a failed ring allocation.
            if *S.used_q4 == 0 {
                feo_m8_display_drain();
                if !want && mode == AUTO {
                    present_ring_free();
                }
            }
            Some(Route {
                queue: *S.q4,
                image: self.src,
                copied: false,
            })
        }
    }

    unsafe fn submit(
        &self,
        route: &Route,
        dr: Id,
        latch: f64,
        pin: u64,
        handed: Int,
    ) -> Option<u64> {
        static SIGNAL: AtomicU64 = AtomicU64::new(0);
        unsafe {
            let q = route.queue;
            let hold_v = (*S.hold_v).load(SeqCst);
            if hold_v != 0 && !(*S.hold).is_null() {
                let hold = Owned(objc_retain(*S.hold));
                send!(q,c"waitForEvent:value:",Id=>hold.0,u64=>hold_v;());
            }
            send!(q,c"waitForDrawable:",Id=>dr;());
            let cb = *S.cb.add(self.slot);
            send!(cb,c"beginCommandBufferWithAllocator:",Id=>*S.alloc.add(self.slot);());
            let kind = feo_m8_display_encode(
                cb,
                route.image,
                send!(dr,c"texture";Id),
                self.crop,
                *S.uv.add(self.slot),
            );
            let set = send!(send!(dr,c"layer";Id),c"residencySet";Id);
            if kind == 0 && route.copied {
                // Keep the ticket alive until the already-committed copy
                // finishes, even though the display pass failed to encode.
                feo_m8_display_order(cb);
            }
            feo_m8_display_end(cb, set);
            let separate = q == *S.pq4;
            let signal = if separate && self.snapshot != 0 && kind != 0 {
                let value = SIGNAL.fetch_add(1, Relaxed).wrapping_add(1);
                feo_m8_display_snap(self.snapshot, value);
                value
            } else {
                0
            };
            if kind != 0 || route.copied {
                if !handed.is_null() {
                    *handed = 1;
                }
                let fx = if kind == 0 { -1 } else { i32::from(kind == 2) };
                let job = Submission {
                    ticket: self.ticket,
                    slot: self.slot,
                    signal,
                    pin,
                    latch,
                    fx,
                };
                {
                    let _lock = Lock::take(S.mu);
                    *S.inflight += 1;
                }
                feo_m8_display_submit(q, cb, self.src, job);
                *S.used_q4 = (!separate) as i32;
            }
            if kind == 0 {
                if route.copied {
                    *S.fences.add(self.slot) = self.ticket;
                }
                send!(q,c"signalDrawable:",Id=>dr;());
                None
            } else {
                Some(signal)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn present_now(
    src: Id,
    serial: u64,
    period: f64,
    _frame: u64,
    ticket: u64,
    crop: Crop,
    ev_val: u64,
    flags: u32,
    supplied: Id,
    target: f64,
    latch: f64,
    snapshot: u64,
    pin: u64,
    handed: Int,
) -> i32 {
    unsafe {
        feo_m8_display_flags(flags);
        let stall = (*S.stall).load(SeqCst);
        if stall != 0 {
            nanosleep(&[0, stall as i64], null_mut());
        }
        let n = (*S.count).wrapping_add(1);
        *S.count = n;
        let owed = *S.owing != 0;
        if !owed {
            feo_m8_display_keep(period);
        }
        profile(n);
        feo_m8_display_pass(serial);
        *S.serial = serial;
        if src.is_null() {
            return 0;
        }
        report_shape();
        // A first-use window texture may not have been committed by
        // any draw. Snapshots use a separate set committed at creation.
        if serial >> 61 != 1 {
            feo_m8_display_res_commit();
        }
        read_luma(src, n);
        Capture {
            src,
            crop,
            event: ev_val,
            ready: None,
        }
        .run(n, serial);
        if (*S.lost).load(SeqCst) != 0 || (*S.suspended).load(SeqCst) != 0 {
            return 0;
        }
        let layer = Owned(objc_retain(front_metal_layer()));
        if layer.0.is_null() {
            return 0;
        }
        if !send!(layer.0,c"displaySyncEnabled";bool) {
            send!(layer.0,c"setDisplaySyncEnabled:",bool=>true;());
        }
        let pf = send!(src,c"pixelFormat";usize);
        feo_m8_display_layer(pf);
        feo_m8_display_pso(pf, send!(layer.0,c"pixelFormat";usize));
        feo_m8_display_grab(src, crop, layer.0);
        if (*S.capture).load(Acquire) != 0 {
            feo_m8_display_capture(src, crop);
        }
        let drawable = if supplied.is_null() {
            let start = now_ns();
            let value = Owned(objc_retain(send!(layer.0,c"nextDrawable";Id)));
            (*S.drawable).fetch_add(now_ns().wrapping_sub(start), SeqCst);
            value
        } else {
            Owned(objc_retain(supplied))
        };
        let dr = drawable.0;
        if dr.is_null() {
            return 0;
        }
        let slot = allocator_slot(ticket, owed, *S.fg_shown);
        if !reset_slot(slot) {
            return 0;
        }
        let frame = Frame {
            src,
            serial,
            crop,
            ticket,
            snapshot,
            slot,
        };
        let Some(route) = frame.route(layer.0) else {
            return 0;
        };
        let Some(signal) = frame.submit(&route, dr, latch, pin, handed) else {
            return 0;
        };
        if target > 0. && !owed {
            lead_stats(target);
        }
        if signal != 0 {
            send!(route.queue,c"signalEvent:value:",Id=>*S.pres_ev,u64=>signal;());
        }
        *S.fences.add(slot) = ticket;

        // The front end can change its colour space on the main thread
        // after this drawable was obtained. Verify again just before use.
        let encoded = send!(send!(dr,c"texture";Id),c"pixelFormat";usize);
        let current = send!(layer.0,c"pixelFormat";usize);
        if encoded != current {
            send!(route.queue,c"signalDrawable:",Id=>dr;());
            log!(
                "HDR: a drawable of format %lu after the layer changed to %lu: not presented",
                encoded,
                current
            );
            return 0;
        }
        if !owed {
            feo_m8_display_receipt(dr, ticket);
        }
        show(route.queue, dr, target, period);
        1
    }
}

#[path = "metal_m8_census.rs"]
mod census;

#[cfg(test)]
#[path = "checks/metal_m8_present.rs"]
mod tests;
