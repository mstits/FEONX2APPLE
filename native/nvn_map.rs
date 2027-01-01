// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN virtual pool mapping. The first request chooses between a contiguous
//! physical alias and a sparse reservation. The page mapper, deferred unmaps
//! and teardown share the same lock. No reservation pointer or page-table
//! reference may survive a wait for the GPU.

use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{
        AtomicU8, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};

type Arg = *const c_void;

#[repr(C)]
struct Bindings {
    lock: *mut u32,
    pending: *const i32,
    waits: *const AtomicU64,
    kept: *const AtomicU64,
    released: *const AtomicU64,
    lost: *const AtomicU64,
}

unsafe extern "C" {
    static feo_nvn_map_state: Bindings;
    fn feo_nvn_map_drop(pool: *mut Pool);
    fn feo_nvn_map_collect();
    fn feo_nvn_map_shadow(v: *mut Reservation, request: *const Request, source: *const u8) -> i32;
    fn feo_nvn_map_apply(v: *mut Reservation, request: *const Request) -> i32;
    fn dm_log(format: *const c_char, ...);
    fn getpagesize() -> i32;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn mtl_finish();
    fn mtl_alias_drop_range(pool: Arg, base: Arg, offset: u64, size: u64);
    fn mtl_pool_addressed(mem: Arg, size: u64);
}

const CPU_NO_ACCESS: u32 = 0x01;
const PHYSICAL: u32 = 0x100;
const ALIAS: i32 = 1;
const SPARSE: i32 = 2;

// Opaque guest storage can be byte-aligned. Do not load a whole pool, as
// its individual address-tracking bytes are written concurrently.
#[repr(C, packed)]
struct Pool {
    magic: u32,
    flags: u32,
    memory: *mut u8,
    size: u64,
    reservation: *mut Reservation,
    mode: i32,
    asked: u8,
    addr_whole: u8,
    has_buffer: u8,
    _padding: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    physical: *const Pool,
    physical_offset: i64,
    virtual_offset: i64,
    size: u64,
    class: i32,
    _padding: MaybeUninit<i32>,
}

// The host owns the two-level table. Each non-null leaf describes 2 MiB
// in 512 guest pages, independent of the Mac's page size.
const PAGE: u64 = 4096;
const LEAF: usize = 512;

#[repr(C)]
struct Page {
    physical: *const u8,
    generation: u64,
    live: u32,
    shadow: u32,
    stamp: u64,
}

// The planner uses the prefix through pt. The VM implementation owns the
// backing and change tracking fields that follow the page table.
#[repr(C)]
struct Reservation {
    pool: *const Pool,
    base: *mut u8,
    length: u64,
    size: u64,
    top: u64,
    page_top: u64,
    runs: i32,
    taken: i32,
    registered: i32,
    run: Arg,
    table: *mut *mut Page,
    #[cfg(feo_host_msl)]
    extra: vm::Extra,
}

const _: () = {
    assert!(size_of::<Pool>() == 40 && offset_of!(Pool, asked) == 36);
    assert!(size_of::<Request>() == 40 && offset_of!(Request, class) == 32);
    assert!(size_of::<Page>() == 32 && offset_of!(Page, live) == 16);
    assert!(offset_of!(Reservation, taken) == 52 && offset_of!(Reservation, table) == 72);
};

struct Locked(*mut u32);

impl Locked {
    fn acquire() -> Self {
        unsafe {
            let lock = feo_nvn_map_state.lock;
            os_unfair_lock_lock(lock);
            Self(lock)
        }
    }

    fn collect(&self) {
        unsafe {
            if *feo_nvn_map_state.pending != 0 {
                feo_nvn_map_collect();
            }
        }
    }

    fn report_wait(&self, count: u64) {
        if count != 0 && !count.is_power_of_two() {
            return;
        }
        unsafe {
            let state = &feo_nvn_map_state;
            dm_log(
                c"[dm] [nvn] sparse pools: %llu mapping requests over pages that may be under a live buffer waited for the GPU first (%llu unmaps deferred, %llu host pages released after their work, %d still queued, %llu kept for good: queue full)".as_ptr(),
                count, (*state.kept).load(SeqCst), (*state.released).load(SeqCst),
                *state.pending, (*state.lost).load(SeqCst),
            );
        }
    }

    unsafe fn choose(&self, pool: *mut Pool, first: *const Request) -> bool {
        unsafe {
            let v = (*pool).reservation;
            if v.is_null() || (*pool).mode != 0 {
                return true;
            }
            let r = first.read_unaligned();
            let whole = !r.physical.is_null() && r.virtual_offset == 0 && r.size == (*pool).size;
            if whole && (*v).taken == 0 {
                // Dropping the reservation unmaps its pages. Check the source
                // first, including a different pool backed by the same pages.
                // A failed first request must leave a sparse retry possible.
                if !valid_alias(pool, r) {
                    return false;
                }
                let reserved = (*v).base.addr();
                let source = (*r.physical)
                    .memory
                    .addr()
                    .checked_add(r.physical_offset as usize);
                let separate = source.is_some_and(|start| {
                    start.checked_add(r.size as usize).is_some_and(|end| {
                        end <= reserved || start >= reserved.saturating_add((*v).length as usize)
                    })
                });
                if ptr::eq(pool, r.physical) || !separate {
                    dm_log(c"[dm] [RED] MapVirtual: physical pool %p cannot supply independent storage for virtual pool %p".as_ptr(), r.physical, pool);
                    return false;
                }
                feo_nvn_map_drop(pool);
                (*pool).memory = ptr::null_mut();
                (*pool).mode = ALIAS;
            } else {
                (*pool).mode = SPARSE;
                if whole {
                    dm_log(
                        c"[dm] [nvn] MapVirtual: virtual pool %p (%#llx bytes) gave out addresses of its own range before this first mapping: sparse, its physical pool %p's pages remapped into that range, not aliased".as_ptr(),
                        pool, (*pool).size, r.physical,
                    );
                }
            }
            true
        }
    }

    unsafe fn reservation(&self, pool: *const Pool) -> *mut Reservation {
        unsafe {
            if (*pool).mode == SPARSE {
                (*pool).reservation
            } else {
                ptr::null_mut()
            }
        }
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}

// A signed pool offset must be valid on its own. A negative offset must
// never cancel the length after conversion to unsigned arithmetic.
fn range_end(offset: i64, size: u64) -> Option<u64> {
    u64::try_from(offset).ok()?.checked_add(size)
}

// The preflight checks for any live page, including pages whose unmap is
// deferred. After waiting, only a change of physical backing invalidates an
// existing alias. Skip absent leaves without visiting all 512 empty slots.
unsafe fn overlaps<const CHANGE: bool>(v: *const Reservation, r: Request) -> bool {
    unsafe {
        let va = r.virtual_offset as u64;
        if r.physical.is_null()
            || range_end(r.virtual_offset, r.size).is_none_or(|end| end > (*v).size)
        {
            return false;
        }
        let src = if CHANGE {
            let pool = r.physical;
            let pa = r.physical_offset as u64;
            if (*pool).memory.is_null()
                || range_end(r.physical_offset, r.size).is_none_or(|end| end > (*pool).size)
            {
                return false;
            }
            (*pool).memory.wrapping_add(pa as usize).cast_const()
        } else {
            ptr::null()
        };

        let pages = r.size.div_ceil(PAGE) as usize;
        let mut index = 0;
        while index < pages {
            let page = (va / PAGE) as usize + index;
            let leaf = (*v).table.add(page / LEAF).read();
            let slot = page % LEAF;
            let count = (LEAF - slot).min(pages - index);
            if !leaf.is_null() {
                for i in 0..count {
                    let entry = leaf.add(slot + i);
                    if CHANGE {
                        let old = (*entry).physical;
                        if !old.is_null() && old != src.wrapping_add((index + i) * PAGE as usize) {
                            return true;
                        }
                    } else if (*entry).live != 0 {
                        return true;
                    }
                }
            }
            index += count;
        }
        false
    }
}

// A shadow copy can join adjacent host-page-sized requests only if the
// physical and virtual addresses advance together in the same storage class.
unsafe fn shadow_batch(
    v: *const Reservation,
    requests: *const Request,
    remaining: usize,
) -> (usize, Request) {
    unsafe {
        let mut span = requests.read_unaligned();
        let ph = span.physical;
        if remaining < 2
            || span.virtual_offset < 0
            || span.physical_offset < 0
            || span.size == 0
            || ph.is_null()
            || (*ph).memory.is_null()
            || (*ph).flags & PHYSICAL == 0
        {
            return (1, span);
        }
        let mask = getpagesize() as u64 - 1;
        let va = span.virtual_offset as u64;
        let pa = span.physical_offset as u64;
        let limit = (*v).length.min((*v).size);
        if (va | span.size) & mask != 0
            || pa & (PAGE - 1) != 0
            || ((*ph).memory as u64).wrapping_add(pa) & mask == 0
            || va >= limit
            || pa >= (*ph).size
        {
            return (1, span);
        }
        let max = (limit - va).min((*ph).size - pa);
        if span.size > max {
            return (1, span);
        }
        let mut count = 1;
        while count < remaining {
            let next = requests.add(count).read_unaligned();
            if next.physical != ph
                || next.class != span.class
                || next.virtual_offset as u64 != va + span.size
                || next.physical_offset as u64 != pa + span.size
                || next.size == 0
                || next.size & mask != 0
                || next.size > max - span.size
            {
                break;
            }
            span.size += next.size;
            count += 1;
        }
        (count, span)
    }
}

#[derive(Clone, Copy, Default)]
struct Range {
    lo: u64,
    hi: u64,
}

// Retain the first 32 ranges on the stack. Merge with only the immediately
// preceding range so Metal sees invalidations in the original request order.
#[derive(Default)]
struct Drops {
    stack: [Range; 32],
    used: usize,
    extra: Vec<Range>,
}

impl Drops {
    fn add(&mut self, r: Request) {
        let lo = r.virtual_offset as u64;
        let Some(hi) = range_end(r.virtual_offset, r.size) else {
            return;
        };
        if hi == lo {
            return;
        }
        if let Some(last) = self
            .extra
            .last_mut()
            .or_else(|| self.stack[..self.used].last_mut())
            && lo <= last.hi
            && hi >= last.lo
        {
            last.lo = lo.min(last.lo);
            last.hi = hi.max(last.hi);
            return;
        }
        let range = Range { lo, hi };
        if self.used < self.stack.len() {
            self.stack[self.used] = range;
            self.used += 1;
        } else {
            if self.extra.len() == self.extra.capacity() && self.extra.try_reserve(32).is_err() {
                unsafe {
                    dm_log(c"[dm] FATAL sparse pool unmap drop list allocation failed".as_ptr())
                };
                std::process::abort();
            }
            self.extra.push(range);
        }
    }
}

unsafe fn apply_sparse(
    v: *mut Reservation,
    requests: *const Request,
    total: usize,
    over: bool,
    drops: &mut Drops,
) -> u8 {
    unsafe {
        let mut index = 0;
        while index < total {
            let (count, span) = shadow_batch(v, requests.add(index), total - index);
            let end = index + count;
            if count > 1 {
                let changed = over && overlaps::<true>(v, span);
                let src = (*span.physical)
                    .memory
                    .wrapping_offset(span.physical_offset as isize);
                if feo_nvn_map_shadow(v, &span, src) != 0 {
                    if changed {
                        drops.add(span);
                    }
                    index = end;
                    continue;
                }
            }
            // Failed batch attempts fall back to each original request.
            while index < end {
                let r = requests.add(index).read_unaligned();
                // The C page mapper diagnoses ordinary invalid offsets and
                // alignment. Reject wrapping endpoints before its additions.
                let highest = if r.physical.is_null() {
                    r.virtual_offset
                } else {
                    r.virtual_offset.max(r.physical_offset)
                };
                if highest >= 0 && (highest as u64).checked_add(r.size).is_none() {
                    dm_log(c"[dm] [RED] MapVirtual: sparse request at %#llx+%#llx (physical %#llx) overflows a pool offset".as_ptr(),
                        r.virtual_offset as u64, r.size, r.physical_offset as u64);
                    return 0;
                }
                let changed = r.physical.is_null() || (over && overlaps::<true>(v, r));
                if feo_nvn_map_apply(v, &r) == 0 {
                    return 0;
                }
                if changed {
                    drops.add(r);
                }
                index += 1;
            }
        }
    }
    1
}

// The caller has already excluded unmap requests (null physical pools).
unsafe fn valid_alias(pool: *const Pool, r: Request) -> bool {
    unsafe {
        let ph = r.physical;
        if (*ph).memory.is_null() {
            dm_log(
                c"[dm] [RED] MapVirtual: physical pool %p has no storage".as_ptr(),
                ph,
            );
            return false;
        }
        let va = r.virtual_offset as u64;
        let pa = r.physical_offset as u64;
        if range_end(r.virtual_offset, r.size).is_none_or(|end| end > (*pool).size)
            || range_end(r.physical_offset, r.size).is_none_or(|end| end > (*ph).size)
        {
            dm_log(c"[dm] [RED] MapVirtual: request out of range (virtual %#llx+%#llx / pool %#llx, physical %#llx / pool %#llx)".as_ptr(),
                    va, r.size, (*pool).size, pa, (*ph).size);
            return false;
        }
        true
    }
}

unsafe fn apply_alias(pool: *mut Pool, requests: *const Request, total: usize) -> u8 {
    unsafe {
        for i in 0..total {
            let r = requests.add(i).read_unaligned();
            let ph = r.physical;
            if ph.is_null() {
                continue;
            }
            if !valid_alias(pool, r) {
                return 0;
            }
            // Both offsets are now nonnegative and their signed difference
            // fits i64. A valid alias can begin before the physical range.
            let delta = r.physical_offset - r.virtual_offset;
            let base = (*ph).memory.wrapping_offset(delta as isize);
            if !(*pool).memory.is_null() && (*pool).memory != base {
                dm_log(c"[dm] [RED] MapVirtual: non-contiguous mapping (true sparse) not implemented: virtual pool %p already maps to %p, this request wants %p".as_ptr(),
                    pool, (*pool).memory, base);
                return 0;
            }
            if (*pool).memory.is_null() {
                dm_log(c"[dm] [nvn] MapVirtual: the storage of virtual pool %p (%#llx bytes) points at physical pool %p + %#llx".as_ptr(),
                    pool, (*pool).size, ph, delta as u64);
            }
            (*pool).memory = base;
            // Paired with the address markers in the buffer and texture APIs.
            if AtomicU8::from_ptr(&raw mut (*pool).asked).load(Relaxed) != 0
                || (*pool).flags & CPU_NO_ACCESS == 0
            {
                mtl_pool_addressed(base.cast(), (*pool).size);
            }
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMemoryPoolMapVirtual(
    pool: *mut Pool,
    n: i32,
    requests: *const Request,
) -> u8 {
    let total = n.max(0) as usize;
    let mut lock = Locked::acquire();
    unsafe {
        if total != 0 && !lock.choose(pool, requests) {
            return 0;
        }
        let mut v = lock.reservation(pool);
        lock.collect();
        let over = !v.is_null()
            && (0..total).any(|i| overlaps::<false>(v, requests.add(i).read_unaligned()));
        if over {
            drop(lock);
            mtl_finish();
            let waits = (*feo_nvn_map_state.waits)
                .fetch_add(1, SeqCst)
                .wrapping_add(1);
            lock = Locked::acquire();
            v = lock.reservation(pool);
            lock.collect();
            lock.report_wait(waits);
        }
        if v.is_null() {
            drop(lock);
            return apply_alias(pool, requests, total);
        }
        let base = (*v).base;
        let mut drops = Drops::default();
        let result = apply_sparse(v, requests, total, over, &mut drops);
        drop(lock);
        // Even when a later mapping failed, invalidate all earlier successes.
        for r in drops.stack[..drops.used].iter().chain(&drops.extra) {
            mtl_alias_drop_range(pool.cast(), base.cast(), r.lo, r.hi - r.lo);
        }
        result
    }
}

#[cfg(feo_host_msl)]
#[path = "nvn_vm.rs"]
mod vm;
