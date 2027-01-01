// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Buffer shadow lifetime across replay and completion, and feedback views
//! used by the replay thread. The renderer owns the Metal references,
//! generation clocks, ring storage and both mutexes.
use super::*;
use core::sync::atomic::{AtomicBool, fence};

const RING: usize = 16384;
const MAX: usize = 4096;

#[repr(C)]
struct Record {
    fence: u64,
    lo: u64,
    hi: u64,
}

#[repr(C)]
struct Guard {
    lock: Object,
    records: *mut Record,
    count: *mut u64,
    fence: *const AtomicU64,
    enabled: *const i32,
    storage_over: *const i32,
    pending_over: *const i32,
    uniform_misses: *mut u64,
    storage_misses: *mut u64,
    storage_used: *mut u64,
    pending: Query,
    storage: Query,
    host: Query,
    since: unsafe extern "C" fn(u64, u64, u64, i32) -> i32,
}

struct Lock(Object);

impl Lock {
    unsafe fn take(mutex: Object) -> Self {
        unsafe { pthread_mutex_lock(mutex) };
        Self(mutex)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

// The uniform snapshot is validated once, using the full copied span. A
// storage slot instead needs a fresh conflict check for every requested span.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_validate(
    guard: &Guard,
    raw: *mut Snapshot,
    addr: u64,
    size: u64,
    done: u64,
    storage: i32,
) -> *mut Snapshot {
    unsafe {
        let Some(slot) = raw.as_mut() else {
            return ptr::null_mut();
        };
        let hi = if storage == 0 {
            if slot.state != 0 {
                return raw;
            }
            let hi = addr.wrapping_add(slot.copied.into());
            if (guard.since)(addr, hi, done, 0) != 0 {
                slot.state = 2;
                increment(guard.uniform_misses, 1);
                return ptr::null_mut();
            }
            slot.state = 1;
            hi
        } else {
            let hi = addr.wrapping_add(size);
            if *guard.storage_over != 0
                || *guard.pending_over != 0
                || (guard.pending)(addr, size) != 0
                || (guard.storage)(addr, hi) != 0
                || (guard.host)(addr, hi) != 0
                || (guard.since)(addr, hi, done, 1) != 0
            {
                increment(guard.storage_misses, 1);
                return ptr::null_mut();
            }
            hi
        };
        if *guard.enabled != 0 {
            let _lock = Lock::take(guard.lock);
            let index = *guard.count as usize % RING;
            increment(guard.count, 1);
            guard.records.add(index).write(Record {
                fence: (*guard.fence).load(Ordering::SeqCst).wrapping_add(1),
                lo: addr,
                hi,
            });
        }
        if storage != 0 {
            increment(guard.storage_used, 1);
        }
        raw
    }
}

// Matches the checked layouts of the renderer's learning kernels. Pointers
// in the callback table refer to static storage, including scratch buffers
// that are accessed only while holding the log mutex.
#[repr(C)]
struct Learned {
    columns: [[u64; MAX]; 3],
    generation: u64,
    logs: u64,
    misses: u64,
    len: i32,
    stable: i32,
    overflow: i32,
}
#[repr(C)]
struct Predicted {
    lo: [u64; MAX],
    hi: [u64; MAX],
    hot: [u8; MAX],
    len: i32,
    raw: i32,
    submission: u64,
    generation: u64,
    key: u64,
}
#[repr(C)]
struct Shadows {
    spans: [Span; RING],
    len: i32,
    unchecked: i32,
}
#[repr(C)]
struct Report {
    hits: [Hit; ENTRIES],
    count: i32,
    added: i32,
    shadowed: i32,
}
const _: () = {
    assert!(size_of::<Record>() == 24 && size_of::<Snapshot>() == 48);
    assert!(size_of::<Learned>() == 98344 && size_of::<Predicted>() == 69664);
    assert!(size_of::<Shadows>() == 262152 && size_of::<Report>() == 65548);
};

type Collect = unsafe extern "C" fn(*const Hit, i32, *const u8, *mut Span, u64, Age) -> Ages;
type Notify =
    unsafe extern "C" fn(&Notifications, *const u64, *const u64, *const u8, i32, u64, u64) -> i32;
#[repr(C)]
struct Log {
    lock: Object,
    shadow_lock: Object,
    records: *const Record,
    record_count: *const u64,
    ranges: *mut Learned,
    snapshot: *mut Predicted,
    shadows: *mut Shadows,
    report: *mut Report,
    free: *mut Object,
    collect: Collect,
    age: Age,
    log: unsafe extern "C" fn(*const c_char),
    overflow: unsafe extern "C" fn(),
    now: unsafe extern "C" fn() -> u64,
    published: *const AtomicU64,
}

unsafe extern "C" {
    fn pthread_mutex_lock(lock: Object) -> i32;
    fn pthread_mutex_unlock(lock: Object) -> i32;
    fn feo_gml_collect(ring: *const Record, n: u64, fence: u64, out: *mut Shadows);
    fn feo_gml_learn(
        set: *mut Learned,
        mask: *const u32,
        table: *const u8,
        sub: u64,
        shadows: *const Shadows,
        write: i32,
        out: *mut Report,
    );
    fn feo_gml_snapshot(set: *const Learned, snap: *mut Predicted, sub: u64) -> i32;
    fn objc_getClass(name: *const c_char) -> Object;
    fn sel_registerName(name: *const c_char) -> Object;
    fn objc_msgSend();
    fn objc_retain(object: Object) -> Object;
    fn snprintf(out: *mut c_char, length: usize, format: *const c_char, ...) -> i32;
}

// This module also builds in the standalone CPU buffer comparison without
// host MSL. Use concrete arm64 signatures for the small set of selectors.
macro_rules! send {
    ($object:expr, $selector:literal $(, $ty:ty => $value:expr)* ; $result:ty) => {{
        let invoke: unsafe extern "C" fn(Object, Object $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($object, sel_registerName($selector.as_ptr()) $(, $value)*)
    }};
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_read(
    api: &Log,
    buffer: Object,
    map: Object,
    predicted: i32,
    fence: u64,
    writes: Object,
) {
    unsafe {
        let words = send!(buffer, c"contents"; *const u32);
        let table = send!(map, c"contents"; *const u8);
        let now = (api.now)();
        let submission = (*api.published).load(Ordering::Relaxed);
        let lock = Lock::take(api.lock);
        // Match the completion-side lock order. The shadow ring is needed
        // only while collecting records for this submission and later ones.
        let (refs, count, unchecked) = if predicted != 0 {
            let _shadows = Lock::take(api.shadow_lock);
            feo_gml_collect(api.records, *api.record_count, fence, api.shadows);
            (
                api.shadows.cast_const(),
                (*api.shadows).len,
                (*api.shadows).unchecked != 0,
            )
        } else {
            (ptr::null(), 0, false)
        };
        feo_gml_learn(
            api.ranges,
            words,
            table,
            submission,
            refs,
            i32::from(!writes.is_null()),
            api.report,
        );
        let report = &*api.report;
        let (added, shadowed) = (report.added, report.shadowed);
        let out = if !writes.is_null() && report.count > 0 {
            let base = send!(writes, c"length"; usize);
            send!(writes, c"increaseLengthBy:", usize => report.count as usize * size_of::<Span>(); ());
            send!(writes, c"mutableBytes"; *mut u8).add(base).cast()
        } else {
            ptr::null_mut()
        };
        let age = (api.collect)(report.hits.as_ptr(), report.count, table, out, now, api.age);
        let set = &*api.ranges;
        let (logs, misses, learned, over) = (set.logs, set.misses, set.len, set.overflow);
        send!(*api.free, c"addObject:", Object => buffer; ());
        drop(lock);
        if over != 0 {
            (api.overflow)();
        }
        static LINES: AtomicU32 = AtomicU32::new(0);
        let bad = shadowed != 0 || unchecked;
        if predicted != 0 && added != 0 && (bad || LINES.fetch_add(1, Ordering::Relaxed) < 8) {
            let reason = if shadowed != 0 {
                c": those shadows may have missed the write"
            } else if unchecked {
                c"; the shadow record had already wrapped, so not all could be checked"
            } else {
                c""
            };
            let mut message = [0; 640];
            snprintf(message.as_mut_ptr(), message.len(),
                c"%sraw global memory: the stores wrote in %d pool(s) the host had not learned (log %llu, %llu such pools so far, %d learned; the pools were added %.0f-%.0f ms before): %d of them hold one of the %d uniform shadows taken from that submission on%s".as_ptr(),
                if bad { c"[RED] " } else { c"" }.as_ptr(), added, logs, misses, learned,
                if age.min < 1e30 { age.min } else { -1.0 }, age.max, shadowed, count, reason.as_ptr());
            (api.log)(message.as_ptr());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_take(
    api: &Log,
    notifications: &Notifications,
    notify: Notify,
    submission: u64,
    untracked: unsafe extern "C" fn(),
    active: unsafe extern "C" fn() -> i32,
    predict: &mut i32,
    shadow: &mut i32,
) -> Object {
    unsafe {
        let lock = Lock::take(api.lock);
        if (*api.free).is_null() {
            // Transfer the new array's +1 directly into the empty strong slot.
            *api.free = send!(objc_getClass(c"NSMutableArray".as_ptr()), c"new"; Object);
        }
        let array = *api.free;
        let buffer = objc_retain(send!(array, c"lastObject"; Object));
        if !buffer.is_null() {
            send!(array, c"removeLastObject"; ());
        }
        let n = feo_gml_snapshot(api.ranges, api.snapshot, submission);
        *predict = i32::from(n >= 0);
        static ANNOUNCED: AtomicBool = AtomicBool::new(false);
        if n >= 0 && !ANNOUNCED.swap(true, Ordering::Relaxed) {
            let mut message = [0; 192];
            snprintf(message.as_mut_ptr(), message.len(),
                c"raw global memory: the stores' writes are predicted from now on: %d pool(s) learned over %llu logs".as_ptr(),
                (*api.ranges).len, (*api.ranges).logs);
            (api.log)(message.as_ptr());
        }
        drop(lock);
        // Only replay writes the snapshot. The completion thread may update
        // the learned set again while notifications go out.
        *shadow = if n > 0 {
            let snap = &*api.snapshot;
            notify(
                notifications,
                snap.lo.as_ptr(),
                snap.hi.as_ptr(),
                snap.hot.as_ptr(),
                n,
                submission,
                snap.key,
            )
        } else if n < 0 {
            untracked();
            active()
        } else {
            0
        };
        // NS_RETURNS_RETAINED transfers the removed array element to ARC.
        buffer
    }
}

#[repr(C)]
struct Feedback {
    buffer: Object,
    texture: i32,
    format: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_pool(
    rows: *const Feedback,
    count: i32,
    sequence: u64,
    draw: u64,
    b: &Binding,
) -> Object {
    if sequence != 0 && sequence == draw {
        for i in 0..count {
            let row = unsafe { &*rows.add(i as usize) };
            if row.texture == b.texture.into() && row.format == b.format.into() {
                return row.buffer;
            }
        }
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_feedback(
    stage: i32,
    texture: Object,
    kind: u8,
    count: i32,
    sequence: u64,
    draw: u64,
    sources: *const Object,
    types: *const u8,
) -> i32 {
    if stage == 1 && sequence == draw {
        for i in 0..count {
            let index = i as usize;
            unsafe {
                if *sources.add(index) == texture {
                    let found = *types.add(index);
                    if found == 0xff || found == kind {
                        return i;
                    }
                }
            }
        }
    }
    -1
}

// An unchanged argument block is reusable only if registration, guest writes,
// object replacements (including aliases) and sparse mapping all agree.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_sync(
    seen: &mut [u64; 4],
    submitted: u64,
    registered: &AtomicU64,
    serial: &AtomicU64,
    dirty: unsafe extern "C" fn() -> u64,
    sparse: unsafe extern "C" fn() -> u64,
) -> i32 {
    let current = [
        if submitted != 0 {
            submitted
        } else {
            registered.load(Ordering::Relaxed)
        },
        unsafe { dirty() },
        serial.load(Ordering::Relaxed),
        unsafe { sparse() },
    ];
    if *seen == current {
        return 0;
    }
    fence(Ordering::Acquire);
    *seen = current;
    1
}

// A sparse cached view is authoritative only for its current epoch.
// The multisample targets have just one level, regardless of the request.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_more_binding_levels(
    target: u32,
    levels: u32,
    base: u32,
    requested: u32,
    has_range: i32,
    cached: u32,
    sparse: i32,
    view_serial: u64,
    epoch: unsafe extern "C" fn() -> u64,
) -> u32 {
    if cached != 0 && (sparse == 0 || view_serial == unsafe { epoch() }) {
        return cached;
    }
    let available = if matches!(target, 5 | 6) {
        1
    } else {
        levels.max(1)
    };
    if has_range == 0 {
        return available;
    }
    let left = available.saturating_sub(base);
    if requested == 0 {
        left
    } else {
        left.min(requested)
    }
}
