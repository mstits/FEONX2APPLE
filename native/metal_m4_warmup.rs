// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Pipeline warmup on macOS. The renderer supplies borrowed objects and live
//! counters. Foundation results cross the boundary at +0. Only queued work
//! retains descriptors across calls, and workers release them after use.

// The offline exporter uses the same validated rows and renderer callbacks.
#[path = "metal_next_binding.rs"]
mod next_binding;

use crate::metal_helpers::{Map, nvn_hm_clear, nvn_hm_get, nvn_hm_put};
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null_mut},
    slice,
    sync::atomic::{
        AtomicI32, AtomicI64, AtomicU32, AtomicU64,
        Ordering::{AcqRel, Acquire, Relaxed, SeqCst},
    },
};

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn objc_retain(object: Id) -> Id;
    fn objc_getAssociatedObject(object: Id, key: *const c_void) -> Id;
    fn pthread_mutex_lock(mutex: Id) -> i32;
    fn pthread_mutex_unlock(mutex: Id) -> i32;
    fn objc_autorelease(object: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, object: Id);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn rename(old: *const c_char, new: *const c_char) -> i32;
    fn feo_warm_rec_line(
        text: *const c_char,
        kind: i32,
        active: i32,
        lines: &mut u32,
        render: &mut u32,
        compute: &mut u32,
        uncacheable: &AtomicU32,
    ) -> usize;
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

unsafe fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}
unsafe fn array() -> Id {
    unsafe { send!(class(c"NSMutableArray"), c"array"; Id) }
}
unsafe fn count(obj: Id) -> usize {
    unsafe { send!(obj, c"count"; usize) }
}
unsafe fn at(obj: Id, i: usize) -> Id {
    unsafe { send!(obj, c"objectAtIndex:", usize => i; Id) }
}
unsafe fn add(obj: Id, value: Id) {
    unsafe { send!(obj, c"addObject:", Id => value; ()) }
}
unsafe fn file_name(path: Id) -> *const c_char {
    unsafe { send!(path, c"fileSystemRepresentation"; *const c_char) }
}
unsafe fn data(bytes: &[u8]) -> Id {
    unsafe {
        send!(class(c"NSData"), c"dataWithBytes:length:", *const u8 => bytes.as_ptr(), usize => bytes.len(); Id)
    }
}
// The owning NSData must remain alive and unmodified for this borrow.
unsafe fn bytes<'a>(obj: Id) -> &'a [u8] {
    unsafe {
        let n = send!(obj, c"length"; usize);
        if n == 0 {
            return &[];
        }
        slice::from_raw_parts(send!(obj, c"bytes"; *const u8), n)
    }
}
unsafe fn output<T>(dst: *mut T, value: T) {
    if !dst.is_null() {
        unsafe { dst.write(value) }
    }
}

// The renderer also clears this state on teardown. Keep the storage and
// unfair locks shared with that path, including the strong NSMutableData slots.
#[repr(C)]
struct Recording<'a> {
    lock: *mut u32,
    active: *mut i32,
    seen: *mut Map,
    keys: *mut Id,
    text: *mut Id,
    lines: *mut u32,
    render: *mut u32,
    compute: *mut u32,
    invalid: &'a AtomicU32,
    uncaptured: &'a AtomicU32,
}

struct Lock(*mut u32);
impl Lock {
    unsafe fn take(lock: *mut u32) -> Self {
        unsafe {
            os_unfair_lock_lock(lock);
        }
        Self(lock)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_claim(seen: *mut Map, lock: *mut u32, key: u64) -> i32 {
    if key == 0 {
        return 1;
    }
    unsafe {
        let _guard = Lock::take(lock);
        let key = ptr::from_ref(&key).cast();
        if !nvn_hm_get(seen, key).is_null() {
            return 0;
        }
        nvn_hm_put(seen, key, ptr::without_provenance_mut(1));
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_rec_begin(rec: &Recording) {
    unsafe {
        let _guard = Lock::take(rec.lock);
        nvn_hm_clear(rec.seen, None);
        for slot in [rec.keys, rec.text] {
            objc_storeStrong(slot, send!(class(c"NSMutableData"), c"data"; Id));
        }
        *rec.lines = 0;
        *rec.render = 0;
        *rec.compute = 0;
        *rec.active = 1;
        rec.invalid.store(0, SeqCst);
        rec.uncaptured.store(0, SeqCst);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_rec_key(rec: &Recording, k2: u64, k3: u64) {
    if k2 | k3 == 0 {
        rec.invalid.fetch_add(1, Relaxed);
        return;
    }
    unsafe {
        let _guard = Lock::take(rec.lock);
        if *rec.active == 0 || (*rec.keys).is_null() {
            return;
        }
        let pair = [k2, k3];
        let key = pair.as_ptr().cast();
        if !nvn_hm_get(rec.seen, key).is_null() {
            return;
        }
        nvn_hm_put(rec.seen, key, ptr::without_provenance_mut(1));
        send!(*rec.keys, c"appendBytes:length:", *const u8 => key, usize => PAIR_SIZE; ());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_rec_text(rec: &Recording, line: Id, kind: i32) {
    unsafe {
        let text = send!(line, c"UTF8String"; *const c_char);
        let _guard = Lock::take(rec.lock);
        let active = *rec.active != 0 && !(*rec.text).is_null();
        let n = feo_warm_rec_line(
            text,
            kind,
            i32::from(active),
            &mut *rec.lines,
            &mut *rec.render,
            &mut *rec.compute,
            rec.invalid,
        );
        if n != 0 {
            send!(*rec.text, c"appendBytes:length:", *const c_char => text, usize => n; ());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_rec_finish(
    rec: &Recording,
    invalid: *mut u32,
    uncaptured: *mut u32,
    text: *mut Id,
    lines: *mut u32,
    render: *mut u32,
    compute: *mut u32,
) -> Id {
    unsafe {
        let _guard = Lock::take(rec.lock);
        *rec.active = 0;
        let keys = objc_autorelease(objc_retain(*rec.keys));
        if !text.is_null() {
            text.write(objc_autorelease(objc_retain(*rec.text)));
        }
        objc_storeStrong(rec.keys, null_mut());
        objc_storeStrong(rec.text, null_mut());
        nvn_hm_clear(rec.seen, None);
        output(invalid, rec.invalid.load(SeqCst));
        output(uncaptured, rec.uncaptured.load(SeqCst));
        output(lines, *rec.lines);
        output(render, *rec.render);
        output(compute, *rec.compute);
        keys
    }
}

// DMWARMK5 is native endian. Its two fingerprints are opaque. All 9 counters
// must be read unaligned because the preceding manifest may have odd length.
const MAGIC: &[u8; 8] = b"DMWARMK5";
const RECORD_LIMIT: usize = 16;
const PAIR_SIZE: usize = size_of::<[u64; 2]>();

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    environment: [u8; 32],
    file: [u8; 32],
    counts: [u32; 9],
}
const _: () = assert!(size_of::<Header>() == 100);

struct Record<'a> {
    header: Header,
    keys: &'a [u8],
    text: &'a [u8],
}

fn decode(mut input: &[u8]) -> Option<Vec<Record<'_>>> {
    input = input.strip_prefix(MAGIC)?;
    let n = u32::from_ne_bytes(input.split_off(..4)?.try_into().ok()?) as usize;
    if n > RECORD_LIMIT {
        return None;
    }
    let mut records = Vec::with_capacity(n);
    for _ in 0..n {
        let raw = input.split_off(..size_of::<Header>())?;
        // The size is checked above. Header has no padding or invalid bits.
        let header = unsafe { raw.as_ptr().cast::<Header>().read_unaligned() };
        let nk = header.counts[7] as usize;
        let len = header.counts[8] as usize;
        if nk > 2_000_000 || len > 4 << 20 {
            return None;
        }
        let keys = input.split_off(..nk * PAIR_SIZE)?;
        let text = input.split_off(..len)?;
        records.push(Record { header, keys, text });
    }
    Some(records)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_keys_load(
    path: Id,
    append: unsafe extern "C" fn(Id, &Header, Id, Id),
) -> Id {
    unsafe {
        let out = array();
        if path.is_null() {
            return out;
        }
        let file = send!(class(c"NSData"), c"dataWithContentsOfFile:", Id => path; Id);
        // Validate every range first, so an invalid tail cannot publish a prefix.
        if let Some(records) = decode(bytes(file)) {
            for row in records {
                let part = |v: &[u8]| if v.is_empty() { null_mut() } else { data(v) };
                append(out, &row.header, part(row.keys), part(row.text));
            }
        }
        out
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_keys_save(
    path: Id,
    records: Id,
    read: unsafe extern "C" fn(Id, &mut Header, *mut Id, *mut Id),
) {
    unsafe {
        let n = count(records).min(RECORD_LIMIT);
        if path.is_null() || n == 0 {
            return;
        }
        let buf = send!(class(c"NSMutableData"), c"dataWithBytes:length:", *const u8 => MAGIC.as_ptr(), usize => MAGIC.len(); Id);
        send!(buf, c"appendBytes:length:", *const u32 => &(n as u32), usize => 4; ());
        for i in 0..n {
            let mut header = Header::default();
            let (mut keys, mut text) = (null_mut(), null_mut());
            read(at(records, i), &mut header, &mut keys, &mut text);
            header.counts[8] = send!(text, c"length"; usize) as u32;
            send!(buf, c"appendBytes:length:", *const Header => &header, usize => size_of::<Header>(); ());
            if send!(keys, c"length"; usize) > 0 {
                send!(buf, c"appendData:", Id => keys; ());
            }
            if header.counts[8] != 0 {
                send!(buf, c"appendData:", Id => text; ());
            }
        }
        let tmp = send!(path, c"stringByAppendingString:", Id => string(c".tmp"); Id);
        if send!(buf, c"writeToFile:atomically:", Id => tmp, bool => false; bool) {
            rename(file_name(tmp), file_name(path));
        }
    }
}

// Indexed hits are cheap. Only one worker may probe an unverified archive,
// and only successfully probed archives can satisfy a cached manifest.
#[repr(C)]
struct Archives<'a> {
    primary: *const Map,
    canonical: *const Map,
    tag: *const c_void,
    compatibility: unsafe extern "C" fn(Id, *mut Id) -> *const AtomicI32,
    compact: *const i32,
    takes: unsafe extern "C" fn(Id) -> i32,
    mark: unsafe extern "C" fn(Id),
    find: unsafe extern "C" fn(Id, *mut u64, *mut u64) -> Id,
    key: unsafe extern "C" fn(Id) -> u64,
    fallback: unsafe extern "C" fn(Id) -> Id,
    prepare: unsafe extern "C" fn(Id, *mut Id) -> i32,
    asks: &'a AtomicU64,
    verified: unsafe extern "C" fn(Id),
    bundled: *const Id,
    run: *const Id,
    pairs: *const Id,
    bundle_compute: unsafe extern "C" fn(Id) -> Id,
    lookup: unsafe extern "C" fn(Id, i32, *mut i32) -> Id,
}
struct Match {
    keys: [u64; 2],
    hit: bool,
    compact: bool,
}

impl Archives<'_> {
    unsafe fn lookup_pair(&self, pair: &[u8]) -> Id {
        unsafe {
            for (map, key) in [self.primary, self.canonical]
                .into_iter()
                .zip(pair.as_chunks::<8>().0)
            {
                if (*map).n != 0 && key != &[0; 8] {
                    let archive = nvn_hm_get(map, key.as_ptr());
                    if !archive.is_null() {
                        return archive;
                    }
                }
            }
            null_mut()
        }
    }
    unsafe fn compacts(&self, archive: Id) -> bool {
        unsafe { *self.compact != 0 && (self.takes)(archive) != 0 }
    }
    unsafe fn verify(&self, keys: &[u8]) -> bool {
        unsafe {
            for pair in keys.as_chunks::<PAIR_SIZE>().0 {
                let archive = self.lookup_pair(pair);
                if archive.is_null() {
                    return false;
                }
                let compat = objc_getAssociatedObject(archive, self.tag);
                if compat.is_null()
                    || (*(self.compatibility)(compat, null_mut())).load(Acquire) != 1
                    || self.compacts(archive)
                {
                    return false;
                }
            }
            // Don't extend the lifetime of a subset of a stale manifest. The
            // maps are immutable until prepare joins all workers.
            for pair in keys.as_chunks::<PAIR_SIZE>().0 {
                let archive = self.lookup_pair(pair);
                if !archive.is_null() {
                    (self.mark)(archive);
                }
            }
            true
        }
    }

    unsafe fn probe(&self, archive: Id, desc: Id, compat: Id, state: &AtomicI32) -> bool {
        let _pool = Pool::new();
        unsafe {
            let mut keep = [null_mut(); 3];
            let prepared = (self.prepare)(desc, keep.as_mut_ptr()) != 0;
            // prepare filled three __strong slots. Release them before
            // leaving this pool, even when specialization failed halfway.
            let _functions = keep.map(Owned);
            if !prepared {
                return false;
            }
            self.asks.fetch_add(1, Relaxed);
            let pipeline = Owned(if compute(desc) {
                send!(archive, c"newComputePipelineStateWithDescriptor:error:", Id => desc, *mut Id => null_mut(); Id)
            } else {
                send!(archive, c"newRenderPipelineStateWithDescriptor:error:", Id => desc, *mut Id => null_mut(); Id)
            });
            if pipeline.0.is_null() {
                let _ = state.compare_exchange(0, -1, AcqRel, Acquire);
                false
            } else {
                (self.verified)(compat);
                true
            }
        }
    }
    unsafe fn compatible(&self, archive: Id, desc: Id) -> bool {
        unsafe {
            let compat = objc_getAssociatedObject(archive, self.tag);
            if compat.is_null() {
                return true;
            }
            let mut lock = null_mut();
            let state = &*(self.compatibility)(compat, &mut lock);
            // find already screened incompatible files. Synchronize the
            // first direct probe, then let subsequent calls stay lock free.
            if state.load(Acquire) != 0 {
                return true;
            }
            pthread_mutex_lock(lock);
            let ok = match state.load(Acquire) {
                0 => self.probe(archive, desc, compat, state),
                st => st > 0,
            };
            pthread_mutex_unlock(lock);
            ok
        }
    }
    unsafe fn query(&self, desc: Id, plain: i32, want_compact: bool, want_key: bool) -> Match {
        unsafe {
            let [mut k2, mut k3] = [0; 2];
            let archive = (self.find)(desc, &mut k2, &mut k3);
            if k2 == 0 && want_key {
                k2 = (self.key)(desc);
            }
            let mut result = Match {
                keys: [k2, k3],
                hit: false,
                compact: false,
            };
            if !archive.is_null() && self.compatible(archive, desc) {
                (self.mark)(archive);
                result.hit = true;
                result.compact = want_compact && self.compacts(archive);
                return result;
            }
            let compute = compute(desc);
            let run = count(*self.run) > 0;
            let bundles = compute && count(*self.bundled) > 0;
            if !run && !bundles && (compute || plain != 0 || count(*self.pairs) == 0) {
                return result;
            }
            let _pool = Pool::new();
            if bundles && !(self.bundle_compute)(desc).is_null() {
                result.hit = true;
            } else if !compute || run {
                let mut from_run = 0;
                result.hit =
                    !(self.lookup)(desc, if compute { 1 } else { plain }, &mut from_run).is_null();
                result.compact = result.hit && want_compact && from_run != 0 && *self.compact != 0;
            }
            result
        }
    }
}
unsafe fn compute(desc: Id) -> bool {
    unsafe { send!(desc, c"isKindOfClass:", Id => class(c"MTL4ComputePipelineDescriptor"); bool) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_verify(
    archives: &Archives,
    data: Id,
    n_keys: u32,
    lines: u32,
) -> i32 {
    unsafe {
        let keys = bytes(data);
        i32::from(
            keys.len() == n_keys as usize * PAIR_SIZE
                && (n_keys != 0 || lines == 0)
                && archives.verify(keys),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_index(
    archives: &Archives,
    desc: Id,
    plain: i32,
    compact: *mut i32,
    k2: *mut u64,
    k3: *mut u64,
    sparse: i32,
    fallback_used: *mut Id,
) -> i32 {
    unsafe {
        let mut hit = archives.query(
            desc,
            plain,
            !compact.is_null(),
            sparse != 0 || !k2.is_null(),
        );
        let mut used = null_mut();
        if !hit.hit && sparse != 0 {
            let fallback = (archives.fallback)(desc);
            if !fallback.is_null() {
                let alternative = archives.query(fallback, plain, !compact.is_null(), true);
                if alternative.hit {
                    hit = alternative;
                    used = fallback;
                }
            }
        }
        output(fallback_used, used);
        output(compact, i32::from(hit.compact));
        output(k2, hit.keys[0]);
        output(k3, hit.keys[1]);
        i32::from(hit.hit)
    }
}

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn pthread_cond_broadcast(cv: Id) -> i32;
    fn pthread_cond_timedwait(cv: Id, mutex: Id, deadline: *const Timespec) -> i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
}

unsafe fn text(object: Id) -> *const c_char {
    unsafe { send!(object, c"UTF8String"; *const c_char) }
}
unsafe fn error_text(error: Id) -> *const c_char {
    unsafe { text(send!(error, c"localizedDescription"; Id)) }
}

const RENDER: i32 = 1;
const COMPUTE: i32 = 2;
const MESH: i32 = 3;

#[repr(C)]
struct Job {
    descriptor: Id,
    context: Id,
    ids: [u64; 3],
    count: i32,
    kind: i32,
    vertex: i32,
    compact: i32,
    done: i32,
}
type Clock = unsafe extern "C" fn() -> u64;
#[repr(C)]
struct Warm<'a> {
    later: *mut Id,
    mutex: Id,
    changed: Id,
    busy_count: *const i32,
    capacity: i32,
    unpack: unsafe extern "C" fn(Id) -> *mut Job,
    ids: unsafe extern "C" fn(Id, *mut u64) -> i32,
    busy: unsafe extern "C" fn(*const u64, i32) -> i32,
    wait_ms: unsafe extern "C" fn() -> i32,
    render: unsafe extern "C" fn(Id, *mut Id, i32, *mut i32, i32, *mut i32, *mut Id) -> Id,
    compute: unsafe extern "C" fn(Id, *mut Id, *mut i32, i32, *mut i32, *mut Id) -> Id,
    now: Clock,
    done: &'a AtomicI64,
    stop: &'a AtomicI32,
    teardown: &'a AtomicI32,
    defer: &'a AtomicI32,
    compile_only: &'a AtomicI32,
    capped: &'a AtomicI32,
    budget_stop: &'a AtomicI32,
    failed: &'a AtomicI32,
    compacted: &'a AtomicI32,
    compact_bases: &'a AtomicI32,
    compact_bad: &'a AtomicI32,
    uncaptured: &'a AtomicU32,
    compact_ns: &'a AtomicU64,
    compiled: &'a AtomicU64,
    hits: &'a AtomicU64,
    shaders: &'a AtomicU64,
    rps: &'a AtomicU64,
    cps: &'a AtomicU64,
    mps: &'a AtomicU64,
    skip_fz: &'a AtomicU64,
    skip_stale: &'a AtomicU64,
    built: &'a AtomicU64,
    archived: &'a AtomicU64,
    reused: &'a AtomicU64,
    spec: &'a AtomicU64,
    legacy: &'a AtomicU64,
    base_ns: &'a AtomicU64,
    comp_ns: &'a AtomicU64,
    cps_built: &'a AtomicU64,
    cps_arch: &'a AtomicU64,
    cps_run: &'a AtomicU64,
    cps_build_ns: &'a AtomicU64,
    cps_look_ns: &'a AtomicU64,
    mtk_built: &'a AtomicU64,
    mtk_dev: &'a AtomicU64,
    mtk_arch: &'a AtomicU64,
    compact_enabled: *const i32,
    spec_owner: &'a AtomicI32,
}

struct Guard(Id);
impl Guard {
    unsafe fn lock(mutex: Id) -> Self {
        unsafe {
            pthread_mutex_lock(mutex);
        }
        Self(mutex)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}

impl Warm<'_> {
    fn counted(&self, kind: i32) {
        match kind {
            RENDER => self.rps,
            COMPUTE => self.cps,
            _ => self.mps,
        }
        .fetch_add(1, SeqCst);
    }
    fn line_done(&self) {
        self.done.fetch_add(1, SeqCst);
    }
    unsafe fn reset(&self) {
        unsafe {
            let _guard = Guard::lock(self.mutex);
            send!(*self.later, c"removeAllObjects"; ());
        }
    }
    unsafe fn defer(&self, job: &Job) {
        unsafe {
            let later = Owned(send!(class(c"WarmLater"), c"new"; Id));
            let fields = &mut *(self.unpack)(later.0);
            objc_storeStrong(&mut fields.descriptor, job.descriptor);
            objc_storeStrong(&mut fields.context, job.context);
            fields.kind = job.kind;
            fields.vertex = job.vertex;
            fields.compact = job.compact;
            fields.done = job.done;
            fields.count = (self.ids)(job.descriptor, fields.ids.as_mut_ptr());
            let _guard = Guard::lock(self.mutex);
            if (*self.later).is_null() {
                objc_storeStrong(self.later, array());
            }
            add(*self.later, later.0);
            pthread_cond_broadcast(self.changed);
        }
    }
    // The function table and queue use the same mutex. Release it before
    // retrying a compile. A new claimant can win that race and cause requeue.
    unsafe fn take(&self, wait: bool) -> Option<Owned> {
        unsafe {
            let _guard = Guard::lock(self.mutex);
            loop {
                let queue = *self.later;
                let n = count(queue);
                for i in 0..n {
                    let item = at(queue, i);
                    let fields = &*(self.unpack)(item);
                    if (self.busy)(fields.ids.as_ptr(), fields.count) != 0
                        || *self.busy_count + fields.count > self.capacity
                    {
                        continue;
                    }
                    let result = Owned(objc_retain(item));
                    if i + 1 < n {
                        send!(queue, c"replaceObjectAtIndex:withObject:", usize => i, Id => at(queue, n - 1); ());
                    }
                    send!(queue, c"removeLastObject"; ());
                    if n == 1 {
                        pthread_cond_broadcast(self.changed);
                    }
                    return Some(result);
                }
                if !wait || n == 0 || self.stop.load(SeqCst) != 0 {
                    return None;
                }
                // The condition variable uses CLOCK_REALTIME on Darwin.
                let now = clock_gettime_nsec_np(0);
                let until = Timespec {
                    seconds: (now / 1_000_000_000) as i64 + 1,
                    nanos: (now % 1_000_000_000) as i64,
                };
                pthread_cond_timedwait(self.changed, self.mutex, &until);
            }
        }
    }

    fn record_capture(&self, job: &Job, elapsed: u64, success: bool, captured: bool) {
        if job.compact != 0 {
            if job.kind == RENDER {
                self.compact_ns.fetch_add(elapsed, SeqCst);
            }
            if captured {
                self.compacted.fetch_add(1, SeqCst);
                if job.kind == RENDER {
                    self.compact_bases.fetch_add(1, SeqCst);
                }
            } else {
                self.compact_bad.store(1, SeqCst);
            }
        }
        if job.done != 0 {
            self.line_done();
        }
        if !success {
            self.failed.fetch_add(1, SeqCst);
            return;
        }
        if captured {
            match job.kind {
                RENDER => {
                    self.built.fetch_add(1, SeqCst);
                    self.comp_ns.fetch_add(elapsed, SeqCst);
                    self.base_ns.fetch_add(elapsed, SeqCst);
                }
                COMPUTE => {
                    self.cps_built.fetch_add(1, SeqCst);
                    self.cps_build_ns.fetch_add(elapsed, SeqCst);
                }
                _ => {
                    self.mtk_built.fetch_add(1, SeqCst);
                }
            }
            self.compiled.fetch_add(1, SeqCst);
        } else {
            // Plain fallback was discarded. Never cache it as a capture.
            self.uncaptured.fetch_add(1, Relaxed);
            if job.kind == MESH {
                self.mtk_dev.fetch_add(1, SeqCst);
            }
        }
        self.counted(job.kind);
    }
    unsafe fn capture(&self, job: &Job, allow_defer: bool) {
        unsafe {
            let start = (self.now)();
            let (mut error, mut captured, mut busy) = (null_mut(), 0, 0);
            let (wait, busy_out) = if allow_defer {
                (0, ptr::from_mut(&mut busy))
            } else {
                ((self.wait_ms)(), null_mut())
            };
            let pipeline = if job.kind == COMPUTE {
                (self.compute)(
                    job.descriptor,
                    &mut error,
                    &mut captured,
                    wait,
                    busy_out,
                    null_mut(),
                )
            } else {
                (self.render)(
                    job.descriptor,
                    &mut error,
                    job.vertex,
                    &mut captured,
                    wait,
                    busy_out,
                    null_mut(),
                )
            };
            if busy != 0 {
                return self.defer(job);
            }
            let elapsed = (self.now)().wrapping_sub(start);
            self.record_capture(job, elapsed, !pipeline.is_null(), captured != 0);
            if pipeline.is_null() {
                log_failure(job.kind, job.context, error);
            }
        }
    }
}
unsafe fn log_failure(kind: i32, context: Id, error: Id) {
    unsafe {
        match kind {
            RENDER => dm_log(
                c"[dm] [nvn-mtl] [RED] background render pipeline creation failed: %s".as_ptr(),
                error_text(error),
            ),
            COMPUTE => dm_log(
                c"[dm] [nvn-mtl] [RED] background compute pipeline creation failed: %s".as_ptr(),
                error_text(error),
            ),
            _ => dm_log(
                c"[dm] [nvn-mtl] [RED] task / mesh pipeline prewarm failed: %s: %s".as_ptr(),
                if context.is_null() {
                    c"-".as_ptr()
                } else {
                    text(context)
                },
                if error.is_null() {
                    c"invalid depth/stencil formats".as_ptr()
                } else {
                    error_text(error)
                },
            ),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_defer_run(warm: &Warm, wait: i32) -> i32 {
    unsafe {
        let Some(item) = warm.take(wait != 0) else {
            return 0;
        };
        let _pool = Pool::new();
        warm.capture(&*(warm.unpack)(item.0), true);
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_capture(
    warm: &Warm,
    kind: i32,
    descriptor: Id,
    vertex: i32,
    compact: i32,
    context: Id,
    defer: i32,
    done: i32,
) {
    let job = Job {
        descriptor,
        context,
        ids: [0; 3],
        count: 0,
        kind,
        vertex,
        compact,
        done,
    };
    unsafe { warm.capture(&job, defer != 0) };
}

type ProgressFn = unsafe extern "C" fn(*const c_char, i64, i64);
type Ready = unsafe extern "C" fn() -> i32;
type Deferred = unsafe extern "C" fn(i32) -> i32;
type Run = unsafe extern "C" fn(Id, usize);
unsafe extern "C" {
    fn dispatch_group_create() -> Id;
    fn dispatch_group_wait(group: Id, deadline: u64) -> isize;
    fn dispatch_group_async_f(group: Id, queue: Id, context: Id, worker: unsafe extern "C" fn(Id));
    fn dispatch_release(group: Id);
    fn dispatch_get_global_queue(qos: isize, flags: usize) -> Id;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn feo_warm_done(done: i64, initial: i64, total: i64) -> i64;
    fn feo_warm_show(elapsed: u64, done: i64, total: i64) -> i32;
    fn feo_warm_worker(
        tasks: Id,
        count: i64,
        offline: i32,
        next: &AtomicI64,
        teardown: &AtomicI32,
        stop: &AtomicI32,
        exceeded: Ready,
        deferred: Deferred,
        run: Run,
    );
    fn sysctlbyname(name: *const c_char, buf: Id, len: *mut usize, new: Id, size: usize) -> i32;
    fn getenv(key: *const c_char) -> *mut c_char;
    fn atoi(s: *const c_char) -> i32;
    fn snprintf(buf: *mut c_char, cap: usize, format: *const c_char, ...) -> i32;
}
#[unsafe(no_mangle)]
unsafe extern "C" fn prepare_workers() -> i32 {
    unsafe {
        let e = getenv(c"DM_PSO_PREPARE_THREADS".as_ptr());
        let mut n = if e.is_null() { 0 } else { atoi(e) };
        if n > 0 {
            return n;
        }
        let mut len = size_of::<i32>();
        if sysctlbyname(
            c"hw.activecpu".as_ptr(),
            ptr::from_mut(&mut n).cast(),
            &mut len,
            null_mut(),
            0,
        ) != 0
        {
            return 2;
        }
        n.max(2)
    }
}

#[repr(C)]
struct Progress {
    initial: i64,
    total: i64,
    start: u64,
    built: u64,
    archived: u64,
    reused: u64,
    spec: u64,
    shaders: u64,
    rps: u64,
    cps: u64,
    hits: u64,
    compiled: u64,
    workers: i32,
    shown: i32,
}
impl Progress {
    fn done(&self, warm: &Warm) -> i64 {
        unsafe { feo_warm_done(warm.done.load(SeqCst), self.initial, self.total) }
    }
    fn elapsed(&self, warm: &Warm) -> u64 {
        unsafe { (warm.now)().wrapping_sub(self.start) }
    }
    fn bases(&self, warm: &Warm) -> (u64, u64) {
        let built = warm.built.load(SeqCst).wrapping_sub(self.built);
        let archived = warm
            .archived
            .load(SeqCst)
            .wrapping_sub(self.archived)
            .wrapping_add(warm.hits.load(SeqCst));
        (built, archived)
    }
    unsafe fn tick(&mut self, warm: &Warm, progress: ProgressFn, offline: bool) {
        unsafe {
            let elapsed = self.elapsed(warm);
            if offline {
                let (built, archived) = self.bases(warm);
                dm_log(c"[dm] [nvn-mtl] pipeline prebuild: %ld of %ld prewarm lines, %llu bases compiled, %llu already archived, %d failed, %.0f s".as_ptr(),
                    warm.done.load(SeqCst), self.total, built, archived, warm.failed.load(SeqCst), elapsed as f64 / 1e9);
                return;
            }
            let done = self.done(warm);
            if self.shown == 0 && feo_warm_show(elapsed, done, self.total) != 0 {
                self.shown = 1;
                dm_log(c"[dm] [nvn-mtl] pipeline prepare: %ld of %ld lines done after %.1f s, the progress screen shows".as_ptr(),
                    done, self.total, elapsed as f64 / 1e9);
            }
            if self.shown != 0 {
                progress(c"Preparing shaders".as_ptr(), done, self.total);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_prog_begin(
    warm: &Warm,
    out: *mut Progress,
    total: i64,
    workers: i32,
) {
    unsafe {
        out.write(Progress {
            initial: warm.done.load(SeqCst),
            total,
            start: (warm.now)(),
            built: warm.built.load(SeqCst),
            archived: warm.archived.load(SeqCst),
            reused: warm.reused.load(SeqCst),
            spec: warm.spec.load(SeqCst),
            shaders: warm.shaders.load(SeqCst),
            rps: warm.rps.load(SeqCst),
            cps: warm.cps.load(SeqCst),
            hits: warm.hits.load(SeqCst),
            compiled: warm.compiled.load(SeqCst),
            workers: if workers == -1 {
                prepare_workers()
            } else {
                workers
            },
            shown: 0,
        });
    }
}
struct Work<'a> {
    warm: &'a Warm<'a>,
    tasks: Id,
    count: i64,
    next: AtomicI64,
    offline: i32,
    exceeded: Ready,
    deferred: Deferred,
    run: Run,
}

unsafe extern "C" fn worker(context: Id) {
    unsafe {
        let work = &*context.cast::<Work>();
        feo_warm_worker(
            work.tasks,
            work.count,
            work.offline,
            &work.next,
            work.warm.teardown,
            work.warm.stop,
            work.exceeded,
            work.deferred,
            work.run,
        );
    }
}

// One shared atomic ticket per launch. The immutable array and context
// outlive the workers because the group is always joined before returning.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_launch(
    warm: &Warm,
    tasks: Id,
    prog: &mut Progress,
    offline: i32,
    exceeded: Ready,
    deferred: Deferred,
    run: Run,
    show: ProgressFn,
    qos: isize,
) {
    unsafe {
        warm.reset();
        warm.defer.store(1, SeqCst);
        let work = Work {
            warm,
            tasks,
            count: count(tasks) as i64,
            next: AtomicI64::new(0),
            offline,
            exceeded,
            deferred,
            run,
        };
        let group = dispatch_group_create();
        let queue = dispatch_get_global_queue(qos, 0);
        for _ in 0..prog.workers {
            dispatch_group_async_f(group, queue, ptr::from_ref(&work).cast_mut().cast(), worker);
        }
        let period = if offline != 0 {
            10_000_000_000
        } else {
            50_000_000
        };
        while dispatch_group_wait(group, dispatch_time(0, period)) != 0 {
            prog.tick(warm, show, offline != 0);
        }
        dispatch_release(group);
        warm.defer.store(0, SeqCst);
        warm.reset();
        if prog.shown != 0 {
            let done = prog.done(warm);
            if done < prog.total {
                show(c"Preparing shaders".as_ptr(), done, prog.total);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_prog_end(
    warm: &Warm,
    prog: &Progress,
    cached: i64,
    progress: ProgressFn,
    offline: i32,
) {
    unsafe {
        if offline != 0 {
            let (built, archived) = prog.bases(warm);
            dm_log(c"[dm] [nvn-mtl] pipeline prebuild: the prewarm lists' %ld lines in %.1f s: %llu render pipelines (bases %llu compiled, %llu already archived), %llu compute, %llu mesh, %d failed".as_ptr(),
                prog.total, prog.elapsed(warm) as f64 / 1e9, warm.rps.load(SeqCst), built, archived,
                warm.cps.load(SeqCst), warm.mps.load(SeqCst), warm.failed.load(SeqCst));
            return;
        }
        let visible = prog.shown != 0;
        if visible {
            progress(ptr::null(), prog.total, prog.total);
        }
        let mut again = [0; 64];
        if *warm.compact_enabled != 0 {
            snprintf(
                again.as_mut_ptr(),
                again.len(),
                c" (%d of them captured again for the compaction)".as_ptr(),
                warm.compact_bases.load(SeqCst),
            );
        }
        let done = prog.done(warm);
        let mut stopped = [0; 64];
        if warm.budget_stop.load(SeqCst) != 0 {
            snprintf(
                stopped.as_mut_ptr(),
                stopped.len(),
                c" (stopped early at %ld of %ld lines)".as_ptr(),
                done,
                prog.total,
            );
        }
        let delta = |a: &AtomicU64, old| a.load(SeqCst).wrapping_sub(old);
        let total = |a: &AtomicU64, old| delta(a, if cached != 0 { 0 } else { old });
        let mut info = [0; 144];
        if warm.compile_only.load(SeqCst) != 0 {
            let hits = total(warm.hits, prog.hits);
            let compiled = total(warm.compiled, prog.compiled);
            if cached != 0 {
                snprintf(info.as_mut_ptr(), info.len(), c"; archive compile-only: %llu indexed, %llu compiled (%ld lines from cached keys)".as_ptr(), hits, compiled, cached);
            } else {
                snprintf(
                    info.as_mut_ptr(),
                    info.len(),
                    c"; archive compile-only: %llu indexed, %llu compiled".as_ptr(),
                    hits,
                    compiled,
                );
            }
        }
        dm_log(c"[dm] [nvn-mtl] pipeline prepare: %ld lines (%llu shaders, %llu render pipelines, %llu compute pipelines) in %.2f s on %d workers before the first frame, progress screen %s%s; bases %llu compiled, %llu from the archive%s, %llu reused; %llu specializations%s".as_ptr(),
            cached.wrapping_add(done), total(warm.shaders, prog.shaders), total(warm.rps, prog.rps), total(warm.cps, prog.cps),
            prog.elapsed(warm) as f64 / 1e9, prog.workers, if visible { c"shown".as_ptr() } else { c"not shown".as_ptr() }, stopped.as_ptr(),
            delta(warm.built, prog.built), delta(warm.archived, prog.archived), again.as_ptr(), delta(warm.reused, prog.reused), delta(warm.spec, prog.spec), info.as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_finish_log(
    warm: &Warm,
    start: u64,
    compile_only: i32,
    compiler: i32,
    archives: i32,
) {
    unsafe {
        let load = |a: &AtomicU64| a.load(SeqCst);
        let ms = |a: &AtomicU64| load(a) as f64 / 1e6;
        let mut suffix = [0; 128];
        if compile_only != 0 {
            snprintf(
                suffix.as_mut_ptr(),
                suffix.len(),
                c"; archive compile-only: %llu indexed, %llu compiled".as_ptr(),
                load(warm.hits),
                load(warm.compiled),
            );
        }
        dm_log(c"[dm] [nvn-mtl] pipeline prewarm done: shaders %llu / render pipelines %llu (specialized fragment skipped %llu) / compute pipelines %llu, background time %.1f ms; shader keys not in the shader map (another game version) %llu%s".as_ptr(),
            load(warm.shaders), load(warm.rps), load(warm.skip_fz), load(warm.cps), (warm.now)().wrapping_sub(start) as f64 / 1e6, load(warm.skip_stale), suffix.as_ptr());
        if load(warm.mps) != 0 {
            dm_log(c"[dm] [nvn-mtl] pipeline prewarm: %llu native task / mesh pipelines; so far %llu taken from the pipeline archive, %llu built and captured for it, %llu built without it".as_ptr(),
                load(warm.mps), load(warm.mtk_arch), load(warm.mtk_built), load(warm.mtk_dev));
        }
        let mut again = [0; 96];
        if *warm.compact_enabled != 0 {
            snprintf(
                again.as_mut_ptr(),
                again.len(),
                c" (%d of them captured again for the compaction, %.1f ms)".as_ptr(),
                warm.compact_bases.load(SeqCst),
                ms(warm.compact_ns),
            );
        }
        if compiler != 0 {
            let owners = [
                c"not asked for yet",
                c"returned retained",
                c"returned autoreleased",
            ];
            let owner = warm.spec_owner.load(SeqCst) as usize % owners.len();
            dm_log(c"[dm] [nvn-mtl] pipeline bases so far: %llu compiled, %llu from the archive%s, %llu reused (%.1f ms for the bases); %llu specializations (their descriptors %s), %llu pipelines without a base (MTLDevice)".as_ptr(),
                load(warm.built), load(warm.archived), again.as_ptr(), load(warm.reused), ms(warm.base_ns), load(warm.spec), owners[owner].as_ptr(), load(warm.legacy));
        }
        if archives != 0 {
            dm_log(c"[dm] [nvn-mtl] compute pipelines so far: %llu from the archive bundled with the app, %llu from this device's archive, %llu built (%.1f ms looking up, %.1f ms building)".as_ptr(),
                load(warm.cps_arch), load(warm.cps_run), load(warm.cps_built), ms(warm.cps_look_ns), ms(warm.cps_build_ns));
        }
    }
}

unsafe fn equal(a: Id, b: Id) -> bool {
    unsafe { send!(a, c"isEqualToString:", Id => b; bool) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn warm_filter_paths(paths: Id, user: Id, skip: i32, skipped: *mut i32) -> Id {
    unsafe {
        output(skipped, 0);
        if skip == 0 || count(paths) == 0 {
            return paths;
        }
        let kept = array();
        for i in 0..count(paths) {
            let path = at(paths, i);
            if !user.is_null() && equal(path, user) {
                add(kept, path);
            }
        }
        if count(kept) == count(paths) {
            return paths;
        }
        output(skipped, 1);
        kept
    }
}

type Path = unsafe extern "C" fn() -> Id;
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_paths(
    explicit: *const c_char,
    tool: i32,
    seed: Path,
    downloaded: Path,
    user: Path,
) -> Id {
    unsafe {
        if !explicit.is_null() {
            let e = CStr::from_ptr(explicit);
            if e == c"off" {
                return null_mut();
            }
            if !e.is_empty() {
                return send!(class(c"NSArray"), c"arrayWithObject:", Id => string(e); Id);
            }
        }
        let seed = seed();
        let downloaded = downloaded();
        let manager = send!(class(c"NSFileManager"), c"defaultManager"; Id);
        let exists =
            |path: Id| !path.is_null() && send!(manager, c"fileExistsAtPath:", Id => path; bool);
        let has_seed = exists(seed);
        let has_download = (seed.is_null() || !equal(downloaded, seed)) && exists(downloaded);
        let user = user();
        let has_user = exists(user);
        let all = array();
        // On a live start prioritize the user's active areas before the
        // memory guard or line cap can terminate the scan.
        if tool == 0 && has_user {
            add(all, user);
        }
        if has_seed {
            add(all, seed);
        }
        if has_download {
            add(all, downloaded);
        }
        if !has_seed && !has_download {
            dm_log(
                c"[dm] [nvn-mtl] pipeline prewarm: no bundled seed list: %s".as_ptr(),
                if seed.is_null() {
                    c"(no shader map)".as_ptr()
                } else {
                    text(seed)
                },
            );
        }
        if tool != 0 && has_user {
            add(all, user);
        }
        if !has_user {
            if user.is_null() {
                dm_log(c"[dm] [nvn-mtl] pipeline prewarm: this device's user list has no path (neither DM_PSO_USER nor DM_SAVE is set)".as_ptr());
            } else {
                dm_log(c"[dm] [nvn-mtl] pipeline prewarm: this device's user list does not exist yet: %s".as_ptr(), text(user));
            }
        }
        if count(all) == 0 { null_mut() } else { all }
    }
}

// Normalized pso_skey ABI. Only fields read or changed by warm_task are
// named. The packed blend, stream and attribute state passes through intact.
#[repr(C)]
#[derive(Clone, Copy)]
struct Key {
    vertex: Id,
    fragment: Id,
    colors: [u32; 8],
    layout: [u8; 280],
    logical: [u8; 8],
    function: Id,
    high: [u8; 73],
    checked: u8,
    flags: [u8; 6],
}
#[repr(C)]
struct Row {
    names: [u8; 48],
    vertex_stage: u8,
    fragment_stage: u8,
    merged: u8,
    specialized: u8,
    kind: u8,
    mask: u8,
    effects: [i8; 32],
    padding: [u8; 2],
    key: Key,
}
const _: () = {
    assert!(size_of::<Row>() == 512 && std::mem::offset_of!(Row, key) == 88);
    assert!(size_of::<Key>() == 424 && std::mem::offset_of!(Key, checked) == 417);
};
#[repr(C)]
struct Shader {
    function: Id,
    key: *const c_char,
    stage: i32,
    mesh: i32,
    no_task: i32,
    reads_prim_id: i32,
}
#[repr(C)]
struct Task {
    owner: Id,
    key: Id,
    vertex: Id,
    fragment: Id,
    task: Id,
    rows: Id,
    face_label: Id,
    whole_label: Id,
    kind: i32,
    zero: i32,
    generation: u32,
    compile: i32,
    defer: i32,
    tool: i32,
    compiler: i32,
}
type Test = unsafe extern "C" fn(Id) -> i32;
type Load = unsafe extern "C" fn(Id, i32, i32, u32) -> Id;
type Build = unsafe extern "C" fn(Id, u64, *mut Id, i32, *mut i32) -> Id;
type Publish = unsafe extern "C" fn(Id, Id, Id, Id, Id, Id, *const Key, Id, i32, i32, i32);
#[repr(C)]
struct TaskOps<'a> {
    warm: &'a Warm<'a>,
    archives: &'a Archives<'a>,
    rec: &'a Recording<'a>,
    claim: unsafe extern "C" fn(u64) -> i32,
    exceeded: Ready,
    load: Load,
    shader: unsafe extern "C" fn(Id) -> Shader,
    publish: Publish,
    cache_key: unsafe extern "C" fn(Id, i32, i32) -> Id,
    offsets: unsafe extern "C" fn(Id, i32, *mut i32) -> i32,
    skip_mark: Ready,
    function: unsafe extern "C" fn(Id, u64) -> Id,
    host_constants: Test,
    build_compute: unsafe extern "C" fn(Id, i32, *mut Id, *mut i32) -> Id,
    checked: unsafe extern "C" fn(Id, Id, Id) -> i32,
    dual: unsafe extern "C" fn(&Key, Id) -> i32,
    drop_mrt: unsafe extern "C" fn(&mut Key),
    describe: unsafe extern "C" fn(&Key, Id, Id, Id, i32) -> Id,
    valid: unsafe extern "C" fn(Id, *mut i32, *mut u32) -> i32,
    offset: unsafe extern "C" fn(&Key, Id, i32) -> u64,
    nop: unsafe extern "C" fn() -> Id,
    describe_mesh: unsafe extern "C" fn(Id, Id, Id, Id, u64) -> Id,
    build_mesh: unsafe extern "C" fn(&Key, Id, Id, Id, *mut Id, *mut i32) -> Id,
    specialize: unsafe extern "C" fn(&Row, Id) -> Id,
    pull: unsafe extern "C" fn(Id, &Key) -> i32,
    describe_pull: unsafe extern "C" fn(&Key, Id, Id) -> Id,
    has_src1_mrt: Test,
    whole: Test,
    describe4: unsafe extern "C" fn(Id, i32, u64) -> Id,
    build: Build,
}

unsafe fn append_string(a: Id, b: Id) -> Id {
    unsafe { send!(a, c"stringByAppendingString:", Id => b; Id) }
}
unsafe fn mesh_context(ts: &Shader, vs: &Shader, fs: &Shader) -> Id {
    unsafe {
        let name = |shader: &Shader| {
            if shader.key.is_null() {
                c"-"
            } else {
                CStr::from_ptr(shader.key)
            }
        };
        let context = std::ffi::CString::new(format!(
            "task {} mesh {} fragment {}",
            name(ts).to_string_lossy(),
            name(vs).to_string_lossy(),
            name(fs).to_string_lossy()
        ))
        .unwrap();
        string(&context)
    }
}

struct Pair {
    vertex: Id,
    fragment: Id,
    cache_key: Id,
    has_fragment: bool,
    vs: Shader,
    fs: Shader,
}
struct Request {
    descriptor: Id,
    plain: i32,
    vertex: i32,
    done: bool,
}

impl TaskOps<'_> {
    // Shared indexed/sparse path for all three kinds. Returning true means
    // the capture owns the line ticket, including if it had to defer.
    unsafe fn compile(&self, task: &Task, req: Request, context: impl FnOnce() -> Id) -> bool {
        unsafe {
            let (mut k2, mut k3, mut compact, mut used) = (0, 0, 0, null_mut());
            let hit = feo_warm_index(
                self.archives,
                req.descriptor,
                req.plain,
                &mut compact,
                &mut k2,
                &mut k3,
                1,
                &mut used,
            );
            feo_warm_rec_key(self.rec, k2, k3);
            if hit != 0 && compact == 0 {
                self.warm.hits.fetch_add(1, SeqCst);
            } else if (self.claim)(if k2 == 0 { k3 } else { k2 }) != 0 {
                let descriptor = if used.is_null() { req.descriptor } else { used };
                feo_warm_capture(
                    self.warm,
                    task.kind,
                    descriptor,
                    req.vertex,
                    compact,
                    context(),
                    task.defer,
                    i32::from(req.done),
                );
                return req.done;
            }
            self.warm.counted(task.kind);
            false
        }
    }

    unsafe fn compute(&self, task: &Task) {
        unsafe {
            let shader = (self.load)(task.key, 5, task.zero, task.generation);
            let mut offsets = [0; 2];
            let marked = task.tool != 0 || (self.skip_mark)() != 0;
            let n = (self.offsets)(shader, i32::from(marked), offsets.as_mut_ptr()) as usize;
            let function = (self.shader)(shader).function;
            let mut recorded = false;
            let mut counted = false;
            for (i, &off) in offsets[..n].iter().enumerate() {
                if shader.is_null() {
                    break;
                }
                if task.compile != 0 {
                    let fd = (self.function)(function, off as u64);
                    if !fd.is_null()
                        && (send!(fd, c"isKindOfClass:", Id => class(c"MTL4LibraryFunctionDescriptor"); bool)
                            || (self.host_constants)(fd) != 0)
                    {
                        let d = Owned(send!(class(c"MTL4ComputePipelineDescriptor"), c"new"; Id));
                        send!(d.0, c"setComputeFunctionDescriptor:", Id => fd; ());
                        counted |= self.compile(
                            task,
                            Request {
                                descriptor: d.0,
                                plain: 1,
                                vertex: 0,
                                done: i + 1 == n,
                            },
                            null_mut,
                        );
                    } else if !recorded {
                        recorded = true;
                        let line =
                            append_string(append_string(string(c"C\t"), task.key), string(c"\n"));
                        feo_warm_rec_text(self.rec, line, COMPUTE);
                    }
                } else {
                    let (mut error, mut archived) = (null_mut(), 0);
                    let pipeline = (self.build_compute)(function, off, &mut error, &mut archived);
                    if pipeline.is_null() {
                        log_failure(COMPUTE, null_mut(), error);
                    } else {
                        if task.tool == 0 {
                            (self.publish)(
                                task.owner,
                                shader,
                                null_mut(),
                                null_mut(),
                                null_mut(),
                                null_mut(),
                                ptr::null(),
                                pipeline,
                                archived,
                                0,
                                off,
                            );
                        }
                        self.warm.counted(COMPUTE);
                    }
                }
            }
            if !counted {
                self.warm.line_done();
            }
        }
    }

    unsafe fn mesh(&self, task: &Task, pair: &Pair, mut key: Key) -> bool {
        unsafe {
            let ts = if task.task.is_null() {
                null_mut()
            } else {
                (self.load)(task.task, 3, task.zero, task.generation)
            };
            let shader = (self.shader)(ts);
            let (vs, fs) = (&pair.vs, &pair.fs);
            if vs.stage != 4
                || vs.mesh != 2
                || vs.function.is_null()
                || (pair.has_fragment && (fs.stage != 1 || fs.function.is_null()))
            {
                return false;
            }
            if task.task.is_null() {
                if vs.no_task == 0 {
                    return false;
                }
            } else if shader.stage != 3
                || shader.mesh != 1
                || shader.function.is_null()
                || vs.no_task != 0
            {
                return false;
            }
            if (self.checked)(ts, pair.vertex, pair.fragment) != 0 {
                key.checked = 255;
            }
            if (self.dual)(&key, pair.fragment) != 0 {
                (self.drop_mrt)(&mut key);
            }
            let context = || mesh_context(&shader, vs, fs);
            if task.compile != 0 {
                let d = (self.describe)(&key, null_mut(), pair.fragment, null_mut(), 0);
                if (self.valid)(d, null_mut(), null_mut()) == 0 {
                    return false;
                }
                let mut ff = send!(d, c"fragmentFunction"; Id);
                if ff.is_null() {
                    ff = (self.nop)();
                }
                let descriptor = (self.describe_mesh)(
                    d,
                    ts,
                    pair.vertex,
                    ff,
                    (self.offset)(&key, pair.fragment, 0),
                );
                if descriptor.is_null() {
                    self.rec.invalid.fetch_add(1, Relaxed);
                    return false;
                }
                return self.compile(
                    task,
                    Request {
                        descriptor,
                        plain: 0,
                        vertex: 0,
                        done: true,
                    },
                    context,
                );
            }
            let (mut error, mut archived) = (null_mut(), 0);
            let pipeline = (self.build_mesh)(
                &key,
                ts,
                pair.vertex,
                pair.fragment,
                &mut error,
                &mut archived,
            );
            if pipeline.is_null() {
                self.warm.failed.fetch_add(1, SeqCst);
                log_failure(MESH, context(), error);
            } else {
                if task.tool == 0 {
                    (self.publish)(
                        task.owner,
                        pair.vertex,
                        pair.fragment,
                        ts,
                        pair.cache_key,
                        null_mut(),
                        &key,
                        pipeline,
                        archived,
                        0,
                        0,
                    );
                }
                self.warm.counted(MESH);
            }
            false
        }
    }

    unsafe fn render(&self, task: &Task, pair: &Pair, row: &Row) {
        unsafe {
            let warm = self.warm;
            let (vs, fs) = (pair.vertex, pair.fragment);
            if vs.is_null() || (pair.has_fragment && fs.is_null()) {
                return warm.line_done();
            }
            let function = if row.specialized != 0 {
                let f = (self.specialize)(row, fs);
                if f.is_null() {
                    warm.skip_fz.fetch_add(1, SeqCst);
                    return warm.line_done();
                }
                f
            } else {
                null_mut()
            };
            let mut key = row.key;
            key.vertex = vs;
            key.fragment = fs;
            key.function = function;
            if (self.checked)(null_mut(), vs, fs) != 0 {
                key.checked = 255;
            }
            let simple = row.merged == 0 && row.specialized == 0;
            if simple
                && (task.compiler == 0 || pair.fs.reads_prim_id != 0)
                && (self.dual)(&key, fs) != 0
            {
                (self.drop_mrt)(&mut key);
            }
            let merged = i32::from(row.merged);
            let mut desc = if simple && (self.pull)(vs, &key) != 0 {
                (self.describe_pull)(&key, vs, fs)
            } else {
                null_mut()
            };
            let pulled = !desc.is_null();
            if !pulled {
                desc = (self.describe)(&key, vs, fs, function, merged);
            }
            let offset = (self.offset)(&key, fs, merged);
            if task.compile != 0 {
                if (self.valid)(desc, null_mut(), null_mut()) == 0 {
                    return warm.line_done();
                }
                let raster = send!(desc, c"isRasterizationEnabled"; bool);
                let label = if raster {
                    send!(desc, c"label"; Id)
                } else {
                    null_mut()
                };
                let skip = equal(label, task.face_label)
                    || (equal(label, task.whole_label) && (self.has_src1_mrt)(desc) != 0);
                let whole = (self.whole)(desc);
                let base = if skip {
                    null_mut()
                } else {
                    (self.describe4)(desc, i32::from(raster && whole == 0), offset)
                };
                if !base.is_null() {
                    let mut vertex = whole;
                    let vd = send!(base, c"vertexDescriptor"; Id);
                    if !vd.is_null() && vertex == 0 {
                        let attrs = send!(vd, c"attributes"; Id);
                        for i in 0..31 {
                            let attr = send!(attrs, c"objectAtIndexedSubscript:", usize => i; Id);
                            if send!(attr, c"format"; usize) != 0 {
                                vertex = 1;
                                break;
                            }
                        }
                    }
                    if !self.compile(
                        task,
                        Request {
                            descriptor: base,
                            plain: vertex,
                            vertex,
                            done: true,
                        },
                        null_mut,
                    ) {
                        warm.line_done();
                    }
                    return;
                }
                if task.tool != 0 {
                    return warm.line_done();
                }
                // Non-archiveable rows must be hydrated on every live launch.
                // Record the normalized row before installing live pointers.
                let mut line = [0_u8; 2 * size_of::<Row>() + 4];
                line[..2].copy_from_slice(b"R\t");
                let raw = slice::from_raw_parts(ptr::from_ref(row).cast::<u8>(), size_of::<Row>());
                for (out, &b) in line[2..].as_chunks_mut::<2>().0.iter_mut().zip(raw) {
                    let hex = b"0123456789abcdef";
                    out[0] = hex[usize::from(b >> 4)];
                    out[1] = hex[usize::from(b & 15)];
                }
                line[line.len() - 2] = b'\n';
                feo_warm_rec_text(
                    self.rec,
                    string(CStr::from_bytes_with_nul_unchecked(&line)),
                    RENDER,
                );
            }
            let (mut error, mut archived) = (null_mut(), 0);
            let pipeline = (self.build)(desc, offset, &mut error, 1, &mut archived);
            warm.line_done();
            if pipeline.is_null() {
                warm.failed.fetch_add(1, SeqCst);
                log_failure(RENDER, null_mut(), error);
                return;
            }
            if task.tool == 0 {
                (self.publish)(
                    task.owner,
                    vs,
                    fs,
                    null_mut(),
                    pair.cache_key,
                    function,
                    &key,
                    pipeline,
                    i32::from(archived != 0 && simple),
                    i32::from(pulled),
                    0,
                );
            }
            warm.counted(RENDER);
        }
    }
}

unsafe fn read_row(rows: Id, index: usize) -> Row {
    unsafe {
        let mut out = std::mem::MaybeUninit::<Row>::uninit();
        send!(at(rows, index), c"getBytes:length:", *mut Row => out.as_mut_ptr(), usize => size_of::<Row>(); ());
        out.assume_init()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_task(ops: &TaskOps, task: &Task) {
    let _pool = Pool::new();
    unsafe {
        if task.kind == COMPUTE {
            return ops.compute(task);
        }
        let first = read_row(task.rows, 0);
        let stage = i32::from(first.vertex_stage);
        let vertex = (ops.load)(task.vertex, stage, task.zero, task.generation);
        let has_fragment = send!(task.fragment, c"length"; usize) != 0;
        let fragment = if has_fragment {
            (ops.load)(
                task.fragment,
                i32::from(first.fragment_stage),
                task.zero,
                task.generation,
            )
        } else {
            null_mut()
        };
        let cache_key = (ops.cache_key)(task.vertex, stage, task.zero);
        let pair = Pair {
            vertex,
            fragment,
            cache_key,
            has_fragment,
            vs: (ops.shader)(vertex),
            fs: (ops.shader)(fragment),
        };
        if task.kind == MESH {
            if !ops.mesh(task, &pair, first.key) {
                ops.warm.line_done();
            }
            return;
        }
        for i in 0..count(task.rows) {
            if ops.warm.stop.load(SeqCst) != 0 || (ops.exceeded)() != 0 {
                break;
            }
            let _row_pool = Pool::new();
            if i == 0 {
                ops.render(task, &pair, &first);
            } else {
                ops.render(task, &pair, &read_row(task.rows, i));
            }
        }
    }
}
#[repr(C)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

// Fingerprint framing is a wire contract with existing warm_keys.bin
// files. Keep CommonCrypto, the original byte order and Foundation's string
// sort order, including support for decomposed names on APFS.
#[repr(C)]
struct Digest([u32; 26]);
unsafe extern "C" {
    fn CC_SHA256_Init(ctx: *mut Digest) -> i32;
    fn CC_SHA256_Update(ctx: *mut Digest, bytes: *const c_void, count: u32) -> i32;
    fn CC_SHA256_Final(output: *mut u8, ctx: *mut Digest) -> i32;
}

unsafe fn sorted(names: Id) -> Id {
    unsafe {
        send!(names, c"sortedArrayUsingSelector:", Id => sel_registerName(c"compare:".as_ptr()); Id)
    }
}
unsafe fn child(dir: Id, name: Id) -> Id {
    unsafe { send!(dir, c"stringByAppendingPathComponent:", Id => name; Id) }
}
unsafe fn directory(manager: Id, dir: Id) -> Id {
    unsafe {
        send!(manager, c"contentsOfDirectoryAtPath:error:", Id => dir, *mut Id => null_mut(); Id)
    }
}
unsafe fn file_path<'a>(path: Id) -> Option<&'a std::path::Path> {
    use std::os::unix::ffi::OsStrExt;
    unsafe {
        let value = file_name(path);
        if value.is_null() {
            return None;
        }
        let bytes = CStr::from_ptr(value).to_bytes();
        Some(std::path::Path::new(std::ffi::OsStr::from_bytes(bytes)))
    }
}
impl Digest {
    fn new() -> Self {
        let mut ctx = Self([0; 26]);
        unsafe {
            CC_SHA256_Init(&mut ctx);
        }
        ctx
    }
    fn append(&mut self, data: &[u8]) {
        unsafe {
            CC_SHA256_Update(self, data.as_ptr().cast(), data.len() as u32);
        }
    }
    fn words(&mut self, words: &[u64]) {
        unsafe {
            CC_SHA256_Update(self, words.as_ptr().cast(), size_of_val(words) as u32);
        }
    }
    unsafe fn name(&mut self, value: Id) {
        unsafe {
            let utf8 = text(value);
            let value = if utf8.is_null() {
                c""
            } else {
                CStr::from_ptr(utf8)
            };
            self.words(&[value.to_bytes().len() as u64]);
            self.append(value.to_bytes());
        }
    }
    unsafe fn finish(mut self, out: *mut u8) {
        unsafe {
            CC_SHA256_Final(out, &mut self);
        }
    }

    unsafe fn shaders(&mut self, dir: Id) -> Option<()> {
        use std::os::unix::fs::{FileExt, MetadataExt};
        unsafe {
            if send!(dir, c"length"; usize) == 0 {
                return None;
            }
            self.name(dir);
            let image = append_string(dir, string(c".img"));
            let path = file_path(image)?;
            let meta = std::fs::metadata(path).ok().filter(|v| v.is_file());
            let has_image = meta.is_some();
            self.append(&i32::from(has_image).to_ne_bytes());
            if let Some(m) = meta {
                self.words(&[m.size(), m.mtime() as u64, m.mtime_nsec() as u64, m.ino()]);
                let mut header = [0; 4096];
                let n = std::fs::File::open(path)
                    .ok()?
                    .read_at(&mut header, 0)
                    .ok()?;
                if n == 0 {
                    return None;
                }
                self.words(&[n as u64]);
                self.append(&header[..n]);
            }
            let fm = send!(class(c"NSFileManager"), c"defaultManager"; Id);
            let names = directory(fm, dir);
            let files = array();
            let suffixes = [string(c".metallib"), string(c".json")];
            for i in 0..count(names) {
                let name = at(names, i);
                if suffixes
                    .iter()
                    .any(|s| send!(name, c"hasSuffix:", Id => *s; bool))
                {
                    add(files, name);
                    // Avoid individual stats and a large sort on loose trees.
                    if count(files) > 256 {
                        return None;
                    }
                }
            }
            let files = sorted(files);
            let n = count(files);
            self.append(&(n as u32).to_ne_bytes());
            for i in 0..n {
                let name = at(files, i);
                let meta = std::fs::metadata(file_path(child(dir, name))?).ok()?;
                self.name(name);
                self.words(&[meta.size(), meta.mtime() as u64, meta.mtime_nsec() as u64]);
            }
            (has_image || n != 0).then_some(())
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_env(
    out: *mut u8,
    chain: *const c_char,
    flags: &[u64; 7],
    clamp: *const u8,
    clamp_len: usize,
    gpu: Id,
    build: Id,
    map_path: Id,
    map: Id,
    dir: Id,
    siblings: Id,
    sibling_dir: unsafe extern "C" fn(Id) -> Id,
) -> i32 {
    unsafe {
        let mut ctx = Digest::new();
        ctx.append(b"DMWARMK5:");
        ctx.append(CStr::from_ptr(chain).to_bytes_with_nul());
        ctx.words(flags);
        ctx.words(&[clamp_len as u64]);
        if !clamp.is_null() && clamp_len != 0 {
            ctx.append(slice::from_raw_parts(clamp, clamp_len));
        }
        ctx.name(gpu);
        ctx.name(build);
        if send!(map_path, c"length"; usize) != 0 {
            let file = send!(class(c"NSData"), c"dataWithContentsOfFile:", Id => map_path; Id);
            if file.is_null() {
                return 0;
            }
            let contents = bytes(file);
            ctx.words(&[contents.len() as u64]);
            ctx.append(contents);
        } else if count(map) != 0 {
            let keys = sorted(send!(map, c"allKeys"; Id));
            ctx.words(&[count(keys) as u64]);
            for i in 0..count(keys) {
                let key = at(keys, i);
                ctx.name(key);
                ctx.name(send!(map, c"objectForKey:", Id => key; Id));
            }
        } else {
            return 0;
        }
        if ctx.shaders(dir).is_none() {
            return 0;
        }
        ctx.append(&(count(siblings) as u32).to_ne_bytes());
        for i in 0..count(siblings) {
            if ctx.shaders(sibling_dir(at(siblings, i))).is_none() {
                return 0;
            }
        }
        ctx.finish(out);
        1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn warm_keys_rec_hash(out: *mut u8, file: *const u8, prior: Id) {
    unsafe {
        let n = count(prior);
        if n == 0 {
            return ptr::copy(file, out, 32);
        }
        let mut ctx = Digest::new();
        ctx.append(c"DMWARMDEP1".to_bytes_with_nul());
        ctx.append(slice::from_raw_parts(file, 32));
        ctx.append(&(n as u32).to_ne_bytes());
        for i in 0..n {
            ctx.append(bytes(at(prior, i)));
        }
        ctx.finish(out);
    }
}
