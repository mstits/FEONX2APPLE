// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN command storage, control list traversal and compact record expansion.
//! Callbacks may replace the current segment or reenter the allocator. Keep
//! guest pointers raw, and release the pool and statistics locks before calls.

use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};
use std::sync::{Mutex, OnceLock};

type Ptr = *mut c_void;
type Cmd = *mut Command;
type Callback = unsafe extern "C" fn(Cmd, u32, usize, Ptr);

#[repr(C, packed)]
struct Command {
    magic: u32,
    recording: u32,
    cursor: *mut u8,
    guest_flag: u64,
    end: *mut u8,
    begin: *mut u8,
    callback: Option<Callback>,
    user: Ptr,
    device: Ptr,
    used: u64,
    copy_row: i64,
    copy_image: i64,
    cmd_size: usize,
    ctl_mem: *mut u8,
    ctl_size: u32,
    ctl_used: u32,
    pending: [u64; 2],
    list: *mut u8,
    chunk: *mut u8,
    rec_id: u32,
    own_back: u32,
}

#[repr(C)]
struct ControlIter {
    cursor: *const u8,
    done: i32,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}

#[repr(C)]
struct Segment {
    mem: *mut u8,
    len: usize,
    frame: u64,
    busy: i32,
    lo: usize,
    hi: usize,
    rec_id: u32,
}

// The queue teardown and native tests observe these same globals.
#[repr(C)]
struct Pool {
    segments: *mut *mut Segment,
    count: *mut usize,
    capacity: *mut usize,
    bytes: *mut u64,
    held: *const AtomicI32,
    mutex: Ptr,
}

const _: () = {
    assert!(size_of::<Command>() == 152);
    assert!(offset_of!(Command, pending) == 112);
    assert!(offset_of!(Command, own_back) == 148);
    assert!(size_of::<Segment>() == 56);
    assert!(offset_of!(Segment, lo) == 32);
    assert!(size_of::<ControlIter>() == 16);
    assert!(size_of::<Header>() == 8);
};

unsafe extern "C" {
    static feo_nvn_record_pool: Pool;
    fn pthread_mutex_lock(m: Ptr) -> i32;
    fn pthread_mutex_unlock(m: Ptr) -> i32;
    fn malloc(size: usize) -> Ptr;
    fn realloc(p: Ptr, size: usize) -> Ptr;
    fn free(p: Ptr);
    fn abort() -> !;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn snprintf(out: *mut c_char, len: usize, format: *const c_char, ...) -> i32;
    fn dm_log(format: *const c_char, ...);
    fn dm_nvn_frame_count() -> u64;
    fn feo_nvn_ctl_chunk_close(c: Cmd);
    fn feo_nvn_ctl_push(c: Cmd, entry: u64);
    fn feo_nvn_ctl_flush(c: Cmd);
}

// The disabled statistics path is a single cached flag check. Count the
// allocated bytes separately from op bytes (copying does not rewrite headers).
struct Stats {
    bytes: u64,
    records: u64,
    grants: u64,
    grant_bytes: u64,
    grant_min: u64,
    grant_max: u64,
    callbacks: u64,
    loans: u64,
    counts: [u64; 256],
    sizes: [u64; 256],
    frame: u64,
    waste: u64,
}

const EMPTY: Stats = Stats {
    bytes: 0,
    records: 0,
    grants: 0,
    grant_bytes: 0,
    grant_min: 0,
    grant_max: 0,
    callbacks: 0,
    loans: 0,
    counts: [0; 256],
    sizes: [0; 256],
    frame: 0,
    waste: 0,
};
static STATS: Mutex<Stats> = Mutex::new(EMPTY);

// A negative mode routes the very first allocation through the slow path.
// No other state depends on this flag, so a relaxed load is sufficient.
static STATS_MODE: AtomicI32 = AtomicI32::new(-1);

#[inline]
fn stats_on() -> bool {
    let mode = STATS_MODE.load(Relaxed);
    if mode >= 0 {
        return mode != 0;
    }
    let enabled = unsafe { !getenv(c"DM_NVN_CMDSTAT".as_ptr()).is_null() };
    match STATS_MODE.compare_exchange(-1, i32::from(enabled), Relaxed, Relaxed) {
        Ok(_) => enabled,
        Err(initialized) => initialized != 0,
    }
}

#[cold]
fn count_op(op: u32, size: u32) {
    let i = op as u8 as usize;
    let mut stats = STATS.lock().unwrap();
    stats.counts[i] += 1;
    stats.sizes[i] += u64::from(size);
}

#[inline]
unsafe fn put_header(p: *mut u8, op: u32, size: u32) {
    unsafe { p.cast::<Header>().write_unaligned(Header { op, size }) };
    if op != 0 && stats_on() {
        count_op(op, size);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_record_dump() {
    if !stats_on() {
        return;
    }
    let frame = unsafe { dm_nvn_frame_count() };
    let mut s = STATS.lock().unwrap();
    let frames = frame.wrapping_sub(s.frame);
    if frames < 300 {
        return;
    }
    let n = frames as f64;
    let mut top = [0; 700];
    let mut pos = 0;
    for _ in 0..8 {
        let Some((op, &bytes)) = s.sizes.iter().enumerate().rev().max_by_key(|&(_, b)| b) else {
            break;
        };
        if bytes == 0 {
            break;
        }
        let count = s.counts[op] as f64;
        let wrote = unsafe {
            snprintf(
                top.as_mut_ptr().add(pos),
                top.len() - pos,
                c" op %d: %.0f × %.0f bytes = %.1f KB;".as_ptr(),
                op as i32,
                count / n,
                bytes as f64 / count,
                bytes as f64 / n / 1024.0,
            )
        };
        if wrote < 0 || wrote as usize >= top.len() - pos {
            break;
        }
        pos += wrote as usize;
        s.sizes[op] = 0;
    }
    unsafe {
        dm_log(c"[dm] [nvn] command memory up to frame %llu: recorded per frame %.1f KB / %.0f records; segments from the game per frame %.2f, mean %.1f KB each (min %.1f / max %.1f); out-of-memory callbacks per frame %.2f; host-lent segments per frame %.3f; segment tails dropped on a switch per frame %.1f KB | per frame%s".as_ptr(),
            frame, s.bytes as f64 / n / 1024.0, s.records as f64 / n, s.grants as f64 / n,
            s.grant_bytes as f64 / s.grants.max(1) as f64 / 1024.0,
            s.grant_min as f64 / 1024.0, s.grant_max as f64 / 1024.0,
            s.callbacks as f64 / n, s.loans as f64 / n, s.waste as f64 / n / 1024.0, top.as_ptr());
    }
    *s = Stats { frame, ..EMPTY };
}

const SEGMENT: usize = 256 << 10;
const SMALL: usize = 4 << 10;
const POOL_LIMIT: u64 = 1 << 30;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_record_size(c: *const Command, empty_pool: i32, want: usize) -> usize {
    if empty_pool != 0 {
        if (1..=SMALL).contains(&want) && unsafe { (*c).recording == 0 } {
            return SMALL;
        }
        return SEGMENT;
    }
    if want > SEGMENT {
        want.wrapping_add(4095) & !4095
    } else {
        SEGMENT
    }
}

#[cold]
unsafe fn grow(pool: &Pool) {
    unsafe {
        let cap = *pool.capacity;
        if cap > usize::MAX / size_of::<Segment>() / 2 {
            dm_log(c"[dm] FATAL host command segment table capacity overflow".as_ptr());
            abort();
        }
        let next = if cap == 0 { 64 } else { cap * 2 };
        let table = realloc((*pool.segments).cast(), next * size_of::<Segment>());
        if table.is_null() {
            dm_log(c"[dm] FATAL host command segment table allocation failed".as_ptr());
            abort();
        }
        *pool.segments = table.cast();
        *pool.capacity = next;
    }
}

// Inherit the guest range when a loan itself fills up. A cursor can coincide
// with the start of a neighboring block, so also match the end of the block.
unsafe fn origin(c: Cmd, pool: &Pool) -> (usize, usize) {
    unsafe {
        let cur = (*c).cursor.addr();
        if cur == 0 {
            return (0, 0);
        }
        let end = (*c).end.addr();
        for i in 0..*pool.count {
            let seg = &*(*pool.segments).add(i);
            if cur >= seg.mem.addr() && end == seg.mem.addr() + seg.len {
                return (seg.lo, seg.hi);
            }
        }
        if (*c).recording == 0 {
            return (0, 0);
        }
        let start = end.wrapping_sub((*c).own_back as usize);
        if (*c).own_back != 0 && start != 0 && start <= cur {
            return (start, cur.max(start + 1));
        }
        if cur < end {
            return (cur, cur + 1);
        }
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Relaxed) {
            dm_log(c"[dm] [RED] NVN command memory: a recording ran short at the very end of the game's memory with no byte of its own there; the segment the host lends it is never reclaimed".as_ptr());
        }
        (0, 0)
    }
}

unsafe fn lend(c: Cmd, len: usize) -> *mut u8 {
    static TOTAL: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let frame = dm_nvn_frame_count();
        if (*c).recording != 0 {
            feo_nvn_ctl_chunk_close(c);
        }
        let pool = &feo_nvn_record_pool;
        pthread_mutex_lock(pool.mutex);
        let (lo, hi) = origin(c, pool);
        let count = *pool.count;
        let mut index = 0;
        while index < count {
            let seg = &*(*pool.segments).add(index);
            if seg.busy == 0 && seg.len == len {
                break;
            }
            index += 1;
        }
        let mem = if index < count {
            (*(*pool.segments).add(index)).mem
        } else if len as u64 <= POOL_LIMIT.saturating_sub(*pool.bytes) {
            malloc(len).cast()
        } else {
            ptr::null_mut()
        };
        if mem.is_null() {
            pthread_mutex_unlock(pool.mutex);
            dm_log(c"[dm] FATAL NVN command memory: the game's pool is empty and host-lent segments reached %u MB without being reclaimed by the game's blocks".as_ptr(), (POOL_LIMIT >> 20) as u32);
            abort();
        }
        if index == count {
            if count == *pool.capacity {
                grow(pool);
            }
            *pool.count += 1;
            *pool.bytes += len as u64;
        }
        (*pool.segments).add(index).write(Segment {
            mem,
            len,
            frame,
            busy: 1,
            lo,
            hi,
            rec_id: (*c).rec_id,
        });
        if hi > lo {
            (*pool.held).fetch_add(1, Relaxed);
        }
        let total = TOTAL.fetch_add(1, Relaxed).wrapping_add(1);
        let count = *pool.count;
        let bytes = *pool.bytes;
        pthread_mutex_unlock(pool.mutex);
        if total == 1 || (total != 0 && total.is_multiple_of(1024)) {
            dm_log(c"[dm] [nvn] the game's command memory ran short, the host lends a segment of %zu KB (%u times so far, frame %llu, segment pool %zu segments, %llu KB)".as_ptr(), len >> 10, total, frame, count, bytes >> 10);
        }
        mem
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_record_reset() {
    unsafe {
        let pool = &feo_nvn_record_pool;
        pthread_mutex_lock(pool.mutex);
        for i in 0..*pool.count {
            free((*(*pool.segments).add(i)).mem.cast());
        }
        free((*pool.segments).cast());
        *pool.segments = ptr::null_mut();
        *pool.count = 0;
        *pool.capacity = 0;
        *pool.bytes = 0;
        (*pool.held).store(0, SeqCst);
        pthread_mutex_unlock(pool.mutex);
    }
}

// A grant alone doesn't invalidate a list. Reuse only after a different
// recording actually writes over its guest range.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sync_written(c: *const Command, p: *const u8, len: u64) {
    unsafe {
        let pool = &feo_nvn_record_pool;
        if len == 0 || (*pool.held).load(Relaxed) == 0 {
            return;
        }
        let lo = p.addr();
        let hi = lo.wrapping_add(len as usize);
        pthread_mutex_lock(pool.mutex);
        for i in 0..*pool.count {
            let s = &mut *(*pool.segments).add(i);
            if s.busy != 0 && s.hi > s.lo && s.rec_id != (*c).rec_id && s.hi > lo && s.lo < hi {
                s.busy = 0;
                (*pool.held).fetch_sub(1, Relaxed);
            }
        }
        pthread_mutex_unlock(pool.mutex);
    }
}

unsafe fn new_segment(c: Cmd, p: *mut u8, len: usize) {
    unsafe {
        let cursor = (*c).cursor;
        if (*c).recording == 1 && !cursor.is_null() && stats_on() && (*c).end > cursor {
            STATS.lock().unwrap().waste += ((*c).end.addr() - cursor.addr()) as u64;
        }
        if (*c).recording != 0 {
            feo_nvn_ctl_chunk_close(c);
        }
        (*c).cursor = p.wrapping_add(p.addr().wrapping_neg() & 7);
        (*c).end = p.wrapping_add(len);
        (*c).own_back = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sync_segment(c: Cmd, p: *mut u8, len: usize, empty_pool: i32) {
    if stats_on() {
        let mut s = STATS.lock().unwrap();
        if p.is_null() {
            s.loans += 1;
        } else {
            s.grants += 1;
            s.grant_bytes += len as u64;
            if s.grant_min == 0 || (len as u64) < s.grant_min {
                s.grant_min = len as u64;
            }
            s.grant_max = s.grant_max.max(len as u64);
        }
    }
    unsafe {
        if p.is_null() {
            let size = feo_nvn_record_size(c, empty_pool, len);
            new_segment(c, lend(c, size), size);
        } else {
            new_segment(c, p, len);
        }
    }
}

// Bits 63..62 hold the kind, 61 ends a list, 60..44 hold the length
// in 8-byte units. The remaining 44 bits hold an address divided by 8.
const CHUNK: u64 = 1 << 62;
const SYNC: u64 = 2 << 62;
const LINK: u64 = 3 << 62;
const LAST: u64 = 1 << 61;
const ADDRESS: u64 = (1 << 44) - 1;
const SINGLE: usize = ((1 << 17) - 1) * 8;
const MAX_CHUNK: usize = SINGLE - 8;

fn address(entry: u64) -> *const u8 {
    ((entry & ADDRESS) << 3) as *const u8
}

unsafe fn claim(c: Cmd, p: *mut u8) {
    unsafe {
        let len = (*c).end.addr().wrapping_sub(p.addr());
        if (*c).own_back == 0 && p < (*c).end && len <= u32::MAX as usize {
            (*c).own_back = len as u32;
        }
    }
}

unsafe fn push_chunk(c: Cmd, start: *mut u8, len: usize) {
    unsafe {
        feo_nvn_sync_written(c, start, len as u64);
        let encoded = (len.min(SINGLE) as u64 >> 3) << 44;
        feo_nvn_ctl_push(c, CHUNK | encoded | (start as u64 >> 3));
    }
}

#[cold]
unsafe fn request(c: Cmd, callback: Callback, size: u32) {
    static LOG: OnceLock<bool> = OnceLock::new();
    static CALLS: AtomicU64 = AtomicU64::new(0);
    if stats_on() {
        STATS.lock().unwrap().callbacks += 1;
    }
    unsafe {
        if *LOG.get_or_init(|| !getenv(c"DM_NVN_CBLOG".as_ptr()).is_null()) {
            let n = CALLS.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 40 || n.is_multiple_of(1000) {
                let usage = if (*c).cursor.is_null() || (*c).end.is_null() {
                    -1
                } else {
                    (*c).cursor
                        .addr()
                        .wrapping_sub((*c).end.addr())
                        .wrapping_add(1) as i64
                };
                dm_log(c"[dm] [nvn] command memory callback #%llu cmd=%p need %u (used in this segment %ld)".as_ptr(), n, c, size, usage);
            }
        }
        callback(c, 0, size as usize, (*c).user);
    }
}

enum Allocation {
    Raw,
    Copy(u32),
    Payload(u32),
}

#[cold]
#[inline(never)]
unsafe fn allocate_slow(c: Cmd, requested: u32, kind: Allocation) -> *mut u8 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let size = requested.wrapping_add(7) & !7;
    unsafe {
        let len = size as usize;
        for attempt in 0..=2 {
            let cur = (*c).cursor;
            if !cur.is_null() && cur.wrapping_add(len) <= (*c).end {
                break;
            }
            // Even a record that will need a loan consumes this position
            // in the guest's accounting. Retire any older loans it covers.
            if (*c).recording != 0 && !cur.is_null() && cur < (*c).end {
                claim(c, cur);
                feo_nvn_sync_written(c, cur, 1);
            }
            if attempt < 2
                && let Some(callback) = (*c).callback
            {
                request(c, callback, size);
                continue;
            }
            if !WARNED.swap(true, Relaxed) {
                let cb = (*c).callback.map_or(ptr::null(), |cb| cb as *const c_void);
                dm_log(c"[dm] [nvn] command memory: the game's callback did not add enough (cb=%p, need %u bytes), using a host-lent segment".as_ptr(), cb, size);
            }
            let n = feo_nvn_record_size(c, 0, len);
            new_segment(c, lend(c, n), n);
            break;
        }
        if stats_on() {
            let mut stats = STATS.lock().unwrap();
            stats.bytes += u64::from(size);
            stats.records += 1;
        }
        let p = (*c).cursor;
        (*c).cursor = p.add(len);
        (*c).used = (*c).used.wrapping_add(u64::from(size));
        put_header(p, 0, size);
        if (*c).recording == 2 {
            (*c).begin = p;
            (*c).recording = 1;
        }
        if (*c).recording != 0 {
            claim(c, p);
            let chunk = (*c).chunk;
            if !chunk.is_null() && (*c).cursor.addr().wrapping_sub(chunk.addr()) > MAX_CHUNK {
                if p > chunk {
                    push_chunk(c, chunk, p.addr() - chunk.addr());
                }
                (*c).chunk = ptr::null_mut();
            }
            // A single record above the length field's range gets a piece
            // of its own. Readers take the actual size from its header.
            if len > MAX_CHUNK {
                push_chunk(c, p, len);
            } else if (*c).chunk.is_null() {
                (*c).chunk = p;
            }
            feo_nvn_ctl_flush(c);
        }
        match kind {
            Allocation::Raw => p,
            Allocation::Copy(op) => {
                if stats_on() {
                    count_op(op, requested);
                }
                p
            }
            Allocation::Payload(op) => {
                put_header(p, op, requested);
                p.add(8)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_record_alloc(c: Cmd, size: u32) -> *mut u8 {
    unsafe { allocate(c, size, Allocation::Raw) }
}

#[inline(always)]
unsafe fn allocate(c: Cmd, requested: u32, kind: Allocation) -> *mut u8 {
    let size = requested.wrapping_add(7) & !7;
    let len = size as usize;
    unsafe {
        let p = (*c).cursor;
        let chunk = (*c).chunk;
        if (*c).recording == 1
            && !p.is_null()
            && p < (*c).end
            && (*c).end.addr() - p.addr() >= len
            && !chunk.is_null()
            && (*c).own_back != 0
            && (*c).pending[1] == 0
            && STATS_MODE.load(Relaxed) == 0
            && p.addr().wrapping_sub(chunk.addr()).wrapping_add(len) <= MAX_CHUNK
        {
            (*c).cursor = p.add(len);
            (*c).used = (*c).used.wrapping_add(u64::from(size));
            if let Allocation::Payload(op) = kind {
                p.cast::<Header>().write_unaligned(Header {
                    op,
                    size: requested,
                });
                return p.add(8);
            }
            return p;
        }
        allocate_slow(c, requested, kind)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sync_copy_alloc(c: Cmd, op: u32, size: u32) -> *mut u8 {
    unsafe { allocate(c, size, Allocation::Copy(op)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_commands_alloc(c: Ptr, op: u32, size: u32) -> *mut u8 {
    unsafe { allocate(c.cast(), size, Allocation::Payload(op)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sync_next(it: *mut ControlIter, out: *mut u64) -> i32 {
    unsafe {
        if (*it).done != 0 {
            return 0;
        }
        for _ in 0..1024 {
            let p = (*it).cursor;
            let v = p.cast::<u64>().read_unaligned();
            match v & LINK {
                LINK => (*it).cursor = address(v),
                CHUNK | SYNC => {
                    (*it).cursor = p.add(8);
                    (*it).done = i32::from(v & LAST != 0);
                    out.write(v & !LAST);
                    return 1;
                }
                _ => {
                    dm_log(
                        c"[dm] [RED] NVN command list: control entry %#llx at %p is no piece"
                            .as_ptr(),
                        v,
                        p,
                    );
                    (*it).done = 1;
                    return 0;
                }
            }
        }
        dm_log(
            c"[dm] [RED] NVN command list: more than 1024 links in a row at %p".as_ptr(),
            (*it).cursor,
        );
        (*it).done = 1;
        0
    }
}

#[cold]
unsafe fn bad_record(list: *const c_void, entry: u64, p: *const u8, end: *const u8, h: Header) {
    static BAD: AtomicU64 = AtomicU64::new(0);
    let n = BAD.fetch_add(1, SeqCst).wrapping_add(1);
    if n <= 8 || n.is_multiple_of(1000) {
        let start = address(entry);
        unsafe {
            dm_log(c"[dm] [RED] NVN command list %p: record {op %u, size %u} at %p, %zu bytes into its piece of %zu at %p, does not fit: the piece was recorded over after it was called; the rest of the piece is skipped (%llu so far)".as_ptr(),
                list, h.op, h.size, p, p.addr().wrapping_sub(start.addr()), end.addr().wrapping_sub(start.addr()), start, n);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sync_record(
    list: *const c_void,
    entry: u64,
    p: *const u8,
    end: *const u8,
    out: *mut Header,
) -> i32 {
    if p >= end {
        return 0;
    }
    let rem = end.addr() - p.addr();
    let h = if rem < 8 {
        Header::default()
    } else {
        unsafe { p.cast::<Header>().read_unaligned() }
    };
    unsafe {
        out.write(h);
    }
    if h.size >= 8 && h.size & 7 == 0 && h.size as usize <= rem {
        return 1;
    }
    unsafe {
        bad_record(list, entry, p, end, h);
    }
    0
}

#[cold]
fn no_memory() -> ! {
    unsafe {
        dm_log(c"[dm] FATAL NVN command list: out of memory for a linear copy".as_ptr());
        abort();
    }
}

struct Linear {
    data: *mut u8,
    len: usize,
    capacity: usize,
}

impl Linear {
    // The caller frees the result using libc. Reserve space for OP_END even
    // if the list ends in a zero-length chunk or a truncated record.
    unsafe fn append(&mut self, bytes: usize) -> *mut u8 {
        let want = self
            .len
            .checked_add(bytes + 8)
            .unwrap_or_else(|| no_memory());
        if want > self.capacity {
            self.capacity = want.checked_mul(2).unwrap_or_else(|| no_memory());
            self.data = unsafe { realloc(self.data.cast(), self.capacity) }.cast();
            if self.data.is_null() {
                no_memory();
            }
        }
        let p = unsafe { self.data.add(self.len) };
        self.len += bytes;
        p
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_rec_linear(handle: u64, len: *mut usize) -> *mut u8 {
    unsafe {
        let mut buf = Linear {
            data: malloc(4096).cast(),
            len: 0,
            capacity: 4096,
        };
        if buf.data.is_null() {
            no_memory();
        }
        let mut it = ControlIter {
            cursor: handle as *const u8,
            done: 0,
        };
        let mut entry = 0;
        while feo_nvn_sync_next(&mut it, &mut entry) != 0 {
            let mut p = address(entry);
            let mut bytes = (entry >> 41) as usize & SINGLE;
            if entry & LINK == SYNC {
                let dest = buf.append(16);
                put_header(dest, if bytes == 8 { 57 } else { 42 }, 16);
                dest.add(8).cast::<*const u8>().write_unaligned(p);
                continue;
            }
            if bytes == SINGLE {
                bytes = p.cast::<Header>().read_unaligned().size as usize;
            }
            let end = p.wrapping_add(bytes);
            let mut h = Header::default();
            while feo_nvn_sync_record(handle as *const c_void, entry, p, end, &mut h) != 0 {
                if h.op & 0x80 != 0 {
                    // Expand straight into the result, then trim the reserve.
                    let dest = buf.append(EXPAND_MAX);
                    buf.len -= EXPAND_MAX - feo_nvn_record_expand(h, p, dest);
                } else {
                    let dest = buf.append(h.size as usize);
                    ptr::copy_nonoverlapping(p, dest, h.size as usize);
                }
                p = p.add(h.size as usize);
            }
        }
        put_header(buf.data.add(buf.len), 0, 8);
        if !len.is_null() {
            len.write(buf.len + 8);
        }
        buf.data
    }
}

// Commands are little-endian header/payload pairs, padded to eight bytes.
// These tags are the compact command-memory ABI in nvn_obj.h.
const DRAW: u8 = 0x80;
const DRAW_INST: u8 = 0x81;
const DRAW_IND: u8 = 0x82;
const DRAW_IDX: u8 = 0x83;
const DRAW_IDX_INST: u8 = 0x84;
const DRAW_IDX_IND: u8 = 0x85;
const VIEWPORTS: u8 = 0x86;
const STENCIL: u8 = 0x87;
const HANDLES: u8 = 0x88;
const BUFS: u8 = 0x89;
const VBUFS: u8 = 0x8a;
const VATTR: u8 = 0x8b;
const VSTREAM: u8 = 0x8c;
const UBO: u8 = 0x8d;
const STATE: u8 = 0x8e;
const STATE8: u8 = 0x8f;
const BARRIER: u8 = 0x90;
const PRIM_RESTART: u8 = 0x91;
const SCISSOR: u8 = 0x92;

const EXPAND_MAX: usize = 4096;
const OP_BIND_UBO_SMALL: u32 = 49;

#[inline]
fn pair(lo: u32, hi: u32) -> u64 {
    u64::from(lo) | (u64::from(hi) << 32)
}

#[inline]
unsafe fn emit<const N: usize>(out: *mut u8, op: u32, words: [u64; N]) -> usize {
    let size = 8 + 8 * N;
    const { assert!(8 + 8 * N <= EXPAND_MAX) };
    unsafe {
        out.cast::<u64>().write_unaligned(pair(op, size as u32));
        out.add(8).cast::<[u64; N]>().write_unaligned(words);
    }
    size
}

#[inline]
unsafe fn small_ubo(out: *mut u8, stage: u32, index: u32, size: u32, addr: u64) -> usize {
    unsafe {
        emit(
            out,
            OP_BIND_UBO_SMALL,
            [pair(stage | (index << 16), size), addr],
        )
    }
}

// A guest can overwrite a record between calls. Check the implied payload
// size before touching it, including variable-length vertex and binding data.
#[inline]
fn require(h: Header, payload: usize) {
    if (h.size as usize) < payload + 8 {
        truncated(h, payload + 8);
    }
}

#[cold]
#[inline(never)]
fn truncated(h: Header, expected: usize) -> ! {
    unsafe {
        dm_log(
            c"[dm] FATAL NVN compact record: op %#x needs %zu bytes, got %u".as_ptr(),
            h.op,
            expected,
            h.size,
        );
        abort();
    }
}

#[inline]
unsafe fn variable(out: *mut u8, op: u32, size: usize, first: u32, count: u32) -> usize {
    unsafe {
        if size > EXPAND_MAX {
            dm_log(c"[dm] FATAL NVN compact record: its expansion exceeds REC_EXPAND_MAX".as_ptr());
            abort();
        }
        out.cast::<[u64; 2]>()
            .write_unaligned([pair(op, size as u32), pair(first, count)]);
    }
    size
}

#[inline]
unsafe fn word(p: *const u8, offset: usize) -> u64 {
    unsafe { p.add(offset).cast::<u64>().read_unaligned() }
}

#[inline]
unsafe fn dword(p: *const u8, offset: usize) -> u32 {
    unsafe { p.add(offset).cast::<u32>().read_unaligned() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_record_expand(h: Header, rec: *const u8, out: *mut u8) -> usize {
    let tag = h.op as u8;
    let args = h.op >> 8;
    let q = unsafe { rec.add(8) };
    // Keep the common uniform, indexed draw and state cases small enough
    // for inlining when linearizing a list.
    unsafe {
        match tag {
            UBO => {
                let stage = args & 7;
                let first = (args >> 3) & 15;
                let count = (args >> 7) & 31;
                require(h, count as usize * 8);
                for i in 0..count {
                    let v = word(q, i as usize * 8);
                    let addr = (v & ((1 << 40) - 1)) << 8;
                    small_ubo(
                        out.add(i as usize * 24),
                        stage,
                        first + i,
                        (v >> 40) as u32,
                        addr,
                    );
                }
                count as usize * 24
            }
            DRAW_IDX => {
                require(h, 16);
                emit(
                    out,
                    26,
                    [
                        pair(args & 255, (args >> 8) & 255),
                        word(q, 0),
                        pair(0, 1),
                        word(q, 8),
                    ],
                )
            }
            STATE => emit(out, 15, [pair(args & 7, args >> 3)]),
            _ => expand_other(h, q, out),
        }
    }
}

#[inline(never)]
unsafe fn expand_other(h: Header, q: *const u8, out: *mut u8) -> usize {
    let tag = h.op as u8;
    let a = h.op >> 8;
    let first = a & 255;
    let count = (a >> 8) & 255;
    unsafe {
        match tag {
            DRAW | DRAW_INST | DRAW_IND => {
                require(h, if tag == DRAW_INST { 16 } else { 8 });
                let (start, n, base, instances, ind) = match tag {
                    DRAW_IND => (0, 0, 0, 1, word(q, 0)),
                    DRAW_INST => (dword(q, 0), dword(q, 4), dword(q, 8), dword(q, 12), 0),
                    _ => (dword(q, 0), dword(q, 4), 0, 1, 0),
                };
                let prefix = pair(first, start);
                let ranges = pair(n, instances);
                if ind == 0 {
                    emit(out, 25, [prefix, ranges, base as u64])
                } else {
                    emit(out, 25, [prefix, ranges, base as u64, ind, 0, 0])
                }
            }
            DRAW_IDX_INST | DRAW_IDX_IND => {
                let types = pair(first, count);
                if tag == DRAW_IDX_INST {
                    require(h, 24);
                    emit(out, 26, [types, word(q, 0), word(q, 8), word(q, 16)])
                } else {
                    require(h, 16);
                    let ibuf = word(q, 0);
                    let ind = word(q, 8);
                    if ind == 0 {
                        emit(out, 26, [types, 0, pair(0, 1), ibuf])
                    } else {
                        emit(out, 26, [types, 0, pair(0, 1), ibuf, ind, 0, 0])
                    }
                }
            }
            VIEWPORTS => {
                require(h, count as usize * 16);
                let size = variable(out, 11, 400, first, count);
                // Each old viewport row has room for six floats. Its first
                // unused slot carries the recording origin in row zero.
                out.add(16).write_bytes(0, 384);
                for i in 0..count.min(16) as usize {
                    ptr::copy_nonoverlapping(q.add(16 * i), out.add(16 + i * 24), 16);
                }
                out.add(32).cast::<u32>().write_unaligned((a >> 16) & 3);
                size
            }
            STENCIL => {
                let which = (a >> 2) & 3;
                let mut fields = [a & 3, 0, 0, 0, which, 0];
                fields[1 + which.min(2) as usize] = a >> 4;
                emit(
                    out,
                    23,
                    [
                        pair(fields[0], fields[1]),
                        pair(fields[2], fields[3]),
                        which as u64,
                    ],
                )
            }
            HANDLES | BUFS => {
                let op = a & 63;
                let stage = (a >> 6) & 7;
                let base = (a >> 9) & 255;
                let n = (a >> 17) & 63;
                if tag == HANDLES {
                    require(h, n as usize * 4);
                    let size = variable(out, op, 32 + n as usize * 8, stage, base);
                    out.add(16)
                        .cast::<[u64; 2]>()
                        .write_unaligned([n as u64, 0]);
                    for i in 0..n as usize {
                        out.add(32 + 8 * i)
                            .cast::<u64>()
                            .write_unaligned(u64::from(dword(q, 4 * i)));
                    }
                    return size;
                }
                require(h, n as usize * 12);
                let mut used = 0;
                for i in 0..n {
                    let addr = word(q, i as usize * 12);
                    let len = dword(q, i as usize * 12 + 8);
                    used += if op == OP_BIND_UBO_SMALL {
                        small_ubo(out.add(used), stage, base + i, len, addr)
                    } else {
                        emit(out.add(used), op, [pair(stage, base + i), addr, len as u64])
                    };
                }
                used
            }
            VBUFS => {
                require(h, count as usize * 12);
                let size = variable(out, 18, 16 + count as usize * 16, first, count);
                for i in 0..count as usize {
                    let pair = [word(q, 12 * i), u64::from(dword(q, 12 * i + 8))];
                    out.add(16 + 16 * i)
                        .cast::<[u64; 2]>()
                        .write_unaligned(pair);
                }
                size
            }
            VATTR | VSTREAM => {
                let (op, stride) = if tag == VATTR { (16, 4) } else { (17, 8) };
                let bytes = first as usize * stride;
                require(h, bytes);
                let size = variable(out, op, (16 + bytes + 7) & !7, 0, first);
                ptr::copy_nonoverlapping(q, out.add(16), bytes);
                if bytes & 4 != 0 {
                    out.add(16 + bytes).cast::<u32>().write_unaligned(0);
                }
                size
            }
            STATE8 => {
                require(h, 8);
                emit(out, 15, [pair(a & 7, dword(q, 0)), u64::from(dword(q, 4))])
            }
            BARRIER => emit(out, 28, [u64::from(a)]),
            PRIM_RESTART => emit(
                out,
                48,
                [pair(a & 1, if a & 2 != 0 { u32::MAX } else { a >> 2 })],
            ),
            SCISSOR => {
                require(h, 8);
                let v = q.cast::<[u16; 4]>().read_unaligned();
                emit(
                    out,
                    12,
                    [
                        pair(v[0] as u32, v[1] as u32),
                        pair(v[2] as u32, v[3] as u32),
                    ],
                )
            }
            _ => {
                dm_log(
                    c"[dm] FATAL NVN command list: unknown compact record %#x".as_ptr(),
                    h.op,
                );
                abort();
            }
        }
    }
}
