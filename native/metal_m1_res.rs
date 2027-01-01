// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN Metal residency, deferred retirement and replay instrumentation.
//! See LICENSE and NOTICE. The renderer and its teardown code still own the
//! ARC slots, locks and queue storage. The immutable reference tables point
//! into that state. Only take a Rust reference to a mutable field while its
//! lock is held, never across an object release or user callback.

use core::{
    ffi::{CStr, c_char, c_void},
    mem, ptr, slice,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering::*},
};

type Id = *mut c_void;
type Text = *const c_char;
const NIL: Id = ptr::null_mut();
const MB: f64 = 1_048_576.;
const UPTIME: u32 = 8; // CLOCK_UPTIME_RAW
const WALL: u32 = 4; // CLOCK_MONOTONIC_RAW
const THREAD_CPU: u32 = 16; // CLOCK_THREAD_CPUTIME_ID

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: Text) -> Id;
    fn objc_getProtocol(name: Text) -> Id;
    fn objc_getClass(name: Text) -> Id;
    fn objc_storeStrong(slot: *mut Id, object: Id);
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

unsafe extern "C" {
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn free(data: Id);
    fn realloc(data: Id, size: usize) -> Id;
    fn getpagesize() -> i32;
    fn mlock(base: Id, size: usize) -> i32;
    fn munlock(base: Id, size: usize) -> i32;
    fn __error() -> *mut i32;
    fn snprintf(out: *mut c_char, len: usize, format: Text, ...) -> i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn pthread_self() -> Id;
    fn pthread_getname_np(thread: Id, out: *mut c_char, len: usize) -> i32;
    fn pthread_mach_thread_np(thread: Id) -> u32;
    fn dispatch_get_specific(key: Id) -> Id;
    fn dm_log(format: Text, ...);
    fn dm_guest_file_active() -> i32;
    static mach_task_self_: u32;
    fn vm_region_recurse_64(
        task: u32,
        address: *mut u64,
        size: *mut u64,
        depth: *mut u32,
        info: *mut Region,
        count: *mut u32,
    ) -> i32;
    static feo_m1_res: Residency;
}

// Selectors and protocol identities are permanent. Cache at the call sites
// to keep registry lookups out of hot per-allocation and per-draw loops.
macro_rules! cached {
    ($lookup:expr) => {{
        static VALUE: AtomicPtr<c_void> = AtomicPtr::new(NIL);
        let mut p = VALUE.load(Acquire);
        if p.is_null() {
            p = $lookup;
            VALUE.store(p, Release);
        }
        p
    }};
}

macro_rules! msg {
    ($obj:expr, $selector:literal $(, $ty:ty => $value:expr)* ; $ret:ty) => {{
        let dispatch: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $ret =
            mem::transmute(objc_msgSend as unsafe extern "C" fn());
        dispatch($obj, cached!(sel_registerName($selector.as_ptr())) $(, $value)*)
    }};
}

macro_rules! conforms {
    ($obj:expr, $name:literal) => {
        msg!($obj, c"conformsToProtocol:", Id => cached!(objc_getProtocol($name.as_ptr())); bool)
    };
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

struct Lock(*mut u32);
impl Lock {
    unsafe fn take(lock: *mut u32) -> Self {
        unsafe { os_unfair_lock_lock(lock) };
        Self(lock)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}

fn now() -> u64 {
    unsafe { clock_gettime_nsec_np(UPTIME) }
}

unsafe fn array(objects: Id) -> impl Iterator<Item = Id> {
    let len = unsafe { msg!(objects, c"count"; usize) };
    (0..len).map(move |i| unsafe { msg!(objects, c"objectAtIndex:", usize => i; Id) })
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Site {
    line: i32,
    count: u64,
    bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Op {
    object: Id,
    add: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Wire {
    base: Id,
    len: usize,
}

#[repr(C)]
struct Queue<T> {
    data: *mut *mut T,
    count: *mut usize,
    capacity: *mut usize,
}

impl<T: Copy> Queue<T> {
    // Under the producer lock. Keep malloc storage compatible with teardown.
    unsafe fn push(&self, value: T, initial: usize) -> bool {
        unsafe {
            let n = *self.count;
            if n == *self.capacity {
                let cap = n.saturating_mul(2).max(initial);
                let Some(bytes) = cap.checked_mul(size_of::<T>()) else {
                    return false;
                };
                let grown = realloc((*self.data).cast(), bytes);
                if grown.is_null() {
                    return false;
                }
                *self.data = grown.cast();
                *self.capacity = cap;
            }
            (*self.data).add(n).write(value);
            *self.count = n + 1;
            true
        }
    }

    unsafe fn detach(&self) -> Batch<T> {
        unsafe {
            *self.capacity = 0;
            Batch {
                data: self.data.replace(ptr::null_mut()),
                count: self.count.replace(0),
            }
        }
    }
}

struct Batch<T> {
    data: *mut T,
    count: usize,
}

impl<T> Batch<T> {
    fn values(&self) -> &[T] {
        if self.count == 0 {
            &[]
        } else {
            // Only constructed by detach, with exclusive storage ownership.
            unsafe { slice::from_raw_parts(self.data, self.count) }
        }
    }
}

impl<T> Drop for Batch<T> {
    fn drop(&mut self) {
        unsafe { free(self.data.cast()) };
    }
}

#[repr(C)]
struct Residency {
    commit: *mut u32,
    producer: *mut u32,
    sets: [*const Id; 3],
    members: [*mut Id; 2],
    bytes: [*const AtomicU64; 3],
    queues: [Queue<Op>; 2],
    wires: Queue<Wire>,
    want: *const AtomicU64,
    done: *const AtomicU64,
    sites: *mut [Site; 16],
    removed: *mut u64,
    commits: *mut u64,
    elapsed: *mut u64,
    wired: *mut u64,
    wire_bytes: *mut u64,
    wire_ns: *mut u64,
    wire_fail: *const AtomicU64,
    names: *const AtomicU64,
    name_ns: *const AtomicU64,
    name_max: *const AtomicU64,
    slow_limit: *const u64,
    slow_res: *const AtomicU64,
    slow_queue: *const AtomicU64,
    feedback_key: Id,
}

const _: () = {
    assert!(size_of::<Residency>() == 36 * 8);
    assert!(size_of::<Op>() == 16 && size_of::<Site>() == 24 && size_of::<Wire>() == 16);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn res_name(cb: Id, extra: Id) {
    unsafe {
        let start = now();
        let r = &feo_m1_res;
        {
            let _commit = Lock::take(r.commit);
            for set in r.sets.map(|s| *s).into_iter().chain([extra]) {
                if !set.is_null() {
                    msg!(cb, c"useResidencySet:", Id => set; ());
                }
            }
        }
        let dt = now().wrapping_sub(start);
        (*r.name_ns).fetch_add(dt, SeqCst);
        (*r.names).fetch_add(1, SeqCst);
        (*r.name_max).fetch_max(dt, SeqCst);
    }
}

fn sample(counter: &AtomicU64) -> u64 {
    let n = counter.fetch_add(1, Relaxed).wrapping_add(1);
    if n <= 20 || n.is_multiple_of(100) {
        n
    } else {
        0
    }
}

fn thread_name() -> [c_char; 64] {
    let mut name = [0; 64];
    unsafe {
        pthread_getname_np(pthread_self(), name.as_mut_ptr(), name.len());
        if name[0] == 0 {
            snprintf(
                name.as_mut_ptr(),
                name.len(),
                c"%#x".as_ptr(),
                pthread_mach_thread_np(pthread_self()),
            );
        }
    }
    name
}

fn queue_note() -> Text {
    if unsafe { dispatch_get_specific(feo_m1_res.feedback_key) }.is_null() {
        c"".as_ptr()
    } else {
        c", on the feedback queue".as_ptr()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn q4_commit_slow(dt: u64, site: Text) {
    unsafe {
        if dt < *feo_m1_res.slow_limit {
            return;
        }
        let n = sample(&*feo_m1_res.slow_queue);
        if n != 0 {
            let name = thread_name();
            log!(
                "[RED] slow queue commit: %.1f ms at %s on thread %s%s (#%llu)",
                dt as f64 / 1e6,
                site,
                name.as_ptr(),
                queue_note(),
                n
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn res_bytes(object: Id) -> u64 {
    unsafe {
        // A buffer or heap is counted separately from views backed by it.
        if conforms!(object, c"MTLTexture")
            && (!msg!(object, c"buffer"; Id).is_null() || !msg!(object, c"heap"; Id).is_null())
        {
            0
        } else {
            msg!(object, c"allocatedSize"; u64)
        }
    }
}

// vm_region_submap_info_data_64_t uses 4-byte packing in Darwin's MIG ABI.
// The adapter verifies the fields touched and the currently allocated size.
#[repr(C, packed(4))]
#[derive(Default)]
struct Region {
    protection: u32,
    reserved: [u32; 2],
    offset: u64,
    tag: u32,
    resident: u32,
    shared: u32,
    swapped: u32,
    dirty: u32,
    refs: u32,
    shadow: u16,
    external: u8,
    share_mode: u8,
    submap: u32,
    behavior: u32,
    object: u32,
    tail: [u32; 6],
}

unsafe fn file_backed(start: usize, end: usize) -> bool {
    let mut cursor = start as u64;
    let mut depth = 0;
    while cursor < end as u64 {
        let mut base = cursor;
        let mut length = 0;
        let mut info = Region::default();
        let mut count = (size_of::<Region>() / 4) as u32;
        if unsafe {
            vm_region_recurse_64(
                mach_task_self_,
                &mut base,
                &mut length,
                &mut depth,
                &mut info,
                &mut count,
            )
        } != 0
            || length == 0
            || base >= end as u64
        {
            break;
        }
        if info.submap != 0 {
            depth += 1;
        } else if info.external != 0 {
            return true;
        } else {
            let next = base.saturating_add(length);
            if next <= cursor {
                break;
            }
            cursor = next;
        }
    }
    false
}

unsafe fn wire_buffer(buffer: Id) -> Option<(Wire, u64)> {
    unsafe {
        let data = msg!(buffer, c"contents"; Id);
        if data.is_null() {
            return None;
        }
        let len = msg!(buffer, c"length"; usize);
        let mask = getpagesize() as usize - 1;
        let start = data.addr() & !mask;
        let end = data.addr().checked_add(len)?.checked_add(mask)? & !mask;
        if !file_backed(start, end) {
            return None;
        }
        let wire = Wire {
            base: data.with_addr(start),
            len: end - start,
        };
        let time = now();
        if mlock(wire.base, wire.len) != 0 {
            let error = *__error();
            if (*feo_m1_res.wire_fail).fetch_add(1, SeqCst) == 0 {
                log!(
                    "[RED] residency: file pages under a buffer of %.1f MB could not be wired before the commit (mlock errno %d); the commit pages them in itself",
                    wire.len as f64 / MB,
                    error
                );
            }
            return None;
        }
        Some((wire, now().wrapping_sub(time)))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn file_unwire(data: *mut Wire, count: usize) {
    let wires = Batch { data, count };
    for w in wires.values() {
        unsafe { munlock(w.base, w.len) };
    }
}

impl Residency {
    unsafe fn membership(&self, object: Id) -> Option<usize> {
        self.members
            .iter()
            .position(|slot| unsafe { msg!(**slot, c"containsObject:", Id => object; bool) })
    }

    unsafe fn enqueue(&self, object: Id, index: usize, add: bool) {
        unsafe {
            let op = Op {
                object: objc_retain(object),
                add: i32::from(add),
            };
            if !self.queues[index].push(op, if index == 0 { 256 } else { 64 }) {
                log!("FATAL no memory for the residency changes");
                std::process::abort();
            }
            (*self.want).fetch_add(1, Release);
            let table = *self.members[index];
            if add {
                msg!(table, c"addObject:", Id => object; ());
            } else {
                msg!(table, c"removeObject:", Id => object; ());
                *self.removed += 1;
            }
        }
    }

    unsafe fn add(&self, object: Id, line: i32, transient: bool) {
        if object.is_null() {
            return;
        }
        // Weak NSHashTable lookups may autorelease their arguments. Guest
        // threads can lack a draining outer pool, so keep the scope local.
        let _pool = Pool::new();
        unsafe {
            if conforms!(object, c"MTLResource") {
                let heap = msg!(object, c"heap"; Id);
                if !heap.is_null() {
                    self.add(heap, line, false);
                }
            }
            let index = usize::from(transient && !(*self.sets[1]).is_null());
            let maybe_file = dm_guest_file_active() != 0
                && conforms!(object, c"MTLBuffer")
                && msg!(object,c"storageMode";usize) == 0
                && msg!(object,c"length";usize) > 0;
            let mut guard = Lock::take(self.producer);
            for slot in &self.members[..=index] {
                if (**slot).is_null() {
                    let table =
                        msg!(objc_getClass(c"NSHashTable".as_ptr()),c"weakObjectsHashTable";Id);
                    objc_storeStrong(*slot, table);
                }
            }
            if self.membership(object).is_some() {
                return;
            }
            if maybe_file {
                // A file page-in must never block the producer lock. If a
                // concurrent producer won, undo only our own wire.
                drop(guard);
                let prepared = wire_buffer(object);
                guard = Lock::take(self.producer);
                if self.membership(object).is_some() {
                    drop(guard);
                    if let Some((wire, _)) = prepared {
                        munlock(wire.base, wire.len);
                    }
                    return;
                }
                if let Some((wire, dt)) = prepared {
                    *self.wired += 1;
                    *self.wire_bytes += wire.len as u64;
                    *self.wire_ns += dt;
                    if !self.wires.push(wire, 64) {
                        munlock(wire.base, wire.len);
                    }
                }
            }
            let bytes = res_bytes(object);
            let sites = &mut *self.sites;
            let slot = sites
                .iter()
                .position(|s| s.line == 0 || s.line == line)
                .unwrap_or(sites.len() - 1);
            sites[slot].line = line;
            sites[slot].count += 1;
            sites[slot].bytes = sites[slot].bytes.wrapping_add(bytes);
            self.enqueue(object, index, true);
            drop(guard);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn res_add_at(object: Id, line: i32) {
    unsafe { feo_m1_res.add(object, line, false) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tmp_res_add_at(object: Id, line: i32) {
    unsafe { feo_m1_res.add(object, line, true) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn res_remove(object: Id) {
    if object.is_null() {
        return;
    }
    let _pool = Pool::new();
    unsafe {
        let r = &feo_m1_res;
        let _lock = Lock::take(r.producer);
        if let Some(index) = r.membership(object) {
            r.enqueue(object, index, false);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn res_has_locked(object: Id) -> i32 {
    i32::from(unsafe { feo_m1_res.membership(object).is_some() })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn res_pending() -> i32 {
    unsafe {
        let r = &feo_m1_res;
        let _lock = Lock::take(r.producer);
        i32::from(r.queues.iter().any(|q| *q.count != 0))
    }
}

unsafe fn commit_set(set: Id, bytes: *const AtomicU64) {
    unsafe {
        msg!(set,c"commit";());
        (*bytes).store(msg!(set,c"allocatedSize";u64), Relaxed);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn res_commit_retiring(staging: Id) {
    unsafe {
        let r = &feo_m1_res;
        let want = &*r.want;
        let done = &*r.done;
        if staging.is_null() {
            let requested = want.load(Acquire);
            if requested == done.load(Acquire) {
                return;
            }
        }
        let _pool = Pool::new();
        let commit = Lock::take(r.commit);
        for object in array(staging) {
            res_remove(object);
        }
        // Detach both queues and exactly their wire list as one transaction.
        // Producers can queue new changes throughout the expensive Metal commit.
        let (target, batches, wires) = {
            let _producer = Lock::take(r.producer);
            (
                want.load(Relaxed),
                r.queues.each_ref().map(|q| q.detach()),
                r.wires.detach(),
            )
        };
        let changed = batches.iter().any(|b| b.count != 0);
        let mut dt = 0;
        if changed {
            let start = now();
            for (index, batch) in batches.iter().enumerate() {
                let set = *r.sets[index];
                if batch.count == 0 || (index == 1 && set.is_null()) {
                    continue;
                }
                for op in batch.values() {
                    if op.add != 0 {
                        msg!(set,c"addAllocation:", Id => op.object;());
                    } else {
                        msg!(set,c"removeAllocation:", Id => op.object;());
                    }
                }
                commit_set(set, r.bytes[index]);
            }
            dt = now().wrapping_sub(start);
            let _producer = Lock::take(r.producer);
            *r.commits += 1;
            *r.elapsed += dt;
        }
        for w in wires.values() {
            munlock(w.base, w.len);
        }
        drop(wires);
        let slow = if changed && dt >= *r.slow_limit {
            sample(&*r.slow_res)
        } else {
            0
        };
        let mut sizes = [0u64; 2];
        let mut counts = [0u64; 2];
        if slow != 0 {
            for op in batches.iter().flat_map(Batch::values) {
                let k = usize::from(op.add == 0);
                counts[k] += 1;
                sizes[k] = sizes[k].wrapping_add(res_bytes(op.object));
            }
        }
        // Releasing can enqueue a heap retirement. Hold the commit lock but
        // never the producer lock here. Publish progress only after the pool
        // has drained, so a racing commit cannot return before final release.
        {
            let _releases = Pool::new();
            for op in batches.iter().flat_map(Batch::values) {
                objc_release(op.object);
            }
        }
        drop(batches);
        done.store(target, Release);
        drop(commit);
        if slow != 0 {
            let name = thread_name();
            log!(
                "[RED] slow residency commit: %.1f ms (adds %llu, %.1f MB; removes %llu, %.1f MB) on thread %s%s (#%llu)",
                dt as f64 / 1e6,
                counts[0],
                sizes[0] as f64 / MB,
                counts[1],
                sizes[1] as f64 / MB,
                name.as_ptr(),
                queue_note(),
                slow
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn snap_res_add_many(objects: *const Id, count: i32) {
    unsafe {
        let r = &feo_m1_res;
        let set = *r.sets[2];
        if set.is_null() || count <= 0 {
            return;
        }
        let _lock = Lock::take(r.commit);
        let mut added = false;
        for &object in slice::from_raw_parts(objects, count as usize) {
            if !object.is_null() {
                msg!(set,c"addAllocation:",Id => object;());
                added = true;
            }
        }
        if added {
            commit_set(set, r.bytes[2]);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn snap_res_add(object: Id) {
    if !object.is_null() {
        unsafe { snap_res_add_many(&object, 1) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn snap_res_remove_many(objects: Id) {
    unsafe {
        let r = &feo_m1_res;
        let set = *r.sets[2];
        if set.is_null() || msg!(objects,c"count";usize) == 0 {
            return;
        }
        // The caller owns this array for the duration of the FFI call.
        let _lock = Lock::take(r.commit);
        for object in array(objects) {
            msg!(set,c"removeAllocation:",Id => object;());
        }
        commit_set(set, r.bytes[2]);
    }
}

// Keep snprintf's truncation and floating-point formatting, including the
// counter reset boundaries when the caller gives us a short output buffer.
struct Line {
    out: *mut c_char,
    capacity: usize,
    used: usize,
}

impl Line {
    fn new(out: *mut c_char, capacity: usize) -> Self {
        Self {
            out,
            capacity,
            used: 0,
        }
    }
    fn advance(&mut self, n: i32) {
        self.used += n.max(0) as usize;
    }
    fn left(&self) -> usize {
        self.capacity.saturating_sub(self.used)
    }
}

macro_rules! append {
    ($line:ident, $fmt:literal $(, $arg:expr)* $(,)?) => {
        if $line.left() > 0 {
            let n = snprintf($line.out.add($line.used), $line.left(), $fmt.as_ptr() $(, $arg)*);
            $line.advance(n);
        }
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_res_stats(out: *mut c_char, cap: usize) {
    unsafe {
        let r = &feo_m1_res;
        let (allocations, mb, snapshot) = {
            let _commit = Lock::take(r.commit);
            let [a, b, s] = r.sets.map(|p| *p);
            let count = msg!(a,c"allocationCount";u64) + msg!(b,c"allocationCount";u64);
            let bytes = msg!(a,c"allocatedSize";u64) + msg!(b,c"allocatedSize";u64);
            (
                count,
                bytes as f64 / MB,
                msg!(s,c"allocatedSize";u64) as f64 / MB,
            )
        };
        let _producer = Lock::take(r.producer);
        let mut sites = mem::take(&mut *r.sites);
        let mut line = Line::new(out, cap);
        let count = sites.iter().map(|s| s.count).sum::<u64>();
        let bytes = sites
            .iter()
            .fold(0u64, |total, s| total.wrapping_add(s.bytes));
        append!(
            line,
            c"commits %llu / %.1f ms, added %llu, %.0f MB (",
            *r.commits,
            *r.elapsed as f64 / 1e6,
            count,
            bytes as f64 / MB
        );
        for i in 0..4 {
            // Stable tie-break by the first site registered in this window.
            let Some(best) = sites
                .iter_mut()
                .rev()
                .filter(|s| s.count != 0)
                .max_by_key(|s| s.bytes)
            else {
                break;
            };
            append!(
                line,
                c"%sline %d: %llu, %.0f MB",
                if i == 0 { c"" } else { c", " }.as_ptr(),
                best.line,
                best.count,
                best.bytes as f64 / MB
            );
            best.count = 0;
        }
        append!(
            line,
            c"), removed %llu, %lu allocations in the set (%.0f MB)",
            *r.removed,
            allocations,
            mb
        );
        if snapshot > 0. {
            append!(line, c" (+%.1f MB snapshots)", snapshot);
        }
        append!(
            line,
            c", named on %llu command buffers in %.2f ms, longest %.2f ms",
            (*r.names).swap(0, SeqCst),
            (*r.name_ns).swap(0, SeqCst) as f64 / 1e6,
            (*r.name_max).swap(0, SeqCst) as f64 / 1e6
        );
        let failed = (*r.wire_fail).load(SeqCst);
        if *r.wired != 0 || failed != 0 {
            append!(line,c", file-backed buffers wired before their commit %llu, %.0f MB, %.1f ms (refused %llu)",
                *r.wired,*r.wire_bytes as f64/MB,*r.wire_ns as f64/1e6,failed);
        }
        *r.wired = 0;
        *r.wire_bytes = 0;
        *r.wire_ns = 0;
        *r.removed = 0;
        *r.commits = 0;
        *r.elapsed = 0;
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Stamp {
    wall: u64,
    cpu: u64,
}

#[repr(C)]
#[derive(Default)]
struct Phases {
    wall: [u64; 8],
    cpu: [u64; 8],
    calls: [u64; 8],
    last: u64,
    waited: u64,
    safe: u64,
}

const PHASES: [&CStr; 8] = [
    c"pass_end",
    c"pass_begin",
    c"pipeline",
    c"arguments",
    c"texture",
    c"draw",
    c"geometry_setup",
    c"index",
];

#[unsafe(no_mangle)]
extern "C" fn feo_m1_clock_begin() -> Stamp {
    unsafe {
        Stamp {
            wall: clock_gettime_nsec_np(WALL),
            cpu: clock_gettime_nsec_np(THREAD_CPU),
        }
    }
}

impl Phases {
    fn end(&mut self, phase: usize, start: Stamp, finish: Stamp) {
        self.cpu[phase] = self.cpu[phase].wrapping_add(finish.cpu.wrapping_sub(start.cpu));
        self.wall[phase] = self.wall[phase].wrapping_add(finish.wall.wrapping_sub(start.wall));
        self.calls[phase] += 1;
    }

    fn window(&mut self, time: u64) -> Option<Self> {
        if self.last == 0 {
            self.last = time;
        }
        (time.wrapping_sub(self.last) >= 5_000_000_000).then(|| {
            mem::replace(
                self,
                Self {
                    last: time,
                    ..Self::default()
                },
            )
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_clock_end(state: *mut Phases, phase: i32, start: Stamp) {
    unsafe {
        let finish = Stamp {
            cpu: clock_gettime_nsec_np(THREAD_CPU),
            wall: clock_gettime_nsec_np(WALL),
        };
        (*state).end(phase as usize, start, finish);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_clock_report(state: *mut Phases) {
    unsafe {
        let time = clock_gettime_nsec_np(WALL);
        let Some(p) = (*state).window(time) else {
            return;
        };
        let mut text = [0; 1000];
        let mut line = Line::new(text.as_mut_ptr(), text.len());
        for (i, name) in PHASES.iter().enumerate() {
            if p.calls[i] != 0 {
                append!(
                    line,
                    c" %s %llu calls %.2f/%.2f ms CPU/wall;",
                    name.as_ptr(),
                    p.calls[i],
                    p.cpu[i] as f64 / 1e6,
                    p.wall[i] as f64 / 1e6
                );
            }
        }
        log!(
            "[cpuprof] inclusive phases over %.2f s (nested phases overlap):%s",
            time.wrapping_sub(p.last) as f64 / 1e9,
            text.as_ptr()
        );
        if p.waited != 0 || p.safe != 0 {
            log!(
                "[cpuprof] geometry CPU reads: waited %llu / proven safe %llu",
                p.waited,
                p.safe
            );
        }
    }
}

const WAIT_NAMES: [&CStr; 17] = [
    c"SyncWait (game, older fence)",
    c"SyncWait (game, newest fence)",
    c"SyncWait polls",
    c"SyncWait on an acquire sync",
    c"QueueFinish",
    c"allocator",
    c"occlusion ring",
    c"indirect-count multi-draw",
    c"texture readback",
    c"texture copy t2t",
    c"diagnostics",
    c"snapshot ring",
    c"upload batches",
    c"upload slot",
    c"encode thread drain",
    c"uniform copy worker",
    c"old-queue command buffer",
];

#[repr(C)]
#[derive(Default)]
struct Feedback {
    fence: AtomicU64,
    wake_fence: AtomicU64,
    end: AtomicU64,
    reply: AtomicU64,
    wake: AtomicU64,
    counted: AtomicI32,
}

#[repr(C)]
struct Ledger {
    calls: [AtomicU64; WAIT_NAMES.len()],
    blocked: [AtomicU64; WAIT_NAMES.len()],
    nanos: [AtomicU64; WAIT_NAMES.len()],
    feedback: [Feedback; 64],
    wakes: AtomicU64,
    delay: AtomicU64,
    latency: AtomicU64,
    posts: [AtomicU64; 5],
}

const _: () = {
    assert!(size_of::<Feedback>() == 48 && size_of::<Ledger>() == 3544);
    assert!(size_of::<Phases>() == 216);
};

unsafe extern "C" {
    static feo_m1_wait: Ledger;
    fn CACurrentMediaTime() -> f64;
    static MTL4CommandQueueErrorDomain: Id;
}

impl Feedback {
    fn times(&self) -> Option<(u64, u64)> {
        // Either half can arrive first. Publish each timestamp before the
        // corresponding fence, and let just one thread add the sample.
        if self.fence.load(SeqCst) != self.wake_fence.load(SeqCst)
            || self.counted.swap(1, SeqCst) != 0
        {
            return None;
        }
        let end = f64::from_bits(self.end.load(Relaxed));
        let delta =
            |stamp: &AtomicU64| ((f64::from_bits(stamp.load(Relaxed)) - end).max(0.) * 1e9) as u64;
        Some((delta(&self.wake), delta(&self.reply)))
    }

    fn record(&self, ledger: &Ledger) {
        if let Some((wake, reply)) = self.times() {
            ledger.wakes.fetch_add(1, SeqCst);
            ledger.delay.fetch_add(wake, SeqCst);
            ledger.latency.fetch_add(reply, SeqCst);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ws_put(site: i32, start: u64, blocked: i32) {
    let ledger = unsafe { &feo_m1_wait };
    let i = site as usize;
    ledger.calls[i].fetch_add(1, Relaxed);
    if blocked != 0 {
        ledger.blocked[i].fetch_add(1, Relaxed);
        ledger.nanos[i].fetch_add(now().wrapping_sub(start), Relaxed);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ws_wake(fence: u64) {
    static FIRST: AtomicI32 = AtomicI32::new(0);
    unsafe {
        let pair = &feo_m1_wait.feedback[(fence % 64) as usize];
        pair.wake.store(CACurrentMediaTime().to_bits(), Relaxed);
        pair.wake_fence.store(fence, SeqCst);
        pair.record(&feo_m1_wait);
        if FIRST.swap(1, Relaxed) == 0 {
            let mut name = [0; 64];
            pthread_getname_np(pthread_self(), name.as_mut_ptr(), name.len());
            log!(
                "[waits] first blocking SyncWait on the newest fence: thread '%s'",
                name.as_ptr()
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ws_fb(fence: u64, end: f64) {
    unsafe {
        let pair = &feo_m1_wait.feedback[(fence % 64) as usize];
        if pair.fence.load(SeqCst) != fence {
            pair.counted.store(0, SeqCst);
            pair.end.store(end.to_bits(), Relaxed);
            pair.reply.store(CACurrentMediaTime().to_bits(), Relaxed);
            pair.fence.store(fence, SeqCst);
        }
        pair.record(&feo_m1_wait);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ws_report(frame: u64, frames: u64) {
    let mut text = [0; 2048];
    let mut line = Line::new(text.as_mut_ptr(), text.len());
    let frames = frames as f64;
    unsafe {
        let w = &feo_m1_wait;
        let [e, s, t, o] = [1, 2, 3, 4].map(|i: usize| w.posts[i].swap(0, SeqCst));
        if e | s | t | o != 0 {
            append!(line,c" CPU-side writes at GPU end: events %.2f, samples-passed reports %.2f, timestamp reports %.2f, other counter reports %.2f;",
                e as f64/frames,s as f64/frames,t as f64/frames,o as f64/frames);
        }
        let wakes = w.wakes.swap(0, SeqCst);
        let delay = w.delay.swap(0, SeqCst);
        let latency = w.latency.swap(0, SeqCst);
        if wakes != 0 {
            append!(line,c" newest-fence SyncWait wakes %.3f ms after the GPU end (feedback handler at %.3f ms);",
                delay as f64/1e6/wakes as f64,latency as f64/1e6/wakes as f64);
        }
        for (i, name) in WAIT_NAMES.iter().enumerate() {
            let calls = w.calls[i].swap(0, SeqCst);
            let blocked = w.blocked[i].swap(0, SeqCst);
            let nanos = w.nanos[i].swap(0, SeqCst);
            if calls != 0 && line.left() > 160 {
                append!(
                    line,
                    c" %s %.2f/frame (blocked %.2f, %.3f ms);",
                    name.as_ptr(),
                    calls as f64 / frames,
                    blocked as f64 / frames,
                    nanos as f64 / 1e6 / frames
                );
            }
        }
        log!(
            "[waits] up to frame %llu, per frame:%s",
            frame,
            if line.used == 0 {
                c" none".as_ptr()
            } else {
                text.as_ptr()
            }
        );
    }
}

unsafe fn queue_error(error: Id, code: isize) -> bool {
    unsafe {
        msg!(error,c"code";isize) == code
            && msg!(msg!(error,c"domain";Id),c"isEqualToString:", Id => MTL4CommandQueueErrorDomain;bool)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gpu_err_has(error: Id, code: isize, depth: i32) -> i32 {
    if error.is_null() || depth > 3 {
        return 0;
    }
    unsafe {
        i32::from(
            queue_error(error, code)
                || array(msg!(error,c"underlyingErrors";Id))
                    .any(|e| gpu_err_has(e, code, depth + 1) != 0),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gpu_err_only_victim(error: Id, ignored: i32, depth: i32) -> i32 {
    if error.is_null() || depth > 3 {
        return 0;
    }
    unsafe {
        let desc = msg!(error,c"localizedDescription";Id);
        let matches = |s: &CStr| {
            let string = msg!(objc_getClass(c"NSString".as_ptr()),c"stringWithUTF8String:",Text => s.as_ptr();Id);
            msg!(desc,c"containsString:", Id => string;bool)
        };
        if matches(c"InnocentVictim")
            || ignored != 0 && (matches(c"SubmissionsIgnored") || queue_error(error, 5))
        {
            return 1;
        }
        // A merged commit may contain a real fault followed by many
        // InnocentVictim discards. Every child must qualify.
        let nested = msg!(error,c"underlyingErrors";Id);
        i32::from(
            msg!(nested,c"count";usize) != 0
                && array(nested).all(|e| gpu_err_only_victim(e, ignored, depth + 1) != 0),
        )
    }
}

// A deferred entry is still an Objective-C object: the renderer's census,
// teardown and owner diagnostics enumerate those entries. Ask the compiler
// for the addresses of its fields to honor non-fragile ivar offsets.
#[repr(C)]
struct Ticket {
    object: *mut Id,
    fence: *mut u64,
    keep: *mut i32,
}

#[repr(C)]
struct Deferred {
    queue: *mut Id,
    mutex: Id,
    changed: Id,
    active: *mut u32,
    owner_lock: *mut u32,
    done: *const AtomicU64,
    fence: *const AtomicU64,
    open: *const AtomicU64,
    command: *const Id,
    upload: *const Id,
    checking: *const i32,
    last_use: *const Id,
    late: *mut u64,
    missing: *mut i32,
    ticket: unsafe extern "C" fn(Id) -> Ticket,
    on_submit: unsafe extern "C" fn() -> i32,
    kick: unsafe extern "C" fn(),
    drain_temporary: unsafe extern "C" fn(),
    retire: unsafe extern "C" fn(Id) -> i32,
    rows_source: unsafe extern "C" fn(Id) -> Id,
}

const _: () = {
    assert!(size_of::<Ticket>() == 24 && size_of::<Deferred>() == 160);
};

unsafe extern "C" {
    static feo_m1_defer: Deferred;
    fn pthread_mutex_lock(mutex: Id) -> i32;
    fn pthread_mutex_unlock(mutex: Id) -> i32;
    fn pthread_cond_broadcast(condition: Id) -> i32;
    fn pthread_cond_wait(condition: Id, mutex: Id) -> i32;
    fn sched_yield() -> i32;
    fn os_unfair_lock_trylock(lock: *mut u32) -> bool;
    fn CFSetGetCount(set: *const c_void) -> isize;
    fn CFSetContainsValue(set: *const c_void, value: *const c_void) -> u8;
    fn CFGetRetainCount(object: *const c_void) -> isize;
}

struct QueueLock(Id);
impl Drop for QueueLock {
    fn drop(&mut self) {
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) };
    }
}

thread_local! {
    // A wrapper's dealloc can retire further objects recursively. They
    // inherit its completed fence instead of waiting for a future submission.
    static RETIRING: core::cell::Cell<Option<u64>> = const { core::cell::Cell::new(None) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn defer_fence_now() -> u64 {
    if let Some(fence) = RETIRING.get() {
        return fence;
    }
    unsafe {
        let d = &feo_m1_defer;
        if (*d.command).is_null()
            && (*d.upload).is_null()
            && (d.on_submit)() != 0
            && (*d.open).load(Acquire) == 0
        {
            (*d.fence).load(Acquire)
        } else {
            (*d.fence).load(SeqCst).wrapping_add(1)
        }
    }
}

impl Deferred {
    unsafe fn lock(&self) -> QueueLock {
        unsafe { pthread_mutex_lock(self.mutex) };
        QueueLock(self.mutex)
    }

    unsafe fn push(&self, objects: &[Id], keep: i32, fence: u64) {
        if objects.is_empty() {
            return;
        }
        unsafe {
            let lock = self.lock();
            if (*self.queue).is_null() {
                let queue = Owned(msg!(objc_getClass(c"NSMutableArray".as_ptr()),c"new";Id));
                objc_storeStrong(self.queue, queue.0);
            }
            let class = cached!(objc_getClass(c"NvDeferredRelease".as_ptr()));
            for &object in objects {
                if object.is_null() {
                    continue;
                }
                let entry = Owned(msg!(class,c"new";Id));
                let slots = (self.ticket)(entry.0);
                objc_storeStrong(slots.object, object);
                *slots.fence = fence;
                *slots.keep = keep;
                msg!(*self.queue,c"addObject:",Id => entry.0;());
            }
            drop(lock);
            // The feedback handler publishes done before draining. Reading
            // it after enqueue covers a handler that already saw the queue.
            if fence <= (*self.done).load(SeqCst) {
                (self.kick)();
            }
        }
    }

    unsafe fn matches(&self, object: Id, buffers: Id) -> bool {
        unsafe {
            let root = tex_root_buf(object);
            let source = (self.rows_source)(if root.is_null() { object } else { root });
            [object, root, source]
                .into_iter()
                .any(|p| !p.is_null() && CFSetContainsValue(buffers, p) != 0)
        }
    }

    unsafe fn take(&self, buffers: Id) -> Vec<Retired> {
        unsafe {
            let _lock = self.lock();
            let queue = *self.queue;
            let done = (*self.done).load(SeqCst);
            let mut ready = Vec::new();
            let mut keep = None;
            for (i, entry) in array(queue).enumerate() {
                let slots = (self.ticket)(entry);
                let fence = *slots.fence;
                let hit = if buffers.is_null() {
                    fence <= done
                } else {
                    self.matches(*slots.object, buffers)
                };
                if hit {
                    // Do not allocate a replacement queue if nothing is
                    // ready. On the first hit copy the prefix exactly once.
                    if keep.is_none() {
                        let rest = Owned(msg!(objc_getClass(c"NSMutableArray".as_ptr()),c"new";Id));
                        for old in array(queue).take(i) {
                            msg!(rest.0,c"addObject:",Id => old;());
                        }
                        keep = Some(rest);
                    }
                    ready.push(Retired {
                        owner: Owned(objc_retain(entry)),
                        slot: slots.object,
                        fence,
                        keep: *slots.keep != 0,
                        resource: false,
                    });
                } else if let Some(rest) = &keep {
                    msg!(rest.0,c"addObject:",Id => entry;());
                }
            }
            if let Some(rest) = keep {
                objc_storeStrong(self.queue, rest.0);
                if buffers.is_null() {
                    *self.active += 1;
                }
            }
            ready
        }
    }

    unsafe fn classify(&self, entries: &mut Vec<Retired>, by_buffer: bool) -> i32 {
        unsafe {
            let mut required = false;
            for entry in entries.iter_mut() {
                entry.resource =
                    (by_buffer || !entry.keep) && conforms!(*entry.slot, c"MTLResource");
                required |= entry.resource;
            }
            if !required && !by_buffer {
                return 0;
            }
            let _owner = if by_buffer {
                Lock::take(self.owner_lock)
            } else if os_unfair_lock_trylock(self.owner_lock) {
                Lock(self.owner_lock)
            } else {
                // Feedback never waits for the submit thread's owner lock.
                // A handed-back object might be freed by another drain
                // immediately after unlock. Do not inspect the slot again.
                let _queue = self.lock();
                let before = entries.len();
                entries.retain(|entry| {
                    if entry.resource {
                        msg!(*self.queue,c"addObject:",Id => entry.owner.0;());
                    }
                    !entry.resource
                });
                return (before - entries.len()) as i32;
            };
            for entry in entries {
                let obj = *entry.slot;
                if entry.resource && (self.retire)(obj) == 0 {
                    entry.keep = true;
                } else if by_buffer && conforms!(obj, c"MTLTexture") {
                    entry.keep = false;
                }
            }
            0
        }
    }

    unsafe fn verify(&self, obj: Id, fence: u64, keep: bool) {
        unsafe {
            let seen = {
                let _lock = Lock::take(feo_m1_res.producer);
                let values = msg!(*self.last_use,c"objectForKey:",Id => obj;Id);
                Owned(objc_retain(values))
            };
            if seen.0.is_null() {
                return;
            }
            let refs = CFGetRetainCount(obj);
            let number = msg!(seen.0,c"objectAtIndex:",usize => 0;Id);
            let submission = msg!(number,c"unsignedLongLongValue";u64);
            if submission <= fence || keep && refs > 3 {
                return;
            }
            let n = {
                let _lock = Lock::take(feo_m1_res.producer);
                *self.late += 1;
                *self.late
            };
            if n <= 40 {
                let is_texture = conforms!(obj, c"MTLTexture");
                let texture = if is_texture { obj } else { NIL };
                let label = msg!(seen.0,c"objectAtIndex:",usize => 1;Id);
                log!(
                    "[RED] released too early #%llu: %s %p (%lux%lu format %lu) retired behind fence %llu, bound by shader %s in submission %llu; %s, references %ld",
                    n,
                    if is_texture { c"texture" } else { c"object" }.as_ptr(),
                    obj,
                    msg!(texture,c"width";usize),
                    msg!(texture,c"height";usize),
                    msg!(texture,c"pixelFormat";usize),
                    fence,
                    msg!(label,c"UTF8String";Text),
                    submission,
                    if keep {
                        c"reference dropped"
                    } else {
                        c"out of the residency set"
                    }
                    .as_ptr(),
                    refs
                );
            }
        }
    }

    unsafe fn drain(&self, buffers: Id) -> i32 {
        let pool = Pool::new();
        let by_buffer = !buffers.is_null();
        unsafe {
            let mut entries = self.take(buffers);
            if entries.is_empty() {
                return 0;
            }
            let back = self.classify(&mut entries, by_buffer);
            for entry in entries {
                let object = *entry.slot;
                if !by_buffer && *self.checking != 0 {
                    let _local = Owned(objc_retain(object));
                    self.verify(object, entry.fence, entry.keep);
                }
                if !entry.keep
                    && entry.resource
                    && (by_buffer || {
                        let _lock = Lock::take(feo_m1_res.producer);
                        res_has_locked(object) != 0
                    })
                {
                    res_remove(object);
                }
                let fence = if by_buffer {
                    (*self.done).load(SeqCst)
                } else {
                    entry.fence
                };
                let previous = RETIRING.replace(Some(fence));
                objc_storeStrong(entry.slot, NIL);
                RETIRING.set(previous);
            }
            drop(pool);
            if !by_buffer {
                let _queue = self.lock();
                *self.active -= 1;
                if *self.active == 0 {
                    pthread_cond_broadcast(self.changed);
                }
            }
            back
        }
    }
}

struct Retired {
    // The retained wrapper owns the strong slot up to the explicit release.
    owner: Owned,
    slot: *mut Id,
    fence: u64,
    keep: bool,
    resource: bool,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn defer_obj_at(object: Id, keep: i32, fence: u64) {
    if !object.is_null() {
        unsafe { feo_m1_defer.push(&[object], keep, fence) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn defer_objs_at(objects: *const Id, count: usize, keep: i32, fence: u64) {
    if count != 0 {
        unsafe { feo_m1_defer.push(slice::from_raw_parts(objects, count), keep, fence) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn defer_drain() -> i32 {
    unsafe {
        let back = feo_m1_defer.drain(NIL);
        (feo_m1_defer.drain_temporary)();
        back
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn defer_drain_wait() {
    unsafe {
        let d = &feo_m1_defer;
        loop {
            let back = defer_drain();
            let queue = d.lock();
            loop {
                if *d.active == 0 {
                    break;
                }
                pthread_cond_wait(d.changed, d.mutex);
            }
            let done = (*d.done).load(SeqCst);
            let more = array(*d.queue).any(|entry| *(d.ticket)(entry).fence <= done);
            drop(queue);
            if !more {
                break;
            }
            if back != 0 {
                sched_yield();
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn defer_drain_buffers(buffers: Id) {
    if !buffers.is_null() && unsafe { CFSetGetCount(buffers) } != 0 {
        unsafe { feo_m1_defer.drain(buffers) };
    }
}

unsafe fn texture_root(mut texture: Id) -> (Id, i32) {
    let mut depth = 0;
    loop {
        let parent = unsafe { msg!(texture,c"parentTexture";Id) };
        if parent.is_null() {
            return (texture, depth);
        }
        texture = parent;
        depth += 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_root_buf(object: Id) -> Id {
    unsafe {
        if object.is_null() || !conforms!(object, c"MTLTexture") {
            return NIL;
        }
        msg!(texture_root(object).0,c"buffer";Id)
    }
}

// The replay map stays in the renderer so the existing pressure sweep and
// teardown walk the same serials. Its key is the object's identity, not its
// Metal resource ID, which the driver can recycle.
use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put};

#[repr(C)]
struct Use {
    used: u32,
    wrote: u32,
    storage: Id,
    unheld: u8,
}

#[repr(C)]
struct Record {
    stamp: Use,
    pass: u32,
}

#[repr(C)]
struct Textures {
    lock: *mut u32,
    records: *mut Map,
    gone: *mut Map,
    time: *const u32,
    pass: *const u32,
    remade: *mut u64,
    command: *const Id,
    fence: *const AtomicU64,
    writes: *const [AtomicU64; 4096],
    images: *const AtomicU64,
    family_owner: unsafe extern "C" fn(Id, *mut u64) -> Id,
    invalidate: unsafe extern "C" fn(),
}

unsafe extern "C" {
    static feo_m1_textures: Textures;
    fn malloc(size: usize) -> Id;
}

const _: () = {
    assert!(size_of::<Use>() == 24 && size_of::<Record>() == 32);
    assert!(size_of::<Textures>() == 96);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn tu_find(mut object: Id) -> *mut Record {
    unsafe {
        let map = feo_m1_textures.records;
        while !object.is_null() {
            let record = nvn_hm_get(map, ptr::from_ref(&object).cast());
            if !record.is_null() {
                return record.cast();
            }
            let parent = cached!(sel_registerName(c"parentTexture".as_ptr()));
            if !msg!(object,c"respondsToSelector:",Id => parent;bool) {
                break;
            }
            object = msg!(object,c"parentTexture";Id);
        }
        ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tu_stamp(object: Id, wrote: i32) {
    unsafe {
        let t = &feo_m1_textures;
        if object.is_null() || (*t.records).n == 0 {
            return;
        }
        let time = *t.time;
        let _lock = Lock::take(t.lock);
        if let Some(record) = tu_find(object).as_mut() {
            record.stamp.used = time;
            if wrote != 0 {
                record.stamp.wrote = time;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tu_register(object: Id, serial: u64, unheld: i32) {
    unsafe {
        let t = &feo_m1_textures;
        let key = ptr::from_ref(&object).cast();
        let storage = (t.family_owner)(object, ptr::null_mut());
        let _lock = Lock::take(t.lock);
        let mut slot = nvn_hm_get(t.records, key);
        if slot.is_null() {
            slot = malloc(size_of::<Record>());
            if slot.is_null() {
                log!("FATAL the render target use records");
                std::process::abort();
            }
            nvn_hm_put(t.records, key, slot);
        }
        slot.cast::<Record>().write(Record {
            stamp: Use {
                used: *t.time,
                wrote: 0,
                storage,
                unheld: u8::from(unheld != 0),
            },
            pass: *t.pass,
        });
        if (*t.gone).n != 0 && !nvn_hm_del(t.gone, ptr::from_ref(&serial).cast()).is_null() {
            *t.remade += 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tu_upgrade(old: Id, new: Id) {
    unsafe {
        let t = &feo_m1_textures;
        if old.is_null() || new.is_null() || old == new || (*t.records).n == 0 {
            return;
        }
        let storage = if conforms!(new, c"MTLTexture") {
            (t.family_owner)(new, ptr::null_mut())
        } else {
            NIL
        };
        let _lock = Lock::take(t.lock);
        let slot = nvn_hm_del(t.records, ptr::from_ref(&old).cast());
        if !slot.is_null() {
            (*slot.cast::<Record>()).stamp.storage = storage;
            let previous = nvn_hm_put(t.records, ptr::from_ref(&new).cast(), slot);
            free(previous);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn tex_wf_slot(key: Id) -> usize {
    let x = key.addr() as u64;
    let x = (x ^ (x >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    ((x ^ (x >> 33)) & 4095) as usize
}

fn note_fence(slot: &AtomicU64, fence: u64) {
    // Only the replay thread writes the table, while concurrent readbacks
    // acquire its values. A hash collision must never lower a prior fence.
    if fence > slot.load(Relaxed) {
        slot.store(fence, Release);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_wf_note_tex(texture: Id) {
    unsafe {
        let t = &feo_m1_textures;
        if (*t.command).is_null() || texture.is_null() {
            return;
        }
        let root = texture_root(texture).0;
        let fence = (*t.fence).load(Relaxed).wrapping_add(1);
        let slots = &*t.writes;
        note_fence(&slots[tex_wf_slot(root)], fence);
        for alias in [msg!(root,c"heap";Id), msg!(root,c"buffer";Id)] {
            if !alias.is_null() {
                note_fence(&slots[tex_wf_slot(alias)], fence);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_wf_note_id(object: Id) {
    unsafe {
        if !(*feo_m1_textures.command).is_null()
            && !object.is_null()
            && conforms!(object, c"MTLTexture")
        {
            tex_wf_note_tex(object);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_wf_note_rw_img() {
    unsafe {
        let t = &feo_m1_textures;
        (t.invalidate)();
        if !(*t.command).is_null() {
            note_fence(&*t.images, (*t.fence).load(Relaxed).wrapping_add(1));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tu_wrote(object: Id) {
    unsafe {
        tex_wf_note_tex(object);
        tu_stamp(object, 1);
    }
}

#[repr(C)]
#[derive(Default)]
struct SystemMemory {
    total: u64,
    free: u64,
    wired: u64,
    compressed: u64,
    file: u64,
    purgeable: u64,
    valid: i32,
}

#[repr(C)]
struct Pressure {
    want: *const AtomicI32,
    current: *const AtomicI32,
    events: *const [AtomicU64; 3],
    trims: *const AtomicU64,
    freed: *const AtomicU64,
    idle: *const AtomicU64,
    idle_bytes: *const AtomicU64,
    level: *mut i32,
}

const _: () = {
    assert!(size_of::<Pressure>() == 64 && size_of::<SystemMemory>() == 56);
};

unsafe extern "C" {
    static feo_m1_pressure: Pressure;
    static vm_kernel_page_size: u64;
    fn mach_host_self() -> u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut u32, count: *mut u32) -> i32;
    fn sysctlbyname(name: Text, buffer: Id, len: *mut usize, new: Id, new_len: usize) -> i32;
    fn getenv(name: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sys_mem() -> SystemMemory {
    unsafe {
        let host = mach_host_self();
        if host == 0 || host == u32::MAX {
            return SystemMemory::default();
        }
        // Darwin's vm_statistics64_data_t, expressed in MIG words. Only the
        // stable fields checked by the adapter are read. free_count includes
        // speculative pages already.
        let mut stats = [0u32; 104];
        let mut count = stats.len() as u32;
        let kr = host_statistics64(host, 4, stats.as_mut_ptr(), &mut count);
        mach_port_deallocate(mach_task_self_, host);
        if kr != 0 {
            return SystemMemory::default();
        }
        let mut total = 0u64;
        let mut size = size_of::<u64>();
        sysctlbyname(
            c"hw.memsize".as_ptr(),
            ptr::from_mut(&mut total).cast(),
            &mut size,
            NIL,
            0,
        );
        let pages = |offset: usize| (u64::from(stats[offset / 4]) * vm_kernel_page_size) >> 20;
        SystemMemory {
            total: total >> 20,
            free: pages(0),
            wired: pages(12),
            compressed: pages(128),
            file: pages(136),
            purgeable: pages(88),
            valid: 1,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mp_act_level() -> i32 {
    unsafe {
        let level = feo_m1_pressure.level;
        if *level < 0 {
            let env = getenv(c"DM_NVN_MEM_PRESSURE".as_ptr());
            let mode = if env.is_null() || *env == 0 {
                2
            } else {
                atoi(env)
            };
            *level = if (0..=2).contains(&mode) { mode } else { 2 };
        }
        *level
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mem_pressure_said(out: *mut c_char, size: usize) {
    unsafe {
        let p = &feo_m1_pressure;
        let counts = &*p.events;
        snprintf(out,size,c"memory pressure events warn %llu, critical %llu, back to normal %llu; trims %llu, %llu MB given back; idle uploaded textures freed without pressure %llu, %llu MB".as_ptr(),
            counts[1].load(SeqCst),counts[2].load(SeqCst),counts[0].load(SeqCst),
            (*p.trims).load(SeqCst),(*p.freed).load(SeqCst)>>20,(*p.idle).load(SeqCst),(*p.idle_bytes).load(SeqCst)>>20);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mem_pressure_event(level: i32) {
    const NAMES: [&CStr; 3] = [c"back to normal", c"warn", c"critical"];
    unsafe {
        let p = &feo_m1_pressure;
        (*p.events)[level as usize].fetch_add(1, SeqCst);
        (*p.current).store(level, Relaxed);
        let memory = sys_mem();
        let [main, temporary, snapshot] = feo_m1_res.bytes.map(|s| (*s).load(Relaxed));
        let mut note = [0; 40];
        if snapshot > 0 {
            snprintf(
                note.as_mut_ptr(),
                note.len(),
                c" (+%.1f MB snapshots)".as_ptr(),
                snapshot as f64 / MB,
            );
        }
        let threshold = if level != 0 { mp_act_level() } else { 0 };
        let trim = threshold != 0 && level >= threshold;
        let action = if trim {
            c"trimming at the next submission"
        } else if level != 0 {
            c"no trim at this level here"
        } else {
            c""
        };
        log!(
            "[mem] memory pressure %s: system free %llu MB, wired %llu MB, compressed %llu MB, file-backed %llu MB; residency set %llu MB%s; headroom none; %s",
            NAMES[level as usize].as_ptr(),
            memory.free,
            memory.wired,
            memory.compressed,
            memory.file,
            main.wrapping_add(temporary) >> 20,
            note.as_ptr(),
            action.as_ptr()
        );
        if trim {
            (*p.want).fetch_max(level, SeqCst);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_memtrim() {
    unsafe {
        (*feo_m1_pressure.want).fetch_max(1, SeqCst);
        log!("DM_CTL memtrim: a memory pressure trim at the next submission's start");
    }
}

type NoteUse = unsafe extern "C" fn(Id, Text);
type PoolNote = unsafe extern "C" fn(Id, *mut c_char, usize) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_check(object: Id, label: Text, slot: i32, note: NoteUse) {
    unsafe {
        let r = &feo_m1_res;
        let d = &feo_m1_defer;
        {
            let _lock = Lock::take(r.producer);
            note(object, label);
            if *d.missing >= 40 {
                return;
            }
        }
        let texture = conforms!(object, c"MTLTexture");
        if !texture && !conforms!(object, c"MTLBuffer") {
            return;
        }
        let (allocation, depth) = if texture {
            let (root, n) = texture_root(object);
            let buffer = msg!(root,c"buffer";Id);
            (if buffer.is_null() { root } else { buffer }, n)
        } else {
            (object, 0)
        };
        let index = {
            let _lock = Lock::take(r.producer);
            if allocation != object {
                note(allocation, label);
            }
            let heap = msg!(allocation,c"heap";Id);
            let resident = if heap.is_null() {
                r.membership(allocation).is_some()
            } else {
                r.membership(heap).is_some()
                    && (msg!(heap,c"type";usize) != 1 || r.membership(allocation).is_some())
            };
            if resident {
                return;
            }
            *d.missing += 1;
            *d.missing
        };
        let mut detail = [0; 192];
        if texture {
            snprintf(
                detail.as_mut_ptr(),
                detail.len(),
                c" format %lu %lux%lu type %lu usage %#lx".as_ptr(),
                msg!(object,c"pixelFormat";usize),
                msg!(object,c"width";usize),
                msg!(object,c"height";usize),
                msg!(object,c"textureType";usize),
                msg!(object,c"usage";usize),
            );
        }
        log!(
            "[RED] missing residency #%d: %s slot %d %s %p (parent chain %d deep) allocated %lu B storage mode %lu%s",
            index,
            label,
            slot,
            if texture { c"texture" } else { c"buffer" }.as_ptr(),
            allocation,
            depth,
            msg!(allocation,c"allocatedSize";usize),
            msg!(allocation,c"storageMode";usize),
            detail.as_ptr()
        );
    }
}

#[derive(Clone, Copy, Default)]
struct Allocation {
    object: Id,
    kind: usize,
    bytes: u64,
}

#[derive(Default)]
struct Census {
    total: u64,
    count: [u64; 4],
    sizes: [u64; 4],
    largest: [Allocation; 24],
}

impl Census {
    fn push(&mut self, a: Allocation) {
        self.total = self.total.wrapping_add(a.bytes);
        self.count[a.kind] += 1;
        self.sizes[a.kind] = self.sizes[a.kind].wrapping_add(a.bytes);
        // Cache the measured byte count and binary-search the small ordered
        // prefix. Equal sizes preserve the original enumeration order.
        let insert = self
            .largest
            .partition_point(|old| !old.object.is_null() && old.bytes >= a.bytes);
        let last = self.largest.len() - 1;
        if insert <= last {
            self.largest.copy_within(insert..last, insert + 1);
            self.largest[insert] = a;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_res_top(why: Text, dev: Id, note: PoolNote) {
    let _pool = Pool::new();
    unsafe {
        let snapshots = {
            let r = &feo_m1_res;
            let _lock = Lock::take(r.producer);
            r.members
                .map(|slot| Owned(objc_retain(msg!(*slot,c"allObjects";Id))))
        };
        let mut report = Census::default();
        for group in &snapshots {
            for object in array(group.0) {
                let kind = if conforms!(object, c"MTLTexture") {
                    0
                } else if conforms!(object, c"MTLHeap") {
                    1
                } else if msg!(object,c"storageMode";usize) == 0 {
                    2
                } else {
                    3
                };
                report.push(Allocation {
                    object,
                    kind,
                    bytes: res_bytes(object),
                });
            }
        }
        let n = report.count;
        let sizes = report.sizes.map(|bytes| bytes >> 20);
        log!(
            "%s: the residency set holds %llu objects, %llu MB (Metal's recommended working set %llu MB, GPU allocated %llu MB): textures %llu, %llu MB; heaps %llu, %llu MB; shared buffers %llu, %llu MB; private buffers %llu, %llu MB; the largest:",
            why,
            n.iter().sum::<u64>(),
            report.total >> 20,
            msg!(dev,c"recommendedMaxWorkingSetSize";u64) >> 20,
            msg!(dev,c"currentAllocatedSize";u64) >> 20,
            n[0],
            sizes[0],
            n[1],
            sizes[1],
            n[2],
            sizes[2],
            n[3],
            sizes[3]
        );
        for a in report.largest {
            let obj = a.object;
            if obj.is_null() {
                break;
            }
            match a.kind {
                0 => {
                    let depth = msg!(obj,c"depth";usize).max(msg!(obj,c"arrayLength";usize));
                    let extra = if msg!(obj,c"isSparse";bool) {
                        c" (sparse)"
                    } else {
                        c""
                    };
                    log!(
                        "  texture %lux%lux%lu format %lu levels %lu%s: %llu MB",
                        msg!(obj,c"width";usize),
                        msg!(obj,c"height";usize),
                        depth,
                        msg!(obj,c"pixelFormat";usize),
                        msg!(obj,c"mipmapLevelCount";usize),
                        extra.as_ptr(),
                        a.bytes >> 20
                    );
                }
                1 => {
                    log!("  heap: %llu MB", msg!(obj,c"size";u64) >> 20);
                }
                _ => {
                    let mut info = [0; 160];
                    let (base, storage) = if a.kind == 2 {
                        note(obj, info.as_mut_ptr(), info.len());
                        (msg!(obj,c"contents";Id), c"shared")
                    } else {
                        (NIL, c"private")
                    };
                    log!(
                        "  buffer %p+%#lx (%s): %llu MB%s",
                        base,
                        msg!(obj,c"length";usize),
                        storage.as_ptr(),
                        a.bytes >> 20,
                        info.as_ptr()
                    );
                }
            }
        }
    }
}

// Placement heaps are owned by the recycled list between uses. All +1
// results crossing back to ARC have ns_returns_retained declarations.
#[repr(C)]
struct HeapEntry {
    object: Id,
    size: u64,
    since: u64,
    storage: u64,
    cache: u64,
}
#[repr(C)]
struct HeapBatch {
    bytes: u64,
    count: u32,
    more: i32,
}
#[repr(C)]
struct HeapState {
    device: *const Id,
    cache: Id,
    teardown: *const AtomicI32,
    made: *const AtomicU64,
    reused: *const AtomicU64,
    trimmed: *const AtomicU64,
    dirty: *const AtomicI32,
    enabled: unsafe extern "C" fn() -> i32,
    attach: unsafe extern "C" fn(Id, Id),
}

#[repr(C)]
struct SizeAlign {
    size: u64,
    alignment: u64,
}

const _: () = {
    assert!(size_of::<HeapState>() == 72 && size_of::<HeapEntry>() == 40);
    assert!(size_of::<HeapBatch>() == 16 && size_of::<SizeAlign>() == 16);
};

unsafe extern "C" {
    static feo_m1_heaps: HeapState;
    fn feo_heap_wait(cache: Id, entry: HeapEntry);
    fn feo_heap_acquire(cache: Id, size: u64, storage: u64, mode: u64) -> Id;
    fn feo_heap_trim(cache: Id, all: i32, time: u64, working_set: u64, drop: *mut Id) -> HeapBatch;
    fn rh_new_heap_size(size: u64, enabled: i32, working_set: u64) -> u64;
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rh_wait(heap: Id) {
    unsafe {
        let h = &feo_m1_heaps;
        if heap.is_null() || (*h.teardown).load(SeqCst) != 0 {
            return;
        }
        if (h.enabled)() == 0 {
            res_remove(heap);
            return;
        }
        feo_heap_wait(
            h.cache,
            HeapEntry {
                object: objc_retain(heap),
                size: msg!(heap,c"size";u64),
                since: clock_gettime_nsec_np(6), // CLOCK_MONOTONIC
                storage: msg!(heap,c"storageMode";u64),
                cache: msg!(heap,c"cpuCacheMode";u64),
            },
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rh_heap(
    size: u64,
    storage: u64,
    cache: u64,
    hazards: u64,
    reused: *mut i32,
) -> Id {
    unsafe {
        let h = &feo_m1_heaps;
        *reused = 0;
        if size == 0 {
            return NIL;
        }
        let enabled = (h.enabled)();
        if enabled != 0 {
            let found = feo_heap_acquire(h.cache, size, storage, cache);
            if !found.is_null() {
                *reused = 1;
                (*h.reused).fetch_add(1, SeqCst);
                return found;
            }
        }
        let desc = Owned(msg!(objc_getClass(c"MTLHeapDescriptor".as_ptr()),c"new";Id));
        msg!(desc.0,c"setType:",u64 => 1;());
        let budget = msg!(*h.device,c"recommendedMaxWorkingSetSize";u64);
        msg!(desc.0,c"setSize:",u64 => rh_new_heap_size(size,enabled,budget);());
        msg!(desc.0,c"setStorageMode:",u64 => storage;());
        msg!(desc.0,c"setCpuCacheMode:",u64 => cache;());
        msg!(desc.0,c"setHazardTrackingMode:",u64 => hazards;());
        let heap = msg!(*h.device,c"newHeapWithDescriptor:",Id => desc.0;Id);
        if enabled != 0 && !heap.is_null() {
            (*h.made).fetch_add(1, SeqCst);
        }
        heap
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rh_place(desc: Id) -> Id {
    unsafe {
        let h = &feo_m1_heaps;
        if (h.enabled)() == 0
            || msg!(desc,c"storageMode";u64) != 2
            || msg!(desc,c"textureType";u64) == 9
        {
            return NIL;
        }
        let need = msg!(*h.device,c"heapTextureSizeAndAlignWithDescriptor:",Id => desc;SizeAlign);
        let mut reused = 0;
        let heap = Owned(rh_heap(
            need.size,
            msg!(desc,c"storageMode";u64),
            msg!(desc,c"cpuCacheMode";u64),
            msg!(desc,c"hazardTrackingMode";u64),
            &mut reused,
        ));
        if heap.0.is_null() {
            return NIL;
        }
        let texture = msg!(heap.0,c"newTextureWithDescriptor:offset:",Id => desc,u64 => 0;Id);
        if texture.is_null() {
            if reused != 0 {
                rh_wait(heap.0);
            }
            return NIL;
        }
        if reused != 0 {
            (*h.dirty).store(1, Release);
        }
        (h.attach)(texture, heap.0);
        texture
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rh_trim_n(all: i32, out: *mut u32) -> u64 {
    unsafe {
        let h = &feo_m1_heaps;
        let time = clock_gettime_nsec_np(6);
        let budget = msg!(*h.device,c"recommendedMaxWorkingSetSize";u64);
        let mut bytes = 0u64;
        let mut count = 0u32;
        loop {
            let mut retired = [NIL; 64];
            let batch = feo_heap_trim(h.cache, all, time, budget, retired.as_mut_ptr());
            for &heap in &retired[..batch.count as usize] {
                res_remove(heap);
                objc_release(heap);
            }
            bytes = bytes.wrapping_add(batch.bytes);
            count += batch.count;
            if batch.more == 0 {
                break;
            }
        }
        if count != 0 {
            (*h.trimmed).fetch_add(u64::from(count), SeqCst);
        }
        if !out.is_null() {
            *out = count;
        }
        bytes
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_family_owner(texture: Id, out: *mut u64, key: *const c_void) -> Id {
    unsafe {
        let root = texture_root(texture).0;
        let owner = objc_getAssociatedObject(root, key);
        if !owner.is_null() && !out.is_null() {
            // The 4x multisample storage pair shares a 2W x 2H layout.
            let scale = if msg!(root,c"sampleCount";usize) == 4 {
                2
            } else {
                1
            };
            let width = (msg!(root,c"width";usize) as u32).wrapping_mul(scale);
            let height = (msg!(root,c"height";usize) as u32).wrapping_mul(scale);
            *out = (u64::from(width) << 32) | u64::from(height);
        }
        owner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inclusive_phases_have_one_publish_boundary() {
        for seed in 1..=512u64 {
            let mut phases = Phases::default();
            assert!(phases.window(seed).is_none());
            let mut wall = 0;
            for i in 0..(seed % 37 + 1) {
                let start = Stamp {
                    wall: u64::MAX - i,
                    cpu: seed,
                };
                let end = Stamp {
                    wall: seed,
                    cpu: seed + i,
                };
                phases.end(((seed + i) % 8) as usize, start, end);
                wall += seed + i + 1;
            }
            phases.waited = seed;
            assert!(phases.window(seed + 4_999_999_999).is_none());
            let out = phases.window(seed + 5_000_000_000).unwrap();
            assert_eq!(out.wall.iter().sum::<u64>(), wall);
            assert_eq!(out.waited, seed);
            assert_eq!(out.calls.iter().sum::<u64>(), seed % 37 + 1);
            assert_eq!(phases.waited, 0);
            assert_eq!(phases.calls, [0; 8]);
            assert!(phases.window(seed + 5_000_000_001).is_none());
        }
    }

    #[test]
    fn waits_publish_once_in_either_order() {
        for fence in 1..=512u64 {
            let record = Feedback::default();
            let (first, last) = if fence % 2 == 0 {
                (&record.fence, &record.wake_fence)
            } else {
                (&record.wake_fence, &record.fence)
            };
            let end = fence as f64;
            let wake = end + (fence as i64 - 256) as f64 / 1024.;
            record.end.store(end.to_bits(), Relaxed);
            record.reply.store((end + 0.25).to_bits(), Relaxed);
            record.wake.store(wake.to_bits(), Relaxed);
            first.store(fence, SeqCst);
            assert_eq!(record.times(), None);
            last.store(fence, SeqCst);
            let expected = (fence.saturating_sub(256) * 1_000_000_000) / 1024;
            assert_eq!(record.times(), Some((expected, 250_000_000)));
            assert_eq!(record.times(), None);
        }
    }

    #[test]
    fn stable_largest_allocations_with_ties() {
        for seed in 0..512usize {
            let mut report = Census::default();
            let mut all = Vec::new();
            for i in 0..(seed % 139) {
                let a = Allocation {
                    object: ptr::without_provenance_mut(i + 1),
                    kind: i % 4,
                    bytes: ((seed + i * 37) % 19) as u64,
                };
                report.push(a);
                all.push(a);
            }
            all.sort_by_key(|a| core::cmp::Reverse(a.bytes));
            assert_eq!(report.count.iter().sum::<u64>() as usize, all.len());
            for (i, actual) in report.largest.iter().enumerate() {
                assert_eq!(actual.object, all.get(i).map_or(NIL, |a| a.object));
            }
        }
    }

    #[test]
    fn colliding_texture_writes_preserve_maximum_fence() {
        let mut expected = [0; 4096];
        let writes = [const { AtomicU64::new(0) }; 4096];
        for i in 0..65_536usize {
            let key = ptr::without_provenance_mut((i + 1) << 6);
            let slot = tex_wf_slot(key);
            let fence = ((i * 4777) % 8191) as u64;
            note_fence(&writes[slot], fence);
            expected[slot] = expected[slot].max(fence);
            assert_eq!(writes[slot].load(Acquire), expected[slot]);
        }
    }
}

// Shader dispatch wrappers return the +1 from Metal directly to ARC. The
// serialization gate contains error classification as well as the device call.
#[repr(C)]
struct Compiler {
    device: *const Id,
    begin: unsafe extern "C" fn(),
    end: unsafe extern "C" fn(),
    failure: unsafe extern "C" fn(Id),
    missing: unsafe extern "C" fn(Id, *mut Id) -> Id,
}

unsafe extern "C" {
    static feo_m1_compiler: Compiler;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_compile(
    kind: i32,
    object: Id,
    name: Id,
    values: Id,
    out: *mut Id,
) -> Id {
    unsafe {
        let c = &feo_m1_compiler;
        let missing = match kind {
            0 if object.is_null() => Some(c"compute"),
            1 if msg!(object,c"vertexFunction";Id).is_null() => Some(c"vertex"),
            2 if msg!(object,c"meshFunction";Id).is_null() => Some(c"mesh"),
            2 if msg!(object,c"fragmentFunction";Id).is_null() => Some(c"mesh fragment"),
            _ => None,
        };
        if let Some(stage) = missing {
            let label = msg!(objc_getClass(c"NSString".as_ptr()),c"stringWithUTF8String:",Text => stage.as_ptr();Id);
            return (c.missing)(label, out);
        }
        (c.begin)();
        let mut error = NIL;
        let result = match kind {
            0 => {
                msg!(*c.device,c"newComputePipelineStateWithFunction:error:",Id => object,*mut Id => &mut error;Id)
            }
            1 => {
                msg!(*c.device,c"newRenderPipelineStateWithDescriptor:error:",Id => object,*mut Id => &mut error;Id)
            }
            2 => {
                msg!(*c.device,c"newRenderPipelineStateWithMeshDescriptor:options:reflection:error:",Id => object,usize => 0,*mut Id => ptr::null_mut(),*mut Id => &mut error;Id)
            }
            3 => {
                msg!(object,c"newFunctionWithName:constantValues:error:",Id => name,Id => values,*mut Id => &mut error;Id)
            }
            4 => {
                msg!(*c.device,c"newLibraryWithSource:options:error:",Id => object,Id => NIL,*mut Id => &mut error;Id)
            }
            _ => unreachable!(),
        };
        if result.is_null() {
            (c.failure)(error);
            if !out.is_null() {
                *out = error;
            }
        }
        (c.end)();
        result
    }
}

#[unsafe(no_mangle)]
extern "C" fn c0_ssbo_base(stage: i32, mesh: i32) -> i32 {
    match (stage, mesh) {
        (0, _) => 0x110,
        (1, _) => 0x510,
        (2, _) => 0x410,
        (3, 1) => 0x670,
        (4, 2) => 0x770,
        (4 | 5, _) => 0x310,
        _ => -1,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_slot_h(textures: *const u64, images: *const u64, register: u32) -> u64 {
    if (32..40).contains(&register) {
        let image = unsafe { *images.add(register as usize - 32) };
        if image != 0 {
            return image;
        }
    }
    if register < 256 {
        unsafe { *textures.add(register as usize) }
    } else {
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_commit_elapsed(
    queue: Id,
    buffers: *const Id,
    count: usize,
    options: Id,
) -> u64 {
    let start = now();
    unsafe {
        if options.is_null() {
            msg!(queue,c"commit:count:",*const Id => buffers,usize => count;());
        } else {
            msg!(queue,c"commit:count:options:",*const Id => buffers,usize => count,Id => options;());
        }
    }
    now().wrapping_sub(start)
}
