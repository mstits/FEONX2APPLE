// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Presentation producer, snapshot ring and macOS GPU clock keeper.
//!
//! The rendering and display threads share the same queue mutex as the Metal
//! host. Only the submitter replaces slot textures. The display thread stores
//! its event sequence in an atomic so reuse can wait on the GPU, without a
//! host-side stall. All ARC stores into shared slots use objc_storeStrong.
use crate::gpu_keep::{ARMED_NS, DONE, Event, Keeper, PROBE, RELAPSE_NS, SUSTAIN, SUSTAIN_TRIES};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use core::{
    ffi::{CStr, c_char},
    mem::{MaybeUninit, offset_of},
    ptr::null_mut,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};
use std::{
    sync::{Condvar, LazyLock, Mutex, MutexGuard, Once, OnceLock},
    time::Duration,
};

const EXT_SERIAL: u64 = 1 << 62;
const SNAP_SERIAL: u64 = 1 << 61;
const PQ: u64 = 8;
const HISTORY: u64 = 1024;
const TICK: u64 = 50_000_000;
const CLOCK_UPTIME_RAW: u32 = 8;
const LOG_LIMIT: u32 = 40;
const NIL: Id = null_mut();
type Text = *const c_char;
type Flag = *const AtomicI32;
type Counter = *const AtomicU64;
type Predicate = unsafe extern "C" fn() -> i32;
type Action = unsafe extern "C" fn();
type TextureFn = unsafe extern "C" fn(*const Texture) -> Id;

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: u32,
    payload: [MaybeUninit<u8>; 116],
    serial: u64,
}

impl Texture {
    fn from_serial(serial: u64) -> Self {
        Self {
            magic: u32::from_le_bytes(*b"TEX\0"),
            payload: [MaybeUninit::new(0); 116],
            serial,
        }
    }
}

#[repr(C)]
struct Item {
    texture: Texture,
    src: Id,
    period: f64,
    frame: u64,
    crop: [i32; 4],
    enqueued: f64,
    external: u64,
    snapshot: u64,
    submission: u64,
    generated: u64,
    gen_src: Id,
    flags: u32,
}

#[repr(C)]
struct Slot {
    texture: Id,
    old: Id,
    generated: Id,
    gen_old: Id,
    pyramid: [Id; 5],
    pyr_old: [Id; 5],
    serial: u64,
    gen_serial: u64,
    sequence: u64,
    generated_ok: i32,
    ticket: AtomicU64,
    event: AtomicU64,
    presented: AtomicU64,
}

const _: () = {
    assert!(size_of::<Host>() == 640 && offset_of!(Host, vrr) == 312);
    assert!(offset_of!(Host, crop) == 536 && offset_of!(Host, commit_op) == 624);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Item>() == 224 && offset_of!(Item, enqueued) == 168);
    assert!(offset_of!(Item, flags) == 216);
    assert!(size_of::<Slot>() == 168 && offset_of!(Slot, ticket) == 144);
};

// The table is immutable. Pointees belong to the host and its frame-generation
// include. A condition wait or an encoder callback may mutate shared storage,
// so never carry a Rust reference to mutable queue data across such a call.
#[repr(C)]
struct Host {
    device: *mut Id,
    nvn_event: *mut Id,
    queue: *mut Id,
    present_event: *mut Id,
    external_event: *mut Id,
    retire: *mut Id,
    upload: *mut Id,
    snap_event: *mut Id,
    allocators: *mut Id,
    commands: *mut Id,
    heap: *mut Id,
    queue_mu: Id,
    queue_cv: Id,
    commit_mu: *mut u32,
    items: *mut Item,
    slots: *mut Slot,
    input: *mut u64,
    done: *mut u64,
    read: *mut u64,
    frames: *mut u64,
    seq: *mut u64,
    value: *mut u64,
    times: *mut f64,
    count: *mut i32,
    inflight: *const i32,
    classic: *const i32,
    rec_started: *const i32,
    classic_ok: Flag,
    discard: Flag,
    suspended: Flag,
    lost: Flag,
    origin_ll: Flag,
    test_hold: Flag,
    red: Flag,
    current: Counter,
    present_ns: Counter,
    fence: Counter,
    next: Counter,
    committed: Counter,
    vrr: Predicate,
    cap: Predicate,
    fg: Predicate,
    sub_thread: Predicate,
    ws: Predicate,
    rec: Predicate,
    gpu_inflight: unsafe extern "C" fn() -> u64,
    drop_queued: unsafe extern "C" fn() -> u64,
    start: Action,
    sync: Action,
    flush: Action,
    commit: Action,
    catchup: Action,
    drain: Action,
    publish: Action,
    seen_frame: unsafe extern "C" fn(u64),
    wait_commit: unsafe extern "C" fn(u64),
    slow: unsafe extern "C" fn(i32, i32),
    wait_stats: unsafe extern "C" fn(i32, u64, i32),
    report: unsafe extern "C" fn(u64, u64),
    wait_ticket: unsafe extern "C" fn(u64, u64, i32) -> i32,
    lost_check: unsafe extern "C" fn(Id, Text),
    made: TextureFn,
    resolve: TextureFn,
    raw: unsafe extern "C" fn(Id) -> Id,
    remove: unsafe extern "C" fn(Id),
    snap_add: unsafe extern "C" fn(Id),
    snap_remove: unsafe extern "C" fn(Id),
    crop: unsafe extern "C" fn(Id, *const i32, *mut usize) -> i32,
    shown_size: unsafe extern "C" fn(usize, usize, *mut usize, *mut usize) -> i32,
    scale: unsafe extern "C" fn(Id, i32, Id, Id, *const usize) -> i32,
    generate: unsafe extern "C" fn(Id, i32, i32, f64),
    visibility: unsafe extern "C" fn() -> usize,
    end: unsafe extern "C" fn(Id, Id),
    elapsed: unsafe extern "C" fn(*const Id, usize, Id) -> u64,
    warn: unsafe extern "C" fn(u64, Text),
    begin: unsafe extern "C" fn() -> Id,
    put: unsafe extern "C" fn(Id, u32, u32, u32) -> *mut u64,
    push: unsafe extern "C" fn(Id),
    commit_op: u32,
    signal_op: u32,
    note_op: u32,
}

unsafe extern "C" {
    #[link_name = "feo_m8_snap"]
    static HOST: Host;
    fn feo_m8_event_wait(event: Id, value: u64, block: Id);
    fn feo_m8_feedback(options: Id, heap: Id, slot: i32, width: usize, height: usize);
    fn feo_m8_res_add(texture: Id);
    fn feo_m8_default_snap() -> i32;
    fn feo_late_clear_owe();
    fn feo_late_slow(hz: i32) -> i32;
    fn mtl_init();
    fn mtl_hdr_vi_answer() -> i32;
    fn mtl_present_wait(ticket: u64);
    fn mtl_link_active() -> i32;
    fn mtl_link_pause(on: i32);
    fn mtl_fps_target() -> i32;
    fn mtl_gpu_ms(frame: u64) -> f64;
    fn mtl_tex_pin(serial: u64);
    fn mtl_tex_unpin(serial: u64);
    fn serial_put(serial: u64, object: Id);
    fn own_ext_take(serial: u64) -> Id;
    fn own_tex_live(serial: u64) -> i32;
    fn tex_from_storage(texture: *const core::ffi::c_void) -> i32;
    fn nvn_period_hz(period: f64) -> i32;
    fn dm_teardown_is_parking() -> i32;
    fn dm_focus_now() -> i32;
    fn front_window_covered() -> i32;
    fn dm_log(format: Text, ...);
    fn now_ns() -> u64;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn CACurrentMediaTime() -> f64;
    fn atexit(handler: extern "C" fn()) -> i32;
    fn usleep(microseconds: u32) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn sscanf(input: Text, format: Text, ...) -> i32;
    fn pthread_mutex_lock(mutex: Id) -> i32;
    fn pthread_mutex_unlock(mutex: Id) -> i32;
    fn pthread_cond_wait(cv: Id, mutex: Id) -> i32;
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn objc_storeStrong(slot: *mut Id, value: Id);
    fn objc_retain(object: Id) -> Id;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    static kOSThermalNotificationPressureLevelName: Text;
    fn notify_register_check(name: Text, token: *mut i32) -> u32;
    fn notify_get_state(token: i32, state: *mut u64) -> u32;
}

macro_rules! log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $fmt, "\0").as_ptr().cast() $(, $arg)*)
    };
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

struct QueueGuard(Id);
impl QueueGuard {
    unsafe fn lock(host: &Host) -> Self {
        unsafe { pthread_mutex_lock(host.queue_mu) };
        Self(host.queue_mu)
    }
}
impl Drop for QueueGuard {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

impl Host {
    unsafe fn discarding(&self) -> bool {
        unsafe { (*self.discard).load(SeqCst) != 0 }
    }

    unsafe fn suspended(&self) -> bool {
        unsafe { (*self.suspended).load(SeqCst) != 0 }
    }

    unsafe fn stopping(&self) -> bool {
        unsafe { self.suspended() || self.discarding() || dm_teardown_is_parking() != 0 }
    }

    unsafe fn red_once(&self, index: usize) -> bool {
        unsafe { (*self.red.add(index)).fetch_add(1, Relaxed) == 0 }
    }
}

// External producers transfer ownership through the serial table. They never
// drain NVN's deferred unpin queue, so do not pin their textures for a frame.
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_device() -> Id {
    unsafe {
        mtl_init();
        *HOST.device
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_nvn_event() -> Id {
    unsafe { *HOST.nvn_event }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_device_classic() -> Id {
    unsafe {
        (*HOST.classic_ok).store(1, Relaxed);
        mtl_device()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_wait_gl_event(event: Id, value: u64) {
    unsafe {
        if value > signaled(event) {
            feo_m8_event_wait(event, value, NIL);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_ext_tex(texture: Id) -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(EXT_SERIAL + 1);
    let serial = SERIAL.fetch_add(1, SeqCst);
    unsafe {
        feo_m8_res_add(texture);
        serial_put(serial, texture);
    }
    serial
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_ext_retire(textures: Id) {
    let _pool = Pool::new();
    unsafe {
        for i in 0..send!(textures, c"count"; usize) {
            (HOST.remove)(send!(textures, c"objectAtIndex:", usize => i; Id));
        }
        (HOST.commit)();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_ext_tex_release(serial: u64) {
    if serial < EXT_SERIAL {
        return;
    }
    let _pool = Pool::new();
    unsafe {
        let host = &HOST;
        let ticket = {
            let _queue = QueueGuard::lock(host);
            *host.input
        };
        mtl_present_wait(ticket);
        let object = own_ext_take(serial);
        if object.is_null() {
            return;
        }
        // A ticket counts the latest completion. An earlier command buffer
        // can still be reading this texture, even after the wait above.
        {
            let _queue = QueueGuard::lock(host);
            if *host.inflight != 0 {
                if (*host.retire).is_null() {
                    let list = send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id);
                    objc_storeStrong(host.retire, list);
                }
                send!(*host.retire, c"addObject:", Id => object; ());
                return;
            }
        }
        (host.remove)(object);
        (host.commit)();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_ext(
    serial: u64,
    period: f64,
    event: Id,
    value: u64,
    crop: *const i32,
    origin_ll: i32,
) -> u64 {
    unsafe {
        let flags = u32::from(mtl_hdr_vi_answer() != 0) | (u32::from(origin_ll != 0) << 1);
        let texture = Texture::from_serial(serial);
        if !event.is_null() && (*HOST.external_event).is_null() {
            objc_storeStrong(HOST.external_event, event);
        }
        let external = if event.is_null() { 0 } else { value };
        feo_m8_present_enqueue(&texture, period, crop, external, flags, null_mut())
    }
}

unsafe fn signaled(event: Id) -> u64 {
    unsafe { send!(event, c"signaledValue"; u64) }
}

unsafe fn wait_event(event: Id, value: u64, milliseconds: u64) -> bool {
    unsafe {
        send!(event, c"waitUntilSignaledValue:timeoutMS:", u64 => value, u64 => milliseconds; bool)
    }
}

fn snap_count(requested: i32, generate: bool) -> i32 {
    if generate {
        requested.max(3)
    } else {
        requested
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_snap_on() -> i32 {
    static ENABLED: OnceLock<i32> = OnceLock::new();
    *ENABLED.get_or_init(|| unsafe {
        let env = getenv(c"DM_PRESENT_SNAP".as_ptr());
        let request = if env.is_null() { feo_m8_default_snap() * 2 } else { atoi(env) };
        let n = snap_count(request, (HOST.fg)() != 0);
        if request != n {
            log!("frame generation: present snapshots on with a ring of 3 (DM_PRESENT_SNAP=%d)", request);
        }
        *HOST.count = n.clamp(2, 4);
        if n > 0 {
            log!("present snapshots (DM_PRESENT_SNAP=%d): each present is copied into a ring of %d host textures, so the screen never samples the game's texture", n, *HOST.count);
        }
        i32::from(n > 0)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_snap_note(value: u64, ticket: u64) {
    unsafe {
        for i in 0..*HOST.count {
            let slot = HOST.slots.add(i as usize);
            if (*slot).event.load(SeqCst) == value {
                (*slot).presented.store(ticket, SeqCst);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_snap_drain(strict: i32) {
    // Dropping tickets at suspend does not cancel copies on the Metal queue.
    unsafe {
        let value = *HOST.value;
        if value != 0 {
            (HOST.wait_commit)(value);
            while !wait_event(*HOST.snap_event, value, 10_000) {
                if strict != 0 {
                    log!("FATAL present snapshots: GPU did not drain within 10 s");
                    std::process::abort();
                }
            }
            (HOST.drain)();
        }
    }
}

// An owed frame is consumed or skipped before the following ticket is taken.
// With frame generation it is enough to wait for that take, while copies on
// the asynchronous queue still need their separate shared-event wait.
fn slot_free(ticket: u64, done: u64, read: u64, generated: bool) -> bool {
    ticket <= done || (generated && ticket <= read)
}

impl Host {
    unsafe fn next_slot(&self) -> usize {
        unsafe { ((*self.next).load(SeqCst) % *self.count as u64) as usize }
    }

    unsafe fn busy_under_lock(&self, ticket: impl FnOnce() -> u64) -> bool {
        unsafe {
            let _guard = QueueGuard::lock(self);
            let ticket = ticket();
            !slot_free(
                ticket,
                *self.done,
                *self.read,
                ticket > *self.done && (self.fg)() != 0,
            )
        }
    }

    unsafe fn slot_events(&self) -> (u64, u64) {
        unsafe {
            let slot = self.slots.add(self.next_slot());
            ((*slot).ticket.load(SeqCst), (*slot).event.load(SeqCst))
        }
    }
}

// A timeout applies to the entire acquisition, including time spent waiting
// for the presentation thread. An unbounded call falls back to showing the
// original texture after two seconds, without resetting a busy allocator.
trait Waits {
    fn now(&self) -> u64;
    fn busy(&self, ticket: u64) -> bool;
    fn ticket(&self, ticket: u64, timeout: u64) -> bool;
    fn pending(&self, event: u64) -> bool;
    fn still_pending(&self, event: u64) -> bool {
        self.pending(event)
    }
    fn copy(&self, event: u64, milliseconds: u64) -> bool;
    fn warn(&self);
}

impl Waits for Host {
    fn now(&self) -> u64 {
        unsafe { now_ns() }
    }
    fn busy(&self, ticket: u64) -> bool {
        unsafe { self.busy_under_lock(|| ticket) }
    }
    fn ticket(&self, ticket: u64, timeout: u64) -> bool {
        unsafe { (self.wait_ticket)(ticket, timeout, (self.fg)()) != 0 }
    }
    fn pending(&self, event: u64) -> bool {
        unsafe { !self.discarding() && signaled(*self.snap_event) < event }
    }
    fn still_pending(&self, event: u64) -> bool {
        // A suspend can arrive while the timed wait is checking the event.
        unsafe { signaled(*self.snap_event) < event && !self.discarding() }
    }
    fn copy(&self, event: u64, milliseconds: u64) -> bool {
        unsafe { wait_event(*self.snap_event, event, milliseconds) }
    }
    fn warn(&self) {
        unsafe {
            if self.red_once(111) {
                log!(
                    "[RED] present snapshots: the previous copy into a ring slot did not finish within 2 s"
                );
            }
        }
    }
}

fn acquire(waits: &impl Waits, ticket: u64, event: u64, timeout: u64) -> (bool, bool) {
    let deadline = waits.now().saturating_add(timeout);
    let busy = waits.busy(ticket);
    if ticket != 0 && busy && !waits.ticket(ticket, timeout) {
        return (false, true);
    }
    if event == 0 || !waits.pending(event) {
        return (true, busy);
    }
    let unbounded = timeout == u64::MAX;
    let left = if unbounded {
        u64::MAX
    } else {
        deadline.saturating_sub(waits.now())
    };
    if left == 0 {
        return (false, true);
    }
    let ms = if unbounded {
        2_000
    } else {
        (left.wrapping_add(999_999) / 1_000_000).min(2_000)
    };
    if !waits.copy(event, ms) {
        if left > 2_000_000_000 {
            waits.warn();
        }
        if !unbounded && waits.still_pending(event) {
            return (false, true);
        }
    }
    (true, true)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_snap_acquire_wait_timeout(timeout: u64, waited: *mut u64) -> i32 {
    unsafe {
        if !waited.is_null() {
            waited.write(0);
        }
        let host = &HOST;
        if mtl_snap_on() == 0 || host.discarding() {
            return 1;
        }
        let (ticket, event) = host.slot_events();
        let start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        let (ready, blocked) = acquire(host, ticket, event, timeout);
        if (host.ws)() != 0 {
            (host.wait_stats)(11, start, blocked.into());
        }
        if blocked && !waited.is_null() {
            waited.write(clock_gettime_nsec_np(CLOCK_UPTIME_RAW).wrapping_sub(start));
        }
        ready.into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_snap_acquire_wait() -> u64 {
    let mut waited = 0;
    unsafe {
        mtl_snap_acquire_wait_timeout(u64::MAX, &mut waited);
    }
    waited
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_snap_acquire_ready() -> i32 {
    unsafe {
        let host = &HOST;
        if mtl_snap_on() == 0 || host.discarding() {
            return 1;
        }
        let (ticket, event) = host.slot_events();
        i32::from(!host.busy(ticket) && (event == 0 || signaled(*host.snap_event) >= event))
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Triple(usize, usize, usize);

#[derive(Copy, Clone)]
struct CopyPlan {
    region: [usize; 4],
    width: usize,
    height: usize,
    scaled: bool,
    subrect: bool,
}

impl CopyPlan {
    fn new(extent: [usize; 2], region: Option<[usize; 4]>, scaled: Option<[usize; 2]>) -> Self {
        let full = [0, 0, extent[0], extent[1]];
        let region = region.unwrap_or(full);
        let [width, height] = scaled.unwrap_or([region[2], region[3]]);
        Self {
            region,
            width,
            height,
            scaled: scaled.is_some(),
            subrect: scaled.is_none() && region != full,
        }
    }

    unsafe fn for_source(host: &Host, raw: Id, crop: *const i32, generate: bool) -> Self {
        unsafe {
            let extent = [send!(raw, c"width"; usize), send!(raw, c"height"; usize)];
            let mut region = [0; 4];
            if !generate
                || (*host.origin_ll).load(Relaxed) != 0
                || (host.crop)(raw, crop, region.as_mut_ptr()) == 0
            {
                return Self::new(extent, None, None);
            }
            let [mut w, mut h] = extent;
            let scaled = (host.shown_size)(region[2], region[3], &mut w, &mut h) != 0;
            Self::new(extent, Some(region), scaled.then_some([w, h]))
        }
    }

    unsafe fn blit(&self, visibility: unsafe extern "C" fn() -> usize, cb: Id, raw: Id, dst: Id) {
        const ALL: usize = isize::MAX as usize;
        const BLIT: usize = 1 << 28;
        let origin = Triple(self.region[0], self.region[1], 0);
        unsafe {
            let encoder = send!(cb, c"computeCommandEncoder"; Id);
            // Order both sides of the read, including the previous scan-out
            // and the game's next write into the swap-chain image.
            send!(encoder, c"barrierAfterQueueStages:beforeStages:visibilityOptions:",
                usize => ALL, usize => BLIT, usize => visibility(); ());
            send!(encoder, c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
                Id => raw, usize => 0, usize => 0, Triple => origin,
                Triple => Triple(self.width, self.height, 1), Id => dst,
                usize => 0, usize => 0, Triple => Triple(0, 0, 0); ());
            send!(encoder, c"barrierAfterStages:beforeQueueStages:visibilityOptions:",
                usize => BLIT, usize => ALL, usize => visibility(); ());
            send!(encoder, c"endEncoding"; ());
        }
    }
}

#[derive(Clone, Copy)]
struct Snapshot {
    slot: *mut Slot,
    serial: u64,
    texture: Id,
    whole: bool,
}

impl Host {
    unsafe fn retire_old(&self, slot: *mut Slot) {
        unsafe {
            (self.drain)();
            // The completed replacement follows the previous present on the
            // queue. Keep every removed allocation alive through the residency
            // commit and unlock, even when several pyramid levels changed.
            let mut removed = Owned(NIL);
            let old = &raw mut (*slot).old;
            let generated = &raw mut (*slot).gen_old;
            let pyramid = (&raw mut (*slot).pyr_old).cast::<Id>();
            for field in [old, generated]
                .into_iter()
                .chain((0..5).map(|i| pyramid.add(i)))
            {
                if !(*field).is_null() {
                    if removed.0.is_null() {
                        let array = send!(objc_getClass(c"NSMutableArray".as_ptr()), c"alloc"; Id);
                        removed = Owned(send!(array, c"initWithCapacity:", usize => 7; Id));
                    }
                    send!(removed.0, c"addObject:", Id => *field; ());
                    objc_storeStrong(field, NIL);
                }
            }
            if !removed.0.is_null() {
                (self.snap_remove)(removed.0);
            }
            (*slot).generated_ok = 0;
        }
    }

    unsafe fn ensure_commands(&self) {
        unsafe {
            if !(*self.snap_event).is_null() {
                return;
            }
            let event = Owned(send!(*self.device, c"newSharedEvent"; Id));
            if event.0.is_null() {
                log!("FATAL present snapshots: no shared event");
                std::process::abort();
            }
            objc_storeStrong(self.snap_event, event.0);
            for i in 0..*self.count as usize {
                let allocator = Owned(send!(*self.device, c"newCommandAllocator"; Id));
                let command = Owned(send!(*self.device, c"newCommandBuffer"; Id));
                if allocator.0.is_null() || command.0.is_null() {
                    log!("FATAL present snapshots: no command allocator / buffer");
                    std::process::abort();
                }
                objc_storeStrong(self.allocators.add(i), allocator.0);
                objc_storeStrong(self.commands.add(i), command.0);
            }
        }
    }

    unsafe fn destination(
        &self,
        index: usize,
        src: Id,
        format: usize,
        plan: CopyPlan,
        generate: bool,
    ) -> Option<Id> {
        const PRIVATE: usize = 2;
        const READ: usize = 1;
        const TARGET: usize = 4;
        static SERIAL: AtomicU64 = AtomicU64::new(SNAP_SERIAL + 1);
        let usage = READ | if generate { TARGET } else { 0 };
        unsafe {
            let slot = self.slots.add(index);
            let dst = (*slot).texture;
            if !dst.is_null()
                && send!(dst, c"width"; usize) == plan.width
                && send!(dst, c"height"; usize) == plan.height
                && send!(dst, c"pixelFormat"; usize) == format
                && send!(dst, c"usage"; usize) & usage == usage
            {
                return Some(dst);
            }
            let descriptor = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),
                c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                usize => format, usize => plan.width, usize => plan.height, bool => false; Id);
            send!(descriptor, c"setStorageMode:", usize => PRIVATE; ());
            send!(descriptor, c"setUsage:", usize => usage; ());
            let replacement =
                Owned(send!(*self.device, c"newTextureWithDescriptor:", Id => descriptor; Id));
            if replacement.0.is_null() {
                if self.red_once(112) {
                    log!("[RED] present snapshots: no texture");
                }
                return None;
            }
            // Being taken/committed does not imply GPU completion. Defer
            // removing the old allocation until this slot is used again.
            objc_storeStrong(&raw mut (*slot).old, dst);
            (self.snap_add)(replacement.0);
            if (*slot).serial == 0 {
                (*slot).serial = SERIAL.fetch_add(1, SeqCst);
            }
            serial_put((*slot).serial, replacement.0);
            objc_storeStrong(&raw mut (*slot).texture, replacement.0);
            let raw = if format != send!(src, c"pixelFormat"; usize) {
                c" (raw bytes of sRGB)"
            } else {
                c""
            };
            let detail = if plan.scaled {
                c" (the crop at the size it is shown at: frame generation)"
            } else if plan.subrect {
                c" (the crop alone: frame generation)"
            } else {
                c""
            };
            log!(
                "present snapshots: ring slot %d %lux%lu format %lu%s%s",
                index as i32,
                plan.width,
                plan.height,
                format,
                raw.as_ptr(),
                detail.as_ptr()
            );
            Some(replacement.0)
        }
    }

    unsafe fn submit_copy(&self, cb: Id, options: Id, wait: u64, value: u64) {
        unsafe {
            if (self.rec)() != 0 && *self.rec_started != 0 {
                if (self.sub_thread)() != 0 {
                    (self.publish)();
                }
                let block = (self.begin)();
                if wait != 0 {
                    feo_m8_event_wait(*self.present_event, wait, block);
                }
                // The record owns its first nobj objects until replay. All
                // other words must refer to static data or host globals.
                let commit = (self.put)(block, self.commit_op, 2, 3);
                commit.write(objc_retain(options) as u64);
                commit.add(1).write(objc_retain(cb) as u64);
                commit
                    .add(2)
                    .write(c"encode thread (snapshot copy)".as_ptr() as u64);
                let signal = (self.put)(block, self.signal_op, 1, 2);
                signal.write(objc_retain(*self.snap_event) as u64);
                signal.add(1).write(value);
                let note = (self.put)(block, self.note_op, 0, 2);
                note.write(self.committed as u64);
                note.add(1).write(value);
                (self.push)(block);
            } else {
                os_unfair_lock_lock(self.commit_mu);
                if wait != 0 {
                    send!(*self.queue, c"waitForEvent:value:", Id => *self.present_event, u64 => wait; ());
                }
                let elapsed = (self.elapsed)(&cb, 1, options);
                send!(*self.queue, c"signalEvent:value:", Id => *self.snap_event, u64 => value; ());
                os_unfair_lock_unlock(self.commit_mu);
                (*self.committed).store(value, SeqCst);
                (self.warn)(elapsed, c"snap_take (snapshot copy)".as_ptr());
            }
        }
    }

    unsafe fn snapshot(&self, src: Id, period: f64, crop: *const i32) -> Option<Snapshot> {
        unsafe {
            let index = self.next_slot();
            let slot = self.slots.add(index);
            let busy = self.busy_under_lock(|| (*slot).ticket.load(SeqCst));
            let event = (*slot).event.load(SeqCst);
            if busy || (event != 0 && signaled(*self.snap_event) < event) {
                return None;
            }
            self.retire_old(slot);
            let present = (*slot).presented.load(SeqCst);
            let wait = if present != 0
                && !(*self.present_event).is_null()
                && signaled(*self.present_event) < present
            {
                present
            } else {
                0
            };
            // Newly created window textures can precede the first submission.
            // Commit residency before the copy reads one of them.
            (self.commit)();
            self.ensure_commands();
            // Scan-out reads sRGB as raw bytes. The same non-sRGB view here
            // avoids decoding the image twice in frame generation and HDR.
            let raw = Owned(objc_retain((self.raw)(src)));
            let format = send!(raw.0, c"pixelFormat"; usize);
            let generate = (self.fg)() != 0;
            let plan = CopyPlan::for_source(self, raw.0, crop, generate);
            let dst = self.destination(index, src, format, plan, generate)?;
            let allocator = *self.allocators.add(index);
            let cb = *self.commands.add(index);
            send!(allocator, c"reset"; ());
            send!(cb, c"beginCommandBufferWithAllocator:", Id => allocator; ());
            if plan.scaled {
                if (self.scale)(cb, index as i32, raw.0, dst, plan.region.as_ptr()) == 0 {
                    (self.end)(cb, NIL);
                    return None;
                }
            } else {
                plan.blit(self.visibility, cb, raw.0, dst);
            }
            if generate {
                let count = *self.count as u64;
                let prev = (*self.next).load(SeqCst).wrapping_add(count - 1) % count;
                (*slot).sequence = *self.seq;
                (self.generate)(cb, index as i32, prev as i32, period);
            }
            (self.end)(cb, NIL);
            let options = if (*slot).generated_ok != 0 && !(*self.heap).is_null() {
                let opts = Owned(send!(objc_getClass(c"MTL4CommitOptions".as_ptr()), c"new"; Id));
                feo_m8_feedback(opts.0, *self.heap, index as i32, plan.width, plan.height);
                opts
            } else {
                Owned(NIL)
            };
            let value = (*self.value).wrapping_add(1);
            *self.value = value;
            self.submit_copy(cb, options.0, wait, value);
            (*slot).event.store(value, SeqCst);
            Some(Snapshot {
                slot,
                serial: (*slot).serial,
                texture: dst,
                whole: plan.scaled || plan.subrect,
            })
        }
    }
}

// The stall injector emulates a foreground display link that stops calling
// back. No lock or allocation on the normal, unconfigured presentation path.
struct Stall {
    start: f64,
    offset: f64,
    duration: f64,
    stage: AtomicI32,
}

impl Stall {
    unsafe fn load(now: f64) -> Option<Self> {
        let (mut offset, mut duration) = (0.0_f64, 0.0_f64);
        unsafe {
            let value = getenv(c"DM_TEST_LINK_STALL".as_ptr());
            if !value.is_null()
                && sscanf(value, c"%lf,%lf".as_ptr(), &mut offset, &mut duration) == 2
                && offset > 0.0
                && duration > 0.0
            {
                return Some(Self {
                    start: now,
                    offset,
                    duration,
                    stage: AtomicI32::new(1),
                });
            }
        }
        None
    }

    unsafe fn check(host: &Host) {
        static STALL: OnceLock<Option<Stall>> = OnceLock::new();
        unsafe {
            let Some(stall) = STALL.get_or_init(|| Self::load(CACurrentMediaTime())) else {
                return;
            };
            let elapsed = CACurrentMediaTime() - stall.start;
            let stage = stall.stage.load(SeqCst);
            let should_pause = stage == 1 && mtl_link_active() != 0 && elapsed >= stall.offset;
            let should_resume = stage == 2 && elapsed >= stall.offset + stall.duration;
            if (should_pause || should_resume)
                && stall
                    .stage
                    .compare_exchange(stage, stage + 1, SeqCst, SeqCst)
                    .is_ok()
            {
                (*host.test_hold).store(should_pause.into(), SeqCst);
                mtl_link_pause(should_pause.into());
                let frame = (*host.current).load(SeqCst);
                if should_pause {
                    log!(
                        "DM_TEST_LINK_STALL: pausing the display link for %.1f s (frame %llu)",
                        stall.duration,
                        frame
                    );
                } else {
                    log!(
                        "DM_TEST_LINK_STALL: resuming the display link (frame %llu)",
                        frame
                    );
                }
            }
        }
    }
}

impl Host {
    unsafe fn report_waits(&self) {
        static FIRST: AtomicU64 = AtomicU64::new(0);
        unsafe {
            if (self.ws)() == 0 {
                return;
            }
            let frame = (*self.current).load(SeqCst);
            let first = FIRST.load(Relaxed);
            if first == 0 {
                FIRST.store(frame, Relaxed);
            } else if frame >= first.wrapping_add(300) {
                (self.report)(frame, frame.wrapping_sub(first));
                FIRST.store(frame, Relaxed);
            }
        }
    }

    unsafe fn source(&self, texture: *const Texture, serial: u64, external: u64) -> Owned {
        // A finalized texture may have a dangling pool. Only the submitter can
        // resolve a live texture from storage, otherwise use the cached image.
        unsafe {
            if external != 0 || serial >= EXT_SERIAL {
                return Owned(objc_retain((self.made)(texture)));
            }
            if own_tex_live(serial) == 0 {
                let src = Owned(objc_retain((self.made)(texture)));
                if !src.0.is_null() && (self.sub_thread)() != 0 && !(*self.upload).is_null() {
                    (self.flush)();
                }
                return src;
            }
            if (self.sub_thread)() == 0 {
                return Owned(objc_retain((self.made)(texture)));
            }
            let src = Owned(objc_retain((self.resolve)(texture)));
            if !src.0.is_null() && tex_from_storage(texture.cast()) != 0 {
                (self.flush)();
            }
            src
        }
    }

    unsafe fn advance(&self, snapshot: Option<Snapshot>, ticket: u64, copy: *mut u64) {
        // Even a dropped present can have a live GPU copy. The next acquire
        // waits for the copy event and can avoid waiting for the display.
        unsafe {
            if let Some(snapshot) = snapshot {
                let owed = ticket != 0 && (self.fg)() != 0;
                (*snapshot.slot)
                    .ticket
                    .store(ticket.wrapping_add(u64::from(owed)), SeqCst);
                (*self.next).fetch_add(1, SeqCst);
                if !copy.is_null() {
                    copy.write((*snapshot.slot).event.load(SeqCst));
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present(
    texture: *const Texture,
    period: f64,
    crop: *const i32,
    flags: u32,
    copy: *mut u64,
) -> u64 {
    unsafe { feo_m8_present_enqueue(texture, period, crop, 0, flags, copy) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_present_enqueue(
    texture: *const Texture,
    period: f64,
    crop: *const i32,
    external: u64,
    flags: u32,
    copy: *mut u64,
) -> u64 {
    static START: Once = Once::new();
    unsafe {
        let host = &HOST;
        (*host.present_ns).store(now_ns(), SeqCst);
        if !copy.is_null() {
            copy.write(0);
        }
        if texture.is_null()
            || (*texture).serial == 0
            || *host.classic != 0
            || host.discarding()
            || host.suspended()
        {
            return 0;
        }
        let src = host.source(texture, (*texture).serial, external);
        if src.0.is_null() {
            (host.seen_frame)((*host.current).load(SeqCst));
            return 0;
        }
        START.call_once(|| (host.start)());
        (host.sync)();
        Stall::check(host);
        host.report_waits();
        let snapshot = if external == 0 && mtl_snap_on() != 0 {
            *host.seq = (*host.seq).wrapping_add(1);
            host.snapshot(src.0, period, crop)
        } else {
            None
        };
        let rate = if period > 0.0 {
            nvn_period_hz(period)
        } else {
            mtl_fps_target()
        };
        let slow = feo_late_slow(rate);
        (host.slow)(slow, rate);
        let serial = snapshot.map_or((*texture).serial, |s| s.serial);
        if serial < EXT_SERIAL {
            mtl_tex_pin(serial);
        }
        let queue = QueueGuard::lock(host);
        if slow != 0 && *host.read < *host.input {
            feo_late_clear_owe();
            (host.drop_queued)();
            (host.catchup)();
        }
        while (*host.input).wrapping_sub(*host.done) >= PQ && !host.stopping() {
            pthread_cond_wait(host.queue_cv, host.queue_mu);
        }
        if host.stopping() {
            host.advance(snapshot, 0, copy);
            drop(queue);
            if serial < EXT_SERIAL {
                mtl_tex_unpin(serial);
            }
            return 0;
        }
        let item = host.items.add((*host.input % PQ) as usize);
        let held = snapshot.map_or(src.0, |s| s.texture);
        let frame = (*host.current).load(SeqCst);
        let enqueued = CACurrentMediaTime();
        let mut entry = Item {
            texture: snapshot.map_or_else(|| texture.read(), |s| Texture::from_serial(s.serial)),
            src: objc_retain(held),
            period,
            frame,
            crop: [0; 4],
            enqueued,
            external,
            snapshot: snapshot.map_or(0, |s| (*s.slot).event.load(SeqCst)),
            submission: if snapshot.is_none() && external == 0 && (host.sub_thread)() != 0 {
                (*host.fence).load(SeqCst)
            } else {
                0
            },
            generated: 0,
            gen_src: NIL,
            flags,
        };
        if !crop.is_null() && !snapshot.is_some_and(|s| s.whole) {
            entry.crop = crop.cast::<[i32; 4]>().read();
        }
        if let Some(s) = snapshot
            && (*s.slot).generated_ok != 0
            && !(*s.slot).generated.is_null()
        {
            entry.generated = (*s.slot).gen_serial;
            entry.gen_src = objc_retain((*s.slot).generated);
        }
        item.write(entry);
        let ticket = (*host.input).wrapping_add(1);
        *host.input = ticket;
        let history = (ticket % HISTORY) as usize;
        host.times.add(history).write(enqueued);
        host.frames.add(history).write(frame);
        host.advance(snapshot, ticket, copy);
        pthread_cond_broadcast(host.queue_cv);
        ticket
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_present_progress(queued: *mut u64, done: *mut u64) {
    unsafe {
        let _queue = QueueGuard::lock(&HOST);
        queued.write(*HOST.input);
        done.write(*HOST.done);
    }
}

// Clock keeper. macOS may lower the GPU clock during a two-vsync hold and
// prevent the game from returning to a one-vsync hold. Never launch a worker
// at the short hold, and never compile its kernel before the first probe.
#[derive(Default)]
struct Runtime {
    policy: Keeper,
    vrr: bool,
    started: bool,
    joined: bool,
    busy: bool,
    finished: bool,
}

static RUNTIME: LazyLock<Mutex<Runtime>> = LazyLock::new(|| Mutex::new(Runtime::default()));
static WAKE: Condvar = Condvar::new();
static IDLE: Condvar = Condvar::new();
static FINISHED: Condvar = Condvar::new();
static ON: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);

fn runtime() -> MutexGuard<'static, Runtime> {
    RUNTIME.lock().unwrap_or_else(|e| e.into_inner())
}

#[unsafe(no_mangle)]
extern "C" fn feo_m8_keep_init() {
    unsafe {
        let switch = getenv(c"DM_GPU_KEEP".as_ptr());
        let value = if switch.is_null() {
            b"".as_slice()
        } else {
            CStr::from_ptr(switch).to_bytes()
        };
        if value == b"0" {
            log!("GPU clock keeper: off (DM_GPU_KEEP=0)");
            return;
        }
        let sustain = value == b"sustain";
        runtime().policy.sustain = sustain.into();
        ON.store(true, SeqCst);
        log!("GPU clock keeper: on%s; it keeps the GPU busy for a few seconds when frames are held longer than the shortest hold and their GPU time may not fit it at the lowered clock%s (DM_GPU_KEEP=0 turns it off%s)",
            if sustain { c" (DM_GPU_KEEP=sustain)" } else { c"" }.as_ptr(),
            if sustain { c", and once the frames step back to the longer hold soon after a won probe, keeps the clock up at the shortest hold while the GPU stays loaded" } else { c"" }.as_ptr(),
            if sustain { c"" } else { c", DM_GPU_KEEP=sustain also keeps the clock up at the shortest hold after a relapse" }.as_ptr());
    }
}

impl Runtime {
    fn note(&mut self, period: f64, now: u64, vrr: bool, cap: i32) -> (bool, bool) {
        let was = self.policy.longer();
        self.policy
            .cap(if cap > 0 { 1.0 / f64::from(cap) } else { 0.0 });
        self.policy.present(period, now);
        let longer = self.policy.longer();
        let wake = was != longer || (longer && !vrr && self.vrr) || self.policy.cap_raised != 0;
        self.vrr = vrr;
        (wake, longer && !vrr && !self.started)
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m8_keep_note(period: f64) {
    if !ON.load(Relaxed) {
        return;
    }
    unsafe {
        let now = now_ns();
        LAST_PRESENT.store(now, Relaxed);
        let vrr = (HOST.vrr)() != 0;
        let cap = (HOST.cap)();
        let mut state = runtime();
        let (wake, start) = state.note(period, now, vrr, cap);
        if start && !STOP.load(SeqCst) {
            match std::thread::Builder::new()
                .name("dm-gpu-keep".to_owned())
                .spawn(worker)
            {
                Ok(_) => {
                    state.started = true;
                    atexit(feo_m8_keep_quit);
                }
                Err(_) => {
                    ON.store(false, SeqCst);
                    log!("[RED] GPU clock keeper: cannot start its thread; off");
                }
            }
        }
        let signal = wake && state.started;
        drop(state);
        if signal {
            WAKE.notify_one();
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m8_keep_wake() {
    if ON.load(Relaxed) {
        let state = runtime();
        if state.started {
            WAKE.notify_all();
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m8_keep_drain() {
    let mut state = runtime();
    while state.busy {
        state = IDLE.wait(state).unwrap_or_else(|e| e.into_inner());
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m8_keep_quit() {
    let mut state = runtime();
    STOP.store(true, SeqCst);
    if !state.started {
        return;
    }
    WAKE.notify_all();
    if !state.joined {
        state.joined = true;
        let (state, _) = FINISHED
            .wait_timeout_while(state, Duration::from_millis(200), |state| !state.finished)
            .unwrap_or_else(|e| e.into_inner());
        if !state.finished {
            unsafe {
                log!("GPU clock keeper: its thread did not stop within 200 ms at quit");
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    Vrr,
    Unfocused,
    Covered,
    Suspended,
    Discarded,
    Revoked,
    Stale,
    Heavy,
    Serious,
    Power,
    Cap,
}

impl Hold {
    fn thermal_or_power(self) -> bool {
        matches!(self, Self::Heavy | Self::Serious | Self::Power)
    }
    fn reason(self) -> &'static CStr {
        match self {
            Self::Vrr => c"VRR pacing is active",
            Self::Unfocused => c"the window is not focused",
            Self::Covered => c"the window is covered",
            Self::Suspended => c"graphics are suspended",
            Self::Discarded => c"the app is being suspended",
            Self::Revoked => c"GPU access was revoked",
            Self::Stale => c"nothing is presented",
            Self::Heavy => c"the thermal pressure is heavy or worse",
            Self::Serious => c"the thermal state is serious",
            Self::Power => c"Low Power Mode is on",
            Self::Cap => c"the frame rate cap changed",
        }
    }
}

fn pressure_name(pressure: i32) -> &'static CStr {
    match pressure {
        0 => c"nominal",
        1 => c"moderate",
        2 => c"heavy",
        3 => c"trapping",
        4 => c"sleeping",
        _ => c"not known",
    }
}

fn pressure() -> i32 {
    static TOKEN: OnceLock<Option<i32>> = OnceLock::new();
    unsafe {
        let token = TOKEN.get_or_init(|| {
            let mut token = 0;
            (notify_register_check(kOSThermalNotificationPressureLevelName, &mut token) == 0)
                .then_some(token)
        });
        let mut level = 0;
        if let Some(token) = *token
            && notify_get_state(token, &mut level) == 0
            && level <= 4
        {
            level as i32
        } else {
            -1
        }
    }
}

fn hold(now: u64, pressure: i32) -> Option<Hold> {
    unsafe {
        if (HOST.vrr)() != 0 {
            return Some(Hold::Vrr);
        }
        if dm_focus_now() != 1 {
            return Some(Hold::Unfocused);
        }
        if front_window_covered() != 0 {
            return Some(Hold::Covered);
        }
        if HOST.suspended() {
            return Some(Hold::Suspended);
        }
        if HOST.discarding() {
            return Some(Hold::Discarded);
        }
        if (*HOST.lost).load(SeqCst) != 0 {
            return Some(Hold::Revoked);
        }
        if now.saturating_sub(LAST_PRESENT.load(Relaxed)) > 250_000_000 {
            return Some(Hold::Stale);
        }
        if pressure >= 2 {
            return Some(Hold::Heavy);
        }
        let info = send!(objc_getClass(c"NSProcessInfo".as_ptr()), c"processInfo"; Id);
        if send!(info, c"thermalState"; isize) >= 2 {
            return Some(Hold::Serious);
        }
        if send!(info, c"isLowPowerModeEnabled"; bool) {
            return Some(Hold::Power);
        }
        None
    }
}

fn gpu_load(frame: u64, mut sample: impl FnMut(u64) -> f64) -> f64 {
    // Allow eight frames for feedback. Match the timing line's thirty samples.
    let mut sum = 0.0;
    let mut n = 0;
    for distance in 8..frame.min(38) {
        let ms = sample(frame - distance);
        if ms >= 0.0 {
            sum += ms;
            n += 1;
        }
    }
    if n >= 4 { sum / f64::from(n) } else { -1.0 }
}

struct Kernel {
    pipeline: Owned,
    queue: Owned,
    buffer: Owned,
}

unsafe fn message(error: Id) -> Text {
    unsafe {
        if error.is_null() {
            return c"no error".as_ptr();
        }
        let description = send!(error, c"localizedDescription"; Id);
        send!(description, c"UTF8String"; Text)
    }
}

impl Kernel {
    unsafe fn compile(device: Id) -> Result<Self, Id> {
        const SOURCE: &CStr = c"#include <metal_stdlib>
using namespace metal;
kernel void dm_keep(device float *o [[buffer(0)]], constant uint &n [[buffer(1)]], uint t [[thread_position_in_grid]]) {
    float x = t;
    for (uint i = 0; i < n; i++) x = fma(x, 1.0000001f, 0.5f);
    if (x == 12345.f) o[t] = x;
}
";
        unsafe {
            let mut error = NIL;
            let library = Owned(send!(device, c"newLibraryWithSource:options:error:",
                Id => string(SOURCE), Id => NIL, *mut Id => &mut error; Id));
            let function =
                Owned(send!(library.0, c"newFunctionWithName:", Id => string(c"dm_keep"); Id));
            if function.0.is_null() {
                return Err(error);
            }
            let pipeline = Owned(send!(device, c"newComputePipelineStateWithFunction:error:",
                Id => function.0, *mut Id => &mut error; Id));
            if pipeline.0.is_null() {
                return Err(error);
            }
            let queue = Owned(send!(device, c"newCommandQueue"; Id));
            if queue.0.is_null() {
                return Err(error);
            }
            let buffer = Owned(
                send!(device, c"newBufferWithLength:options:", usize => 4096, usize => 32; Id),
            );
            if buffer.0.is_null() {
                return Err(error);
            }
            Ok(Self {
                pipeline,
                queue,
                buffer,
            })
        }
    }

    unsafe fn spin(&self) -> Result<u64, Id> {
        let iterations: u32 = 35_000;
        unsafe {
            let cb = send!(self.queue.0, c"commandBuffer"; Id);
            let encoder = send!(cb, c"computeCommandEncoder"; Id);
            if encoder.is_null() {
                return Err(NIL);
            }
            send!(encoder, c"setComputePipelineState:", Id => self.pipeline.0; ());
            send!(encoder, c"setBuffer:offset:atIndex:", Id => self.buffer.0, usize => 0, usize => 0; ());
            send!(encoder, c"setBytes:length:atIndex:", *const u32 => &iterations, usize => 4, usize => 1; ());
            send!(encoder, c"dispatchThreadgroups:threadsPerThreadgroup:",
                Triple => Triple(1, 1, 1), Triple => Triple(32, 1, 1); ());
            send!(encoder, c"endEncoding"; ());
            let started = now_ns();
            send!(cb, c"commit"; ());
            send!(cb, c"waitUntilCompleted"; ());
            let elapsed = now_ns().wrapping_sub(started);
            let error = send!(cb, c"error"; Id);
            if error.is_null() {
                Ok(elapsed)
            } else {
                Err(error)
            }
        }
    }
}

struct Tick {
    policy: Keeper,
    event: Event,
    now: u64,
    gpu_ms: f64,
    pressure: i32,
    reason: Option<Hold>,
    cap_raised: bool,
    was_armed: bool,
    was_rearms: u32,
}

impl Tick {
    fn sample(now: u64) -> Self {
        let pressure = pressure();
        let reason = hold(now, pressure);
        let gpu_ms = unsafe { gpu_load((*HOST.current).load(SeqCst), |frame| mtl_gpu_ms(frame)) };
        let mut state = runtime();
        let keeper = &mut state.policy;
        let was_armed = keeper.armed != 0;
        let was_rearms = keeper.rearms;
        let cap_raised = keeper.cap_raised != 0;
        let event = keeper.step(now, gpu_ms, reason.is_none());
        Self {
            policy: *keeper,
            event,
            now,
            gpu_ms,
            pressure,
            reason,
            cap_raised,
            was_armed,
            was_rearms,
        }
    }

    fn sleep(&self) {
        // Leaving a sustain should allow the probe to start without a gap.
        if self.event == Event::SustainEnd && self.policy.longer() && !self.policy.scripted() {
            return;
        }
        let state = runtime();
        if STOP.load(SeqCst) || state.policy.spin() {
            return;
        }
        if !state.policy.longer() && state.policy.armed == 0 {
            drop(WAKE.wait(state));
        } else {
            drop(WAKE.wait_timeout(state, Duration::from_nanos(4 * TICK)));
        }
    }
}

#[derive(Default)]
struct Report {
    lines: u32,
    sustain_lines: u32,
    held: bool,
    held_lines: u32,
    started: u64,
    spun: u64,
}

fn log_line(lines: &mut u32, number: u32) -> bool {
    let line = *lines;
    *lines = lines.wrapping_add(1);
    line < LOG_LIMIT || number == 0 || number.is_power_of_two()
}

impl Report {
    unsafe fn event(&mut self, tick: &Tick) {
        let k = &tick.policy;
        let event = tick.event;
        if event == Event::None {
            return;
        }
        let why = tick.reason.or(tick.cap_raised.then_some(Hold::Cap));
        let gpu = tick.gpu_ms;
        let elapsed = tick.now.saturating_sub(self.started) as f64 / 1e9;
        let spun = self.spun as f64 / 1e6;
        let frame = k.period * 1e3;
        let short = k.minimum() * 1e3;
        unsafe {
            if matches!(event, Event::Sustain | Event::SustainEnd) {
                if !log_line(&mut self.sustain_lines, k.sustains) {
                    return;
                }
                if event == Event::Sustain {
                    log!(
                        "GPU clock keeper: sustain %u: a frame's GPU time %.1f ms at the shortest hold (%.1f ms) after a won probe; keeping the clock up",
                        k.sustains,
                        gpu,
                        short
                    );
                } else if why.is_none() && k.scripted() {
                    log!(
                        "GPU clock keeper: sustain %u ended after %.1f s, %.0f ms of spinning: frames held %.1f ms, %.1f times the shortest, a hold the game chose",
                        k.sustains,
                        elapsed,
                        spun,
                        frame,
                        frame / short
                    );
                } else if why.is_none() && k.longer() {
                    let status = if k.armed != 0 {
                        c""
                    } else {
                        c"; it did not hold the shortest hold, so it is disarmed"
                    };
                    log!(
                        "GPU clock keeper: sustain %u ended after %.1f s, %.0f ms of spinning: frames held %.1f ms anyway%s",
                        k.sustains,
                        elapsed,
                        spun,
                        frame,
                        status.as_ptr()
                    );
                } else {
                    log!(
                        "GPU clock keeper: sustain %u ended after %.1f s, %.0f ms of spinning: %s",
                        k.sustains,
                        elapsed,
                        spun,
                        why.map_or(c"the GPU stayed light", Hold::reason).as_ptr()
                    );
                }
                return;
            }
            if !log_line(&mut self.lines, k.probes) {
                return;
            }
            match event {
                Event::Start => log!(
                    "GPU clock keeper: probe %u: frames held %.1f ms against %.1f ms at the shortest, a frame's GPU time %.1f ms, thermal pressure %s; keeping the GPU busy",
                    k.probes,
                    frame,
                    short,
                    gpu,
                    pressure_name(tick.pressure).as_ptr()
                ),
                Event::Won => log!(
                    "GPU clock keeper: probe %u won: frames back to %.1f ms after %.1f s, %.0f ms of spinning (%u won, %u lost so far)%s",
                    k.probes,
                    frame,
                    elapsed,
                    spun,
                    k.won,
                    k.lost,
                    if k.state == SUSTAIN {
                        c"; sustaining the clock at the shortest hold"
                    } else {
                        c""
                    }
                    .as_ptr()
                ),
                Event::Lost => log!(
                    "GPU clock keeper: probe %u lost: frames still held %.1f ms, a frame's GPU time %.1f ms, %.0f ms of spinning; %s (%u won, %u lost so far)",
                    k.probes,
                    frame,
                    gpu,
                    spun,
                    if k.state == DONE {
                        c"no more tries until the hold shortens"
                    } else {
                        c"next try after a wait"
                    }
                    .as_ptr(),
                    k.won,
                    k.lost
                ),
                Event::Scripted => log!(
                    "GPU clock keeper: probe %u stopped: frames held %.1f ms, %.1f times the shortest, a hold the game chose (not probed)",
                    k.probes,
                    frame,
                    frame / short
                ),
                _ => log!(
                    "GPU clock keeper: probe %u stopped: %s",
                    k.probes,
                    why.map_or(c"?", Hold::reason).as_ptr()
                ),
            }
        }
    }

    unsafe fn update(&mut self, tick: &Tick) {
        let k = &tick.policy;
        let report_arm = k.relapses.wrapping_add(k.rearms) <= LOG_LIMIT;
        unsafe {
            if k.armed != 0 && !tick.was_armed && report_arm {
                if k.rearms != tick.was_rearms {
                    log!(
                        "GPU clock keeper: sustain armed again: a won probe after a lapse (re-arm %u)",
                        k.rearms
                    );
                } else {
                    log!(
                        "GPU clock keeper: sustain armed: frames held %.1f ms again %.1f s after a won probe (relapse %u)",
                        k.period * 1e3,
                        k.relapse_s,
                        k.relapses
                    );
                }
            }
            self.event(tick);
            if k.armed == 0 && tick.was_armed && report_arm {
                if k.t_block > tick.now {
                    log!(
                        "GPU clock keeper: sustain disarmed: %d sustains in a row were stepped out of within %.0f s; not armed again for %.0f s",
                        SUSTAIN_TRIES,
                        RELAPSE_NS as f64 / 1e9,
                        k.block_ns as f64 / 1e9
                    );
                } else {
                    log!(
                        "GPU clock keeper: sustain disarmed: %.0f s at the shortest hold with nothing to keep up; the next won probe arms it again",
                        ARMED_NS as f64 / 1e9
                    );
                }
            }
            if tick.event == Event::Sustain || (tick.event == Event::Won && k.state == SUSTAIN) {
                self.started = tick.now;
                self.spun = 0;
            } else if tick.event == Event::SustainEnd {
                self.spun = 0;
            }
            if k.longer() {
                let reason = tick.reason.filter(|hold| hold.thermal_or_power());
                if reason.is_some() != self.held {
                    self.held = reason.is_some();
                    let pressure = pressure_name(tick.pressure).as_ptr();
                    if self.held_lines < LOG_LIMIT * 2 {
                        if let Some(reason) = reason {
                            log!(
                                "GPU clock keeper: held back: %s (thermal pressure %s); frames held %.1f ms, a frame's GPU time %.1f ms",
                                reason.reason().as_ptr(),
                                pressure,
                                k.period * 1e3,
                                tick.gpu_ms
                            );
                        } else {
                            log!(
                                "GPU clock keeper: no longer held back by heat or Low Power Mode (thermal pressure %s)",
                                pressure
                            );
                        }
                    }
                    self.held_lines = self.held_lines.wrapping_add(1);
                }
            }
        }
    }
}

fn begin_spin() -> bool {
    let mut state = runtime();
    let k = &state.policy;
    let blocked = unsafe {
        STOP.load(SeqCst)
            || HOST.suspended()
            || HOST.discarding()
            || (*HOST.lost).load(SeqCst) != 0
            || k.cap_raised != 0
            || (!k.longer() && k.state != SUSTAIN)
    };
    state.busy = !blocked;
    !blocked
}

fn worker() {
    let mut kernel = None;
    let mut report = Report::default();
    let mut next = 0;
    while !STOP.load(SeqCst) {
        let _pool = Pool::new();
        unsafe {
            let now = now_ns();
            if now >= next {
                let tick = Tick::sample(now);
                if tick.event == Event::Start {
                    if kernel.is_none() {
                        match Kernel::compile(*HOST.device) {
                            Ok(value) => kernel = Some(value),
                            Err(error) => {
                                ON.store(false, SeqCst);
                                log!(
                                    "[RED] GPU clock keeper: cannot make its kernel (%s); off",
                                    message(error)
                                );
                                break;
                            }
                        }
                        // Do not charge initial shader compilation to the probe.
                        report.started = now_ns();
                        let mut state = runtime();
                        if state.policy.state == PROBE {
                            state.policy.t_state = report.started;
                        }
                        if STOP.load(SeqCst) {
                            break;
                        }
                    } else {
                        report.started = now;
                    }
                    report.spun = 0;
                }
                report.update(&tick);
                if tick.policy.spin() {
                    next = now_ns().wrapping_add(TICK);
                } else {
                    tick.sleep();
                    next = 0;
                }
                continue;
            }
            if (HOST.gpu_inflight)() != 0 {
                usleep(500);
                continue;
            }
            if !begin_spin() {
                next = 0;
                continue;
            }
            let result = kernel.as_ref().ok_or(NIL).and_then(|kernel| kernel.spin());
            {
                let mut state = runtime();
                state.busy = false;
                IDLE.notify_all();
            }
            match result {
                Ok(elapsed) => report.spun = report.spun.wrapping_add(elapsed),
                Err(error) => {
                    if error.is_null() {
                        log!("[RED] GPU clock keeper: cannot encode spin command buffer; off");
                    } else {
                        log!(
                            "[RED] GPU clock keeper: spin command buffer failed (%s); off",
                            message(error)
                        );
                        (HOST.lost_check)(error, c"GPU clock keeper".as_ptr());
                    }
                    ON.store(false, SeqCst);
                    break;
                }
            }
        }
    }
    drop(kernel);
    let mut state = runtime();
    state.finished = true;
    FINISHED.notify_all();
}
