// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Pending guest writes for Metal replay. The submitter owns all mutations
//! and the shared merge scratch. Diagnostic readers take the driver's lock.
//! The driver resets and frees the tables, so allocations stay in its heap.

use core::{ffi::c_void, ptr, slice};

unsafe extern "C" {
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn malloc(len: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
    // Preserve the driver's allocation fault injection and lookup probes.
    fn feo_pending_resize(ptr: *mut c_void, len: usize) -> *mut c_void;
    static feo_gwi_read: Option<extern "C" fn()>;
}

const HASH: u64 = 0x9e37_79b9_7f4a_7c15;

// All requested capacities are bounded by a signed 32-bit count.
fn resize<T>(data: &mut *mut T, count: i32) -> bool {
    let p = unsafe { feo_pending_resize(data.cast(), count as usize * size_of::<T>()) };
    if p.is_null() {
        return false;
    }
    *data = p.cast();
    true
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Interval {
    lo: u64,
    hi: u64,
    fence: u64,
}

#[repr(C)]
struct Ranges {
    data: *mut Interval,
    count: i32,
    cap: i32,
    max_fence: u64,
}

impl Ranges {
    fn entries(&self) -> &[Interval] {
        if self.count == 0 {
            return &[];
        }
        unsafe { slice::from_raw_parts(self.data, self.count as usize) }
    }

    fn room(&mut self, need: usize) -> bool {
        if need <= self.cap as usize {
            return true;
        }
        if need > (i32::MAX / 2) as usize {
            return false;
        }
        let mut cap = if self.cap == 0 { 512 } else { self.cap };
        while (cap as usize) < need {
            cap *= 2;
        }
        if !resize(&mut self.data, cap) {
            return false;
        }
        self.cap = cap;
        true
    }

    // Count reads in the same loop as production and report them after
    // the search. This keeps callbacks out of the binary search loop.
    fn observe(count: usize) {
        if let Some(read) = unsafe { feo_gwi_read } {
            for _ in 0..count {
                read();
            }
        }
    }

    // Lower bound of the first interval ending strictly after lo.
    fn lower_bound(&self, lo: u64) -> (usize, usize) {
        let mut probes = 0;
        let entries = self.entries();
        let (mut left, mut right) = (0, entries.len());
        while left < right {
            let mid = (left + right) / 2;
            probes += 1;
            if entries[mid].hi <= lo {
                left = mid + 1;
            } else {
                right = mid;
            }
        }
        (left, probes)
    }

    fn first(&self, lo: u64) -> usize {
        let (left, probes) = self.lower_bound(lo);
        Self::observe(probes);
        left
    }

    #[inline]
    fn fence<const ANY: bool>(&self, lo: u64, hi: u64, since: u64) -> u64 {
        if self.count == 0 || self.max_fence <= since {
            return 0;
        }
        let entries = self.entries();
        if hi <= entries[0].lo || lo >= entries[entries.len() - 1].hi {
            return 0;
        }
        let mut newest = 0;
        let (left, mut probes) = self.lower_bound(lo);
        for item in &entries[left..] {
            if item.lo >= hi {
                break;
            }
            probes += 1;
            if item.fence > since {
                newest = newest.max(item.fence);
                if ANY {
                    break;
                }
            }
        }
        Self::observe(probes);
        newest
    }

    // Both streams are sorted, disjoint half-open intervals. Include touching
    // neighbors in the rebuilt window. Each endpoint produces at most one
    // segment. Reserve before changing any existing entries so failure is atomic.
    fn merge(&mut self, tmp: &mut Self, n: usize, incoming: impl Fn(usize) -> Interval) -> bool {
        let first = incoming(0);
        let end = incoming(n - 1).hi;
        let a = self.first(first.lo).saturating_sub(1);
        let mut b = self.first(end);
        if self.entries().get(b).is_some_and(|item| item.lo <= end) {
            b += 1;
        }
        let most = 2 * (b - a + n);
        let tail = self.count as usize - b;
        if !tmp.room(most) || !self.room(a + tail + most) {
            return false;
        }
        let mut old = self.entries()[a..b].iter().copied();
        let mut new = (0..n).map(incoming);
        let (mut left, mut right) = (old.next(), new.next());
        let mut used = 0;
        while left.is_some() || right.is_some() {
            let item = match (&mut left, &mut right) {
                (Some(x), Some(y)) => {
                    let lo = x.lo.min(y.lo);
                    let hi = (if lo == x.lo { x.hi } else { x.lo }).min(if lo == y.lo {
                        y.hi
                    } else {
                        y.lo
                    });
                    let fence = (if lo == x.lo { x.fence } else { 0 }).max(if lo == y.lo {
                        y.fence
                    } else {
                        0
                    });
                    if x.lo == lo {
                        x.lo = hi;
                        if x.lo == x.hi {
                            left = old.next();
                        }
                    }
                    if y.lo == lo {
                        y.lo = hi;
                        if y.lo == y.hi {
                            right = new.next();
                        }
                    }
                    Interval { lo, hi, fence }
                }
                (Some(x), None) => {
                    let item = *x;
                    left = old.next();
                    item
                }
                (None, Some(y)) => {
                    let item = *y;
                    right = new.next();
                    item
                }
                _ => break,
            };
            unsafe {
                if used != 0 {
                    let last = &mut *tmp.data.add(used - 1);
                    if last.hi == item.lo && last.fence == item.fence {
                        last.hi = item.hi;
                        continue;
                    }
                }
                tmp.data.add(used).write(item);
            }
            used += 1;
        }
        // The tail can move in either direction and may overlap its source.
        unsafe {
            if tail != 0 && a + used != b {
                ptr::copy(self.data.add(b), self.data.add(a + used), tail);
            }
            ptr::copy_nonoverlapping(tmp.data, self.data.add(a), used);
        }
        self.count = (a + used + tail) as i32;
        self.max_fence = self.max_fence.max(first.fence);
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gwi_first(w: *const Ranges, lo: u64) -> i32 {
    unsafe { (*w).first(lo) as i32 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gwi_live(w: *const Ranges, lo: u64, hi: u64, done: u64) -> i32 {
    i32::from(unsafe { (*w).fence::<true>(lo, hi, done) } != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gwi_fence(w: *const Ranges, lo: u64, hi: u64, since: u64) -> u64 {
    unsafe { (*w).fence::<false>(lo, hi, since) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gwi_put(
    w: *mut Ranges,
    tmp: *mut Ranges,
    lo: *const u64,
    hi: *const u64,
    step: usize,
    n: i32,
    fence: u64,
) -> i32 {
    if n <= 0 {
        return 1;
    }
    // The driver's source can be two columns or the first two words of
    // an array of records. Neither may alias the destination or scratch.
    unsafe {
        i32::from((*w).merge(&mut *tmp, n as usize, |i| Interval {
            lo: *lo.add(i * step),
            hi: *hi.add(i * step),
            fence,
        }))
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Page {
    page: u64,
    generation: u32,
    source: u8,
    lo: u8,
    hi: u8,
}

#[repr(C)]
struct Storage {
    pages: *mut Page,
    list: *mut u32,
    cap: u32,
    shift: u32,
    count: u32,
    over: i32,
    wide: Ranges,
}

const GPU: u8 = 1;
const INITIAL_PAGES: u32 = 16384;

// The listing preserves first-touch order across rehashes. Previous
// generations count as free, and at most half of the slots are occupied.
impl Storage {
    fn grow(&mut self, generation: u32) -> bool {
        if self.cap >= 1 << 24 {
            return false;
        }
        let cap = (self.cap * 2).max(INITIAL_PAGES);
        let shift = 64 - cap.trailing_zeros();
        unsafe {
            let pages = calloc(cap as usize, size_of::<Page>()).cast::<Page>();
            let list = malloc(cap as usize * size_of::<u32>()).cast::<u32>();
            if pages.is_null() || list.is_null() {
                free(pages.cast());
                free(list.cast());
                return false;
            }
            for i in 0..self.count as usize {
                let entry = *self.pages.add(*self.list.add(i) as usize);
                let mut slot = (entry.page.wrapping_mul(HASH) >> shift) as u32;
                while (*pages.add(slot as usize)).generation == generation {
                    slot = (slot + 1) & (cap - 1);
                }
                pages.add(slot as usize).write(entry);
                list.add(i).write(slot);
            }
            free(self.pages.cast());
            free(self.list.cast());
            self.pages = pages;
            self.list = list;
        }
        self.cap = cap;
        self.shift = shift;
        true
    }

    fn find(&self, page: u64, generation: u32) -> u32 {
        let mut slot = (page.wrapping_mul(HASH) >> self.shift) as u32;
        loop {
            let entry = unsafe { &*self.pages.add(slot as usize) };
            if entry.generation != generation || entry.page == page {
                return slot;
            }
            slot = (slot + 1) & (self.cap - 1);
        }
    }

    fn slot(&mut self, page: u64, generation: u32, add: bool) -> Option<u32> {
        if add {
            if self.count >= self.cap / 2 && !self.grow(generation) {
                return None;
            }
        } else if self.count == 0 {
            return None;
        }
        let slot = self.find(page, generation);
        let entry = unsafe { &mut *self.pages.add(slot as usize) };
        if entry.generation != generation {
            if !add {
                return None;
            }
            *entry = Page {
                page,
                generation,
                source: 0,
                lo: 255,
                hi: 0,
            };
            unsafe { self.list.add(self.count as usize).write(slot) };
            self.count += 1;
        }
        Some(slot)
    }

    fn record(&mut self, tmp: &mut Ranges, generation: u32, lo: u64, n: u64, source: u8) -> bool {
        if source == GPU && self.over != 0 {
            return false;
        }
        let Some(hi) = lo.checked_add(n).filter(|_| n != 0) else {
            if source != GPU {
                return false;
            }
            self.over = 1;
            return true;
        };
        if source == GPU && ((hi - 1) >> 12) - (lo >> 12) >= 64 {
            if self
                .wide
                .entries()
                .get(self.wide.first(lo))
                .is_some_and(|r| r.lo <= lo && hi <= r.hi)
            {
                return false;
            }
            if !self.wide.merge(tmp, 1, |_| Interval { lo, hi, fence: 1 }) {
                self.over = 1;
            }
            return true;
        }
        let mut changed = false;
        for page in (lo >> 12)..=((hi - 1) >> 12) {
            let Some(slot) = self.slot(page, generation, true) else {
                self.over = 1;
                return true;
            };
            let entry = unsafe { &mut *self.pages.add(slot as usize) };
            changed |= entry.source & source != source;
            entry.source |= source;
            if source == GPU {
                let (a, b) = granules(lo, hi - 1, page);
                changed |= a < entry.lo || b > entry.hi;
                entry.lo = entry.lo.min(a);
                entry.hi = entry.hi.max(b);
            }
        }
        changed
    }

    fn hits(&self, generation: u32, lo: u64, hi: u64, exact: bool) -> bool {
        if exact && hi <= lo {
            return false;
        }
        if self.wide.fence::<true>(lo, hi, 0) != 0 {
            return true;
        }
        if self.count == 0 {
            return false;
        }
        let last = hi.wrapping_sub(1);
        let matches = |item: &Page| {
            if item.generation != generation || item.source & GPU == 0 {
                return false;
            }
            let (a, b) = granules(lo, last, item.page);
            !exact || (a <= item.hi && item.lo <= b)
        };
        let pages = (lo >> 12)..=(last >> 12);
        // A large sparse query can span vastly more pages than the active
        // list. Bound work by the smaller of the query and the live index.
        if (last >> 12).saturating_sub(lo >> 12) >= u64::from(self.count) {
            let occupied = unsafe { slice::from_raw_parts(self.list, self.count as usize) };
            return occupied.iter().any(|&slot| {
                let item = unsafe { &*self.pages.add(slot as usize) };
                pages.contains(&item.page) && matches(item)
            });
        }
        for page in pages {
            let slot = self.find(page, generation);
            if matches(unsafe { &*self.pages.add(slot as usize) }) {
                return true;
            }
        }
        false
    }
}

// Inclusive 16-byte bounds within a 4 KiB page.
fn granules(lo: u64, last: u64, page: u64) -> (u8, u8) {
    let a = if page == lo >> 12 { (lo >> 4) as u8 } else { 0 };
    let b = if page == last >> 12 {
        (last >> 4) as u8
    } else {
        255
    };
    (a, b)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sbw_slot(s: *mut Storage, generation: u32, page: u64, add: i32) -> i32 {
    unsafe {
        (*s).slot(page, generation, add != 0)
            .map_or(-1, |i| i as i32)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sbw_record(
    s: *mut Storage,
    tmp: *mut Ranges,
    generation: u32,
    lo: u64,
    n: u64,
    source: i32,
) -> i32 {
    unsafe { i32::from((*s).record(&mut *tmp, generation, lo, n, source as u8)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_sbw_hits(
    s: *const Storage,
    generation: u32,
    lo: u64,
    hi: u64,
    exact: i32,
) -> i32 {
    unsafe { i32::from((*s).hits(generation, lo, hi, exact != 0)) }
}

const BUCKETS: usize = 8192;
const LEVELS: u32 = 16;
const SPAN: u64 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct Node {
    entry: i32,
    next: i32,
}

// The driver fills the update descriptors after a successful insert.
// Keep them opaque here, including the unretained Objective-C pointer.
#[repr(C)]
struct Pending {
    lo: *mut u64,
    hi: *mut u64,
    kind: *mut u8,
    updates: *mut u32,
    descriptors: *mut [u64; 4],
    nodes: *mut Node,
    indices: *mut i32,
    min: u64,
    max: u64,
    len: i32,
    cap: i32,
    node_len: i32,
    node_cap: i32,
    over: i32,
    levels: u32,
    generation: u32,
    heads: [i32; BUCKETS],
    tags: [u32; BUCKETS],
}

fn shift(level: u32) -> u32 {
    12 + 3 * level
}
fn bucket(granule: u64, level: u32) -> usize {
    let key = granule * u64::from(LEVELS) + u64::from(level);
    (key.wrapping_mul(HASH) >> (64 - BUCKETS.trailing_zeros())) as usize
}

impl Pending {
    // A partially grown column remains allocated, but shared capacity
    // advances only after every column has grown successfully.
    fn room(&mut self, extra: i32) -> bool {
        if self.len == self.cap {
            let Some(cap) = self.cap.checked_mul(2) else {
                return false;
            };
            let cap = cap.max(4096);
            if !resize(&mut self.lo, cap)
                || !resize(&mut self.hi, cap)
                || !resize(&mut self.kind, cap)
                || !resize(&mut self.updates, cap)
                || !resize(&mut self.descriptors, cap)
            {
                return false;
            }
            self.cap = cap;
        }
        let Some(need) = self.node_len.checked_add(extra) else {
            return false;
        };
        if need > self.node_cap {
            let mut cap = self.node_cap.max(8192);
            while cap < need {
                let Some(next) = cap.checked_mul(2) else {
                    return false;
                };
                cap = next;
            }
            if !resize(&mut self.nodes, cap) || !resize(&mut self.indices, cap) {
                return false;
            }
            self.node_cap = cap;
        }
        true
    }

    // Record each write at the finest level covering it in at most eight
    // nodes. A zero-byte write still has a node, with an empty interval.
    fn insert(&mut self, lo: u64, n: u64, kind: i32) -> Option<i32> {
        let hi = lo.checked_add(n)?;
        let last = lo + n.saturating_sub(1);
        let level = (0..LEVELS).find(|&lv| (last >> shift(lv)) - (lo >> shift(lv)) < SPAN)?;
        let first = lo >> shift(level);
        let end = last >> shift(level);
        if !self.room((end - first + 1) as i32) {
            return None;
        }
        let entry = self.len;
        for granule in first..=end {
            let b = bucket(granule, level);
            let next = if self.tags[b] == self.generation {
                self.heads[b]
            } else {
                -1
            };
            unsafe {
                self.nodes
                    .add(self.node_len as usize)
                    .write(Node { entry, next });
            }
            self.heads[b] = self.node_len;
            self.tags[b] = self.generation;
            self.node_len += 1;
        }
        self.levels |= 1 << level;
        let i = entry as usize;
        unsafe {
            self.lo.add(i).write(lo);
            self.hi.add(i).write(hi);
            self.kind.add(i).write(kind as u8);
            self.updates.add(i).write(0);
        }
        self.min = if entry == 0 { lo } else { self.min.min(lo) };
        self.max = if entry == 0 { hi } else { self.max.max(hi) };
        self.len += 1;
        Some(entry)
    }

    fn last(&self, lo: u64, n: u64) -> i32 {
        if self.over != 0 {
            return -2;
        }
        let hi = lo.wrapping_add(n);
        if self.len == 0 || self.levels == 0 || lo >= self.max || hi <= self.min {
            return -1;
        }
        let last = lo.wrapping_add(n.saturating_sub(1));
        let intersects = |entry: i32| unsafe {
            lo < *self.hi.add(entry as usize) && hi > *self.lo.add(entry as usize)
        };
        let bits = shift(self.levels.trailing_zeros());
        let limit = if self.len > 32 { 64 } else { SPAN };
        if last < lo || (last >> bits) - (lo >> bits) >= limit {
            return (0..self.len).rev().find(|&i| intersects(i)).unwrap_or(-1);
        }
        // Each chain is newest first. Stop at an entry already beaten
        // by another chain or level, even if the bucket has collisions.
        let mut best = -1;
        let mut levels = self.levels;
        while levels != 0 {
            let level = levels.trailing_zeros();
            levels &= levels - 1;
            let s = shift(level);
            for g in (lo >> s)..=(last >> s) {
                let b = bucket(g, level);
                if self.tags[b] != self.generation {
                    continue;
                }
                let mut k = self.heads[b];
                while k >= 0 {
                    let node = unsafe { *self.nodes.add(k as usize) };
                    if node.entry <= best {
                        break;
                    }
                    if intersects(node.entry) {
                        best = node.entry;
                        break;
                    }
                    k = node.next;
                }
            }
        }
        best
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pend_put(
    p: *mut Pending,
    lo: u64,
    n: u64,
    kind: i32,
    epoch: *mut u64,
) -> i32 {
    let table = unsafe { &mut *p };
    if table.over != 0 {
        return -1;
    }
    let Some(entry) = table.insert(lo, n, kind) else {
        table.over = 1;
        return -1;
    };
    if kind != 1 {
        unsafe { *epoch = (*epoch).wrapping_add(1) };
    }
    entry
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pend_last(p: *const Pending, lo: u64, n: u64) -> i32 {
    unsafe { (*p).last(lo, n) }
}

const _: () = {
    assert!(size_of::<Node>() == 8);
    assert!(size_of::<Pending>() == 65640);
    assert!(size_of::<Interval>() == 24);
    assert!(size_of::<Ranges>() == 24);
    assert!(size_of::<Page>() == 16);
    assert!(size_of::<Storage>() == 56);
};
