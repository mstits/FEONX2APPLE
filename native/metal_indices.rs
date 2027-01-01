// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Index bounds for direct draws, shared by CPU vertex conversion and
//! primitive restart. The submitter serializes cache access. The renderer
//! owns the tables and frees their backing arrays at teardown.

use crate::metal_helpers::{Map, nvn_hm_clear, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use core::{
    ffi::{CStr, c_char, c_void},
    mem::offset_of,
    ptr, slice,
};

unsafe extern "C" {
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn realloc(p: *mut c_void, len: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn memchr(p: *const c_void, target: i32, len: usize) -> *mut c_void;
    fn dm_log(format: *const c_char, ...);
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_span(addr: usize, len: usize) -> *const c_void;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn nvn_dirty_protect(addr: usize, len: usize);
}

const MAX_ENTRIES: u32 = 1 << 16;
const SMALL_PAGES: u64 = 8;
const SHIFTS: [u32; 2] = [12, 20];

#[cold]
fn fatal(message: &CStr) -> ! {
    unsafe { dm_log(c"[dm] [nvn-mtl] FATAL %s".as_ptr(), message.as_ptr()) };
    std::process::abort()
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Bounds {
    min: u32,
    max: u32,
}

// Accumulate at the native index width. This lets the vectorizer reduce
// sixteen 8-bit or eight 16-bit indices per vector before widening.
#[inline]
unsafe fn extrema<T: Copy + Ord + Into<u32>>(
    p: *const T,
    n: usize,
    mut min: T,
    mut max: T,
) -> Bounds {
    for i in 0..n {
        let x = unsafe { p.add(i).read_unaligned() };
        min = min.min(x);
        max = max.max(x);
    }
    Bounds {
        min: min.into(),
        max: max.into(),
    }
}

unsafe fn scan(p: *const u8, width: i32, count: i32) -> Bounds {
    if count <= 0 {
        return Bounds {
            min: u32::MAX,
            max: 0,
        };
    }
    let n = count as usize;
    unsafe {
        match width {
            1 => extrema(p, n, u8::MAX, 0),
            2 => extrema(p.cast(), n, u16::MAX, 0),
            _ => extrema(p.cast(), n, u32::MAX, 0),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ir_minmax(
    p: *const u8,
    width: i32,
    count: i32,
    min: *mut u32,
    max: *mut u32,
) {
    unsafe {
        let b = scan(p, width, count);
        min.write(b.min);
        max.write(b.max);
    }
}

// A 16-index batch lets the compiler reduce the comparison to one NEON
// mask for either width. Use a scalar tail to avoid any guest overread.
#[inline]
unsafe fn contains<T: Copy + Eq>(mut p: *const T, mut n: usize, target: T) -> bool {
    const N: usize = 16;
    while n >= N {
        let words = unsafe { p.cast::<[T; N]>().read_unaligned() };
        if words.into_iter().fold(false, |hit, x| hit | (x == target)) {
            return true;
        }
        p = unsafe { p.add(N) };
        n -= N;
    }
    (0..n).any(|i| unsafe { p.add(i).read_unaligned() == target })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ix_has_index(p: *const u8, width: i32, count: i32, target: u32) -> i32 {
    if count <= 0 {
        return 0;
    }
    let n = count as usize;
    i32::from(unsafe {
        match width {
            1 => !memchr(p.cast(), target as i32, n).is_null(),
            2 => contains(p.cast(), n, target as u16),
            _ => contains(p.cast(), n, target),
        }
    })
}

#[repr(C)]
struct Key {
    addr: usize,
    count: i32,
    itype: i32,
}

#[repr(C)]
struct Entry {
    bounds: Bounds,
    stamp: u64,
    seen: u64,
    lo: u64,
    bytes: u64,
    span: *const c_void,
    gpu_write: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Node {
    entry: *mut Entry,
    next: u32,
}

#[repr(C)]
struct Storage<T> {
    data: *mut T,
    len: u32,
    cap: u32,
}

impl<T: Copy> Storage<T> {
    fn items(&self) -> &[T] {
        if self.len == 0 {
            return &[];
        }
        unsafe { slice::from_raw_parts(self.data, self.len as usize) }
    }

    fn reserve_one(&mut self, initial: u32, limit: &CStr, oom: &CStr) {
        if self.len < self.cap {
            return;
        }
        let cap = self
            .cap
            .checked_mul(2)
            .unwrap_or_else(|| fatal(limit))
            .max(initial);
        let data = unsafe { realloc(self.data.cast(), cap as usize * size_of::<T>()) };
        if data.is_null() {
            fatal(oom);
        }
        self.data = data.cast();
        self.cap = cap;
    }
}

#[repr(C)]
struct Level {
    map: Map,
    order: Storage<u64>,
}

impl Level {
    // Emptied buckets keep their place so wide writes can walk a sorted
    // range without rebuilding the order on every invalidation.
    fn remember(&mut self, region: u64) {
        let keys = self.order.items();
        let at = if keys.last().is_none_or(|&last| last < region) {
            keys.len()
        } else {
            keys.partition_point(|&key| key < region)
        };
        if keys.get(at) == Some(&region) {
            return;
        }
        self.order.reserve_one(
            64,
            c"index-range region order limit reached",
            c"no memory for the index-range region order",
        );
        unsafe {
            let slot = self.order.data.add(at);
            ptr::copy(slot, slot.add(1), self.order.len as usize - at);
            slot.write(region);
        }
        self.order.len += 1;
    }
}

#[repr(C)]
struct Reverse {
    nodes: Storage<Node>,
    live: u32,
    candidates: u64,
}

fn head(map: &Map, region: &u64) -> u32 {
    unsafe { nvn_hm_get(map, ptr::from_ref(region).cast()) as usize as u32 }
}

fn set_head(map: &mut Map, region: &u64, node: u32) {
    let key = ptr::from_ref(region).cast();
    unsafe {
        if node == 0 {
            nvn_hm_del(map, key);
        } else {
            nvn_hm_put(map, key, node as usize as *mut c_void);
        }
    }
}

impl Reverse {
    // One-based handles remain valid if the storage moves. Zero ends a chain.
    fn push(&mut self, entry: *mut Entry, next: u32) -> u32 {
        self.nodes.reserve_one(
            1024,
            c"index-range reverse index node limit reached",
            c"no memory for the index-range reverse index",
        );
        unsafe {
            self.nodes
                .data
                .add(self.nodes.len as usize)
                .write(Node { entry, next })
        };
        self.nodes.len += 1;
        self.nodes.len
    }

    fn visit(&mut self, map: &mut Map, region: u64, dst: u64, last: u64) {
        let first = head(map, &region);
        if first == 0 {
            return;
        }
        // Slice only the initialized prefix. Nodes and entries survive all
        // visits until clear. Each entry can occur once per bucket.
        let nodes = unsafe { slice::from_raw_parts_mut(self.nodes.data, self.nodes.len as usize) };
        let (mut new_head, mut prev, mut cur) = (first, 0, first);
        while cur != 0 {
            let node = nodes[(cur - 1) as usize];
            let e = unsafe { &mut *node.entry };
            self.candidates = self.candidates.wrapping_add(1);
            if e.gpu_write == 0 && dst < e.lo + e.bytes && last >= e.lo {
                e.gpu_write = 1;
                self.live -= 1;
            }
            // Entries spanning several buckets are invalidated once. Remove
            // their other links lazily when a write next visits those buckets.
            if e.gpu_write == 0 {
                prev = cur;
            } else if prev == 0 {
                new_head = node.next;
            } else {
                nodes[(prev - 1) as usize].next = node.next;
            }
            cur = node.next;
        }
        if new_head != first {
            set_head(map, &region, new_head);
        }
    }
}

#[repr(C)]
struct Cache {
    entries: Map,
    levels: [Level; 2],
    reverse: Reverse,
    checks: u64,
    bad: u64,
}

const _: () = {
    assert!(size_of::<Key>() == 16);
    assert!(size_of::<Entry>() == 56 && offset_of!(Entry, span) == 40);
    assert!(size_of::<Node>() == 16 && size_of::<Level>() == 48);
    assert!(size_of::<Cache>() == 176 && offset_of!(Cache, reverse) == 128);
};

impl Cache {
    fn clear(&mut self) {
        unsafe { nvn_hm_clear(&mut self.entries, Some(free)) };
        for level in &mut self.levels {
            unsafe { nvn_hm_clear(&mut level.map, None) };
            level.order.len = 0;
        }
        self.reverse.nodes.len = 0;
        self.reverse.live = 0;
    }

    fn insert(&mut self, key: &Key, bytes: usize) -> *mut Entry {
        if self.entries.n >= MAX_ENTRIES {
            self.clear();
        }
        let e = unsafe { calloc(1, size_of::<Entry>()).cast::<Entry>() };
        if e.is_null() {
            fatal(c"no memory for the index-range cache");
        }
        let lo = key.addr as u64;
        let last = lo + bytes as u64 - 1;
        unsafe {
            (*e).lo = lo;
            (*e).bytes = bytes as u64;
            nvn_hm_put(&mut self.entries, ptr::from_ref(key).cast(), e.cast());
        }
        let wide = (last >> SHIFTS[0]) - (lo >> SHIFTS[0]) >= SMALL_PAGES;
        let level = &mut self.levels[usize::from(wide)];
        let shift = SHIFTS[usize::from(wide)];
        for region in (lo >> shift)..=(last >> shift) {
            let next = head(&level.map, &region);
            if next == 0 {
                level.remember(region);
            }
            let node = self.reverse.push(e, next);
            set_head(&mut level.map, &region, node);
        }
        self.reverse.live += 1;
        e
    }

    #[cold]
    unsafe fn verify(&mut self, key: &Key, width: i32, cached: Bounds) {
        let actual = unsafe { scan(key.addr as *const u8, width, key.count) };
        self.checks = self.checks.wrapping_add(1);
        if actual == cached {
            return;
        }
        let bad = self.bad;
        self.bad = self.bad.wrapping_add(1);
        if bad < 20 {
            unsafe {
                dm_log(
                    c"[dm] [nvn-mtl] [RED] vertex conversion: the kept index range of %#llx (%d indices) is %u-%u, the indices now %u-%u".as_ptr(),
                    key.addr as u64, key.count, cached.min, cached.max, actual.min, actual.max,
                );
            }
        }
    }

    // The caller already rejected indirect draws, empty or wrapping index
    // ranges and pending writes. A GPU write poisons the entry until clear.
    unsafe fn lookup(
        &mut self,
        key: Key,
        width: i32,
        check: extern "C" fn() -> i32,
    ) -> Option<Bounds> {
        let bytes = key.count as usize * width as usize;
        let p = key.addr as *const u8;
        let mut entry =
            unsafe { nvn_hm_get(&self.entries, ptr::from_ref(&key).cast()).cast::<Entry>() };
        let now = unsafe { nvn_dirty_now() };
        if let Some(e) = unsafe { entry.as_mut() } {
            if e.gpu_write != 0 {
                return None;
            }
            if now == e.seen
                || unsafe { nvn_dirty_since_span(e.span, key.addr, bytes, e.stamp) } == 0
            {
                e.seen = now;
                if check() != 0 {
                    unsafe { self.verify(&key, width, e.bounds) };
                }
                return Some(e.bounds);
            }
        }
        let span = unsafe { nvn_dirty_span(key.addr, bytes) };
        if span.is_null() {
            return None;
        }
        if entry.is_null() {
            entry = self.insert(&key, bytes);
        }
        // Take the stamp, protect the pages, then read. Refreshing an existing
        // dirty range must not insert duplicate nodes into the reverse index.
        let e = unsafe { &mut *entry };
        e.stamp = unsafe { nvn_dirty_now() };
        e.seen = e.stamp;
        unsafe { nvn_dirty_protect(key.addr, bytes) };
        e.span = span;
        e.bounds = unsafe { scan(p, width, key.count) };
        Some(e.bounds)
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_ir_clear(cache: &mut Cache) {
    cache.clear();
}

#[unsafe(no_mangle)]
extern "C" fn feo_ir_gpu_write(cache: &mut Cache, dst: u64, bytes: u64) {
    // Nonempty writes crossing the top of the address space stop there.
    let last = dst.saturating_add(bytes - 1);
    for (level, shift) in cache.levels.iter_mut().zip(SHIFTS) {
        if cache.reverse.live == 0 {
            break;
        }
        if level.map.n == 0 {
            continue;
        }
        let (lo, hi) = (dst >> shift, last >> shift);
        if hi - lo >= SMALL_PAGES {
            let keys = level.order.items();
            let at = keys.partition_point(|&r| r < lo);
            for &region in &keys[at..] {
                if region > hi || cache.reverse.live == 0 {
                    break;
                }
                cache.reverse.visit(&mut level.map, region, dst, last);
            }
        } else {
            for region in lo..=hi {
                cache.reverse.visit(&mut level.map, region, dst, last);
                if cache.reverse.live == 0 {
                    break;
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ir_range(
    cache: &mut Cache,
    key: Key,
    width: i32,
    min: *mut u32,
    max: *mut u32,
    check: extern "C" fn() -> i32,
) -> i32 {
    let Some(bounds) = (unsafe { cache.lookup(key, width, check) }) else {
        return 0;
    };
    unsafe {
        min.write(bounds.min);
        max.write(bounds.max);
    }
    1
}
