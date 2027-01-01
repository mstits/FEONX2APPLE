// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Queue completion is shared by Metal feedback and guest SyncWait threads.
//! A slot stays locked until its writes are visible. A late callback only
//! knows a fence, never an owned pointer to the slot that held it.
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr::{self, null_mut},
    slice,
    sync::atomic::{
        AtomicI32, AtomicPtr, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

type Ptr = *mut c_void;
const POST_RING: usize = 512;
const EVENT: i32 = 1;
const COUNTER: i32 = 2;
const SAMPLES: i32 = 3;
const COPY: i32 = 4;
const WRITEBACK: i32 = 5;
const LOOP: i32 = 6;
const REPORT: u32 = 0;
const ZERO: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Op {
    kind: i32,
    word: *mut u32,
    mode: u32,
    value: u32,
    addr: u64,
    ty: u32,
    object: Ptr,
    segment: u32,
    end: u64,
}

#[repr(C)]
struct Record {
    id: AtomicU64,
    claimed: AtomicI32,
    len: usize,
    ops: *mut Op,
    logs: Ptr,
    clock: Ptr,
    last: u32,
    commit: u64,
    ready: u64,
}

#[repr(C)]
struct Sample {
    buffer: Ptr,
    index: u32,
}

#[repr(C)]
struct Samples {
    count: i32,
    slots: [Sample; 0],
}

#[repr(C)]
struct Queue {
    ring: *mut Record,
    post_mu: Ptr,
    finished_mu: Ptr,
    cv: Ptr,
    done: *const AtomicU64,
    feedback: *const AtomicU64,
    submitted: *const AtomicU64,
    open: *const AtomicU64,
    forwarded: *const AtomicU64,
    scratch: *const AtomicPtr<u32>,
    samples: *mut u64,
    between: *const Option<unsafe extern "C" fn()>,
    place: unsafe extern "C" fn(*const Record, u64, u64) -> u64,
    report_ticks: unsafe extern "C" fn(*const Op, Ptr, u32, u64, u64, u64) -> u64,
    gpu_ticks: unsafe extern "C" fn() -> u64,
    segment_times: unsafe extern "C" fn() -> i32,
    previous_end: unsafe extern "C" fn(Ptr) -> u64,
    clock_release: unsafe extern "C" fn(Ptr),
    loop_hit: unsafe extern "C" fn(Ptr, *const u32, u64),
    signal: unsafe extern "C" fn(u64),
    unblock: unsafe extern "C" fn(u64),
    wait_start: unsafe extern "C" fn() -> u64,
    ledger: unsafe extern "C" fn() -> i32,
    record_wait: unsafe extern "C" fn(i32, u64, i32),
    record_wake: unsafe extern "C" fn(u64),
    stalled: unsafe extern "C" fn(u64),
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

const _: () = {
    assert!(size_of::<Op>() == 64 && offset_of!(Op, end) == 56);
    assert!(size_of::<Record>() == 72 && offset_of!(Record, commit) == 56);
    assert!(size_of::<Sample>() == 16 && offset_of!(Samples, slots) == 8);
    assert!(size_of::<Queue>() == 26 * 8);
};

unsafe extern "C" {
    static feo_m1_queue: Queue;
    fn dm_log(fmt: *const c_char, ...);
    fn malloc(size: usize) -> Ptr;
    fn realloc(p: Ptr, size: usize) -> Ptr;
    fn free(p: Ptr);
    fn guest_ns() -> u64;
    fn objc_autoreleasePoolPush() -> Ptr;
    fn objc_autoreleasePoolPop(token: Ptr);
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
    fn pthread_cond_broadcast(cv: Ptr) -> i32;
    fn pthread_cond_timedwait(cv: Ptr, m: Ptr, deadline: *const Timespec) -> i32;
    fn clock_gettime(clock: u32, ts: *mut Timespec) -> i32;
    fn nvn_shadow_writeback(addr: u64, size: u64);
    fn nvn_event_publish_gpu(addr: *mut u32, mode: u32, value: u32, id: u64);
    fn nvn_queue_gpu_progress();
    fn feo_m1_release_logs(logs: Ptr, id: u64);
    fn feo_m1_read_sample(buffer: Ptr, index: u32) -> u64;
    fn feo_m1_wait_event(id: u64, ms: u64) -> i32;
}

#[cold]
fn allocation_failed() -> ! {
    unsafe { dm_log(c"[dm] [nvn-mtl] FATAL no memory for the deferred operations".as_ptr()) };
    std::process::abort();
}

// This storage is shared with shadow coalescing and released on host teardown.
// All three pointers are owned by the submit thread until an immutable copy
// of the table is handed to the completion ring.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_post(
    table: *mut *mut Op,
    count: *mut usize,
    capacity: *mut usize,
    op: Op,
) {
    unsafe {
        let i = *count;
        if i == *capacity {
            let cap = if i == 0 {
                64
            } else if i <= usize::MAX / size_of::<Op>() / 2 {
                i * 2
            } else {
                dm_log(c"[dm] [nvn-mtl] FATAL deferred operation table capacity overflow".as_ptr());
                std::process::abort();
            };
            let next = realloc((*table).cast(), cap * size_of::<Op>());
            if next.is_null() {
                allocation_failed();
            }
            *table = next.cast();
            *capacity = cap;
        }
        (*table).add(i).write(op);
        *count = i + 1;
    }
}

// One submitter grows the visibility ring and records deferred writes.
// ARC owns the buffer fields, including the active reference in g_vis.
#[repr(C)]
struct VisBuffer {
    buffer: Ptr,
    fence: u64,
}

#[repr(C)]
struct Recording {
    buffers: *mut VisBuffer,
    len: *mut i32,
    pick: *mut i32,
    done: *const AtomicU64,
    bind: unsafe extern "C" fn(*mut VisBuffer),
    post: *mut *mut Op,
    count: *mut usize,
    capacity: *mut usize,
    segment: *const u32,
    work: *const i32,
    note: unsafe extern "C" fn(u64, u64, i32),
    clock: unsafe extern "C" fn(),
    reports: *const u64,
    resets: *const u64,
}

const _: () = {
    assert!(size_of::<VisBuffer>() == 16 && offset_of!(VisBuffer, fence) == 8);
    assert!(size_of::<Recording>() == 14 * size_of::<Ptr>());
};

unsafe extern "C" {
    static feo_recording: Recording;
    fn nvn_shadow_arm(address: u64, size: u64) -> i32;
    fn hw_note(addr: u64);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vis_take() {
    unsafe {
        let r = &feo_recording;
        if *r.pick >= 0 {
            return;
        }
        let n = *r.len as usize;
        let mut pick = 0;
        while pick < n && (*r.buffers.add(pick)).fence > (*r.done).load(SeqCst) {
            pick += 1;
        }
        if pick == n {
            if n >= 512 {
                // The render pass can still use its own overflow buffer.
                return;
            }
            *r.len += 1;
        }
        *r.pick = pick as i32;
        let slot = r.buffers.add(pick);
        (*slot).fence = u64::MAX;
        (r.bind)(slot);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_event(word: *mut u32, mode: u32, value: u32) {
    unsafe {
        let r = &feo_recording;
        nvn_shadow_arm(word as u64, 4);
        feo_m1_post(
            r.post,
            r.count,
            r.capacity,
            Op {
                kind: EVENT,
                word,
                mode,
                value,
                addr: 0,
                ty: 0,
                object: null_mut(),
                segment: 0,
                end: 0,
            },
        );
    }
}

unsafe fn counter(addr: u64, ty: u32, value: u32) {
    unsafe {
        let r = &feo_recording;
        // Before any encoder opens, even a bottom timestamp belongs to
        // the segment's opening boundary. Keep the original type otherwise.
        let ty = if ty == 0 && *r.work == 0 { 0x10 } else { ty };
        nvn_shadow_arm(addr, 16);
        (r.note)(addr, 16, 2);
        hw_note(addr);
        feo_m1_post(
            r.post,
            r.count,
            r.capacity,
            Op {
                kind: COUNTER,
                word: null_mut(),
                mode: 0,
                value,
                addr,
                ty,
                object: null_mut(),
                segment: *r.segment,
                end: 0,
            },
        );
        (r.clock)();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_counter(addr: u64, ty: u32) {
    unsafe { counter(addr, ty, 0) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_report_value(addr: u64, value: u32) {
    unsafe { counter(addr, 0, value) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_counter_stats(reports: *mut u64, resets: *mut u64) {
    unsafe {
        ptr::copy_nonoverlapping(feo_recording.reports, reports, 32);
        ptr::copy_nonoverlapping(feo_recording.resets, resets, 32);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_post_copy(
    src: *const Op,
    n: usize,
    stats: *const AtomicU64,
) -> *mut Op {
    if n == 0 {
        return null_mut();
    }
    unsafe {
        let dst = malloc(n * size_of::<Op>()).cast::<Op>();
        if dst.is_null() {
            allocation_failed();
        }
        if !stats.is_null() {
            for op in slice::from_raw_parts(src, n) {
                let bucket = match op.kind {
                    COPY | WRITEBACK | LOOP => continue,
                    COUNTER if matches!(op.ty, 0 | 0x10) => 3,
                    COUNTER => 4,
                    SAMPLES if op.mode == REPORT => 2,
                    SAMPLES => 0,
                    _ => 1,
                };
                (*stats.add(bucket)).fetch_add(1, SeqCst);
            }
        }
        ptr::copy_nonoverlapping(src, dst, n);
        dst
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_register(
    id: u64,
    len: usize,
    ops: *mut Op,
    logs: Ptr,
    clock: Ptr,
    last: u32,
    ready: *mut u64,
) {
    unsafe {
        let q = &feo_m1_queue;
        pthread_mutex_lock(q.post_mu);
        let r = &mut *q.ring.add(id as usize % POST_RING);
        let old = r.id.load(SeqCst);
        if old != 0 && r.claimed.load(SeqCst) == 0 {
            dm_log(c"[dm] [nvn-mtl] FATAL post ring: the writes of fence %llu never ran, %d submissions on (more in flight than the allocator pool allows)".as_ptr(),old, POST_RING as i32);
            std::process::abort();
        }
        r.len = len;
        r.ops = ops;
        r.logs = logs;
        r.clock = clock;
        r.last = last;
        r.commit = guest_ns();
        r.ready = ready.replace(0);
        r.claimed.store(0, SeqCst);
        r.id.store(id, SeqCst);
        pthread_mutex_unlock(q.post_mu);
    }
}

// Lockless guest consumers poll the timestamp before reading the value.
// Misaligned guest counters cannot use Apple silicon atomic stores.
unsafe fn publish(addr: u64, value: u64, timestamp: u64) {
    unsafe {
        let dst = addr as *mut u64;
        if dst.is_aligned() {
            AtomicU64::from_ptr(dst).store(value, Relaxed);
            AtomicU64::from_ptr(dst.add(1)).store(timestamp, Release);
        } else {
            dst.write_unaligned(value);
            fence(Release);
            dst.add(1).write_unaligned(timestamp);
        }
        nvn_shadow_writeback(addr, 16);
    }
}

unsafe fn visibility(q: &Queue, op: &Op) {
    unsafe {
        if op.mode == ZERO {
            *q.samples = 0;
            return;
        }
        let mut sum = *q.samples;
        if op.value != 0 {
            sum = sum.wrapping_add(feo_m1_read_sample(op.object, op.ty));
        } else if !op.object.is_null() {
            let list = op.object.cast::<Samples>();
            let slots = (&raw const (*list).slots).cast::<Sample>();
            for s in slice::from_raw_parts(slots, (*list).count as usize) {
                sum = sum.wrapping_add(feo_m1_read_sample(s.buffer, s.index));
            }
            free(op.object);
        }
        *q.samples = sum;
        if op.mode == REPORT {
            publish(op.addr, sum, (q.gpu_ticks)());
        }
    }
}

// Called with the post lock held. GPU stores already landed in the shadow.
// Report forwarding must expire before a released CPU writer can observe
// the event. A pass teardown can append a readback after the signal itself.
unsafe fn run(q: &Queue, r: &mut Record, id: u64, start: u64, end: u64) {
    unsafe {
        let offset = (q.place)(r, start, end);
        if !r.logs.is_null() {
            feo_m1_release_logs(r.logs, id);
            r.logs = null_mut();
        }
        let ops = if r.len == 0 {
            &[]
        } else {
            slice::from_raw_parts(r.ops, r.len)
        };
        for op in ops {
            match op.kind {
                EVENT => (),
                COPY | WRITEBACK => nvn_shadow_writeback(op.addr, op.end.wrapping_sub(op.addr)),
                LOOP => (q.loop_hit)(op.object, op.word, id),
                SAMPLES => visibility(q, op),
                _ => {
                    let t = (q.report_ticks)(op, r.clock, r.last, start, end, offset);
                    publish(op.addr, op.value.into(), t);
                }
            }
        }
        // Apple silicon lowers this maximum update to a single LSE operation.
        (*q.forwarded).fetch_max(id, Release);
        for op in ops {
            if op.kind == EVENT {
                nvn_event_publish_gpu(op.word, op.mode, op.value, id);
                nvn_shadow_writeback(op.word as u64, 4);
            }
        }
        free(r.ops.cast());
        (q.clock_release)(r.clock);
        r.ops = null_mut();
        r.clock = null_mut();
        r.claimed.store(1, SeqCst);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_complete(target: u64, c0: u64, c1: u64, feedback: i32) {
    unsafe {
        let q = &feo_m1_queue;
        let now = guest_ns();
        for id in (*q.done).load(SeqCst).wrapping_add(1)..=target {
            pthread_mutex_lock(q.post_mu);
            let r = &mut *q.ring.add(id as usize % POST_RING);
            if r.id.load(SeqCst) != id || r.claimed.load(SeqCst) != 0 {
                pthread_mutex_unlock(q.post_mu);
                continue;
            }
            let (start, end) = if id == target && c1 != 0 {
                (c0, c1)
            } else if (q.segment_times)() != 0 {
                (r.commit.max((q.previous_end)(r.clock)).min(now), now)
            } else {
                (0, 0)
            };
            // A SyncWait can be called under a pool that never drains. Limit
            // the lifetime of autoreleased Metal buffer contents to this slot.
            let token = objc_autoreleasePoolPush();
            run(q, r, id, start, end);
            pthread_mutex_unlock(q.post_mu);
            objc_autoreleasePoolPop(token);
        }
        pthread_mutex_lock(q.finished_mu);
        if target > (*q.done).load(SeqCst) {
            (*q.done).store(target, SeqCst);
        }
        // Allocator recycling must see genuine Metal feedback, even if an
        // event already woke the game and published the entire prefix.
        if feedback != 0 && target > (*q.feedback).load(Relaxed) {
            (*q.feedback).store(target, Release);
        }
        let done = (*q.done).load(SeqCst);
        let scratch = (*q.scratch).load(SeqCst);
        if !scratch.is_null() {
            AtomicU32::from_ptr(scratch.add(3)).store(done as u32, Relaxed);
        }
        pthread_cond_broadcast(q.cv);
        pthread_mutex_unlock(q.finished_mu);
        (q.signal)(done);
        nvn_queue_gpu_progress();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_completed_fence() -> u64 {
    unsafe { (*feo_m1_queue.done).load(Acquire) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_last_fence() -> u64 {
    unsafe { (*feo_m1_queue.submitted).load(SeqCst) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_active_fence() -> u64 {
    unsafe {
        let q = &feo_m1_queue;
        // Commit increments submitted before clearing open. Reading open
        // first prevents returning a pre-commit fence between those stores.
        fence(SeqCst);
        let open = (*q.open).load(Acquire);
        if let Some(hook) = *q.between {
            hook();
        }
        if open != 0 {
            open
        } else {
            (*q.submitted).load(Acquire)
        }
    }
}

const SYNC: i32 = 0;
const NEWEST: i32 = 1;
const POLL: i32 = 2;
const ACQUIRE: i32 = 3;
const ALLOC: i32 = 5;
const READ_TEX: i32 = 8;
const MS: u64 = 1_000_000;
const SECOND: u64 = 1000 * MS;
const HOUR: u64 = 3600 * SECOND;

impl Timespec {
    fn deadline(timeout: u64) -> Self {
        let mut t = Self::default();
        unsafe { clock_gettime(0, &mut t) };
        let nanos = t.nanos as u64 + timeout.min(HOUR);
        t.seconds += (nanos / SECOND) as i64;
        t.nanos = (nanos % SECOND) as i64;
        t
    }
}

impl Queue {
    fn finished(&self, id: u64, site: i32) -> bool {
        let watermark = if site == ALLOC {
            self.feedback
        } else {
            self.done
        };
        unsafe { (*watermark).load(Acquire) >= id }
    }

    unsafe fn condition_wait(&self, id: u64, timeout: u64, site: i32) -> bool {
        static WARNINGS: AtomicI32 = AtomicI32::new(0);
        unsafe {
            let deadline = Timespec::deadline(timeout);
            pthread_mutex_lock(self.finished_mu);
            let warn_at = Timespec::deadline(10 * SECOND);
            let mut warn = timeout == u64::MAX && deadline > warn_at;
            while !self.finished(id, site) {
                let next = if warn { &warn_at } else { &deadline };
                if pthread_cond_timedwait(self.cv, self.finished_mu, next) == 0 {
                    continue;
                }
                if !warn {
                    break;
                }
                warn = false;
                if WARNINGS.fetch_add(1, SeqCst) < 4 {
                    let done = (*self.done).load(SeqCst);
                    dm_log(c"[dm] [nvn-mtl] [RED] the host has waited 10 s for GPU work up to fence %llu (wait site %d): completed %llu, submitted %llu; the GPU runs nothing it can finish".as_ptr(), id, site, done, (*self.submitted).load(SeqCst));
                    // The in-flight shader list must be inspected outside the
                    // completion lock to preserve the lock ordering.
                    pthread_mutex_unlock(self.finished_mu);
                    (self.stalled)(done.wrapping_add(1));
                    pthread_mutex_lock(self.finished_mu);
                }
            }
            let ok = self.finished(id, site);
            pthread_mutex_unlock(self.finished_mu);
            ok
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_wait_at(id: u64, mut timeout: u64, site: i32) -> i32 {
    unsafe {
        let q = &feo_m1_queue;
        if q.finished(id, site) {
            if (q.ledger)() != 0 {
                (q.record_wait)(site, 0, 0);
            }
            return 1;
        }
        if timeout > 0 && id <= (*q.submitted).load(SeqCst) {
            (q.unblock)(id);
        }
        let start = (q.wait_start)();
        if matches!(site, SYNC | NEWEST | ACQUIRE | READ_TEX) {
            let ms = (timeout.min(HOUR)) / MS;
            let wait = feo_m1_wait_event(id, ms);
            if wait >= 0 {
                if wait != 0 && (*q.done).load(Acquire) < id {
                    feo_m1_complete(id, 0, 0, 0);
                }
                let ok = q.finished(id, site);
                if ok || timeout < MS {
                    if (q.ledger)() != 0 {
                        (q.record_wait)(site, start, 1);
                        if ok && site == NEWEST && ms != 0 {
                            (q.record_wake)(id);
                        }
                    }
                    return ok.into();
                }
                // A finite event wait and fallback condition wait share a
                // single timeout, including time spent publishing writes.
                if timeout != u64::MAX {
                    timeout = timeout.saturating_sub((q.wait_start)().wrapping_sub(start));
                    if timeout == 0 {
                        if (q.ledger)() != 0 {
                            (q.record_wait)(site, start, 1);
                        }
                        return 0;
                    }
                }
            }
        }
        let ok = q.condition_wait(id, timeout, site);
        if (q.ledger)() != 0 {
            (q.record_wait)(site, start, 1);
            if ok && site == NEWEST && timeout != 0 {
                (q.record_wake)(id);
            }
        }
        ok.into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_wait(id: u64, timeout: u64) -> i32 {
    unsafe {
        let site = if timeout == 0 {
            POLL
        } else if id >= mtl_last_fence() {
            NEWEST
        } else {
            SYNC
        };
        feo_m1_wait_at(id, timeout, site)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_wait_acq(id: u64, timeout: u64) -> i32 {
    unsafe { feo_m1_wait_at(id, timeout, if timeout == 0 { POLL } else { ACQUIRE }) }
}
