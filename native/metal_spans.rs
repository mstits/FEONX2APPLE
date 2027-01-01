// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Resolve Metal memory pools under the renderer's pool lock. A lookup can
//! request an allocation, but no Rust reference survives that operation.
//! Metal may resize or compact the pool list before returning the new slot.

use core::{
    ffi::c_void,
    ptr::{self, null_mut},
    slice,
    sync::atomic::{
        AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{Relaxed, Release, SeqCst},
    },
};

type Object = *const c_void;
pub(crate) const UNKNOWN: u64 = u64::MAX;
pub(crate) const STRIDE: u64 = 1 << 24;
pub(crate) const VIRTUAL: u32 = 0x200;
pub(crate) const WHOLE: i32 = 0;
pub(crate) const END: i32 = 1;
pub(crate) const SHORT: i32 = 2;
pub(crate) const SPAN: i32 = 3;
const RUNS: u64 = 1024;

#[repr(C)]
pub(crate) struct Pool {
    pub(crate) lo: u64,
    pub(crate) hi: u64,
    pub(crate) base: u64,
    pub(crate) buffer: Object,
    pub(crate) gpu: u64,
    pub(crate) key: Object,
    pub(crate) resident: i32,
    pub(crate) born: u64,
    pub(crate) end: u64,
    pub(crate) reach: i32,
    pub(crate) texture_reads: u32,
    pub(crate) other: u32,
    pub(crate) len: u64,
    pub(crate) flags: u32,
    pub(crate) skip: i32,
}

impl Pool {
    fn virtual_pool(&self) -> bool {
        self.flags & VIRTUAL != 0
    }

    fn contains(&self, lo: u64, hi: u64) -> bool {
        self.lo <= lo && hi <= self.hi
    }
}

#[repr(C)]
pub(crate) struct Big {
    pub(crate) lo: u64,
    pub(crate) hi: u64,
    pub(crate) base: u64,
    pub(crate) end: u64,
    pub(crate) mem: Object,
    pub(crate) chunks: *mut i32,
    pub(crate) full: i32,
    pub(crate) has_chunks: i32,
    pub(crate) flags: u32,
}

impl Big {
    // The caller has already located the pool containing address. Both
    // stride entries and full store the corresponding pool slot plus one.
    fn slot(&self, address: u64) -> i32 {
        if self.full != 0 {
            self.full - 1
        } else {
            let k = (address - self.base) / STRIDE;
            unsafe { *self.chunks.add(k as usize) - 1 }
        }
    }
}

#[repr(C)]
pub(crate) struct Registry {
    pub(crate) table: *mut c_void,
    pub(crate) count: *const usize,
    pub(crate) mirror: *const AtomicUsize,
}

#[repr(C)]
struct Run {
    generation: u64,
    lo: u64,
    hi: u64,
    buffer: Object,
}

// The pointers below refer to the renderer globals themselves, including
// across teardown and reinitialization. The renderer still owns all arrays.
#[repr(C)]
pub(crate) struct State {
    pub(crate) pools: *mut *mut Pool,
    pub(crate) count: *mut i32,
    pub(crate) last: *mut i32,
    pub(crate) spans: *mut i32,
    pub(crate) order: *const *const i32,
    pub(crate) max_hi: *const *const u64,
    pub(crate) sort: unsafe extern "C" fn(),
    pub(crate) first: unsafe extern "C" fn(u64) -> i32,
    pub(crate) big: *mut Big,
    pub(crate) nbig: *mut i32,
    pub(crate) vbuf: Registry,
    pub(crate) bbuf: Registry,
    pub(crate) vtex: Registry,
    pub(crate) generation: *const AtomicU64,
    pub(crate) buffer_generation: *const AtomicU64,
    pub(crate) mu: *mut u32,
    pub(crate) leaf: *mut u32,
    pub(crate) touch: unsafe extern "C" fn(u64, u64) -> i32,
    pub(crate) unmap: unsafe extern "C" fn(u64, u64),
    notes: *mut Run,
    pub(crate) sequence: *const AtomicU64,
    pub(crate) valid: *mut i32,
    pub(crate) resident: *mut i32,
    pub(crate) chunked: *const AtomicU32,
    pub(crate) large_count: *const AtomicU32,
    pub(crate) before_remove: unsafe extern "C" fn(i32, i32),
    pub(crate) skippable: unsafe extern "C" fn(*const Pool) -> i32,
}

unsafe extern "C" {
    static feo_spans: State;
    fn free(p: *mut c_void);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn vrange_put(t: *mut c_void, key: u64, pool: Object, lo: u64, hi: u64) -> i32;
    fn vrange_del(t: *mut c_void, key: u64, lo: *mut u64, hi: *mut u64) -> i32;
    fn vrange_drop_pool(t: *mut c_void, pool: Object) -> i32;
    fn vrange_drop_range(t: *mut c_void, lo: u64, hi: u64) -> i32;
    fn vrange_covers(t: Object, lo: u64, hi: u64) -> i32;
    fn vrange_find_max_ex(t: Object, addr: u64, lo: *mut u64, hi: *mut u64, min: *mut u64) -> i32;
}

pub(crate) fn state() -> &'static State {
    unsafe { &feo_spans }
}

pub(crate) struct Guard(*mut u32);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}

pub(crate) fn lock(mu: *mut u32) -> Guard {
    unsafe { os_unfair_lock_lock(mu) };
    Guard(mu)
}

pub(crate) const MAKE_FULL: i32 = -2;
pub(crate) const MAKE_CHUNK: i32 = -3;
pub(crate) const MAKE_SPAN: i32 = -4;
const BOUNDED_BIG: i32 = 1;
const EXPLICIT_SPAN: i32 = 2;
const RAW_VIRTUAL: i32 = 3;
const CLIPPED_BUFFER: i32 = 4;
const MAPPED_BUFFER: i32 = 5;

#[repr(C)]
#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) big: *mut Big,
    pub(crate) lo: u64,
    pub(crate) hi: u64,
    pub(crate) end: u64,
    pub(crate) min_lo: u64,
    pub(crate) old: i32,
    pub(crate) cache: i32,
}

const _: () = {
    assert!(size_of::<State>() == 264 && size_of::<Plan>() == 48);
    assert!(size_of::<Pool>() == 104 && size_of::<Big>() == 64);
    assert!(size_of::<Run>() == 32);
};

struct View<'a> {
    pools: &'a [Pool],
    big: &'a [Big],
}

#[derive(Default)]
struct Bounds {
    lo: u64,
    hi: u64,
    min: u64,
}

impl Registry {
    fn empty(&self) -> bool {
        unsafe { &*self.mirror }.load(Relaxed) == 0
    }

    fn publish(&self) {
        unsafe { (*self.mirror).store(*self.count, Relaxed) };
    }

    fn find(&self, address: u64) -> Option<Bounds> {
        let mut b = Bounds::default();
        let found =
            unsafe { vrange_find_max_ex(self.table, address, &mut b.lo, &mut b.hi, &mut b.min) };
        (found != 0).then_some(b)
    }
}

fn big_bound(addr: u64, lo: u64, hi: u64) -> Option<(u64, u64)> {
    let s = state();
    if s.bbuf.empty() {
        return None;
    }
    let b = {
        let _guard = lock(s.leaf);
        s.bbuf.find(addr)?
    };
    let start = lo.max(b.lo);
    let end = hi.min(b.hi);
    (end > addr && (start > lo || end < hi)).then_some((start, end))
}

fn range_end(addr: u64, len: u64) -> Option<u64> {
    addr.checked_add(if len == UNKNOWN { 1 } else { len.max(1) })
}

impl<'a> View<'a> {
    // Caller holds g_mu. The optional sort reallocates only the index
    // arrays, never either of the tables borrowed by the view.
    unsafe fn current(s: &'a State) -> Self {
        unsafe {
            let pools = if *s.count == 0 {
                &[]
            } else {
                slice::from_raw_parts(*s.pools, *s.count as usize)
            };
            Self {
                pools,
                big: slice::from_raw_parts(s.big, *s.nbig as usize),
            }
        }
    }

    fn containing(&self, addr: u64) -> Option<&Big> {
        self.big.iter().find(|b| b.lo <= addr && addr < b.hi)
    }

    fn ordered(&self, addr: u64) -> (&[i32], usize) {
        let s = state();
        unsafe { (s.sort)() };
        if self.pools.is_empty() {
            return (&[], 0);
        }
        let order = unsafe { slice::from_raw_parts(*s.order, self.pools.len()) };
        let end = order.partition_point(|&id| self.pools[id as usize].lo <= addr);
        (order, end)
    }

    // Try the last hit first. Once the prefix maximum drops below the
    // exclusive end no earlier entry can cover the requested bytes.
    fn held(&self, addr: u64, len: u64, skip_span: bool) -> i32 {
        let Some(end) = range_end(addr, len) else {
            return -1;
        };
        let last = state().last;
        let cached = unsafe { *last };
        if let Some(p) = self.pools.get(cached as usize)
            && (!skip_span || p.reach != SPAN)
            && p.contains(addr, end)
        {
            return cached;
        }
        let (order, upper) = self.ordered(addr);
        for k in (0..upper).rev() {
            if unsafe { *(*state().max_hi).add(k) } < end {
                break;
            }
            let id = order[k];
            let p = &self.pools[id as usize];
            if (!skip_span || p.reach != SPAN) && p.hi >= end {
                unsafe { *last = id };
                return id;
            }
        }
        -1
    }

    // Resident spans can overlap base segments. Ignore those overlays
    // while walking the maximal contiguous run of mapped virtual bases.
    fn contiguous(&self, addr: u64) -> Option<(i32, u64, u64)> {
        let (order, upper) = self.ordered(addr);
        let base = |id: &i32| self.pools[*id as usize].reach != SPAN;
        let pos = order[..upper].iter().rposition(base)?;
        let id = order[pos];
        let p = &self.pools[id as usize];
        if p.hi <= addr || !p.virtual_pool() {
            return None;
        }
        let (mut lo, mut hi) = (p.lo, p.hi);
        for &i in order[..pos].iter().rev() {
            let p = &self.pools[i as usize];
            if p.reach == SPAN {
                continue;
            }
            if !p.virtual_pool() || p.hi != lo {
                break;
            }
            lo = p.lo;
        }
        for &i in &order[pos + 1..] {
            let p = &self.pools[i as usize];
            if p.reach == SPAN {
                continue;
            }
            if !p.virtual_pool() || p.lo != hi {
                break;
            }
            hi = p.hi;
        }
        Some((id, lo, hi))
    }

    fn resident_span(&self, lo: u64, hi: u64) -> Option<i32> {
        if unsafe { *state().spans } == 0 {
            return None;
        }
        self.pools
            .iter()
            .position(|p| p.reach == SPAN && p.resident != 0 && p.contains(lo, hi))
            .map(|i| i as i32)
    }

    fn large_lookup(&self, big: &Big, addr: u64, len: u64, plan: &mut Plan) -> i32 {
        // Publish a pointer from the original mutable table, never from the
        // temporary read-only view used by this lookup.
        let slot = unsafe { ptr::from_ref(big).offset_from(self.big.as_ptr()) };
        plan.big = unsafe { state().big.offset(slot) };
        let end = if len == UNKNOWN {
            if big.full != 0 {
                return big.full - 1;
            }
            let Some((lo, hi)) = big_bound(addr, big.lo, big.hi) else {
                return MAKE_FULL;
            };
            plan.cache = BOUNDED_BIG;
            plan.min_lo = lo;
            plan.hi = hi;
            hi
        } else {
            let Some(end) = range_end(addr, len) else {
                return -1;
            };
            if end > big.hi {
                return -1;
            }
            if big.full != 0 {
                return big.full - 1;
            }
            end
        };
        let old = big.slot(addr);
        if old >= 0 && self.pools[old as usize].end >= end {
            return old;
        }
        // Round to the next stride and wire one additional stride. Keep
        // the renderer's wrap check for the last stride near UINT64_MAX.
        let lo = big.base + (addr - big.base) / STRIDE * STRIDE;
        let rounded = end.wrapping_add(STRIDE - 1) & !(STRIDE - 1);
        let limit = rounded.wrapping_add(STRIDE);
        plan.old = old;
        plan.lo = lo;
        plan.end = if limit < lo {
            big.end
        } else {
            limit.min(big.end)
        };
        MAKE_CHUNK
    }

    fn resolve(&self, addr: u64, len: u64, plan: &mut Plan) -> i32 {
        if let Some(big) = self.containing(addr) {
            return self.large_lookup(big, addr, len, plan);
        }
        let bi = self.held(addr, 1, true);
        if bi >= 0 && !self.pools[bi as usize].virtual_pool() {
            return if range_end(addr, len).is_some_and(|end| end <= self.pools[bi as usize].hi) {
                bi
            } else {
                self.held(addr, len, true)
            };
        }
        let Some((id, lo, hi)) = self.contiguous(addr) else {
            return self.held(addr, len, false);
        };
        let base = &self.pools[id as usize];
        if len == UNKNOWN {
            // Never cache the head of a split mesh against a buffer
            // covering only its tail. Every alias must fit for whole_ord.
            if let Some(b) = state().vbuf.find(addr) {
                plan.lo = b.lo.max(lo);
                plan.hi = b.hi.min(hi);
                plan.min_lo = b.min;
                plan.cache = if b.min >= lo && b.hi <= hi {
                    MAPPED_BUFFER
                } else {
                    CLIPPED_BUFFER
                };
            } else {
                plan.lo = addr;
                plan.hi = hi;
                plan.cache = RAW_VIRTUAL;
            }
            plan.end = hi;
            if base.contains(plan.lo, plan.hi) {
                if base.resident == 0
                    && let Some(span) = self.resident_span(plan.lo, plan.hi)
                {
                    return span;
                }
                return id;
            }
        } else {
            let Some(end) = range_end(addr, len) else {
                return -1;
            };
            if end > hi {
                return -1;
            }
            if end <= base.hi {
                if base.resident == 0
                    && let Some(span) = self.resident_span(addr, end)
                {
                    plan.cache = EXPLICIT_SPAN;
                    return span;
                }
                return id;
            }
            plan.lo = addr;
            plan.hi = end;
            if let Some(b) = state().vbuf.find(addr)
                && b.lo <= addr
                && b.hi >= end
            {
                plan.lo = lo.max(b.lo);
                plan.hi = hi.min(b.hi);
            }
            plan.cache = EXPLICIT_SPAN;
        }
        MAKE_SPAN
    }

    fn wired(&self, mut addr: u64, hi: u64) -> u64 {
        let mut total = 0u64;
        while addr < hi {
            let (end, resident) = if let Some(b) = self.containing(addr) {
                let slot = b.slot(addr);
                let end = if b.full != 0 {
                    b.hi
                } else {
                    let stride = (addr - b.base) / STRIDE + 1;
                    b.hi.min(b.base.wrapping_add(stride.wrapping_mul(STRIDE)))
                };
                (
                    end.min(hi),
                    slot >= 0 && self.pools[slot as usize].resident != 0,
                )
            } else {
                let id = self.held(addr, 1, true);
                if id < 0 {
                    break;
                }
                let p = &self.pools[id as usize];
                let end = hi.min(p.hi);
                if p.resident == 0
                    && p.virtual_pool()
                    && let Some(i) = self.resident_span(addr, addr + 1)
                {
                    (end.min(self.pools[i as usize].hi), true)
                } else {
                    (end, p.resident != 0)
                }
            };
            if resident {
                total = total.wrapping_add(end.wrapping_sub(addr));
            }
            if end <= addr {
                break;
            }
            addr = end;
        }
        total
    }
}

// These private renderer entry points require g_mu on entry.
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_held(addr: u64, len: u64) -> i32 {
    unsafe { View::current(state()) }.held(addr, len, false)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_held_base(addr: u64, len: u64) -> i32 {
    unsafe { View::current(state()) }.held(addr, len, true)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_peek(addr: u64) -> i32 {
    let view = unsafe { View::current(state()) };
    match view.containing(addr) {
        Some(b) => b.slot(addr),
        None => view.held(addr, 1, true),
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_wired_bytes_locked(lo: u64, hi: u64) -> u64 {
    unsafe { View::current(state()) }.wired(lo, hi)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_span_resolve(addr: u64, len: u64, plan: *mut Plan) -> i32 {
    let mut result = Plan::default();
    let id = unsafe { View::current(state()) }.resolve(addr, len, &mut result);
    unsafe { plan.write(result) };
    id
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_span_cache(
    plan: &Plan,
    id: i32,
    lo: *mut u64,
    hi: *mut u64,
    reach: *mut i32,
    whole: *mut i32,
) {
    let p = unsafe { &*(*state().pools).add(id as usize) };
    let (start, end, kind, complete) = match plan.cache {
        BOUNDED_BIG => (
            plan.min_lo.max(p.lo),
            plan.hi.min(p.hi),
            END,
            plan.min_lo >= p.lo && plan.hi <= p.end,
        ),
        EXPLICIT_SPAN => (p.lo, p.hi, SHORT, false),
        RAW_VIRTUAL => (
            p.lo,
            p.hi,
            if p.hi == plan.end { END } else { SHORT },
            false,
        ),
        _ => (
            plan.lo,
            plan.hi,
            END,
            plan.cache == MAPPED_BUFFER && plan.min_lo >= p.lo && plan.hi <= p.hi,
        ),
    };
    unsafe {
        if !lo.is_null() && !hi.is_null() && !reach.is_null() {
            lo.write(start);
            hi.write(end);
            reach.write(kind);
        }
        if plan.cache != EXPLICIT_SPAN && !whole.is_null() {
            whole.write(complete.into());
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_addr_known(addr: u64, len: u64) -> i32 {
    let _guard = lock(state().mu);
    let v = unsafe { View::current(state()) };
    let fits = |hi| len == UNKNOWN || addr.checked_add(len).is_some_and(|end| end <= hi);
    if let Some(big) = v.containing(addr) {
        return fits(big.hi).into();
    }
    (v.held(addr, len, true) >= 0 || v.contiguous(addr).is_some_and(|(_, _, hi)| fits(hi))).into()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_span_flags(
    addr: u64,
    lo: *mut u64,
    hi: *mut u64,
    flags: *mut u32,
) -> i32 {
    let _guard = lock(state().mu);
    let v = unsafe { View::current(state()) };
    let (start, end, bits) = if let Some(b) = v.containing(addr) {
        (b.lo, b.hi, b.flags)
    } else if let Some((id, lo, hi)) = v.contiguous(addr) {
        (lo, hi, v.pools[id as usize].flags)
    } else {
        let i = v.held(addr, 1, true);
        if i < 0 {
            return 0;
        }
        let p = &v.pools[i as usize];
        (p.lo, p.hi, p.flags)
    };
    unsafe {
        lo.write(start);
        hi.write(end);
        if !flags.is_null() {
            flags.write(bits);
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_pool_span(addr: u64, lo: *mut u64, hi: *mut u64) -> i32 {
    unsafe { mtl_pool_span_flags(addr, lo, hi, null_mut()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn big_bbuf_bound(
    addr: u64,
    lo: u64,
    hi: u64,
    start: *mut u64,
    end: *mut u64,
) -> i32 {
    let Some((a, b)) = big_bound(addr, lo, hi) else {
        return 0;
    };
    unsafe {
        if !start.is_null() {
            start.write(a);
        }
        if !end.is_null() {
            end.write(b);
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn big_moved(id: i32) {
    let s = state();
    unsafe {
        let p = &*(*s.pools).add(id as usize);
        if p.key.is_null() {
            return;
        }
        let big = slice::from_raw_parts_mut(s.big, *s.nbig as usize);
        if let Some(b) = big.iter_mut().find(|b| b.mem == p.key) {
            if p.reach == WHOLE {
                b.full = id + 1;
            } else {
                *b.chunks.add(((p.lo - b.base) / STRIDE) as usize) = id + 1;
            }
        }
    }
}

// Buffer notifications share one generation. Large ordinary buffers
// take only the leaf lock and never touch the virtual pool table.
fn wake(lo: u64, hi: u64, check_texture: bool) -> bool {
    let s = state();
    let mut changed = false;
    unsafe {
        let count = *s.count;
        if count == 0 || hi <= lo {
            return false;
        }
        (s.sort)();
        let first = (s.first)(lo);
        for k in first..count {
            let id = *(*s.order).add(k as usize);
            let p = &mut *(*s.pools).add(id as usize);
            if p.lo >= hi {
                break;
            }
            if p.reach == SPAN || p.skip == 0 || p.hi <= lo {
                continue;
            }
            if check_texture && vrange_covers(s.vtex.table, p.lo, p.hi) != 0 {
                continue;
            }
            p.skip = 0;
            changed = true;
        }
    }
    changed
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vseg_clear_skip(lo: u64, hi: u64, check: i32) -> i32 {
    wake(lo, hi, check != 0).into()
}

pub(crate) fn bump(counter: *const AtomicU64) {
    unsafe { &*counter }.fetch_add(1, SeqCst);
}

fn span(mem: Object, len: u64) -> Option<(u64, u64)> {
    let lo = mem as u64;
    let hi = lo.checked_add(len)?;
    (!mem.is_null() && len != 0).then_some((lo, hi))
}

enum Event {
    Add {
        key: Object,
        pool: Object,
        lo: u64,
        hi: u64,
    },
    Delete(Object),
    DropPool(Object),
    DropRange(u64, u64),
}

fn buffer_event(virtual_pool: bool, event: Event) {
    let s = state();
    let (r, mu) = if virtual_pool {
        (&s.vbuf, s.mu)
    } else {
        (&s.bbuf, s.leaf)
    };
    match event {
        Event::Add { key, .. } if key.is_null() => return,
        Event::Delete(key) | Event::DropPool(key) if key.is_null() || r.empty() => return,
        Event::DropRange(lo, hi) if hi <= lo || (!virtual_pool && r.empty()) => return,
        _ => (),
    }
    let _guard = lock(mu);
    let changed = unsafe {
        match event {
            Event::Add { key, pool, lo, hi } => vrange_put(r.table, key as u64, pool, lo, hi),
            Event::Delete(key) => vrange_del(r.table, key as u64, null_mut(), null_mut()),
            Event::DropPool(pool) => vrange_drop_pool(r.table, pool),
            Event::DropRange(lo, hi) => vrange_drop_range(r.table, lo, hi),
        }
    };
    if changed != 0 || matches!(event, Event::DropRange(..)) {
        r.publish();
    }
    if virtual_pool && let Event::DropRange(lo, hi) = event {
        unsafe { (s.unmap)(lo, hi) };
    }
    if changed != 0 {
        bump(s.buffer_generation);
        if virtual_pool
            && let Event::Add { lo, hi, .. } = event
            && wake(lo, hi, false)
        {
            bump(s.generation);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_vbuf_add(key: Object, pool: Object, mem: Object, len: u64) {
    if let Some((lo, hi)) = span(mem, len) {
        buffer_event(true, Event::Add { key, pool, lo, hi });
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_bbuf_add(key: Object, pool: Object, mem: Object, len: u64) {
    if let Some((lo, hi)) = span(mem, len) {
        buffer_event(false, Event::Add { key, pool, lo, hi });
    }
}
#[unsafe(no_mangle)]
extern "C" fn mtl_vbuf_del(key: Object) {
    buffer_event(true, Event::Delete(key));
}
#[unsafe(no_mangle)]
extern "C" fn mtl_bbuf_del(key: Object) {
    buffer_event(false, Event::Delete(key));
}
#[unsafe(no_mangle)]
extern "C" fn mtl_vbuf_drop_pool(pool: Object) {
    buffer_event(true, Event::DropPool(pool));
}
#[unsafe(no_mangle)]
extern "C" fn mtl_bbuf_drop_pool(pool: Object) {
    buffer_event(false, Event::DropPool(pool));
}
#[unsafe(no_mangle)]
extern "C" fn mtl_vbuf_drop_range(mem: Object, len: u64) {
    if let Some((lo, hi)) = span(mem, len) {
        buffer_event(true, Event::DropRange(lo, hi));
    }
}
#[unsafe(no_mangle)]
extern "C" fn bbuf_drop_range(lo: u64, hi: u64) {
    buffer_event(false, Event::DropRange(lo, hi));
}
#[unsafe(no_mangle)]
extern "C" fn mtl_vtouch_add(mem: Object, len: u64) {
    let Some((lo, hi)) = span(mem, len) else {
        return;
    };
    let s = state();
    let _guard = lock(s.mu);
    if unsafe { (s.touch)(lo, hi) } != 0 && wake(lo, hi, false) {
        bump(s.generation);
    }
}

#[unsafe(no_mangle)]
extern "C" fn vtex_del(serial: u64) {
    let s = state();
    if serial == 0 || s.vtex.empty() {
        return;
    }
    let _guard = lock(s.mu);
    let (mut lo, mut hi) = (0, 0);
    if unsafe { vrange_del(s.vtex.table, serial, &mut lo, &mut hi) } != 0 {
        s.vtex.publish();
        if wake(lo, hi, true) {
            bump(s.generation);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_vtex_drop_pool(pool: Object) {
    let s = state();
    if pool.is_null() || s.vtex.empty() {
        return;
    }
    let _guard = lock(s.mu);
    if unsafe { vrange_drop_pool(s.vtex.table, pool) } == 0 {
        return;
    }
    s.vtex.publish();
    let mut changed = false;
    for i in 0..unsafe { *s.count } {
        let p = unsafe { &mut *(*s.pools).add(i as usize) };
        if p.skip != 0 && unsafe { vrange_covers(s.vtex.table, p.lo, p.hi) } == 0 {
            p.skip = 0;
            changed = true;
        }
    }
    if changed {
        bump(s.generation);
    }
}

// Sparse run replacement notes are consumed by the texture registry.
// The ring and its atomic generation remain part of renderer teardown.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_prun_note(lo: u64, hi: u64, buffer: Object) {
    if hi <= lo {
        return;
    }
    let s = state();
    unsafe {
        let generation = (*s.sequence).load(Relaxed).wrapping_add(1);
        s.notes.add((generation % RUNS) as usize).write(Run {
            generation,
            lo,
            hi,
            buffer,
        });
        (*s.sequence).store(generation, Release);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prun_notes_take(
    seen: &mut u64,
    out: *mut [u64; 2],
    buffers: *mut Object,
    nbufs: *mut i32,
    max: i32,
) -> i32 {
    let s = state();
    let mut count = 0;
    let mut nb = 0;
    {
        let _guard = lock(s.mu);
        let now = unsafe { (*s.sequence).load(Relaxed) };
        let from = core::mem::replace(seen, now);
        let delta = now.wrapping_sub(from);
        if delta > RUNS || delta > max as u64 {
            count = -1;
            nb = -1;
        } else {
            for offset in 1..=delta {
                let generation = from.wrapping_add(offset);
                let note = unsafe { &*s.notes.add((generation % RUNS) as usize) };
                if note.generation != generation {
                    count = -1;
                    nb = -1;
                    break;
                }
                unsafe {
                    out.add(count as usize).write([note.lo, note.hi]);
                }
                count += 1;
                if !buffers.is_null() && !note.buffer.is_null() {
                    unsafe {
                        buffers.add(nb as usize).write(note.buffer);
                    }
                    nb += 1;
                }
            }
        }
    }
    if !nbufs.is_null() {
        unsafe { nbufs.write(nb) };
    }
    count
}

// Return at each object boundary so the renderer can transfer a strong
// reference before the next iteration. Holding g_mu across the operation
// preserves the swap order and prevents lookups seeing a partial update.
const REMOVE: i32 = 0;
const KEY: i32 = 1;
const OVERLAP: i32 = 2;
pub(crate) const CHUNKS: i32 = 3;
pub(crate) const SUBSUMED: i32 = 4;
pub(crate) const COVERED: i32 = 5;
pub(crate) const TEXTURE: i32 = 6;
const DONE: i32 = 7;

#[repr(C)]
#[derive(Default)]
pub(crate) struct Detach {
    pub(crate) key: Object,
    pub(crate) lo: u64,
    pub(crate) hi: u64,
    pub(crate) ordinary_lo: u64,
    pub(crate) ordinary_hi: u64,
    pub(crate) action: i32,
    pub(crate) cursor: i32,
    pub(crate) record: i32,
    pub(crate) large: i32,
    pub(crate) noted: i32,
    pub(crate) still: i32,
}
const _: () = assert!(size_of::<Detach>() == 64);

impl Detach {
    fn include(&mut self, lo: u64, hi: u64, virtual_pool: bool) {
        if virtual_pool {
            self.lo = self.lo.min(lo);
            self.hi = self.hi.max(hi);
        } else {
            self.ordinary_lo = self.ordinary_lo.min(lo);
            self.ordinary_hi = self.ordinary_hi.max(hi);
        }
    }

    fn matches(&self, p: &Pool) -> bool {
        match self.action {
            KEY => p.key == self.key,
            OVERLAP => p.reach == SPAN && p.lo < self.hi && p.hi > self.lo,
            CHUNKS => p.key == self.key && p.reach != WHOLE,
            SUBSUMED => p.reach == SPAN && p.lo >= self.lo && p.hi <= self.hi,
            COVERED => {
                p.virtual_pool()
                    && p.reach != SPAN
                    && p.lo >= self.lo
                    && p.hi <= self.hi
                    && p.resident != 0
                    && p.other == 0
                    && p.texture_reads == 0
            }
            TEXTURE => {
                p.hi > self.lo
                    && p.resident != 0
                    && p.other == 0
                    && p.texture_reads == 0
                    && unsafe { (state().skippable)(p) != 0 }
            }
            _ => false,
        }
    }

    // Retire a large pool only after its last stride has left the index.
    unsafe fn finish(&mut self, s: &State) {
        if self.large >= 0 {
            unsafe {
                let b = s.big.add(self.large as usize);
                self.include((*b).lo, (*b).hi, false);
                if self.record != 0 && self.noted == 0 {
                    feo_prun_note((*b).lo, (*b).hi, ptr::null());
                }
                if (*b).has_chunks != 0 {
                    (*s.chunked).fetch_sub(1, Relaxed);
                }
                bbuf_drop_range((*b).lo, (*b).hi);
                free((*b).chunks.cast());
                *s.nbig -= 1;
                ptr::copy(s.big.add(*s.nbig as usize), b, 1);
                *s.valid = 0;
                *s.last = -1;
                bump(s.generation);
                (*s.large_count).fetch_sub(1, SeqCst);
            }
        }
        if self.ordinary_hi > self.ordinary_lo {
            let view = unsafe { View::current(s) };
            let overlaps = |lo, hi| lo < self.ordinary_hi && hi > self.ordinary_lo;
            self.still = (view.pools.iter().any(|p| overlaps(p.lo, p.hi))
                || view.big.iter().any(|b| overlaps(b.lo, b.hi)))
            .into();
        }
    }

    unsafe fn remove(&mut self, s: &State, id: i32) {
        unsafe {
            let p = &*(*s.pools).add(id as usize);
            if self.action == KEY {
                self.include(p.lo, p.hi, p.virtual_pool());
                self.noted = 1;
            }
            if self.record != 0 || self.action == SUBSUMED {
                feo_prun_note(p.lo, p.hi, p.buffer);
            }
            if !p.buffer.is_null() && p.resident != 0 {
                *s.resident -= 1;
            }
            if matches!(self.action, OVERLAP | SUBSUMED) {
                *s.spans -= 1;
            }
            let last = *s.count - 1;
            if matches!(self.action, KEY | OVERLAP) {
                (s.before_remove)(id, last);
            } else {
                *s.valid = 0;
            }
            *s.count = last;
            if id < last {
                ptr::copy_nonoverlapping(
                    (*s.pools).add(last as usize),
                    (*s.pools).add(id as usize),
                    1,
                );
            }
            *s.last = -1;
            if self.action != SUBSUMED {
                bump(s.generation);
            }
            if id < last {
                big_moved(id);
            }
            if self.action == KEY && self.large < 0 {
                self.cursor = last;
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_pool_detach_next(d: &mut Detach) -> Object {
    let s = state();
    unsafe {
        if d.action == REMOVE {
            d.action = KEY;
            d.lo = u64::MAX;
            d.ordinary_lo = u64::MAX;
            d.large = View::current(s)
                .big
                .iter()
                .rposition(|b| b.mem == d.key)
                .map_or(-1, |k| k as i32);
        } else if d.action == TEXTURE && d.cursor == 0 && *s.count != 0 {
            (s.sort)();
            d.cursor = (s.first)(d.lo);
        }
        if d.action == SUBSUMED && *s.spans == 0 {
            return ptr::null();
        }
        loop {
            while d.cursor < *s.count {
                let id = if d.action == TEXTURE {
                    *(*s.order).add(d.cursor as usize)
                } else {
                    d.cursor
                };
                let p = &*(*s.pools).add(id as usize);
                if d.action == TEXTURE && p.lo >= d.hi {
                    break;
                }
                if !d.matches(p) {
                    d.cursor += 1;
                    continue;
                }
                let buf = p.buffer;
                if matches!(d.action, TEXTURE | COVERED) {
                    let p = &mut *(*s.pools).add(id as usize);
                    p.buffer = ptr::null();
                    p.gpu = 0;
                    p.len = 0;
                    p.resident = 0;
                    *s.resident -= 1;
                    if d.action == TEXTURE {
                        p.skip = 1;
                        d.noted = 1;
                    } else {
                        bump(s.generation);
                    }
                    d.cursor += 1;
                } else {
                    d.remove(s, id);
                }
                if !buf.is_null() {
                    return buf;
                }
            }
            if d.action == KEY && d.hi > d.lo && *s.spans != 0 {
                d.action = OVERLAP;
                d.cursor = 0;
                continue;
            }
            if matches!(d.action, KEY | OVERLAP) {
                d.finish(s);
            }
            if d.action == TEXTURE && d.noted != 0 {
                bump(s.generation);
            }
            d.action = DONE;
            return ptr::null();
        }
    }
}
