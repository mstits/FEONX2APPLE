// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay-thread page indexes for Metal writes. The renderer owns the tables,
//! serializes updates and frees the snapshot storage during teardown. A fence
//! of zero means unused. Large writes stay in the renderer's interval sets.

use core::{
    ffi::c_void,
    slice,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

const HASH: u64 = 0x9e37_79b9_7f4a_7c15;
const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: u16 = 1 << PAGE_SHIFT;
const INITIAL_CAPACITY: usize = 1 << 14;

unsafe extern "C" {
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

// Snapshot queries can include bytes that share a page with unrelated writes.
// In addition to byte bounds, retain one bit per 64 bytes for interior holes.
#[derive(Copy, Clone)]
#[repr(C)]
struct Page {
    key: u64,
    fence: u64,
    mask: u64,
    lo: u16,
    hi: u16,
}

fn mask(lo: u16, hi: u16) -> u64 {
    (u64::MAX << (lo >> 6)) & (u64::MAX >> ((PAGE_SIZE - hi) >> 6))
}

// 'last' is inclusive so the final page needs no overflowing end address.
fn bounds(key: u64, lo: u64, last: u64) -> (u16, u16) {
    let a = if key == lo >> PAGE_SHIFT {
        lo as u16 & (PAGE_SIZE - 1)
    } else {
        0
    };
    let b = if key == last >> PAGE_SHIFT {
        (last as u16 & (PAGE_SIZE - 1)) + 1
    } else {
        PAGE_SIZE
    };
    (a, b)
}

// Capacity is a power of two, and at least half the slots are empty.
#[inline]
fn locate(pages: &[Page], key: u64) -> usize {
    let mask = pages.len() - 1;
    let mut i = (key.wrapping_mul(HASH) >> 20) as usize & mask;
    while pages[i].fence != 0 && pages[i].key != key {
        i = (i + 1) & mask;
    }
    i
}

struct Table {
    pages: *mut Page,
    cap: usize,
    len: usize,
}

type Watermark = unsafe extern "C" fn() -> u64;

impl Table {
    // The watermark includes all snapshots taken before replay. Ask for it
    // only on rebuild so ordinary page writes never take the queue mutex.
    #[cold]
    fn rebuild(&mut self, watermark: Watermark) -> bool {
        let (old, done) = if self.cap == 0 {
            (&[][..], 0)
        } else {
            unsafe { (slice::from_raw_parts(self.pages, self.cap), watermark()) }
        };
        let live = old.iter().filter(|entry| entry.fence > done).count();
        let cap = if self.cap == 0 {
            INITIAL_CAPACITY
        } else if live >= self.cap / 2 {
            self.cap * 2
        } else {
            self.cap
        };
        if cap > isize::MAX as usize / size_of::<Page>() {
            return false;
        }
        let ptr = unsafe { calloc(cap, size_of::<Page>()).cast::<Page>() };
        if ptr.is_null() {
            return false;
        }
        let next = unsafe { slice::from_raw_parts_mut(ptr, cap) };
        for entry in old.iter().filter(|entry| entry.fence > done) {
            let i = locate(next, entry.key);
            next[i] = *entry;
        }
        unsafe { free(self.pages.cast()) };
        *self = Self {
            pages: ptr,
            cap,
            len: live,
        };
        true
    }

    fn insert(&mut self, key: u64, lo: u16, hi: u16, fence: u64, watermark: Watermark) -> bool {
        if self.len >= self.cap / 2 && !self.rebuild(watermark) {
            return false;
        }
        let pages = unsafe { slice::from_raw_parts_mut(self.pages, self.cap) };
        let i = locate(pages, key);
        let entry = &mut pages[i];
        let bits = mask(lo, hi);
        if entry.fence == 0 {
            *entry = Page {
                key,
                fence,
                mask: bits,
                lo,
                hi,
            };
            self.len += 1;
        } else {
            entry.lo = entry.lo.min(lo);
            entry.hi = entry.hi.max(hi);
            entry.mask |= bits;
            entry.fence = entry.fence.max(fence);
        }
        true
    }
}

// The three out parameters are disjoint, and the table is either empty or
// a calloc allocation of cap slots. A failed page still lets later pages in
// this write try again. The caller raises its catch-all fence on any failure.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ubwp_mark(
    pages: *mut *mut Page,
    cap: *mut u64,
    len: *mut u64,
    lo: u64,
    last: u64,
    fence: u64,
    watermark: Watermark,
) -> i32 {
    let mut table = unsafe {
        Table {
            pages: *pages,
            cap: *cap as usize,
            len: *len as usize,
        }
    };
    let mut ok = true;
    for key in (lo >> PAGE_SHIFT)..=(last >> PAGE_SHIFT) {
        let (a, b) = bounds(key, lo, last);
        ok &= table.insert(key, a, b, fence, watermark);
    }
    unsafe {
        *pages = table.pages;
        *cap = table.cap as u64;
        *len = table.len as u64;
    }
    i32::from(ok)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ubwp_since(
    pages: *const Page,
    cap: u64,
    lo: u64,
    hi: u64,
    done: u64,
    exact: i32,
) -> i32 {
    if cap == 0 || hi <= lo {
        return 0;
    }
    let pages = unsafe { slice::from_raw_parts(pages, cap as usize) };
    let last = hi - 1;
    for key in (lo >> PAGE_SHIFT)..=(last >> PAGE_SHIFT) {
        let page = &pages[locate(pages, key)];
        if page.fence > done {
            let (a, b) = bounds(key, lo, last);
            if exact == 0 || (a < page.hi && page.lo < b && page.mask & mask(a, b) != 0) {
                return 1;
            }
        }
    }
    0
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Interval {
    lo: u64,
    hi: u64,
    fence: u64,
}

#[repr(C)]
struct Intervals {
    entries: *mut Interval,
    len: i32,
    cap: i32,
    max_fence: u64,
}

// Compact the initialized prefix in order so gwi_first can binary-search it.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ubwp_prune(set: *mut Intervals, done: u64) {
    let set = unsafe { &mut *set };
    if set.len == 0 {
        return;
    }
    let entries = unsafe { slice::from_raw_parts_mut(set.entries, set.len as usize) };
    let mut live = 0;
    let mut newest = 0;
    for i in 0..entries.len() {
        let entry = entries[i];
        if entry.fence > done {
            entries[live] = entry;
            live += 1;
            newest = newest.max(entry.fence);
        }
    }
    set.len = live as i32;
    set.max_fence = newest;
}

// One Apple silicon cache line per set. The main and report tables have
// different sizes, both indexed with the high bits of the same product.
const WAYS: usize = 7;

#[repr(C, align(128))]
struct Set {
    // Replay is the sole writer. The address diagnostic can concurrently
    // sample these fields without locking, and accepts a partial snapshot.
    pages: [AtomicU64; WAYS],
    fences: [AtomicU64; WAYS],
    overflow: AtomicU64,
    pad: u64,
}

const _: () = assert!(size_of::<Set>() == 128 && size_of::<Page>() == 32);

#[inline]
fn slot(page: u64, bits: u32) -> usize {
    (page.wrapping_mul(HASH) >> (64 - bits)) as usize
}

// The renderer provides 1 << bits aligned sets. Prefer an existing match
// even if an earlier way has retired. Only when all seven ways are busy
// does the new fence conservatively cover all pages hashing to this set.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gw_put_pages(
    table: *mut Set,
    bits: u32,
    first: u64,
    last: u64,
    fence: u64,
    done: u64,
) -> u64 {
    let mut evicted = 0;
    for page in first..=last {
        let set = unsafe { &*table.add(slot(page, bits)) };
        if let Some(i) = set.pages.iter().position(|p| p.load(Relaxed) == page) {
            set.fences[i].store(set.fences[i].load(Relaxed).max(fence), Relaxed);
        } else if let Some(i) = set.fences.iter().position(|f| f.load(Relaxed) <= done) {
            evicted = evicted.max(set.fences[i].load(Relaxed));
            set.pages[i].store(page, Relaxed);
            set.fences[i].store(fence, Relaxed);
        } else {
            set.overflow
                .store(set.overflow.load(Relaxed).max(fence), Relaxed);
        }
    }
    evicted
}

#[inline]
unsafe fn lookup<const ANY: bool>(
    table: *const Set,
    bits: u32,
    lo: u64,
    hi: u64,
    since: u64,
) -> u64 {
    if hi <= lo {
        return 0;
    }
    let mut newest = since;
    for page in (lo >> PAGE_SHIFT)..=((hi - 1) >> PAGE_SHIFT) {
        let set = unsafe { &*table.add(slot(page, bits)) };
        newest = newest.max(set.overflow.load(Relaxed));
        for i in 0..WAYS {
            if set.pages[i].load(Relaxed) == page {
                newest = newest.max(set.fences[i].load(Relaxed));
            }
        }
        if ANY && newest > since {
            return newest;
        }
    }
    if newest > since { newest } else { 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gw_set_live(table: *const Set, bits: u32, lo: u64, hi: u64, done: u64) -> i32 {
    i32::from(unsafe { lookup::<true>(table, bits, lo, hi, done) } != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gw_set_fence(
    table: *const Set,
    bits: u32,
    lo: u64,
    hi: u64,
    since: u64,
) -> u64 {
    unsafe { lookup::<false>(table, bits, lo, hi, since) }
}

// The submission owns a reusable array. Fold overlapping or adjacent writes
// into its tail before sorting. On allocation failure the renderer inserts
// that one write directly into the page tables, retaining the existing list.
#[repr(C)]
#[derive(Copy, Clone)]
struct Span {
    lo: u64,
    hi: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gw_span_push(
    data: *mut *mut Span,
    capacity: *mut i32,
    n: i32,
    sorted: *mut i32,
    lo: u64,
    hi: u64,
) -> i32 {
    if hi <= lo {
        return n;
    }
    let mut spans = unsafe { *data };
    let cap = unsafe { *capacity };
    let mut in_order = true;
    if n > 0 {
        let current = unsafe { slice::from_raw_parts_mut(spans, n as usize) };
        let (tail, prefix) = current.split_last_mut().unwrap();
        in_order = lo >= tail.lo;
        if lo <= tail.hi && tail.lo <= hi {
            if !in_order && prefix.last().is_some_and(|prev| lo < prev.lo) {
                unsafe { *sorted = 0 };
            }
            tail.lo = tail.lo.min(lo);
            tail.hi = tail.hi.max(hi);
            return n;
        }
    }
    if n == cap {
        let Some(next) = cap.checked_mul(2) else {
            return -1;
        };
        let next = if next == 0 { 512 } else { next };
        spans = unsafe { realloc(spans.cast(), next as usize * size_of::<Span>()).cast() };
        if spans.is_null() {
            return -1;
        }
        unsafe {
            *data = spans;
            *capacity = next;
        }
    }
    unsafe {
        if !in_order {
            *sorted = 0;
        }
        spans.add(n as usize).write(Span { lo, hi });
    }
    n + 1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gw_merge(data: *mut Span, n: i32, sorted: i32) -> i32 {
    if n <= 1 {
        return n;
    }
    let spans = unsafe { slice::from_raw_parts_mut(data, n as usize) };
    if sorted == 0 {
        spans.sort_unstable_by_key(|s| s.lo);
    }
    let mut tail = 0;
    for i in 1..spans.len() {
        let span = spans[i];
        if span.lo <= spans[tail].hi {
            spans[tail].hi = spans[tail].hi.max(span.hi);
        } else {
            tail += 1;
            spans[tail] = span;
        }
    }
    (tail + 1) as i32
}
