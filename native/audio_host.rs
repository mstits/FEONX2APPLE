// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AudioOut, device routing, Input/Output streams and the renderer's PCM sink.
//! Derived from nxnative hle_audio.c and its teardown includes. See NOTICE.
//!
//! AOS_LOCK owns registry membership, lifecycle and handoff between consumers.
//! The output mutex serializes producers and reclamation. The single consumer
//! uses acquire/release rings and never locks, allocates or logs during render.
//! No whole-output reference may overlap those independent field accesses.
#![allow(non_snake_case)] // Keep the HLE callback names next to the SDK table.
use crate::{
    audio::{feo_audio_fold, feo_audio_gain, feo_audio_pcm, feo_audio_route},
    force::{Entry, dm_bigstack_enter},
};
use std::{
    ffi::{CStr, c_char, c_void},
    mem::{self, size_of},
    ptr::{self, null, null_mut},
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicU32, AtomicU64,
        Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
    },
};
type Ptr = *mut c_void;
type ConstPtr = *const c_void;
type Text = *const c_char;
type Task = unsafe extern "C" fn(Ptr);
const AOMAX: usize = 16;
const QMAX: usize = 64;
const OWNED: usize = 48;
const RATE: i32 = 48000;
const STAGED: usize = RATE as usize / 100;
const LARGE: u32 = RATE as u32 / 150;
const STATE_STARTED: i32 = 0;
const STATE_STOPPED: i32 = 1;
const FMT_PCM16: i32 = 2;
const OS_NONE: i32 = 0;
const OS_STOPPED: i32 = 1;
const OS_STARTED: i32 = 2;
const OS_FLOAT: i32 = 5;
const OS_PCM16: i32 = 2;
const RES_FAIL: u32 = 0x2a2;
const RES_OK: u32 = 0;
const BK_NONE: i32 = 0;
const BK_AU: i32 = 1;
const BK_NULL: i32 = 2;
const AU_IDLE: i32 = 0;
const AU_STARTING: i32 = 1;
const AU_CANCELED: i32 = 2;
const AU_WAIT_CALLBACK: i32 = 3;
const AU_STOPPING: i32 = 4;
const AU_GUEST_AUDIO_OUT: i32 = 0;
const AU_OUTPUT_STREAM: i32 = 1;
const AU_PCM_OUT: i32 = 2;
const AU_DEVICE_SINK: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct OsFormat {
    format: i32,
    channels: i32,
    rate: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct AoutBuf {
    next: Ptr,
    ptr: Ptr,
    cap: u64,
    size: u64,
    offset: u64,
}
const _: () = assert!(size_of::<AoutBuf>() == 40 && size_of::<OsFormat>() == 12);

unsafe extern "C" {
    static mut g_is_arm32: i32;
    static mut g_guest32_base: *mut u8;
    fn dm_log(fmt: Text, ...);
    fn dm_bigstack_enter_n();
    fn dm_bigstack_caller(pc: Ptr) -> Ptr;
    fn module_of(pc: ConstPtr) -> Ptr;
    fn dm_host_helper_qos(qos: u32);
    fn now_ns() -> u64;
    fn objmap_put(key: ConstPtr, value: Ptr);
    fn objmap_del(key: ConstPtr) -> Ptr;
    fn objmap_get(key: ConstPtr) -> Ptr;
    fn hle_bind_system_event(ev: Ptr, autoclear: i32);
    fn hle_signal_system_event(ev: Ptr);
    fn hle_signal_bound_system_event(ev: Ptr) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(value: Text) -> i32;
    fn snprintf(out: *mut c_char, len: usize, fmt: Text, ...) -> i32;
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fwrite(p: ConstPtr, size: usize, n: usize, stream: Ptr) -> usize;
    fn fclose(file: Ptr) -> i32;
    fn malloc(n: usize) -> Ptr;
    fn calloc(n: usize, len: usize) -> *mut u8;
    fn free(p: Ptr);
    fn pthread_create(
        thread: *mut Ptr,
        attr: ConstPtr,
        entry: unsafe extern "C" fn(Ptr) -> Ptr,
        arg: Ptr,
    ) -> i32;
    fn pthread_join(thread: Ptr, res: *mut Ptr) -> i32;
    fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    fn pthread_mutex_init(m: Ptr, attr: ConstPtr) -> i32;
    fn pthread_mutex_destroy(m: Ptr) -> i32;
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
    fn pthread_cond_broadcast(cv: Ptr) -> i32;
    fn pthread_cond_timedwait_relative_np(cv: Ptr, m: Ptr, delay: *const [i64; 2]) -> i32;
    fn sched_yield() -> i32;
    fn usleep(microseconds: u32) -> i32;
    fn dispatch_semaphore_create(value: isize) -> Ptr;
    fn dispatch_semaphore_wait(sem: Ptr, deadline: u64) -> isize;
    fn dispatch_semaphore_signal(sem: Ptr) -> isize;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Ptr;
    fn dispatch_async_f(queue: Ptr, ctx: Ptr, work: Task);
    fn dispatch_sync_f(queue: Ptr, ctx: Ptr, work: Task);
    fn dispatch_retain(object: Ptr);
    fn dispatch_release(object: Ptr);
    fn AudioOutputUnitStart(unit: Ptr) -> i32;
    fn AudioOutputUnitStop(unit: Ptr) -> i32;
}

// Darwin arm64 pthread initializers. These globals survive the host's reset
// of ordinary mutable data, as do the corresponding route and stream locks.
#[repr(transparent)]
struct RawMutex([usize; 8]);
impl RawMutex {
    const fn new() -> Self {
        Self([0x32aaaba7, 0, 0, 0, 0, 0, 0, 0])
    }
}
struct Guard(*mut RawMutex);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0.cast());
        }
    }
}
unsafe fn lock(m: *mut RawMutex) -> Guard {
    unsafe {
        pthread_mutex_lock(m.cast());
    }
    Guard(m)
}
unsafe fn init(m: *mut RawMutex) {
    unsafe {
        pthread_mutex_init(m.cast(), null());
    }
}
unsafe fn destroy(m: *mut RawMutex) {
    unsafe {
        pthread_mutex_destroy(m.cast());
    }
}

// Produce a single format string at compile time, including for fatal errors.
const fn prefixed<const N: usize>(prefix: &[u8], fmt: &CStr) -> [u8; N] {
    let mut buf = [0; N];
    let mut i = 0;
    while i < N {
        buf[i] = if i < prefix.len() {
            prefix[i]
        } else {
            fmt.to_bytes_with_nul()[i - prefix.len()]
        };
        i += 1;
    }
    buf
}
macro_rules! log_line {
    ($prefix:literal,$fmt:expr $(,$arg:expr)* $(,)?) => {{
        const N:usize=$prefix.len()+$fmt.to_bytes_with_nul().len();
        const F:[u8;N]=prefixed($prefix,$fmt);
        dm_log(F.as_ptr().cast() $(,$arg)*)
    }};
}
macro_rules! log {
    ($($t:tt)*)=>{log_line!(b"[dm] ",$($t)*)};
}
macro_rules! die {
    ($($t:tt)*)=>{{log_line!(b"[dm] FATAL ",$($t)*); std::process::abort()}};
}

unsafe fn site(lr: Ptr, buf: &mut [c_char; 64]) -> Text {
    unsafe {
        let module = if lr.is_null() {
            null_mut()
        } else {
            module_of(lr)
        };
        if module.is_null() {
            return c"host".as_ptr();
        }
        // dm.h module_t starts with name[16], dir, base.
        let offset = lr
            .addr()
            .wrapping_sub(module.byte_add(24).cast::<usize>().read());
        snprintf(
            buf.as_mut_ptr(),
            buf.len(),
            c"%s+%#llx".as_ptr(),
            module,
            offset,
        );
        buf.as_ptr()
    }
}
unsafe fn aout_buf_data(b: *const AoutBuf) -> *mut u8 {
    unsafe {
        let p = (*b).ptr;
        if g_is_arm32 != 0 && (1..=u32::MAX as usize).contains(&p.addr()) {
            if g_guest32_base.is_null() {
                null_mut()
            } else {
                g_guest32_base.wrapping_add(p.addr())
            }
        } else {
            p.cast()
        }
    }
}

#[derive(Clone, Copy)]
struct Stats {
    calls: u64,
    count: u64,
    qsum: u64,
    underruns: u64,
    zero_bytes: u64,
    fmin: u32,
    fmax: u32,
}
struct Report {
    stats: Stats,
    id: i32,
    ch: i32,
    rate: i32,
}

// Single-consumer state. Access transfers only after quiescing the previous
// backend. A staged tail keeps q_played behind q_head until actually played.
struct Playback {
    need: u64,
    holds: u32,
    small: u32,
    pos: usize,
    staged: [u8; STAGED * 2 * 8],
    start: usize,
    end: usize,
}
struct Aout {
    m: RawMutex,
    event: Ptr,
    ch: i32,
    rate: i32,
    allow_early_release: bool,
    sink_pcm: bool,
    dev_ch: i32,
    state: AtomicI32,
    vol: AtomicU32,
    q: [AtomicPtr<AoutBuf>; QMAX],
    q_head: AtomicU32,
    q_tail: AtomicU32,
    q_played: AtomicU32,
    played_bytes: AtomicU64,
    rel: [*mut AoutBuf; QMAX],
    rel_head: AtomicU32,
    rel_tail: AtomicU32,
    early: [*mut AoutBuf; QMAX],
    early_head: u32,
    early_tail: u32,
    owned_pcm: *mut u8,
    owned_buf: [AoutBuf; OWNED],
    owned_busy: [AtomicU8; OWNED],
    queued_bytes: AtomicU64,
    target_bytes: AtomicU64,
    guest_in_q: AtomicU32,
    play: Playback,
    au: Ptr,
    start_phase: i32,
    reset_pending: bool,
    unit_lost: bool,
    closed: bool,
    hold_device: AtomicBool,
    device_pulling: AtomicBool,
    backend: i32,
    null_th: Ptr,
    null_run: AtomicBool,
    notify_sem: Ptr,
    notify_th: Ptr,
    notify_run: AtomicBool,
    notify_pending: AtomicBool,
    notify_armed: AtomicBool,
    rel_sem: Ptr,
    id: i32,
    nlog: i32,
    under_n: AtomicU64,
    under_b: AtomicU64,
    stats: Stats,
    report: Stats,
    st_pending: AtomicBool,
    dump: Ptr,
    dump_tried: bool,
    dump_ch: i32,
    cb_n: AtomicU64,
    wd_n: u64,
    wd_t: u64,
    route_until: u64,
    stalled: bool,
    retry_ms: u32,
    retry_at: u64,
    guest_key: ConstPtr,
    free_blocks: bool,
}
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut AOS_LOCK: RawMutex = RawMutex::new();
#[unsafe(link_section = "__DATA,__dm_keep")]
static mut AOS_CV: [usize; 6] = [0x3cb0b1bb, 0, 0, 0, 0, 0];
#[unsafe(link_section = "__DATA,__dm_keep")]
static AUDIO_STOPPING: AtomicBool = AtomicBool::new(false);
static mut AOS: [*mut Aout; AOMAX] = [null_mut(); AOMAX];
static mut WD_TH: Ptr = null_mut();
static mut WD_ON: bool = false;
static mut WD_STOP: bool = false;
static mut SUSPENDED: bool = false;
static mut PAUSED: bool = false;
static HINT: AtomicU32 = AtomicU32::new(0);
static MUTED: AtomicI32 = AtomicI32::new(-1);
static RENDERS: AtomicU64 = AtomicU64::new(0);
static NOPEN: AtomicI32 = AtomicI32::new(0);

unsafe fn ao_find_locked(g: ConstPtr) -> *mut Aout {
    if g.is_null() {
        return null_mut();
    }
    unsafe {
        AOS.into_iter()
            .find(|&a| !a.is_null() && (*a).guest_key == g)
            .unwrap_or(null_mut())
    }
}
unsafe fn au_info(g: Ptr, ch: i32, state: i32) {
    unsafe {
        g.cast::<[i32; 4]>()
            .write_unaligned([RATE, ch, FMT_PCM16, state])
    }
}
unsafe fn require_opened(g: ConstPtr) {
    unsafe {
        if g.is_null()
            || g.cast::<i32>().read_unaligned() != RATE
            || g.cast::<i32>().add(2).read_unaligned() != FMT_PCM16
        {
            die!(c"AudioOut %p was not created by the host", g);
        }
    }
}
unsafe fn lookup<T>(g: ConstPtr, closed: T, f: impl FnOnce(*mut Aout) -> T) -> T {
    unsafe {
        let guard = lock(&raw mut AOS_LOCK);
        let a = ao_find_locked(g);
        if a.is_null() {
            drop(guard);
            require_opened(g);
            closed
        } else {
            f(a)
        }
    }
}
unsafe fn au_note(a: *mut Aout, what: &CStr, lr: Ptr) {
    unsafe {
        if (*a).nlog < 32 {
            (*a).nlog += 1;
            let end = if (*a).nlog == 32 {
                c"; not logged from here on"
            } else {
                c""
            };
            log!(
                c"audio #%d %s (call site %s)%s",
                (*a).id,
                what.as_ptr(),
                site(lr, &mut [0; 64]),
                end.as_ptr()
            );
        }
    }
}

fn env_on(name: &CStr) -> bool {
    unsafe {
        let value = getenv(name.as_ptr());
        !value.is_null() && atoi(value) != 0
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_muted() -> i32 {
    let v = MUTED.load(Acquire);
    if v >= 0 {
        return v;
    }
    let want = i32::from(env_on(c"DM_AUDIO_MUTE"));
    MUTED
        .compare_exchange(-1, want, AcqRel, Acquire)
        .err()
        .unwrap_or(want)
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_mute_set(on: i32) {
    let want = i32::from(on != 0);
    if MUTED.swap(want, AcqRel).max(0) != want {
        let msg = if want != 0 { c"muted" } else { c"unmuted" };
        unsafe { log!(c"audio: %s", msg.as_ptr()) }
    }
}
fn target(ch: i32, frames: u32) -> u64 {
    if frames <= LARGE {
        return 0;
    }
    u64::from(
        frames
            .wrapping_mul(2)
            .wrapping_add(480)
            .min(OWNED as u32 * 240),
    ) * ch as u64
        * 2
}
unsafe fn sync_hint(a: *mut Aout) {
    unsafe {
        (*a).target_bytes
            .fetch_max(target((*a).ch, HINT.load(Acquire)), Release);
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_io_buffer_hint(frames: u32) {
    HINT.store(if frames > LARGE { frames } else { 0 }, Release);
    unsafe {
        let _guard = lock(&raw mut AOS_LOCK);
        for a in AOS {
            if !a.is_null() {
                sync_hint(a)
            }
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_audio_render_calls() -> u64 {
    RENDERS.load(Relaxed)
}

unsafe fn signal_release(a: *mut Aout) {
    unsafe {
        if !(*a).event.is_null() {
            (*a).notify_pending.store(true, Release);
            if !(*a).notify_armed.swap(true, AcqRel) {
                dispatch_semaphore_signal((*a).notify_sem);
            }
        }
        if !(*a).rel_sem.is_null() {
            dispatch_semaphore_signal((*a).rel_sem);
        }
    }
}
unsafe extern "C" fn event_notify(p: Ptr) -> Ptr {
    unsafe {
        let a = p.cast::<Aout>();
        pthread_set_qos_class_self_np(0x21, 0);
        loop {
            dispatch_semaphore_wait((*a).notify_sem, u64::MAX);
            if (*a).notify_pending.swap(false, AcqRel) {
                hle_signal_system_event((*a).event);
            }
            // Acquire a producer that observed armed=true before rechecking.
            (*a).notify_armed.swap(false, AcqRel);
            if !(*a).notify_run.load(Acquire) {
                break;
            }
            if (*a).notify_pending.load(Acquire) && !(*a).notify_armed.swap(true, AcqRel) {
                dispatch_semaphore_signal((*a).notify_sem);
            }
        }
        null_mut()
    }
}

// Ring cursors count submissions modulo 2^32. The producer cannot lap the
// consumer because both outstanding descriptors and PCM slots are bounded.
fn idx(i: u32) -> usize {
    i as usize & (QMAX - 1)
}
unsafe fn owned_slot(a: *mut Aout, b: *mut AoutBuf) -> Option<usize> {
    let base = unsafe { (&raw const (*a).owned_buf).cast::<AoutBuf>() };
    let n = b.addr().wrapping_sub(base.addr()) / size_of::<AoutBuf>();
    (n < OWNED).then_some(n)
}
unsafe fn copy_slot(a: *mut Aout, b: *mut AoutBuf, start: usize) -> Option<*mut AoutBuf> {
    unsafe {
        let cap = 1024 * (*a).ch as usize * 2;
        let count = ((*b).size as usize).saturating_sub(start);
        if count > cap {
            return None;
        }
        let slot = (*a)
            .owned_busy
            .iter()
            .position(|used| used.compare_exchange(0, 1, AcqRel, Relaxed).is_ok())?;
        let dst = (*a).owned_pcm.add(cap * slot);
        if count != 0 {
            ptr::copy_nonoverlapping(aout_buf_data(b).add(start), dst, count)
        }
        let result = &raw mut (*a).owned_buf[slot];
        result.write(AoutBuf {
            next: null_mut(),
            ptr: dst.cast(),
            cap: cap as u64,
            size: count as u64,
            offset: 0,
        });
        Some(result)
    }
}
unsafe fn publish_release(a: *mut Aout, b: *mut AoutBuf) {
    unsafe {
        let w = (*a).rel_tail.load(Relaxed);
        if w.wrapping_sub((*a).rel_head.load(Acquire)) >= QMAX as u32 {
            die!(c"AudioOut released queue overflow")
        }
        (*a).rel[idx(w)] = b;
        (*a).rel_tail.store(w.wrapping_add(1), Release);
        (*a).guest_in_q.fetch_sub(1, Release);
    }
}
unsafe fn promote_pending(a: *mut Aout) {
    unsafe {
        let mut released = false;
        let head = (*a).q_head.load(Relaxed);
        let tail = (*a).q_tail.load(Acquire);
        let mut i = head;
        while i != tail {
            let slot = &(*a).q[idx(i)];
            let b = slot.load(Relaxed);
            if owned_slot(a, b).is_none() && !b.is_null() {
                let offset = if i == head { (*a).play.pos } else { 0 };
                if let Some(copy) = copy_slot(a, b, offset) {
                    slot.store(copy, Relaxed);
                    if i == head {
                        (*a).play.pos = 0
                    }
                    publish_release(a, b);
                    released = true;
                }
            }
            i = i.wrapping_add(1);
        }
        if released {
            signal_release(a)
        }
    }
}

unsafe fn audio_dump(a: *mut Aout, b: *const AoutBuf) {
    unsafe {
        if !(*a).dump_tried {
            (*a).dump_tried = true;
            let env = getenv(c"DM_AUDIO_DUMP".as_ptr());
            if !env.is_null() && *env != 0 {
                let mut buf = [0; 1024];
                let path = buf.as_mut_ptr();
                let n = if (*a).id == 0 {
                    snprintf(path, buf.len(), c"%s".as_ptr(), env)
                } else {
                    snprintf(path, buf.len(), c"%s.%d".as_ptr(), env, (*a).id)
                };
                if n as usize >= buf.len() {
                    log!(c"[RED] DM_AUDIO_DUMP path too long for audio #%d", (*a).id)
                } else {
                    (*a).dump = fopen(path, c"wb".as_ptr());
                    if (*a).dump.is_null() {
                        log!(c"[RED] DM_AUDIO_DUMP cannot open %s", path)
                    } else {
                        log!(c"audio #%d DM_AUDIO_DUMP: its blocks (%d channels, 16-bit, %d Hz) go to %s",(*a).id,(*a).dump_ch,(*a).rate,path)
                    }
                }
            }
        }
        let file = (*a).dump;
        if file.is_null() || b.is_null() || (*b).ptr.is_null() || (*b).size == 0 {
            return;
        }
        if !(*a).sink_pcm {
            fwrite(aout_buf_data(b).cast(), 1, (*b).size as usize, file);
            return;
        }
        let mut src = (*b).ptr.cast::<i16>();
        let mut frames = (*b).size as usize / 16;
        let mut buf = [0i16; 128 * 6];
        let ch = (*a).dump_ch as u32;
        while frames != 0 {
            let n = frames.min(128);
            feo_audio_route(src, buf.as_mut_ptr(), n, ch);
            fwrite(buf.as_ptr().cast(), 2, n * ch as usize, file);
            src = src.add(n * 8);
            frames -= n;
        }
    }
}
unsafe fn au_append(a: *mut Aout, b: *mut AoutBuf) -> u32 {
    unsafe {
        let guard = lock(&raw mut (*a).m);
        let t = (*a).q_tail.load(Relaxed);
        let h = (*a).q_head.load(Acquire);
        let r = (*a).rel_head.load(Acquire);
        if t.wrapping_sub(h) >= QMAX as u32
            || t.wrapping_sub(r).wrapping_sub((*a).early_head) >= QMAX as u32
        {
            return 0;
        }
        audio_dump(a, b);
        let desired = (*a).target_bytes.load(Acquire);
        let copy = if desired > 0
            && (*a).queued_bytes.load(Acquire) < desired
            && (*a).state.load(Acquire) == STATE_STARTED
            && !b.is_null()
            && !(*b).ptr.is_null()
            && (*a).early_tail.wrapping_sub((*a).early_head) < QMAX as u32
        {
            copy_slot(a, b, 0)
        } else {
            None
        };
        (*a).q[idx(t)].store(copy.unwrap_or(b), Relaxed);
        if !b.is_null() {
            (*a).queued_bytes.fetch_add((*b).size, Relaxed);
        }
        if copy.is_none() {
            (*a).guest_in_q.fetch_add(1, Relaxed);
        }
        (*a).q_tail.store(t.wrapping_add(1), Release);
        if copy.is_some() {
            (*a).early[idx((*a).early_tail)] = b;
            (*a).early_tail = (*a).early_tail.wrapping_add(1);
            drop(guard);
            signal_release(a);
        }
        1
    }
}
unsafe fn au_pop_released(a: *mut Aout, more: *mut i32) -> *mut AoutBuf {
    unsafe {
        let _guard = lock(&raw mut (*a).m);
        let mut r = (*a).rel_head.load(Relaxed);
        let w = (*a).rel_tail.load(Acquire);
        let b = if r != w {
            let b = (*a).rel[idx(r)];
            r = r.wrapping_add(1);
            (*a).rel_head.store(r, Release);
            b
        } else if (*a).early_head != (*a).early_tail {
            let b = (*a).early[idx((*a).early_head)];
            (*a).early_head = (*a).early_head.wrapping_add(1);
            b
        } else {
            null_mut()
        };
        if !more.is_null() {
            *more = i32::from(r != w || (*a).early_head != (*a).early_tail)
        }
        b
    }
}
unsafe fn release_pending(a: *mut Aout) -> bool {
    unsafe {
        let guard = lock(&raw mut (*a).m);
        let mut h = (*a).q_head.load(Relaxed);
        let t = (*a).q_tail.load(Acquire);
        let flushed = h != t || (*a).play.start != (*a).play.end;
        let mut released = false;
        while h != t {
            let b = (*a).q[idx(h)].load(Relaxed);
            if let Some(slot) = owned_slot(a, b) {
                (*a).owned_busy[slot].store(0, Release);
            } else {
                publish_release(a, b);
                released = true;
            }
            h = h.wrapping_add(1);
        }
        (*a).q_head.store(h, Release);
        (*a).q_played.store(h, Release);
        (*a).queued_bytes.store(0, Release);
        (*a).guest_in_q.store(0, Release);
        let play = &mut (*a).play;
        play.pos = 0;
        play.start = 0;
        play.end = 0;
        play.need = 0;
        play.holds = 0;
        drop(guard);
        if released {
            signal_release(a)
        }
        flushed
    }
}

// Only the active consumer reads a descriptor's PCM. Publishing a release
// relinquishes every byte of it, including any staged tail copied here.
unsafe fn pull_pcm(a: *mut Aout, output: *mut u8, requested: usize, stage: bool) {
    unsafe {
        let play = &mut (*a).play;
        let mut released = false;
        let mut n = requested;
        let mut dst = output;
        let mut h = (*a).q_head.load(Relaxed);
        if play.start < play.end && (*a).state.load(Acquire) == STATE_STARTED {
            let used = n.min(play.end - play.start);
            ptr::copy_nonoverlapping(play.staged.as_ptr().add(play.start), dst, used);
            play.start += used;
            dst = dst.add(used);
            n -= used;
            if play.start == play.end {
                (*a).q_played.store(h, Release)
            }
        }
        while n != 0 {
            let empty = h == (*a).q_tail.load(Acquire);
            let started = (*a).state.load(Acquire) == STATE_STARTED;
            if empty || !started {
                if empty && started {
                    (*a).under_n.fetch_add(1, SeqCst);
                    (*a).under_b.fetch_add(n as u64, SeqCst);
                }
                dst.write_bytes(0, n);
                break;
            }
            let b = (*a).q[idx(h)].load(Relaxed);
            let slot = owned_slot(a, b);
            let size = if b.is_null() { 0 } else { (*b).size as usize };
            let k = size.saturating_sub(play.pos).min(n);
            if k != 0 {
                ptr::copy_nonoverlapping(aout_buf_data(b).add(play.pos), dst, k);
            }
            dst = dst.add(k);
            n -= k;
            play.pos += k;
            let tail = size.saturating_sub(play.pos);
            let mut deduct = k;
            if n == 0
                && stage
                && slot.is_none()
                && (*a).target_bytes.load(Relaxed) == 0
                && tail != 0
                && tail <= play.staged.len()
                && tail <= STAGED * 2 * (*a).ch as usize
            {
                ptr::copy_nonoverlapping(
                    aout_buf_data(b).add(play.pos),
                    play.staged.as_mut_ptr(),
                    tail,
                );
                play.start = 0;
                play.end = tail;
                play.pos = size;
                deduct += tail;
            }
            (*a).queued_bytes.fetch_sub(deduct as u64, Release);
            if play.pos >= size {
                if let Some(slot) = slot {
                    (*a).owned_busy[slot].store(0, Release)
                } else {
                    publish_release(a, b);
                    released = true;
                }
                h = h.wrapping_add(1);
                (*a).q_head.store(h, Release);
                if play.start == play.end {
                    (*a).q_played.store(h, Release)
                }
                play.pos = 0;
            }
        }
        if requested != n {
            (*a).played_bytes.fetch_add((requested - n) as u64, Relaxed);
        }
        let gain = f32::from_bits((*a).vol.load(Relaxed));
        if gain != 1.0 {
            feo_audio_gain(output.cast(), requested / 2, gain)
        }
        if released {
            signal_release(a)
        }
    }
}
unsafe fn unit_channels(a: *mut Aout, route: i32) -> i32 {
    unsafe {
        if (*a).sink_pcm || (*a).ch == 6 {
            route
        } else {
            (*a).ch
        }
    }
}
unsafe fn pull_device(a: *mut Aout, dst: *mut u8, bytes: usize) {
    unsafe {
        let sink = (*a).sink_pcm;
        let early = (*a).allow_early_release;
        if !sink && ((*a).ch != 6 || (*a).dev_ch == 6) {
            pull_pcm(a, dst, bytes, early);
            return;
        }
        let input = if sink { 8 } else { 6 };
        let output = if (*a).dev_ch == 6 { 6 } else { 2 };
        let mut frames = bytes / (output * 2);
        let mut out = dst.cast::<i16>();
        let mut scratch = [0i16; 128 * 8];
        while frames != 0 {
            let n = frames.min(128);
            pull_pcm(
                a,
                scratch.as_mut_ptr().cast(),
                n * input * 2,
                early && n == frames,
            );
            if sink {
                feo_audio_route(scratch.as_ptr(), out, n, output as u32)
            } else {
                feo_audio_fold(scratch.as_ptr(), out, n)
            }
            out = out.add(n * output);
            frames -= n;
        }
    }
}
unsafe fn queued_blocks(a: *mut Aout) -> u32 {
    unsafe {
        let played = (*a).q_played.load(Acquire);
        (*a).q_tail.load(Acquire).wrapping_sub(played)
    }
}

unsafe fn snapshot(a: *mut Aout, frames: u32) {
    unsafe {
        let st = &mut (*a).stats;
        if st.calls == 0 || frames < st.fmin {
            st.fmin = frames
        }
        st.fmax = st.fmax.max(frames);
        st.qsum = st.qsum.wrapping_add(queued_blocks(a) as u64);
        st.count += 1;
        st.calls += 1;
        // Publish a single snapshot. The watchdog logs it off this thread.
        if st.calls.is_multiple_of(2000) && !(*a).st_pending.load(Acquire) {
            let under = (*a).under_n.load(SeqCst);
            let zeros = (*a).under_b.load(SeqCst);
            (*a).report = Stats {
                underruns: under.wrapping_sub(st.underruns),
                zero_bytes: zeros.wrapping_sub(st.zero_bytes),
                ..*st
            };
            (*a).st_pending.store(true, Release);
            *st = Stats {
                calls: st.calls,
                count: 0,
                qsum: 0,
                underruns: under,
                zero_bytes: zeros,
                fmin: u32::MAX,
                fmax: 0,
            };
        }
    }
}
unsafe fn hold_for_prebuffer(a: *mut Aout, frames: u32) -> bool {
    unsafe {
        let hint = HINT.load(Acquire);
        let want = target((*a).ch, hint.max(frames));
        let cur = (*a).target_bytes.load(Acquire);
        if want > cur {
            (*a).target_bytes.store(want, Release);
            (*a).play.small = 0;
            let need = frames as u64 * (*a).ch as u64 * 2;
            if need > (*a).play.need {
                (*a).play.need = need;
                (*a).play.holds = 0
            }
        } else if frames <= LARGE && hint == 0 && cur != 0 {
            (*a).play.small += 1;
            if (*a).play.small >= 64 {
                let _ = (*a).target_bytes.compare_exchange(cur, 0, AcqRel, Relaxed);
                (*a).play.small = 0;
            }
        }
        if frames > LARGE {
            (*a).play.small = 0
        }
        if (*a).play.need != 0 {
            let queued = (*a).queued_bytes.load(Acquire);
            if queued > 0
                && queued < (*a).play.need
                && (*a).play.holds < 4
                && (*a).state.load(Acquire) == STATE_STARTED
            {
                promote_pending(a);
                (*a).play.holds += 1;
                return true;
            }
            (*a).play.need = 0;
            (*a).play.holds = 0;
        }
        false
    }
}

// Interleaved PCM has one AudioBuffer, following the aligned list count.
#[repr(C)]
struct RenderList {
    count: u32,
    pad: u32,
    channels: u32,
    bytes: u32,
    data: *mut u8,
}
unsafe extern "C" fn au_render(
    ctx: Ptr,
    _flags: *mut u32,
    _ts: ConstPtr,
    _bus: u32,
    frames: u32,
    bl: Ptr,
) -> i32 {
    unsafe {
        let a = ctx.cast::<Aout>();
        let buf = bl.cast::<RenderList>();
        let dst = (*buf).data;
        let bytes = (*buf).bytes as usize;
        RENDERS.fetch_add(1, Relaxed);
        (*a).cb_n.fetch_add(1, Relaxed);
        snapshot(a, frames);
        // Sequentially consistent handoff pairs with quiesce. A late HAL
        // callback must not consume concurrently with the silent backend.
        (*a).device_pulling.store(true, SeqCst);
        let hold = (*a).hold_device.load(SeqCst) || hold_for_prebuffer(a, frames);
        if !hold {
            pull_device(a, dst, bytes);
            let want = (*a).target_bytes.load(Relaxed);
            if want != 0
                && (*a).state.load(Acquire) == STATE_STARTED
                && (*a).queued_bytes.load(Acquire) < want
            {
                promote_pending(a);
            }
        }
        (*a).device_pulling.store(false, Release);
        if bytes != 0 && (hold || MUTED.load(Relaxed) > 0) {
            dst.write_bytes(0, bytes)
        }
        0
    }
}
unsafe fn quiesce(a: *mut Aout) {
    unsafe {
        (*a).hold_device.store(true, SeqCst);
        while (*a).device_pulling.load(SeqCst) {
            sched_yield();
        }
    }
}
unsafe extern "C" fn null_sink(p: Ptr) -> Ptr {
    unsafe {
        let a = p.cast::<Aout>();
        dm_host_helper_qos(0x21);
        let rate = (*a).rate as u64;
        let channels = (*a).ch as usize;
        let mut scratch = [0i16; RATE as usize / 200 * 8];
        let mut deadline = now_ns();
        let mut remainder = 0;
        while (*a).null_run.load(Acquire) {
            deadline += 5_000_000;
            let now = now_ns();
            if deadline > now {
                usleep(((deadline - now) / 1000) as u32);
            } else if now - deadline > 100_000_000 {
                deadline = now
            }
            // Keep fractional frames for rates such as 11025 Hz.
            remainder += rate;
            let mut samples = (remainder / 200) as usize * channels;
            remainder %= 200;
            while samples != 0 {
                let n = samples.min(scratch.len());
                pull_pcm(a, scratch.as_mut_ptr().cast(), n * 2, false);
                samples -= n;
            }
        }
        null_mut()
    }
}
unsafe fn null_start(a: *mut Aout) {
    unsafe {
        quiesce(a);
        (*a).null_run.store(true, Release);
        if pthread_create(&raw mut (*a).null_th, null(), null_sink, a.cast()) != 0 {
            die!(c"AudioOut silent sink thread creation failed");
        }
        (*a).backend = BK_NULL;
    }
}
unsafe fn null_stop(a: *mut Aout) {
    unsafe {
        (*a).null_run.store(false, Release);
        pthread_join((*a).null_th, null_mut());
        (*a).backend = BK_NONE;
    }
}
unsafe fn au_halt(a: *mut Aout) {
    unsafe {
        if (*a).start_phase == AU_STARTING {
            (*a).start_phase = AU_CANCELED
        }
        if (*a).backend == BK_AU || (*a).start_phase == AU_WAIT_CALLBACK {
            quiesce(a);
            if (*a).backend == BK_AU {
                (*a).backend = BK_NONE
            }
            au_request_stop(a);
        }
        (*a).stalled = false;
        (*a).retry_ms = 0;
        (*a).retry_at = 0;
        (*a).route_until = 0;
    }
}
unsafe fn au_retry(a: *mut Aout, now: u64) {
    unsafe {
        (*a).stalled = true;
        (*a).retry_ms = if (*a).retry_ms == 0 {
            1000
        } else {
            ((*a).retry_ms * 2).min(8000)
        };
        (*a).retry_at = now + (*a).retry_ms as u64 * 1_000_000;
    }
}
unsafe fn au_replace(a: *mut Aout, route: i32) {
    unsafe {
        au_dispose((*a).au);
        let status = au_create(a, route);
        if status != 0 {
            log!(c"[RED] audio #%d: no AudioUnit after the media services reset or the route change (status %d): this output is silent until the next route change",(*a).id,status)
        }
        (*a).unit_lost = status != 0;
        (*a).reset_pending = false;
    }
}

// HAL start/stop may block for seconds. The caller only changes ownership
// under AOS_LOCK. A pending driver call can be the final owner after Close.
unsafe fn after_stop(a: *mut Aout) {
    unsafe {
        (*a).start_phase = AU_IDLE;
        if !AUDIO_STOPPING.load(Acquire) {
            if (*a).reset_pending {
                au_replace(a, dm_audio_output_channels())
            }
            if (*a).backend == BK_NULL && (*a).retry_at == 0 && (*a).route_until == 0 {
                au_request_start(a)
            }
        }
    }
}
unsafe extern "C" fn stop_device(p: Ptr) {
    unsafe {
        let a = p.cast::<Aout>();
        AudioOutputUnitStop((*a).au);
        let guard = lock(&raw mut AOS_LOCK);
        if (*a).closed {
            drop(guard);
            aout_free(a);
        } else {
            after_stop(a)
        }
    }
}
unsafe fn au_request_stop(a: *mut Aout) {
    unsafe {
        if !(*a).au.is_null() && (*a).start_phase != AU_STOPPING {
            (*a).start_phase = AU_STOPPING;
            dispatch_async_f(dispatch_get_global_queue(0x19, 0), a.cast(), stop_device);
        }
    }
}
unsafe extern "C" fn start_device(p: Ptr) {
    unsafe {
        let a = p.cast::<Aout>();
        let status = AudioOutputUnitStart((*a).au);
        let guard = lock(&raw mut AOS_LOCK);
        if (*a).closed {
            drop(guard);
            if status == 0 {
                AudioOutputUnitStop((*a).au);
            }
            aout_free(a);
        } else if (*a).start_phase == AU_CANCELED {
            if status == 0 {
                (*a).start_phase = AU_STOPPING;
                drop(guard);
                stop_device(p);
            } else {
                after_stop(a)
            }
        } else if status != 0 {
            if !(*a).stalled {
                log!(c"[RED] audio #%d: the AudioUnit did not start (status %d): the silent sink stands in, retrying",(*a).id,status)
            }
            (*a).start_phase = AU_IDLE;
            au_retry(a, now_ns());
        } else {
            (*a).wd_n = (*a).cb_n.load(Relaxed);
            (*a).start_phase = AU_WAIT_CALLBACK;
            (*a).wd_t = now_ns();
        }
    }
}
unsafe fn au_request_start(a: *mut Aout) {
    unsafe {
        if !(*a).au.is_null()
            && !SUSPENDED
            && !PAUSED
            && !WD_STOP
            && (*a).start_phase == AU_IDLE
            && !AUDIO_STOPPING.load(Acquire)
        {
            (*a).start_phase = AU_STARTING;
            dispatch_async_f(dispatch_get_global_queue(0x19, 0), a.cast(), start_device);
        }
    }
}

unsafe fn aout_free(a: *mut Aout) {
    unsafe {
        if !(*a).au.is_null() {
            au_dispose((*a).au)
        }
        if (*a).free_blocks {
            let mut h = (*a).q_head.load(Acquire);
            let t = (*a).q_tail.load(Acquire);
            while h != t {
                let b = (*a).q[idx(h)].load(Relaxed);
                if owned_slot(a, b).is_none() {
                    free(b.cast())
                }
                h = h.wrapping_add(1);
            }
            loop {
                let block = au_pop_released(a, null_mut());
                if block.is_null() {
                    break;
                }
                free(block.cast());
            }
        }
        if !(*a).dump.is_null() {
            fclose((*a).dump);
        }
        free((*a).owned_pcm.cast());
        if !(*a).notify_sem.is_null() {
            dispatch_release((*a).notify_sem)
        }
        if !(*a).rel_sem.is_null() {
            dispatch_release((*a).rel_sem)
        }
        destroy(&raw mut (*a).m);
        free(a.cast());
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn au_open_impl(
    g: Ptr,
    ev: Ptr,
    name: Text,
    param: *const u8,
    lr: Ptr,
    source: i32,
    with_rel_sem: bool,
    free_blocks: bool,
) -> u32 {
    unsafe {
        if g.is_null() || param.is_null() {
            return RES_FAIL;
        }
        let rate = param.cast::<i32>().read_unaligned();
        let ch = match param.add(4).cast::<u16>().read_unaligned() {
            0 => 2,
            n => n as i32,
        };
        let mut sb = [0; 64];
        if source == AU_OUTPUT_STREAM {
            if rate != 0 && !os_rate_ok(rate) {
                log!(
                    c"[RED] OutputStream sample rate %d: not supported (call site %s)",
                    rate,
                    site(lr, &mut sb)
                );
                return RES_FAIL;
            }
        } else if rate != 0 && rate != RATE {
            log!(c"[RED] AudioOut sample rate %d: audout takes 48 kHz only, the open fails with 0x699 (call site %s)",rate,site(lr,&mut sb));
            return 0x699;
        }
        // All fields admit all-zero storage. Initialize nonzero values and
        // the pthread mutex before publishing to any worker or registry.
        let a = calloc(1, size_of::<Aout>()).cast::<Aout>();
        if a.is_null() {
            return RES_FAIL;
        }
        dm_audio_muted();
        init(&raw mut (*a).m);
        (*a).event = ev;
        (*a).ch = ch;
        (*a).dev_ch = ch;
        (*a).rate = if rate == 0 { RATE } else { rate };
        (*a).sink_pcm = source == AU_DEVICE_SINK;
        (*a).allow_early_release = source == AU_GUEST_AUDIO_OUT;
        (*a).free_blocks = free_blocks;
        (*a).owned_pcm = calloc(OWNED, 1024 * ch as usize * 2);
        if (*a).owned_pcm.is_null() {
            die!(c"AudioOut owned_pcm calloc")
        }
        (*a).state.store(STATE_STOPPED, Relaxed);
        (*a).vol.store(1.0f32.to_bits(), Relaxed);
        sync_hint(a);
        if with_rel_sem {
            (*a).rel_sem = dispatch_semaphore_create(0);
            if (*a).rel_sem.is_null() {
                aout_free(a);
                return RES_FAIL;
            }
        }
        if !ev.is_null() {
            (*a).notify_sem = dispatch_semaphore_create(0);
            (*a).notify_run.store(true, Relaxed);
            if (*a).notify_sem.is_null()
                || pthread_create(&raw mut (*a).notify_th, null(), event_notify, a.cast()) != 0
            {
                aout_free(a);
                return RES_FAIL;
            }
            hle_bind_system_event(ev, 1);
        }
        (*a).id = NOPEN.fetch_add(1, SeqCst);
        let use_au = env_on(c"DM_AUDIO");
        let mut rb = [0; 24];
        if (*a).rate != RATE {
            snprintf(rb.as_mut_ptr(), rb.len(), c" %d Hz".as_ptr(), (*a).rate);
        }
        let name = if name.is_null() {
            c"(default)".as_ptr()
        } else {
            name
        };
        let output = if use_au {
            c"real output"
        } else {
            c"silent sink"
        };
        let event = if ev.is_null() {
            c", no release event (the game polls)"
        } else {
            c""
        };
        log!(
            c"audio #%d OpenAudioOut %s%s channels %d %s%s (call site %s)",
            (*a).id,
            name,
            rb.as_ptr(),
            ch,
            output.as_ptr(),
            event.as_ptr(),
            site(lr, &mut sb)
        );
        // Joining the setup thread can yield the guest core. Publish only
        // after setup has returned and the dump representation is latched.
        if use_au {
            au_open(a)
        }
        (*a).dump_ch = if !(*a).sink_pcm {
            ch
        } else if !(*a).au.is_null() && (*a).dev_ch == 6 {
            6
        } else {
            2
        };
        au_info(g, ch, STATE_STOPPED);
        let _guard = lock(&raw mut AOS_LOCK);
        let Some(slot) = AOS.into_iter().position(|p| p.is_null()) else {
            die!(c"more than %d AudioOuts open at once", AOMAX as i32)
        };
        AOS[slot] = a;
        if !(*a).au.is_null() {
            route_queue()
        }
        (*a).guest_key = g;
        objmap_put(g, a.cast());
        if use_au && !WD_ON && !WD_STOP {
            WD_ON = pthread_create(&raw mut WD_TH, null(), au_watchdog, null_mut()) == 0;
        }
        RES_OK
    }
}
unsafe fn au_start_at(g: Ptr, lr: Ptr) -> u32 {
    unsafe {
        let guard = lock(&raw mut AOS_LOCK);
        let a = ao_find_locked(g);
        if a.is_null() {
            drop(guard);
            if !lr.is_null() {
                require_opened(g)
            }
            return RES_OK;
        }
        let was = (*a).state.swap(STATE_STARTED, AcqRel);
        sync_hint(a);
        let what = if was == STATE_STARTED {
            c"Start (already playing)"
        } else if PAUSED {
            c"Start (paused: playback waits for resume)"
        } else if SUSPENDED {
            c"Start (app in the background: the silent sink takes over for now)"
        } else {
            c"Start"
        };
        au_note(a, what, lr);
        if was != STATE_STARTED && !PAUSED {
            null_start(a);
            au_request_start(a)
        }
        RES_OK
    }
}
unsafe fn stop_locked(a: *mut Aout, lr: Ptr) {
    unsafe {
        let was = (*a).state.swap(STATE_STOPPED, AcqRel);
        if !lr.is_null() {
            au_note(
                a,
                if was == STATE_STARTED {
                    c"Stop"
                } else {
                    c"Stop (already stopped)"
                },
                lr,
            )
        }
        au_halt(a);
        if (*a).backend == BK_NULL {
            null_stop(a)
        }
        if was == STATE_STARTED {
            release_pending(a);
        }
    }
}
unsafe fn au_stop_at(g: Ptr, lr: Ptr) {
    unsafe {
        let guard = lock(&raw mut AOS_LOCK);
        let a = ao_find_locked(g);
        if a.is_null() {
            drop(guard);
            if !lr.is_null() {
                require_opened(g)
            }
        } else {
            stop_locked(a, lr)
        }
    }
}
unsafe fn au_flush_locked(a: *mut Aout) -> bool {
    unsafe {
        if queued_blocks(a) == 0 {
            return false;
        }
        let backend = (*a).backend;
        if backend == BK_AU {
            quiesce(a)
        }
        if backend == BK_NULL {
            null_stop(a)
        }
        let flushed = release_pending(a);
        if backend == BK_AU {
            (*a).hold_device.store(false, Release)
        }
        if backend == BK_NULL {
            null_start(a)
        }
        flushed
    }
}
unsafe fn unregister(a: *mut Aout) {
    unsafe {
        if !(*a).guest_key.is_null() {
            objmap_del((*a).guest_key);
            (*a).guest_key = null();
        }
    }
}

// Never hand ownership to a worker before joining the event thread.
// Under the lock, either the worker has finished or it will free this output.
unsafe fn finish_close(a: *mut Aout, report: Option<Report>) {
    unsafe {
        if !(*a).notify_sem.is_null() {
            (*a).notify_run.store(false, Release);
            dispatch_semaphore_signal((*a).notify_sem);
            pthread_join((*a).notify_th, null_mut());
        }
        if !(*a).dump.is_null() {
            fclose((*a).dump);
            (*a).dump = null_mut()
        }
        let guard = lock(&raw mut AOS_LOCK);
        let in_flight = matches!((*a).start_phase, AU_CANCELED | AU_STOPPING);
        (*a).closed = in_flight;
        (*a).reset_pending = false;
        drop(guard);
        if let Some(r) = report {
            stats_log(r)
        }
        if !in_flight {
            aout_free(a)
        }
    }
}
unsafe fn au_close(g: Ptr, lr: Ptr) {
    unsafe {
        let guard = lock(&raw mut AOS_LOCK);
        let a = ao_find_locked(g);
        if a.is_null() {
            return;
        }
        if let Some(slot) = AOS.into_iter().position(|p| p == a) {
            AOS[slot] = null_mut()
        }
        unregister(a);
        au_note(a, c"Close", lr);
        stop_locked(a, null_mut());
        let ch = (*a).ch;
        let report = stats_take(a);
        drop(guard);
        finish_close(a, report);
        au_info(g, ch, STATE_STOPPED);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_audio_stop_all() {
    unsafe {
        AUDIO_STOPPING.store(true, Release);
        HINT.store(0, SeqCst);
        let guard = lock(&raw mut AOS_LOCK);
        let join = WD_ON;
        let th = WD_TH;
        if join {
            WD_ON = false;
            WD_STOP = true;
            pthread_cond_broadcast((&raw mut AOS_CV).cast());
        } else if !WD_STOP {
            SUSPENDED = false
        }
        PAUSED = false;
        let stopped = AOS;
        AOS = [null_mut(); AOMAX];
        for a in stopped {
            if a.is_null() {
                continue;
            }
            unregister(a);
            (*a).state.store(STATE_STOPPED, Release);
            au_halt(a);
            if (*a).backend == BK_NULL {
                null_stop(a)
            }
            if !(*a).rel_sem.is_null() {
                dispatch_semaphore_signal((*a).rel_sem);
            }
        }
        let inputs = detach_inputs();
        drop(guard);
        route_drain();
        if join {
            pthread_join(th, null_mut());
            let _guard = lock(&raw mut AOS_LOCK);
            WD_STOP = false;
            SUSPENDED = false;
        }
        for a in stopped {
            if !a.is_null() {
                finish_close(a, None)
            }
        }
        stop_ostreams();
        stop_inputs(inputs);
        route_drain();
        MUTED.store(-1, Release);
        AUDIO_STOPPING.store(false, Release);
    }
}

include!("audio_host_device.rs");
include!("audio_host_watchdog.rs");
include!("audio_host_pcm.rs");
include!("audio_host_guest.rs");
include!("audio_host_streams.rs");
include!("audio_host_input.rs");

// Capture the link register before the big-stack entry can replace it.
// The OutputStream opens accept it in their unused work-buffer argument.
// OpenOutputStream with flags also carries one stack argument. Keep the
// guest stack protocol intact, including x8 for indirect struct returns.
use crate::force::service;
macro_rules! with_lr {
    ($name:expr,$why:expr,$func:ident($($ty:ty),*) $(->$ret:ty)?, $reg:literal $(, $stack:literal)?) => {{
        const _:unsafe extern "C" fn($($ty),*) $(->$ret)?=$func;
        with_lr!(@shim $name,$why,$func,$reg $(,$stack)?)
    }};
    (@shim $name:expr,$why:expr,$func:ident,$reg:literal) => {
        with_lr!(@branch $name,$why,$func,$reg,dm_bigstack_enter)
    };
    (@shim $name:expr,$why:expr,$func:ident,$reg:literal,$stack:literal) => {{
        const _:()=assert!($stack==16);
        with_lr!(@branch $name,$why,$func,$reg,dm_bigstack_enter_n,"mov x17, #16")
    }};
    (@branch $name:expr,$why:expr,$func:ident,$reg:literal,$enter:path $(,$size:literal)?) => {{
        #[unsafe(naked)]
        unsafe extern "C" fn shim(){
            core::arch::naked_asm!(
                concat!("mov ",$reg,", x30"),
                "adrp x16, {f}@PAGE","add x16, x16, {f}@PAGEOFF",
                $($size,)? "b {enter}",
                f=sym $func,
                enter=sym $enter,
            )
        }
        Entry::new($name,shim as *const c_void,$why)
    }};
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
#[rustfmt::skip]
static FEO_AUDIO_HOST:[Entry;80]=[
    service!(c"_ZN2nn5audio27InitializeAudioOutParameterEPNS0_17AudioOutParameterE", c"audio output parameter defaults", h_au_InitParam(*mut u8)),
    service!(c"_ZN2nn5audio13ListAudioOutsEPNS0_12AudioOutInfoEi", c"audio output device list; 1 on the host", h_au_List(*mut c_char,i32)->i32),
    with_lr!(c"_ZN2nn5audio12OpenAudioOutEPNS0_8AudioOutEPNS_2os11SystemEventEPKcRKNS0_17AudioOutParameterE", c"connect to the audout service; host AudioUnit / silent sink", h_au_Open(Ptr,Ptr,Text,*const u8,Ptr)->u32, "x4"),
    with_lr!(c"_ZN2nn5audio12OpenAudioOutEPNS0_8AudioOutEPKcRKNS0_17AudioOutParameterE", c"connect to the audout service, no release event (SDK 22 overload)", h_au_Open4(Ptr,Text,*const u8,Ptr)->u32, "x3"),
    with_lr!(c"_ZN2nn5audio19OpenDefaultAudioOutEPNS0_8AudioOutEPNS_2os11SystemEventERKNS0_17AudioOutParameterE", c"connect to the audout service (default device); same as OpenAudioOut", h_au_OpenDef(Ptr,Ptr,*const u8,Ptr)->u32, "x3"),
    with_lr!(c"_ZN2nn5audio19OpenDefaultAudioOutEPNS0_8AudioOutERKNS0_17AudioOutParameterE", c"connect to the audout service (default device, no event); same as OpenAudioOut", h_au_OpenDef0(Ptr,*const u8,Ptr)->u32, "x2"),
    with_lr!(c"_ZN2nn5audio13StartAudioOutEPNS0_8AudioOutE", c"start playback", h_au_Start(Ptr,Ptr)->u32, "x1"),
    with_lr!(c"_ZN2nn5audio12StopAudioOutEPNS0_8AudioOutE", c"stop playback", h_au_Stop(Ptr,Ptr), "x1"),
    service!(c"_ZN2nn5audio20FlushAudioOutBuffersEPNS0_8AudioOutE", c"flush queued audio while playing", h_au_Flush(Ptr)->bool),
    with_lr!(c"_ZN2nn5audio13CloseAudioOutEPNS0_8AudioOutE", c"close the audio output", h_au_Close(Ptr,Ptr), "x1"),
    service!(c"_ZN2nn5audio16GetAudioOutStateEPKNS0_8AudioOutE", c"playback state", h_au_State(ConstPtr)->i32),
    service!(c"_ZN2nn5audio22GetAudioOutBufferCountEPKNS0_8AudioOutE", c"buffers appended and not yet played to the end (the one playing included)", h_au_BufCount(ConstPtr)->u32),
    service!(c"_ZN2nn5audio28GetAudioOutPlayedSampleCountEPKNS0_8AudioOutE", c"played PCM sample frames", h_au_Played(ConstPtr)->u64),
    service!(c"_ZN2nn5audio15GetAudioOutNameEPKNS0_8AudioOutE", c"device name; the host has only the default device", h_au_Name(ConstPtr)->Text),
    service!(c"_ZN2nn5audio17SetAudioOutVolumeEPNS0_8AudioOutEf", c"output volume; a gain on the samples the host plays", h_au_SetVol(Ptr,f32)),
    service!(c"_ZN2nn5audio17GetAudioOutVolumeEPKNS0_8AudioOutE", c"output volume", h_au_GetVol(ConstPtr)->f32),
    service!(c"_ZN2nn5audio20AppendAudioOutBufferEPNS0_8AudioOutEPNS0_14AudioOutBufferE", c"append a buffer to play", h_au_Append(Ptr,*mut AoutBuf)->u32),
    service!(c"_ZN2nn5audio22ContainsAudioOutBufferEPKNS0_8AudioOutEPKNS0_14AudioOutBufferE", c"whether the output still owns this descriptor", h_au_Contains(ConstPtr,*const AoutBuf)->bool),
    service!(c"_ZN2nn5audio25GetReleasedAudioOutBufferEPNS0_8AudioOutE", c"get a played buffer; NULL if none", h_au_Released(Ptr)->*mut AoutBuf),
    service!(c"_ZN2nn5audio26InitializeAudioInParameterEPNS0_16AudioInParameterE", c"audio input parameter defaults", h_ai_InitParam(*mut u8)),
    service!(c"_ZN2nn5audio12ListAudioInsEPNS0_11AudioInInfoEi", c"audio input device list; 1 when DM_MIC=1 and OS microphone permission is granted, else 0", h_ai_List(Ptr,i32)->i32),
    with_lr!(c"_ZN2nn5audio11OpenAudioInEPNS0_7AudioInEPNS_2os11SystemEventEPKcRKNS0_16AudioInParameterE", c"connect to the audin service; opt-in host microphone", h_ai_Open(Ptr,Ptr,Text,*const u8,Ptr)->u32, "x4"),
    with_lr!(c"_ZN2nn5audio11OpenAudioInEPNS0_7AudioInEPKcRKNS0_16AudioInParameterE", c"connect to the audin service (no buffer event: Patrick's Parabox imports this one); opt-in host microphone", h_ai_OpenNoEv(Ptr,Text,*const u8,Ptr)->u32, "x3"),
    with_lr!(c"_ZN2nn5audio18OpenDefaultAudioInEPNS0_7AudioInEPNS_2os11SystemEventERKNS0_16AudioInParameterE", c"connect to the audin service (default device); opt-in host microphone", h_ai_OpenDef(Ptr,Ptr,*const u8,Ptr)->u32, "x3"),
    with_lr!(c"_ZN2nn5audio18OpenDefaultAudioInEPNS0_7AudioInERKNS0_16AudioInParameterE", c"connect to the audin service (default device, no event); opt-in host microphone", h_ai_OpenDefNoEv(Ptr,*const u8,Ptr)->u32, "x2"),
    service!(c"_ZN2nn5audio12StartAudioInEPNS0_7AudioInE", c"start recording into appended buffers", h_ai_Start(Ptr)->u32),
    service!(c"_ZN2nn5audio11StopAudioInEPNS0_7AudioInE", c"stop recording and release pending buffers", h_ai_Stop(Ptr)),
    service!(c"_ZN2nn5audio19FlushAudioInBuffersEPNS0_7AudioInE", c"release pending recording buffers with captured data", h_ai_Flush(Ptr)->bool),
    service!(c"_ZN2nn5audio12CloseAudioInEPNS0_7AudioInE", c"close the audio input", h_ai_Close(Ptr)),
    service!(c"_ZN2nn5audio19AppendAudioInBufferEPNS0_7AudioInEPNS0_13AudioInBufferE", c"append a recording buffer; false when full or invalid", h_ai_Append(Ptr,*mut AoutBuf)->u32),
    service!(c"_ZN2nn5audio24GetReleasedAudioInBufferEPNS0_7AudioInE", c"get a recorded buffer; NULL if none", h_ai_Released(Ptr)->*mut AoutBuf),
    service!(c"_ZN2nn5audio20GetAudioInSampleRateEPKNS0_7AudioInE", c"recording sample rate", h_ai_Rate(ConstPtr)->i32),
    service!(c"_ZN2nn5audio22GetAudioInChannelCountEPKNS0_7AudioInE", c"recording channel count", h_ai_Ch(ConstPtr)->i32),
    service!(c"_ZN2nn5audio22GetAudioInSampleFormatEPKNS0_7AudioInE", c"recording sample format", h_ai_Fmt(ConstPtr)->i32),
    service!(c"_ZN2nn5audio15GetAudioInStateEPKNS0_7AudioInE", c"recording state: 0 started, 1 stopped", h_ai_State(ConstPtr)->i32),
    service!(c"_ZN2nn5audio14GetAudioInNameEPKNS0_7AudioInE", c"recording device name", h_ai_Name(ConstPtr)->Text),
    service!(c"_ZN2nn5audio21GetAudioInBufferCountEPKNS0_7AudioInE", c"buffers appended and not yet released", h_ai_BufCount(ConstPtr)->u32),
    service!(c"_ZN2nn5audio21ContainsAudioInBufferEPKNS0_7AudioInEPKNS0_13AudioInBufferE", c"whether the buffer is in the audio input queues", h_ai_Contains(ConstPtr,*const AoutBuf)->bool),
    service!(c"_ZN2nn5audio29GetDefaultVirtualOutputDeviceEPNS0_15AudioDeviceNameE", c"connect to auddmg:u; the host has one output: its name", h_os_DefaultDev(*mut c_char)),
    service!(c"_ZN2nn5audio24ListVirtualOutputDevicesEPNS0_15AudioDeviceNameEi", c"enumerate the host's virtual output device", h_os_List(*mut c_char,i32)->i32),
    service!(c"_ZN2nn5audio42IsVirtualOutputDeviceStreamFormatSupportedERKNS0_15AudioDeviceNameERKNS0_12StreamFormatE", c"query the formats of the host's virtual output device", h_os_FmtSupported(Text,*const i32)->u32),
    service!(c"_ZN2nn5audio32GetVirtualOutputDevicePropertiesEPNS0_23VirtualDevicePropertiesERKNS0_15AudioDeviceNameE", c"connect to auddmg:u; the host's one output device", h_os_Props(*mut VdevProps,Text)->u32),
    service!(c"_ZN2nn5audio21GetOutputStreamFormatEPKNS0_16OutputStreamTypeE", c"format reference of the open output stream", h_os_Format(ConstPtr)->*const OsFormat),
    with_lr!(c"_ZN2nn5audio16OpenOutputStreamEPNS0_16OutputStreamTypeEPNS_2os11SystemEventEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEiiNS_4util10BitFlagSetILi32ENS0_16OutputStreamFlagEEE", c"connect to auddmg:u; an AudioOut of the host's", h_os_Open(Ptr,Ptr,Ptr,usize,Text,*const i32,i32,i32,u32)->u32, "x2", 16),
    with_lr!(c"_ZN2nn5audio16OpenOutputStreamEPNS0_16OutputStreamTypeEPNS_2os11SystemEventEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEii", c"connect to auddmg:u (no flags); an AudioOut of the host's", h_os_OpenNoFlags(Ptr,Ptr,Ptr,usize,Text,*const i32,i32,i32)->u32, "x2"),
    with_lr!(c"_ZN2nn5audio16OpenOutputStreamEPNS0_16OutputStreamTypeEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEiNS_4util10BitFlagSetILi32ENS0_16OutputStreamFlagEEE", c"connect to auddmg:u (no event: the game polls); an AudioOut of the host's", h_os_OpenNoEv(Ptr,Ptr,usize,Text,*const i32,i32,u32)->u32, "x1"),
    with_lr!(c"_ZN2nn5audio16OpenOutputStreamEPNS0_16OutputStreamTypeEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEi", c"open a polling output stream without flags", h_os_OpenPoll(Ptr,Ptr,usize,Text,*const i32,i32)->u32, "x1"),
    with_lr!(c"_ZN2nn5audio17StartOutputStreamEPNS0_16OutputStreamTypeE", c"start the stream's output", h_os_Start(Ptr,Ptr)->u32, "x1"),
    with_lr!(c"_ZN2nn5audio18StartOutputStreamsEPKPNS0_16OutputStreamTypeEi", c"start several streams' outputs", h_os_StartN(*const Ptr,i32,Ptr)->u32, "x2"),
    with_lr!(c"_ZN2nn5audio16StopOutputStreamEPNS0_16OutputStreamTypeE", c"stop the stream's output", h_os_Stop(Ptr,Ptr), "x1"),
    service!(c"_ZN2nn5audio17PurgeOutputStreamEPNS0_16OutputStreamTypeE", c"drop the frames not yet played", h_os_Purge(Ptr)),
    with_lr!(c"_ZN2nn5audio17CloseOutputStreamEPNS0_16OutputStreamTypeE", c"close the stream's output", h_os_Close(Ptr,Ptr), "x1"),
    service!(c"_ZN2nn5audio20GetOutputStreamStateEPKNS0_16OutputStreamTypeE", c"stream state: 0 not open, 1 stopped, 2 started", h_os_State(ConstPtr)->i32),
    service!(c"_ZN2nn5audio29GetOutputStreamFreeFrameCountEPKNS0_16OutputStreamTypeE", c"frames the stream can take: the capacity less the frames queued", h_os_Free(ConstPtr)->i32),
    service!(c"_ZN2nn5audio17WriteOutputStreamEPNS0_16OutputStreamTypeEPKvi", c"frames to play: one 16-bit interleaved block on the stream's AudioOut", h_os_Write(Ptr,ConstPtr,i32)->i32),
    service!(c"_ZN2nn5audio19SetOutputStreamGainEPNS0_16OutputStreamTypeEfNS_8TimeSpanE", c"stream gain: the AudioOut's volume (no fade)", h_os_Gain(Ptr,f32,i64)),
    service!(c"_ZN2nn5audio31GetOutputStreamFilledFrameCountEPKNS0_16OutputStreamTypeE", c"frames written and not yet played", h_os_Filled(ConstPtr)->i32),
    service!(c"_ZN2nn5audio25GetOutputStreamStatisticsEPNS0_16OutputStreamTypeEb", c"stream statistics: none kept", h_os_Stats(Ptr,bool)->OsStats),
    service!(c"_ZN2nn5audio23ListVirtualInputDevicesEPNS0_15AudioDeviceNameEi", c"list the Switch 2's built-in microphone without prompting; packed launchers request permission before play", h_is_List(Ptr,i32)->i32),
    service!(c"_ZN2nn5audio28GetDefaultVirtualInputDeviceEPNS0_15AudioDeviceNameE", c"connect to auddmg:u; the Switch 2's built-in microphone name", h_is_DefaultDev(*mut c_char)),
    service!(c"_ZN2nn5audio26GetTrueRawAudioInputDeviceEPNS0_15AudioDeviceNameE", c"return the Switch 2's built-in microphone name", h_is_RawDevice(*mut c_char)),
    service!(c"_ZN2nn5audio31GetVirtualInputDevicePropertiesEPNS0_23VirtualDevicePropertiesERKNS0_15AudioDeviceNameE", c"connect to auddmg:u; the Switch 2's built-in microphone properties", h_is_Props(*mut VdevProps,Text)->u32),
    service!(c"_ZN2nn5audio41IsVirtualInputDeviceStreamFormatSupportedERKNS0_15AudioDeviceNameERKNS0_12StreamFormatE", c"connect to auddmg:u; 48 kHz mono/stereo PCM16/float for the built-in microphone", h_is_FmtSupported(Text,ConstPtr)->bool),
    service!(c"_ZN2nn5audio15OpenInputStreamEPNS0_15InputStreamTypeEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEi", c"open a polling queue; hardware start is deferred until StartInputStream", h_is_Open(Ptr,Ptr,usize,Text,ConstPtr,i32)->u32),
    service!(c"_ZN2nn5audio15OpenInputStreamEPNS0_15InputStreamTypeEPNS_2os11SystemEventEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEii", c"open an event-driven microphone queue; hardware start is deferred until StartInputStream", h_is_OpenEv(Ptr,Ptr,Ptr,usize,Text,ConstPtr,i32,i32)->u32),
    service!(c"_ZN2nn5audio16CloseInputStreamEPNS0_15InputStreamTypeE", c"close the host microphone stream", h_is_Close(Ptr)),
    service!(c"_ZN2nn5audio16StartInputStreamEPNS0_15InputStreamTypeE", c"start the host microphone stream", h_is_Start(Ptr)->u32),
    service!(c"_ZN2nn5audio15StopInputStreamEPNS0_15InputStreamTypeE", c"stop the host microphone stream", h_is_Stop(Ptr)),
    service!(c"_ZN2nn5audio15ReadInputStreamEPNS0_15InputStreamTypeEPvi", c"drain captured frames from the host microphone", h_is_Read(Ptr,Ptr,i32)->i32),
    service!(c"_ZN2nn5audio30GetInputStreamFilledFrameCountEPKNS0_15InputStreamTypeE", c"frames captured and not yet read", h_is_Filled(ConstPtr)->i32),
    service!(c"_ZN2nn5audio20GetInputStreamFormatEPKNS0_15InputStreamTypeE", c"input stream format", h_is_Format(ConstPtr)->OsFormat),
    service!(c"_ZN2nn5audio19GetInputStreamStateEPKNS0_15InputStreamTypeE", c"input stream state: closed, stopped or started", h_is_State(ConstPtr)->i32),
    service!(c"_ZN2nn5audio16PurgeInputStreamEPNS0_15InputStreamTypeE", c"discard captured frames", h_is_Purge(Ptr)),
    service!(c"_ZN2nn5audio24GetInputStreamStatisticsEPNS0_15InputStreamTypeEb", c"input stream statistics: none returned to the guest", h_is_Stats(Ptr,bool)->OsStats),
    service!(c"_ZN2nn5audio28GetInputStreamFreeFrameCountEPKNS0_15InputStreamTypeE", c"free frames in the microphone queue", h_is_Free(ConstPtr)->i32),
    service!(c"_ZN2nn5audio32GetInputStreamCapacityFrameCountEPKNS0_15InputStreamTypeE", c"microphone queue capacity", h_is_Capacity(ConstPtr)->i32),
    service!(c"_ZN2nn5audio18GetInputStreamGainEPKNS0_15InputStreamTypeE", c"microphone stream gain", h_is_GetGain(ConstPtr)->f32),
    service!(c"_ZN2nn5audio18SetInputStreamGainEPNS0_15InputStreamTypeEfNS_8TimeSpanE", c"set microphone stream gain without a ramp", h_is_SetGain(Ptr,f32,i64)),
    service!(c"_ZN2nn5audio18SetInputStreamNameEPNS0_15InputStreamTypeERKNS0_15InputStreamNameE", c"set microphone stream debug name", h_is_SetName(Ptr,Text)),
    service!(c"_ZN2nn5audio18GetInputStreamNameEPNS0_15InputStreamNameEPKNS0_15InputStreamTypeE", c"get microphone stream debug name", h_is_GetName(*mut c_char,ConstPtr)),
];
