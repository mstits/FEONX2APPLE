// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Sparse virtual pools, physical aliases and texture upload tracking.
//! The VM owns the sorted reservations, page tables and mapping journals.
//! Borrow them only under its lock. The published bounds and generations
//! allow ordinary addresses and cache hits to avoid the lock entirely.

use core::{
    cell::{Cell, UnsafeCell},
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr, slice,
    sync::atomic::{
        AtomicI32, AtomicPtr, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

type Arg = *const c_void;
type Hits = unsafe extern "C" fn(u64, u64) -> i32;
type Report = unsafe extern "C" fn(u64, u64);
const PAGE: u64 = 4096;
const MASK: u64 = PAGE - 1;
const LEAF_SHIFT: u32 = 21;
const NOTES: usize = 8192;
const LOG: usize = 4096;

#[repr(C)]
struct Bindings {
    lock: *mut u32,
    pools: *const *const *const Pool,
    count: *const i32,
    oversized: *const i32,
    published: *const AtomicI32,
    sequence: *const AtomicU64,
    min_lo: *const AtomicU64,
    max_hi: *const AtomicU64,
    overlap: *const AtomicU64,
    backing: *const *const Span,
    backing_count: *const i32,
    mapping: *const AtomicU64,
    shadow: *const AtomicU64,
    mapping_notes: *const Note,
    shadow_notes: *const Note,
}

unsafe extern "C" {
    static feo_nvn_sparse_state: Bindings;
    fn feo_nvn_sparse_arm(v: *const Pool, entry: *mut Shadow, lo: u64, hi: u64);
    fn feo_nvn_sparse_written(v: *const Pool, lo: u64, hi: u64);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn nvn_dirty_tracked(a: usize, len: usize) -> i32;
    fn nvn_dirty_since(a: usize, len: usize, stamp: u64) -> i32;
    fn nvn_dirty_since_cached(span: *mut Arg, a: usize, len: usize, stamp: u64) -> i32;
    fn nvn_dirty_protect_sparse(a: usize, len: usize);
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn dm_log(format: *const c_char, ...);
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Span {
    lo: u64,
    hi: u64,
}

#[repr(C)]
struct Mapping {
    lo: u64,
    hi: u64,
    physical: u64,
}

#[repr(C)]
struct Shadow {
    off: u64,
    len: u64,
    // Snapshot and dirty tracking are private to the shadow mapper.
    _tracking: [MaybeUninit<u64>; 13],
}

#[repr(C)]
struct Page {
    physical: *const u8,
    generation: u64,
    live: u32,
    shadow: u32,
    stamp: u64,
}

#[repr(C)]
struct Note {
    generation: u64,
    span: Span,
}

#[repr(C)]
struct Entry {
    off: u64,
    len: u64,
}

#[repr(C)]
struct Pool {
    guest: Arg,
    base: *mut u8,
    len: u64,
    size: u64,
    top: u64,
    page_top: u64,
    nrun: i32,
    taken: i32,
    registered: i32,
    runs: *const Span,
    table: *const *const Page,
    maps: *const Mapping,
    nmaps: usize,
    capacity: usize,
    log: AtomicPtr<Entry>,
    nlog: AtomicU64,
    shadows: *mut Shadow,
    nsh: usize,
    shadow_capacity: usize,
}

const _: () = {
    assert!(size_of::<Pool>() == 144 && offset_of!(Pool, table) == 72);
    assert!(offset_of!(Pool, log) == 104 && offset_of!(Pool, shadows) == 120);
    assert!(size_of::<Page>() == 32 && size_of::<Shadow>() == 120);
    assert!(size_of::<Note>() == 24 && size_of::<Mapping>() == 24);
};

fn state() -> &'static Bindings {
    unsafe { &feo_nvn_sparse_state }
}

// Guest pool_t storage may be unaligned. Only load the vp field. Its
// lifetime covers all users of the guest pool, including lockless log reads.
unsafe fn reservation(pool: Arg) -> *const Pool {
    if pool.is_null() {
        ptr::null()
    } else {
        unsafe { pool.byte_add(24).cast::<*const Pool>().read_unaligned() }
    }
}

unsafe fn view<'a, T>(data: *const T, count: usize) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, count) }
    }
}

fn published() -> bool {
    unsafe { (*state().published).load(Acquire) != 0 }
}

fn outside(lo: u64, hi: u64) -> bool {
    let s = state();
    unsafe {
        let before = (*s.sequence).load(Acquire);
        if before & 1 != 0 {
            return false;
        }
        let min = (*s.min_lo).load(Relaxed);
        let max = (*s.max_hi).load(Relaxed);
        fence(Acquire);
        before == (*s.sequence).load(Relaxed) && (hi <= min || lo >= max)
    }
}

struct Locked(*mut u32);

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) }
    }
}

impl Locked {
    fn acquire() -> Self {
        let lock = state().lock;
        unsafe { os_unfair_lock_lock(lock) };
        Self(lock)
    }

    fn pools(&self) -> &[*const Pool] {
        unsafe { view(*state().pools, *state().count as usize) }
    }

    fn first(&self, addr: u64) -> Option<&Pool> {
        let pools = self.pools();
        let i = pools.partition_point(|&p| unsafe { (*p).addr() + (*p).len <= addr });
        pools.get(i).map(|&p| unsafe { &*p })
    }

    fn intersect(&self, lo: u64, hi: u64) -> Option<&Pool> {
        self.first(lo).filter(|p| p.addr() < hi)
    }

    fn find(&self, a: u64) -> Option<&Pool> {
        self.first(a).filter(|p| p.addr() <= a)
    }

    unsafe fn at(&self, guest: Arg, a: u64) -> Option<&Pool> {
        unsafe { reservation(guest).as_ref() }.filter(|p| p.contains(a))
    }
}

impl Pool {
    fn addr(&self) -> u64 {
        self.base as u64
    }

    fn contains(&self, a: u64) -> bool {
        a >= self.addr() && a - self.addr() < self.size
    }

    fn runs(&self) -> &[Span] {
        unsafe { view(self.runs, self.nrun as usize) }
    }

    fn mappings(&self, lo: u64) -> &[Mapping] {
        let maps = unsafe { view(self.maps, self.nmaps) };
        &maps[maps.partition_point(|m| m.hi <= lo)..]
    }

    fn shadows(&self, lo: u64, hi: u64) -> impl Iterator<Item = (*mut Shadow, u64, u64)> + '_ {
        let first =
            unsafe { view(self.shadows, self.nsh) }.partition_point(|s| s.off + s.len <= lo);
        (first..self.nsh).map_while(move |i| unsafe {
            let p = self.shadows.add(i);
            let off = (*p).off;
            (off < hi).then(|| (p, off.max(lo), hi.min(off + (*p).len)))
        })
    }

    // Physical attribution is ambiguous at pool boundaries and on shadows.
    fn exact(&self, a: u64, end: u64) -> Option<Span> {
        let lo = a.checked_sub(self.addr())?;
        let hi = end - self.addr();
        (hi <= self.size && self.shadows(lo, hi).next().is_none()).then_some(Span { lo, hi })
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_host_readable(a: u64, n: u64) -> i32 {
    if !published() || outside(a, a.saturating_add(n.max(1))) {
        return 1;
    }
    let lock = Locked::acquire();
    let Some(v) = lock.find(a) else { return 1 };
    let mut cursor = a - v.addr();
    if n > v.len - cursor {
        return 0;
    }
    let end = cursor + n;
    for run in v.runs() {
        if cursor >= end || run.lo > cursor {
            break;
        }
        cursor = cursor.max(run.hi);
    }
    i32::from(cursor >= end)
}

#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_alias(lo: u64, hi: u64) -> i32 {
    i32::from(
        hi > lo && published() && !outside(lo, hi) && Locked::acquire().intersect(lo, hi).is_some(),
    )
}

#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32 {
    if hi <= lo || nvn_sparse_gen() == 0 {
        return 0;
    }
    let lock = Locked::acquire();
    let count = unsafe { *state().backing_count };
    if count < 0 || lock.intersect(lo, hi).is_some() {
        return 1;
    }
    let spans = unsafe { view(*state().backing, count as usize) };
    let first = spans.partition_point(|s| s.hi <= lo);
    i32::from(spans.get(first).is_some_and(|s| s.lo < hi))
}

#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_backing_span(a: u64, n: u64) -> u64 {
    let Some(end) = a.checked_add(n) else {
        return 0;
    };
    if a == 0 || n == 0 {
        return 0;
    }
    if !published() || outside(a, end) {
        return a;
    }
    let lock = Locked::acquire();
    let Some(v) = lock.intersect(a, end) else {
        return a;
    };
    let Some(span) = v.exact(a, end) else {
        return 0;
    };
    match v.mappings(span.lo).first() {
        Some(m) if m.lo <= span.lo && m.hi >= span.hi => m.physical + (span.lo - m.lo),
        _ => 0,
    }
}

const SLOTS: usize = 128;
const RUNS: usize = 16;

// Keep the lookup key and bounds together before the run array.
#[repr(C)]
#[derive(Clone, Copy)]
struct Cached {
    generation: u64,
    addr: u64,
    size: u64,
    bounds: Span,
    count: i32,
    runs: [Span; RUNS],
}

thread_local! {
    static OVERLAP: UnsafeCell<[Cached; SLOTS]> = const {
        // Zero-length queries bypass the cache, so zeroed entries never hit.
        UnsafeCell::new(unsafe { core::mem::zeroed() })
    };
    static DIRTY_SPAN: Cell<Arg> = const { Cell::new(ptr::null()) };
}

impl Cached {
    fn slot(a: u64, n: u64) -> usize {
        const MIX: u64 = 0x9e37_79b9_7f4a_7c15;
        (((a >> 12).wrapping_mul(MIX) ^ (n >> 12).wrapping_mul(MIX)) as usize) & (SLOTS - 1)
    }

    fn lookup(&mut self, a: u64, n: u64, generation: u64) {
        if self.generation != generation || self.addr != a || self.size != n {
            self.collect(a, n);
        }
    }

    #[inline(never)]
    fn collect(&mut self, a: u64, n: u64) {
        let lock = Locked::acquire();
        self.generation = unsafe { (*state().overlap).load(Acquire) };
        self.addr = a;
        self.size = n;
        let end = a + n;
        let Some(v) = lock.intersect(a, end) else {
            self.bounds = Span { lo: a, hi: end };
            self.runs[0] = self.bounds;
            self.count = 1;
            return;
        };
        self.count = -1;
        let Some(span) = v.exact(a, end) else { return };
        let mut count = 0;
        self.bounds = Span {
            lo: u64::MAX,
            hi: 0,
        };
        for m in v.mappings(span.lo) {
            if m.lo >= span.hi {
                break;
            }
            let off = m.lo.max(span.lo);
            let lo = m.physical + (off - m.lo);
            let hi = lo + (m.hi.min(span.hi) - off);
            self.bounds.lo = self.bounds.lo.min(lo);
            self.bounds.hi = self.bounds.hi.max(hi);
            if count != 0 && self.runs[count - 1].hi == lo {
                self.runs[count - 1].hi = hi;
            } else if count == RUNS {
                return;
            } else {
                self.runs[count] = Span { lo, hi };
                count += 1;
            }
        }
        self.count = count as i32;
    }

    // A collision always misses for the second range, since a virtual
    // overlap was already ruled out. Keep this copy off the hot stack.
    #[inline(never)]
    fn collision(&mut self, b: u64, nb: u64) -> bool {
        let first = *self;
        self.collect(b, nb);
        first.intersects(self)
    }

    fn intersects(&self, other: &Self) -> bool {
        if other.count < 0 {
            return true;
        }
        if other.count == 0
            || self.bounds.hi <= other.bounds.lo
            || other.bounds.hi <= self.bounds.lo
        {
            return false;
        }
        self.runs.iter().take(self.count as usize).any(|a| {
            other
                .runs
                .iter()
                .take(other.count as usize)
                .any(|b| a.lo < b.hi && b.lo < a.hi)
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_ranges_overlap(a: u64, na: u64, b: u64, nb: u64) -> i32 {
    if na == 0 || nb == 0 {
        return 0;
    }
    let (Some(a1), Some(b1)) = (a.checked_add(na), b.checked_add(nb)) else {
        return 1;
    };
    if a < b1 && b < a1 {
        return 1;
    }
    if !published() || (outside(a, a1) && outside(b, b1)) {
        return 0;
    }
    let generation = unsafe { (*state().overlap).load(Acquire) };
    let i = Cached::slot(a, na);
    let j = Cached::slot(b, nb);
    // No callbacks while borrowed. Copy the first entry only on a collision.
    OVERLAP.with(|cell| {
        let cache = unsafe { &mut *cell.get() };
        cache[i].lookup(a, na, generation);
        if cache[i].count <= 0 {
            return i32::from(cache[i].count < 0);
        }
        if i == j {
            return i32::from(cache[i].collision(b, nb));
        }
        cache[j].lookup(b, nb, generation);
        i32::from(cache[i].intersects(&cache[j]))
    })
}

impl Pool {
    // Each leaf covers 512 guest pages. A null leaf represents a 2 MiB hole.
    fn leaf(&self, off: u64) -> *const Page {
        unsafe { *self.table.add((off >> LEAF_SHIFT) as usize) }
    }

    fn memory(&self, off: u64, page: &Page) -> *const u8 {
        if page.shadow != 0 && !page.physical.is_null() {
            self.base.wrapping_add((off & !MASK) as usize)
        } else {
            page.physical
        }
    }

    fn page(&self, off: u64) -> *const u8 {
        if off >= self.size {
            return ptr::null();
        }
        let leaf = self.leaf(off);
        if leaf.is_null() {
            return ptr::null();
        }
        self.memory(off, unsafe { &*leaf.add(((off >> 12) & 511) as usize) })
    }

    // Visit present leaves in ascending order, including their unmapped
    // entries. A new mapping generation can belong to an unmapped page.
    #[inline]
    fn visit(&self, from: u64, end: u64, mut stop: impl FnMut(u64, &Page) -> bool) -> bool {
        let mut at = from & !MASK;
        while at < end {
            let leaf = self.leaf(at);
            let limit = end.min(((at >> LEAF_SHIFT) + 1) << LEAF_SHIFT);
            if leaf.is_null() {
                at = limit;
                continue;
            }
            while at < limit {
                let page = unsafe { &*leaf.add(((at >> 12) & 511) as usize) };
                if stop(at, page) {
                    return true;
                }
                at += PAGE;
            }
        }
        false
    }

    // Report contiguous physical runs. Buffer writes and alias queries
    // include only the requested bytes. Dirty tracking uses complete pages.
    // A newer generation or shadow write stops before flushing a pending run.
    #[inline]
    fn walk<const CLIP: bool>(
        &self,
        a: u64,
        n: u64,
        generation: u64,
        stamp: u64,
        mut report: impl FnMut(u64, u64) -> bool,
    ) -> bool {
        let off = a - self.addr();
        let end = off.wrapping_add(n);
        let mut run = Span::default();
        self.visit(off, end.min(self.size), |at, page| {
            if page.generation > generation {
                return true;
            }
            if page.physical.is_null() {
                return false;
            }
            if page.shadow != 0 {
                return page.stamp > stamp;
            }
            let first = if CLIP { off.saturating_sub(at) } else { 0 };
            let last = if CLIP { PAGE.min(end - at) } else { PAGE };
            run.append(page.physical as u64 + first, last - first, &mut report)
        }) || run.flush(report)
    }
}

impl Span {
    fn flush(self, mut report: impl FnMut(u64, u64) -> bool) -> bool {
        self.lo != 0 && report(self.lo, self.hi - self.lo)
    }

    fn append(&mut self, addr: u64, len: u64, report: impl FnMut(u64, u64) -> bool) -> bool {
        if self.hi == addr {
            self.hi += len;
            false
        } else {
            let stop = self.flush(report);
            self.lo = addr;
            self.hi = addr + len;
            stop
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_pool(pool: Arg) -> i32 {
    i32::from(!unsafe { reservation(pool) }.is_null())
}

#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_gen() -> u64 {
    unsafe { (*state().mapping).load(SeqCst) }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_shadow_gen() -> u64 {
    unsafe { (*state().shadow).load(SeqCst) }
}

// Always advance the cursor, including when a journal wrapped and the
// caller must conservatively invalidate every texture.
unsafe fn read_notes(
    current: *const AtomicU64,
    ring: *const Note,
    seen: *mut u64,
    out: *mut Span,
    max: i32,
) -> i32 {
    let _lock = Locked::acquire();
    let now = unsafe { (*current).load(SeqCst) };
    let prev = unsafe { seen.replace(now) };
    let count = now.wrapping_sub(prev);
    if count > max as u64 || count > NOTES as u64 {
        return -1;
    }
    for i in 0..count as usize {
        let generation = prev.wrapping_add(i as u64 + 1);
        let note = unsafe { &*ring.add(generation as usize % NOTES) };
        if note.generation != generation {
            return -1;
        }
        unsafe { out.add(i).write(note.span) };
    }
    count as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_notes(seen: *mut u64, out: *mut Span, max: i32) -> i32 {
    unsafe { read_notes(state().mapping, state().mapping_notes, seen, out, max) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_shadow_notes(seen: *mut u64, out: *mut Span, max: i32) -> i32 {
    unsafe { read_notes(state().shadow, state().shadow_notes, seen, out, max) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_shadow_since(pool: Arg, a: u64, n: u64, stamp: u64) -> i32 {
    if n == 0 {
        return 0;
    }
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 0;
    };
    let off = a - v.addr();
    let end = off.saturating_add(n).min(v.size);
    i32::from(
        v.shadows(off, end)
            .any(|(_, lo, hi)| v.visit(lo, hi, |_, p| p.shadow != 0 && p.stamp > stamp)),
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_backing_hits(pool: Arg, a: u64, n: u64, hits: Hits) -> i32 {
    // The initial virtual check covers shadow pages omitted by walk().
    if unsafe { hits(a, n) } != 0 {
        return 1;
    }
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 1;
    };
    i32::from(v.walk::<true>(a, n, u64::MAX, u64::MAX, |lo, size| unsafe {
        hits(lo, size) != 0
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_backing_address_hits(a: u64, n: u64, hits: Hits) -> i32 {
    if n == 0 || !published() || outside(a, a.saturating_add(n)) {
        return 0;
    }
    let lock = Locked::acquire();
    let Some(v) = lock.first(a) else { return 0 };
    let Some(off) = a.checked_sub(v.addr()) else {
        return i32::from(n > v.addr() - a);
    };
    i32::from(
        n > v.len - off
            || v.shadows(off, off + n).next().is_some()
            || v.walk::<true>(a, n, u64::MAX, u64::MAX, |lo, size| unsafe {
                hits(lo, size) != 0
            }),
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_buffer_write_ranges(a: u64, n: u64, note: Report) {
    if n == 0 {
        return;
    }
    if published() {
        let lock = Locked::acquire();
        // An oversized pool can extend past the reservation used for lookup.
        let found = if unsafe { *state().oversized } != 0 {
            lock.pools()
                .iter()
                .map(|&p| unsafe { &*p })
                .find(|p| p.contains(a))
        } else {
            lock.find(a).filter(|p| p.contains(a))
        };
        if let Some(v) = found {
            let off = a - v.addr();
            let end = off.saturating_add(n).min(v.size);
            let mut shadowed = false;
            for (entry, lo, hi) in v.shadows(off, end) {
                unsafe { feo_nvn_sparse_arm(v, entry, lo, hi) };
                shadowed = true;
            }
            if shadowed {
                unsafe {
                    feo_nvn_sparse_written(v, off, end);
                    note(a, n);
                }
            }
            v.walk::<true>(a, n, u64::MAX, u64::MAX, |lo, size| {
                unsafe { note(lo, size) };
                false
            });
            return;
        }
    }
    unsafe { note(a, n) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_since(
    pool: Arg,
    a: u64,
    n: u64,
    generation: u64,
    stamp: u64,
) -> i32 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 1;
    };
    DIRTY_SPAN.with(|span| {
        i32::from(v.walk::<false>(a, n, generation, stamp, |lo, size| unsafe {
            nvn_dirty_since_cached(span.as_ptr(), lo as usize, size as usize, stamp) != 0
        }))
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_dirty_info(
    pool: Arg,
    a: u64,
    n: u64,
    generation: u64,
    stamp: u64,
    out: *mut u32,
) -> i32 {
    // Mapped, remapped, shadow-written, physically written and untracked.
    let counts = unsafe { &mut *out.cast::<[u32; 5]>() };
    *counts = [0; 5];
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 0;
    };
    let off = a - v.addr();
    let mut span = ptr::null();
    v.visit(off, off.wrapping_add(n).min(v.size), |_, p| {
        counts[1] += u32::from(p.generation > generation);
        if !p.physical.is_null() {
            counts[0] += 1;
            let addr = p.physical as usize;
            if p.shadow != 0 {
                counts[2] += u32::from(p.stamp > stamp);
            } else if unsafe { nvn_dirty_tracked(addr, PAGE as usize) } == 0 {
                counts[4] += 1;
            } else if unsafe { nvn_dirty_since_cached(&mut span, addr, PAGE as usize, stamp) } != 0
            {
                counts[3] += 1;
            }
        }
        false
    });
    1
}

unsafe fn protect<const TRACK: bool>(pool: Arg, a: u64, n: u64) -> i32 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 1;
    };
    let mut tracked = true;
    v.walk::<false>(a, n, u64::MAX, u64::MAX, |lo, size| {
        unsafe {
            nvn_dirty_protect_sparse(lo as usize, size as usize);
            if TRACK {
                tracked &= nvn_dirty_tracked(lo as usize, size as usize) != 0;
            }
        }
        false
    });
    i32::from(tracked)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_protect(pool: Arg, a: u64, n: u64) -> i32 {
    unsafe { protect::<true>(pool, a, n) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_protect_tile(pool: Arg, a: u64, n: u64) {
    unsafe { protect::<false>(pool, a, n) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_mapped(pool: Arg, a: u64, n: u64) -> i32 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 0;
    };
    let off = a - v.addr();
    let mut at = off & !MASK;
    let end = off.wrapping_add(n);
    while at < end {
        if v.page(at).is_null() {
            return 0;
        }
        at += PAGE;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_pages(pool: Arg, a: u64, n: u64, out: *mut *const u8) -> i32 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 0;
    };
    let off = a - v.addr();
    for i in 0..n >> 12 {
        unsafe { out.add(i as usize).write(v.page(off + i * PAGE)) };
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn nvn_vpool_mapped_span(a: u64) -> u64 {
    if !published() {
        return 0;
    }
    Locked::acquire()
        .find(a)
        .map_or(0, |v| v.page_top.saturating_sub(a - v.addr()))
}

// C and Metal own and free the returned arrays.
fn allocate<T>(count: usize, error: &'static core::ffi::CStr) -> *mut T {
    let p = unsafe { calloc(count, size_of::<T>()) };
    if p.is_null() {
        unsafe { dm_log(error.as_ptr()) };
        std::process::abort();
    }
    p.cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_buffer_pages(
    a: u64,
    n: *mut u64,
    direct_end: u64,
) -> *mut *const u8 {
    if !published() {
        return ptr::null_mut();
    }
    let lock = Locked::acquire();
    let Some(v) = lock.find(a) else {
        return ptr::null_mut();
    };
    let off = a - v.addr();
    if off >= v.page_top {
        return ptr::null_mut();
    }
    let size = unsafe { (*n).min(v.page_top - off) };
    unsafe {
        *n = size;
    }
    if size <= direct_end {
        return ptr::null_mut();
    }
    let start = off & !MASK;
    let end = off + size;
    let count = (end - start).div_ceil(PAGE);
    let mut pages: *mut *const u8 = ptr::null_mut();
    let mut runs = v.runs();
    v.visit(off + direct_end, end, |at, page| {
        if !page.physical.is_null() {
            if pages.is_null() {
                pages = allocate(
                    count as usize,
                    c"[dm] FATAL sparse storage page table allocation failed",
                );
            }
            while runs.first().is_some_and(|r| r.hi <= at) {
                runs = &runs[1..];
            }
            let memory = if runs.first().is_some_and(|r| r.lo <= at) {
                v.base.wrapping_add(at as usize).cast_const()
            } else {
                page.physical
            };
            unsafe { pages.add(((at - start) >> 12) as usize).write(memory) };
        }
        false
    });
    pages
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_tile_phys(pool: Arg, a: u64) -> *const u8 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return ptr::null();
    };
    let off = a - v.addr();
    if off & 0xffff != 0 || v.size - off < 65536 {
        return ptr::null();
    }
    // A 64 KiB aligned tile lies wholly within one 2 MiB leaf.
    let leaf = v.leaf(off);
    if leaf.is_null() {
        return ptr::null();
    }
    let tile = unsafe { view(leaf.add(((off >> 12) & 511) as usize), 16) };
    let first = v.memory(off, &tile[0]);
    if first.is_null() {
        return ptr::null();
    }
    for (index, page) in tile.iter().enumerate().skip(1) {
        let delta = index * PAGE as usize;
        if v.memory(off + delta as u64, page) != first.wrapping_add(delta) {
            return ptr::null();
        }
    }
    first
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_copy(pool: Arg, dst: *mut u8, a: u64, n: u64) -> u64 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        drop(lock);
        if n != 0 {
            unsafe { dst.write_bytes(0, n as usize) };
        }
        return n;
    };
    let off = a - v.addr();
    let mut missed = 0;
    let mut copied = 0;
    while copied < n {
        let at = off + copied;
        let skip = at & MASK;
        let len = (PAGE - skip).min(n - copied);
        let src = v.page(at);
        let target = unsafe { dst.add(copied as usize) };
        if src.is_null() {
            unsafe { target.write_bytes(0, len as usize) };
            missed += len;
        } else {
            unsafe { ptr::copy_nonoverlapping(src.add(skip as usize), target, len as usize) };
        }
        copied += len;
    }
    missed
}

// Texture buffers retain the destination's old contents across holes.
// A null destination queries presence or the last mapped byte alone.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_copy_tbuf(
    pool: Arg,
    a: u64,
    n: u64,
    dst: *mut u8,
    mapped_end: *mut u64,
) -> i32 {
    if !mapped_end.is_null() {
        unsafe { *mapped_end = 0 };
    }
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return 0;
    };
    if n == 0 {
        return 0;
    }
    let off = a - v.addr();
    let end = off.saturating_add(n).min(v.size);
    let mut last = 0;
    v.visit(off, end, |at, p| {
        if p.physical.is_null() {
            return false;
        }
        last = (at + PAGE).min(end) - off;
        if dst.is_null() {
            return mapped_end.is_null();
        }
        let pos = at.saturating_sub(off);
        let skip = off.saturating_sub(at);
        unsafe {
            ptr::copy_nonoverlapping(
                v.memory(at, p).add(skip as usize),
                dst.add(pos as usize),
                (last - pos) as usize,
            )
        };
        false
    });
    drop(lock);
    if !mapped_end.is_null() {
        unsafe { *mapped_end = last };
    }
    i32::from(last != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_log_seq(pool: Arg) -> u64 {
    let p = unsafe { reservation(pool) };
    if p.is_null() {
        return 0;
    }
    // Only these two fields can be borrowed without the VM lock. Publish
    // the lazy allocation once, then pay one acquire load per journal field.
    let log = unsafe { &(*p).log };
    if log.load(Acquire).is_null() {
        let _lock = Locked::acquire();
        if log.load(Relaxed).is_null() {
            log.store(
                allocate(LOG, c"[dm] FATAL sparse pool change log allocation failed"),
                Release,
            );
        }
    }
    unsafe { (*p).nlog.load(Acquire) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_log_read(
    pool: Arg,
    seq: *mut u64,
    out: *mut Span,
    max: i32,
) -> i32 {
    let _lock = Locked::acquire();
    let Some(v) = (unsafe { reservation(pool).as_ref() }) else {
        unsafe { *seq = 0 };
        return -1;
    };
    let log = v.log.load(Relaxed);
    let end = v.nlog.load(Relaxed);
    let start = unsafe { seq.replace(end) };
    let count = end.wrapping_sub(start);
    if log.is_null() || count > LOG as u64 || count > max as u64 {
        return -1;
    }
    for (i, k) in (start..end).enumerate() {
        let entry = unsafe { &*log.add(k as usize % LOG) };
        let lo = v.addr() + entry.off;
        unsafe {
            out.add(i).write(Span {
                lo,
                hi: lo + entry.len,
            })
        };
    }
    // The journal iterates start..end even when the unsigned distance wraps.
    end.saturating_sub(start) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_sparse_tile_state(
    pool: Arg,
    a: u64,
    n: u64,
    generation: u64,
    stamp: u64,
) -> i32 {
    let lock = Locked::acquire();
    let Some(v) = (unsafe { lock.at(pool, a) }) else {
        return -1;
    };
    let off = a - v.addr();
    let end = off.wrapping_add(n);
    let pages = end.saturating_sub(off & !MASK).div_ceil(PAGE);
    let mut mapped = 0;
    let mut changed = false;
    let mut run = Span::default();
    let dirty =
        |lo: u64, size: u64| unsafe { nvn_dirty_since(lo as usize, size as usize, stamp) != 0 };
    v.visit(off, end.min(v.size), |_, p| {
        changed |= p.generation > generation;
        if !p.physical.is_null() {
            mapped += 1;
            if p.shadow != 0 {
                changed |= p.stamp > stamp;
            } else if !changed {
                changed = run.append(p.physical as u64, PAGE, dirty);
            }
        }
        false
    });
    changed = changed || run.flush(dirty);
    i32::from(mapped == pages) | (i32::from(changed) << 1)
}
