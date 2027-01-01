// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Sparse pool storage and page-table mutations for Apple silicon macOS.
//!
//! Pools reserve a host range, with one page-table entry per 4 KiB of guest
//! memory. The active runs are split at 4 MiB host boundaries. An unmapped
//! guest page can stay live until the GPU passes its retirement fence.
//!
//! The queue, replay, and shutdown paths share these tables. Mutations run
//! under the sparse pool lock. Storage referenced by C uses the host heap.
use super::{
    Arg, LEAF, Locked, PAGE, Page, Pool, Request, Reservation, SPARSE, dm_log, feo_nvn_map_shadow,
    feo_nvn_map_state, getpagesize, mtl_finish, range_end,
};
use core::{
    ffi::{c_char, c_void},
    mem::{offset_of, size_of},
    ptr, slice,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

const SEGMENT: u64 = 4 << 20;
const MAX_RESERVATION: u64 = 64 << 30;
const NOTE_COUNT: usize = 8192;
const LOG_COUNT: usize = 4096;
const DEFERRED: usize = 4096;
const MAP_ANON_PRIVATE: i32 = 0x1002;
const MAP_FIXED: i32 = 0x10;
const VM_FLAGS_OVERWRITE: i32 = 0x4000;
const VM_INHERIT_NONE: u32 = 2;
type Ptr = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Span {
    lo: u64,
    hi: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Mapping {
    lo: u64,
    hi: u64,
    physical: u64,
}
#[repr(C)]
struct Note {
    generation: u64,
    lo: u64,
    hi: u64,
}
#[repr(C)]
struct Change {
    offset: u64,
    size: u64,
}
#[repr(C)]
struct Shadow {
    offset: u64,
    size: u64,
    source: *const u8,
    span: Arg,
    alias_base: *mut u8,
    alias: *mut u8,
    alias_len: u64,
    stamp: u64,
    snap: *mut *mut u8,
    pages: u32,
    armed: u32,
    fence: u64,
    sub: u64,
    map_done: u64,
    map_active: u64,
    untracked: u8,
    map_check: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Retired {
    reservation: *mut Reservation,
    offset: u64,
    length: u64,
    generation: u64,
    fence: u64,
}
#[repr(C)]
pub(super) struct Extra {
    mappings: *mut Mapping,
    count: usize,
    capacity: usize,
    log: *mut Change,
    changes: AtomicU64,
    shadows: *mut Shadow,
    shadow_count: usize,
    shadow_capacity: usize,
}
#[repr(C)]
struct Shared {
    pools: *mut *mut *mut Reservation,
    count: *mut i32,
    capacity: *mut i32,
    oversized: *mut i32,
    published: *const AtomicI32,
    sequence: *const AtomicU64,
    min_lo: *const AtomicU64,
    max_hi: *const AtomicU64,
    overlap: *const AtomicU64,
    unaddressed: *const AtomicU64,
    backing: *mut *mut Span,
    backing_count: *mut i32,
    backing_capacity: *mut i32,
    notes: *mut Note,
    retired: *mut Retired,
    shadow_bytes: *const AtomicU64,
    snap_generation: *const AtomicU64,
    shadow_generation: *const AtomicU64,
    shadow_notes: *mut Note,
    snap_bytes: *const AtomicU64,
    current_fence: *const AtomicU64,
    current_sub: *const AtomicU64,
}
const _: () = {
    assert!(size_of::<Reservation>() == 144 && offset_of!(Reservation, extra) == 80);
    assert!(offset_of!(Shadow, snap) == 64 && offset_of!(Shadow, fence) == 80);
    assert!(size_of::<Shadow>() == 120 && size_of::<Retired>() == 40);
    assert!(offset_of!(Extra, shadows) == 40 && size_of::<Mapping>() == 24);
};

unsafe extern "C" {
    static feo_nvn_vm_state: Shared;
    static g_nvn_vp_gen: AtomicU64;
    static mach_task_self_: u32;
    fn feo_nvn_vm_app_pool() -> u64;
    fn feo_nvn_vm_free_shadow(e: *mut Shadow);
    fn feo_nvn_vm_cut(v: *mut Reservation, lo: u64, hi: u64);
    fn mtl_sparse_alias_delta(delta: i32);
    fn mtl_vbuf_drop_range(mem: Arg, size: u64);
    fn mtl_pool_unaddress(mem: Arg, size: u64);
    fn mtl_pool_del(mem: Arg);
    fn mtl_pool_replace(
        remove: *const Arg,
        removed: i32,
        add: *const Arg,
        sizes: *const u64,
        added: i32,
    );
    fn mtl_last_fence() -> u64;
    fn mtl_completed_fence() -> u64;
    fn os_unfair_lock_trylock(lock: *mut u32) -> bool;
    fn snprintf(out: *mut c_char, n: usize, fmt: *const c_char, ...) -> i32;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn realloc(p: Ptr, size: usize) -> Ptr;
    fn free(p: Ptr);
    fn __error() -> *mut i32;
    #[cfg_attr(feo_nvn_vm_fixture, link_name = "fixture_mmap")]
    fn mmap(addr: Ptr, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> Ptr;
    #[cfg_attr(feo_nvn_vm_fixture, link_name = "fixture_munmap")]
    fn munmap(addr: Ptr, len: usize) -> i32;
    #[cfg_attr(feo_nvn_vm_fixture, link_name = "fixture_mprotect")]
    fn mprotect(addr: Ptr, len: usize, prot: i32) -> i32;
    #[cfg_attr(feo_nvn_vm_fixture, link_name = "fixture_remap")]
    fn vm_remap(
        dest: u32,
        to: *mut usize,
        size: usize,
        mask: usize,
        flags: i32,
        source: u32,
        from: usize,
        copy: i32,
        cur: *mut i32,
        max: *mut i32,
        inherit: u32,
    ) -> i32;
}

#[cold]
fn exhausted() -> ! {
    unsafe { dm_log(c"[dm] [RED] sparse pool allocation failed".as_ptr()) };
    std::process::abort()
}

// All stored pointers are owned by the host heap. None are retained across
// a grow or a callback that can change their table.
unsafe fn zeroed<T>(n: usize) -> *mut T {
    let p = unsafe { calloc(n.max(1), size_of::<T>()) }.cast::<T>();
    if p.is_null() {
        exhausted()
    }
    p
}
unsafe fn resize<T>(p: *mut T, n: usize) -> *mut T {
    let Some(bytes) = n.checked_mul(size_of::<T>()) else {
        exhausted()
    };
    let q = unsafe { realloc(p.cast(), bytes) }.cast::<T>();
    if q.is_null() {
        exhausted()
    }
    q
}
unsafe fn entries<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if n == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p, n) }
    }
}
unsafe fn pools<'a>() -> &'a [*mut Reservation] {
    unsafe {
        let state = &feo_nvn_vm_state;
        entries(*state.pools, *state.count as usize)
    }
}
#[inline]
unsafe fn locate(address: u64) -> usize {
    unsafe {
        pools()
            .partition_point(|&v| ((*v).base.addr() as u64).saturating_add((*v).length) <= address)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vm_first(address: u64) -> i32 {
    unsafe { locate(address) as i32 }
}

// Publish bounds as an even sequence. Readers that observe a writer or a
// changed sequence repeat their lookup under the sparse pool lock.
unsafe fn publish() {
    unsafe {
        let s = &feo_nvn_vm_state;
        let (mut low, mut high) = (u64::MAX, 0);
        for &v in pools() {
            let base = (*v).base.addr() as u64;
            low = low.min(base);
            high = high.max(base.saturating_add((*v).length.max((*v).size)));
        }
        let seq = (*s.sequence).load(Relaxed);
        (*s.sequence).store(seq.wrapping_add(1), Relaxed);
        fence(Release);
        (*s.min_lo).store(low, Relaxed);
        (*s.max_hi).store(high, Relaxed);
        (*s.sequence).store(seq.wrapping_add(2), Release);
        (*s.overlap).fetch_add(1, Release);
        (*s.published).store(*s.count, Release);
    }
}

fn outside(address: u64) -> bool {
    unsafe {
        let s = &feo_nvn_vm_state;
        if (*s.published).load(Acquire) == 0 {
            return true;
        }
        let seq = (*s.sequence).load(Acquire);
        if seq & 1 != 0 || address == u64::MAX {
            return false;
        }
        let low = (*s.min_lo).load(Relaxed);
        let high = (*s.max_hi).load(Relaxed);
        fence(Acquire);
        seq == (*s.sequence).load(Relaxed) && (address < low || address >= high)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vpool_taken(pool: *mut Pool) {
    unsafe {
        if pool.is_null() || (*pool).reservation.is_null() || (*pool).mode != 0 {
            return;
        }
        let _lock = Locked::acquire();
        if !(*pool).reservation.is_null() && (*pool).mode == 0 {
            (*(*pool).reservation).taken = 1;
        }
    }
}

// Prefer a single 4 MiB segment boundary for the first segment. Trim the
// unused prefix and suffix of the oversized reservation immediately.
unsafe fn reserve(len: usize) -> *mut u8 {
    unsafe {
        if len >= SEGMENT as usize {
            let bytes = len + SEGMENT as usize;
            let raw = mmap(ptr::null_mut(), bytes, 0, MAP_ANON_PRIVATE, -1, 0).cast::<u8>();
            if raw.addr() != usize::MAX {
                let prefix = raw.addr().wrapping_neg() & (SEGMENT as usize - 1);
                let base = raw.wrapping_add(prefix);
                if prefix != 0 {
                    munmap(raw.cast(), prefix);
                }
                munmap(base.wrapping_add(len).cast(), SEGMENT as usize - prefix);
                return base;
            }
        }
        mmap(ptr::null_mut(), len, 0, MAP_ANON_PRIVATE, -1, 0).cast()
    }
}

fn leaves(size: u64) -> usize {
    size.div_ceil(PAGE * LEAF as u64) as usize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vpool_reserve(pool: *mut Pool) -> *mut u8 {
    unsafe {
        if (*pool).flags & 0x200 == 0 {
            return ptr::null_mut();
        }
        let size = (*pool).size;
        let len = size
            .min(MAX_RESERVATION)
            .next_multiple_of(getpagesize() as u64);
        let base = reserve(len as usize);
        if base.addr() == usize::MAX {
            dm_log(
                c"[dm] [RED] virtual pool %p: cannot reserve %#llx bytes of address space (errno %d)".as_ptr(),
                pool,
                len,
                *__error(),
            );
            return ptr::null_mut();
        }
        let v = zeroed::<Reservation>(1);
        (*v).table = zeroed(leaves(size));
        (*v).pool = pool;
        (*v).base = base;
        (*v).length = len;
        (*v).size = size;
        let lock = Locked::acquire();
        let state = &feo_nvn_vm_state;
        let count = *state.count as usize;
        if count == *state.capacity as usize {
            let cap = count.max(32) * 2;
            *state.pools = resize(*state.pools, cap);
            *state.capacity = cap as i32;
        }
        let index = locate(base.addr() as u64);
        let at = (*state.pools).add(index);
        ptr::copy(at, at.add(1), count - index);
        at.write(v);
        *state.count += 1;
        (*pool).reservation = v;
        if size > len {
            *state.oversized += 1;
        }
        publish();
        let sparse = size > feo_nvn_vm_app_pool();
        (*pool).mode = if sparse { SPARSE } else { 0 };
        drop(lock);
        if sparse {
            dm_log(
                c"[dm] [nvn] virtual pool %p (%#llx bytes, flags %#x): sparse, own address range %p+%#llx, physical pages are remapped into it".as_ptr(),
                pool,
                size,
                (*pool).flags,
                base,
                len,
            );
        }
        base
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_map_drop(pool: *mut Pool) {
    unsafe {
        let v = (*pool).reservation;
        if v.is_null() {
            return;
        }
        let s = &feo_nvn_vm_state;
        let base = (*v).base;
        for run in entries((*v).run.cast::<Span>(), (*v).runs as usize) {
            mtl_pool_del(base.wrapping_add(run.lo as usize).cast());
        }
        if (*v).registered != 0 {
            mtl_sparse_alias_delta(-1);
            (*v).registered = 0;
        }
        mtl_vbuf_drop_range(base.cast(), (*v).length);
        mtl_pool_unaddress(base.cast(), (*v).length);
        (*s.unaddressed).fetch_add(1, Relaxed);
        munmap(base.cast(), (*v).length as usize);
        for &leaf in entries((*v).table, leaves((*v).size)) {
            free(leaf.cast());
        }
        let index = locate(base.addr() as u64);
        let all = pools();
        let pos = if all.get(index) == Some(&v) {
            Some(index)
        } else {
            all.iter().position(|&p| p == v)
        };
        if let Some(i) = pos {
            let at = (*s.pools).add(i);
            ptr::copy(at.add(1), at, all.len() - i - 1);
            *s.count -= 1;
        }
        if (*v).size > (*v).length && *s.oversized > 0 {
            *s.oversized -= 1;
        }
        publish();
        let extra = &(*v).extra;
        for i in 0..extra.shadow_count {
            let shadow = extra.shadows.add(i);
            (*s.shadow_bytes).fetch_sub((*shadow).size, SeqCst);
            feo_nvn_vm_free_shadow(shadow);
        }
        if extra.shadow_count != 0 {
            (*s.snap_generation).fetch_add(1, Release);
        }
        // Preserve fence order even after a pool goes away. Clearing
        // the owner prevents an allocator reusing this address from
        // redirecting an old unmap to a new pool with the same address.
        for i in 0..*feo_nvn_map_state.pending as usize {
            let record = s.retired.add(i);
            if (*record).reservation == v {
                (*record).reservation = ptr::null_mut();
            }
        }
        free_tables(v);
        (*pool).reservation = ptr::null_mut();
    }
}

// Both individual pool destruction and the final queue shutdown own the
// backing map, even when no page table leaves have been allocated yet.
unsafe fn free_tables(v: *mut Reservation) {
    unsafe {
        free((*v).table.cast());
        free((*v).extra.mappings.cast());
        free((*v).extra.log.cast());
        free((*v).run.cast_mut());
        free((*v).extra.shadows.cast());
        free(v.cast());
    }
}

// Called after nq_teardown, when there are no more GPU users. In contrast
// with an individual pool release, shutdown must not call Metal or follow
// any guest pool pointer. The guest's storage may already be gone.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vm_reset() {
    let _lock = Locked::acquire();
    unsafe {
        let s = &feo_nvn_vm_state;
        for &v in pools() {
            if v.is_null() {
                continue;
            }
            for index in 0..(*v).extra.shadow_count {
                feo_nvn_vm_free_shadow((*v).extra.shadows.add(index));
            }
            if !(*v).base.is_null() && (*v).length != 0 {
                munmap((*v).base.cast(), (*v).length as usize);
            }
            for &leaf in entries((*v).table, leaves((*v).size)) {
                free(leaf.cast());
            }
            free_tables(v);
        }
        free((*s.pools).cast());
        *s.pools = ptr::null_mut();
        *s.count = 0;
        *s.capacity = 0;
        (*s.published).store(0, Release);
        free((*s.backing).cast());
        *s.backing = ptr::null_mut();
        *s.backing_count = 0;
        *s.backing_capacity = 0;
        *s.oversized = 0;
        *feo_nvn_map_state.pending.cast_mut() = 0;
        s.retired.write_bytes(0, DEFERRED);
        s.notes.write_bytes(0, NOTE_COUNT);
        (*s.sequence).store(0, Release);
        (*s.min_lo).store(u64::MAX, Release);
        (*s.max_hi).store(0, Release);
        (*s.shadow_generation).store(0, Release);
        (*s.overlap).fetch_add(1, Release);
        s.shadow_notes.write_bytes(0, NOTE_COUNT);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vpool_release(pool: *mut Pool) {
    unsafe {
        let v = (*pool).reservation;
        if !v.is_null() && (*v).runs != 0 {
            mtl_finish();
        }
        let lock = Locked::acquire();
        lock.collect();
        feo_nvn_map_drop(pool);
    }
}

// Insert into the physical range union, keeping pages that were mapped by
// earlier submissions. On allocation failure the overlap query falls back
// to a conservative scan, as it did with the engine's backing table.
unsafe fn remember(mut lo: u64, mut hi: u64) {
    unsafe {
        let s = &feo_nvn_vm_state;
        if *s.backing_count < 0 || lo >= hi {
            return;
        }
        let n = *s.backing_count as usize;
        let spans = entries(*s.backing, n);
        let first = spans.partition_point(|r| r.hi < lo);
        let end = first + spans[first..].partition_point(|r| r.lo <= hi);
        if first < end {
            lo = lo.min(spans[first].lo);
            hi = hi.max(spans[end - 1].hi);
        } else if n == *s.backing_capacity as usize {
            let cap = n.max(128) * 2;
            let p: *mut Span = realloc((*s.backing).cast(), cap * size_of::<Span>()).cast();
            if p.is_null() {
                *s.backing_count = -1;
                return;
            }
            *s.backing = p;
            *s.backing_capacity = cap as i32;
        }
        let p = *s.backing;
        ptr::copy(p.add(end), p.add(first + 1), n - end);
        p.add(first).write(Span { lo, hi });
        *s.backing_count = (n - (end - first) + 1) as i32;
    }
}

impl Mapping {
    fn joins(self, next: Self) -> bool {
        self.hi == next.lo && self.physical.wrapping_add(self.hi - self.lo) == next.physical
    }
}

// A replacement has at most three pieces: a left remainder, the new
// backing and a right remainder. Merge adjacent virtual intervals only
// when their physical addresses advance together.
unsafe fn map_interval(v: *mut Reservation, lo: u64, size: u64, source: *const u8) {
    if size == 0 {
        return;
    }
    unsafe {
        let high = lo + size;
        let data = &mut (*v).extra;
        let maps = entries(data.mappings, data.count);
        let mut first = maps.partition_point(|m| m.hi <= lo);
        let mut end = first + maps[first..].partition_point(|m| m.lo < high);
        if source.is_null() && first == end {
            return;
        }
        let mut pieces = [Mapping::default(); 3];
        let mut count = 0usize;
        let mut insert = |piece: Mapping| {
            if count != 0 && pieces[count - 1].joins(piece) {
                pieces[count - 1].hi = piece.hi;
            } else {
                pieces[count] = piece;
                count += 1;
            }
        };
        if first < end && maps[first].lo < lo {
            insert(Mapping {
                hi: lo,
                ..maps[first]
            });
        }
        if !source.is_null() {
            insert(Mapping {
                lo,
                hi: high,
                physical: source.addr() as u64,
            });
        }
        if first < end && maps[end - 1].hi > high {
            let last = maps[end - 1];
            insert(Mapping {
                lo: high,
                hi: last.hi,
                physical: last.physical.wrapping_add(high - last.lo),
            });
        }
        if first != 0 && count != 0 && maps[first - 1].joins(pieces[0]) {
            first -= 1;
            pieces[0].lo = maps[first].lo;
            pieces[0].physical = maps[first].physical;
        }
        if end < data.count && count != 0 && pieces[count - 1].joins(maps[end]) {
            pieces[count - 1].hi = maps[end].hi;
            end += 1;
        }
        let n = data.count - (end - first) + count;
        if n > data.capacity {
            data.capacity = (data.capacity.max(32) * 2).max(n);
            data.mappings = resize(data.mappings, data.capacity);
        }
        if end != first + count && end < data.count {
            ptr::copy(
                data.mappings.add(end),
                data.mappings.add(first + count),
                data.count - end,
            );
        }
        if count != 0 {
            ptr::copy_nonoverlapping(pieces.as_ptr(), data.mappings.add(first), count);
        }
        data.count = n;
    }
}

// Pages are grouped in 2 MiB leaves. A missing leaf can be skipped as a
// unit when unmapping, and a new one needs only one checked allocation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vm_pages(v: *mut Reservation, lo: u64, size: u64, source: *const u8) {
    unsafe {
        let mapped = !source.is_null();
        if mapped {
            let start = source.addr() as u64;
            remember(start, start.wrapping_add(size));
        }
        map_interval(v, lo, size, source);
        let state = &feo_nvn_vm_state;
        let generation = g_nvn_vp_gen.fetch_add(1, SeqCst).wrapping_add(1);
        (*state.overlap).fetch_add(1, Release);
        if mapped {
            (*v).page_top = (*v).page_top.max(lo + size);
        }
        let address = (*v).base.wrapping_add(lo as usize).addr() as u64;
        state
            .notes
            .add(generation as usize % NOTE_COUNT)
            .write(Note {
                generation,
                lo: address,
                hi: address.wrapping_add(size),
            });
        let data = &(*v).extra;
        if !data.log.is_null() {
            let index = data.changes.load(Relaxed) as usize % LOG_COUNT;
            data.log.add(index).write(Change { offset: lo, size });
            data.changes.fetch_add(1, Release);
        }
        let mut done = 0;
        while done < size {
            let index = ((lo + done) / PAGE) as usize;
            let slot = index % LEAF;
            let leaf = (*v).table.add(index / LEAF);
            if (*leaf).is_null() && mapped {
                *leaf = zeroed(LEAF);
            }
            let chunk = (((LEAF - slot) as u64) * PAGE).min(size - done);
            if !(*leaf).is_null() {
                for i in 0..chunk.div_ceil(PAGE) as usize {
                    let page = (*leaf).add(slot + i);
                    let offset = done as usize + i * PAGE as usize;
                    page.write(Page {
                        physical: if mapped {
                            source.wrapping_add(offset)
                        } else {
                            ptr::null()
                        },
                        generation,
                        live: if mapped { 1 } else { (*page).live },
                        shadow: 0,
                        stamp: 0,
                    });
                }
            }
            done += chunk;
        }
    }
}

unsafe fn page_at(v: *const Reservation, offset: u64) -> *mut Page {
    unsafe {
        let index = (offset / PAGE) as usize;
        let leaf = *(*v).table.add(index / LEAF);
        if leaf.is_null() {
            ptr::null_mut()
        } else {
            leaf.add(index % LEAF)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_vpool_unmapped(address: u64) -> i32 {
    if outside(address) {
        return 0;
    }
    let _lock = Locked::acquire();
    unsafe {
        let all = pools();
        // Oversized reservations use their full logical size, even when
        // only the leading 64 GiB have a contiguous host reservation.
        let mut start = 0;
        let mut end = all.len();
        if *feo_nvn_vm_state.oversized == 0 {
            start = locate(address);
            end = (start + 1).min(end);
        }
        for &v in &all[start..end] {
            let Some(offset) = address.checked_sub((*v).base.addr() as u64) else {
                continue;
            };
            if offset < (*v).size {
                let page = page_at(v, offset);
                return i32::from(page.is_null() || (*page).physical.is_null());
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_vpool_note(address: u64, out: *mut c_char, n: usize) {
    if n == 0 {
        return;
    }
    unsafe {
        out.write(0);
        let mu = feo_nvn_map_state.lock;
        if !os_unfair_lock_trylock(mu) {
            snprintf(out, n, c" (sparse pools busy)".as_ptr());
            return;
        }
        let _lock = Locked(mu);
        let Some(&v) = pools().get(locate(address)) else {
            return;
        };
        let Some(off) = address.checked_sub((*v).base.addr() as u64) else {
            return;
        };
        let page = page_at(v, off);
        let shadow = if !page.is_null() && (*page).shadow != 0 {
            c" (shadow copy)"
        } else {
            c""
        };
        let runs = entries((*v).run.cast::<Span>(), (*v).runs as usize);
        let i = runs.partition_point(|r| r.hi <= off);
        let where_ = if i < runs.len() && runs[i].lo <= off {
            c"in a mapped run"
        } else {
            c"in no run"
        };
        if !page.is_null() && !(*page).physical.is_null() {
            let pa = (*page).physical.wrapping_add((off % PAGE) as usize).addr() as u64;
            snprintf(out,n,c" sparse pool %p (+%#llx of %#llx reserved, %d runs): page mapped from physical %#llx%s, %s".as_ptr(),
                (*v).pool,off,(*v).length,(*v).runs,pa,shadow.as_ptr(),where_.as_ptr());
        } else {
            snprintf(
                out,
                n,
                c" sparse pool %p (+%#llx of %#llx reserved, %d runs): page not mapped%s, %s"
                    .as_ptr(),
                (*v).pool,
                off,
                (*v).length,
                (*v).runs,
                shadow.as_ptr(),
                where_.as_ptr(),
            );
        }
    }
}

// The old run table remains visible to Metal until replacement completes.
// Keep the common small update on the stack and combine the three scratch
// lists into one allocation for larger changes.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_vm_runs(v: *mut Reservation, lo: u64, hi: u64, mapped: i32) {
    if lo >= hi {
        return;
    }
    unsafe {
        let base = (*v).base;
        let addr = base.addr() as u64;
        let first = (addr + lo) / SEGMENT;
        let last = (addr + hi - 1) / SEGMENT;
        let changed = if mapped == 0 {
            2
        } else {
            (last - first + 1) as usize
        };
        let old = entries((*v).run.cast::<Span>(), (*v).runs as usize);
        let next = resize::<Span>(ptr::null_mut(), old.len() + changed + 2);
        let total = old.len() + 1 + 2 * changed;
        let mut fixed = [0usize; 32];
        let mut large;
        let scratch = if total <= fixed.len() {
            fixed.as_mut_ptr()
        } else {
            large = Vec::<usize>::with_capacity(total);
            large.as_mut_ptr()
        };
        let del = scratch.cast::<Arg>();
        let add = del.add(old.len() + 1);
        let sizes = add.add(changed).cast::<u64>();
        let (mut count, mut removed, mut added) = (0usize, 0usize, 0usize);
        let mut remove = |r: Span| {
            del.add(removed)
                .write(base.wrapping_add(r.lo as usize).cast());
            removed += 1;
        };
        let mut emit = |r: Span, register: bool| {
            next.add(count).write(r);
            count += 1;
            if register {
                add.add(added)
                    .write(base.wrapping_add(r.lo as usize).cast());
                sizes.add(added).write(r.hi - r.lo);
                added += 1;
            }
        };
        if mapped == 0 {
            for &run in old {
                if run.hi <= lo || run.lo >= hi {
                    emit(run, false);
                    continue;
                }
                remove(run);
                if run.lo < lo {
                    emit(Span { lo: run.lo, hi: lo }, true);
                }
                if run.hi > hi {
                    emit(Span { lo: hi, hi: run.hi }, true);
                }
            }
            mtl_vbuf_drop_range(base.wrapping_add(lo as usize).cast(), hi - lo);
        } else {
            let mut i = 0;
            for segment in first..=last {
                let left = lo.max((segment * SEGMENT).saturating_sub(addr));
                let right = hi.min((segment + 1) * SEGMENT - addr);
                let mut new = Span {
                    lo: left,
                    hi: right,
                };
                while i < old.len() {
                    let run = old[i];
                    let s = (addr + run.lo) / SEGMENT;
                    if s > segment || (s == segment && run.lo > right) {
                        break;
                    }
                    if s < segment || run.hi < left {
                        emit(run, false);
                    } else {
                        remove(run);
                        new.lo = new.lo.min(run.lo);
                        new.hi = new.hi.max(run.hi);
                    }
                    i += 1;
                }
                emit(new, true);
            }
            for &run in &old[i..] {
                emit(run, false);
            }
        }
        if removed != 0 || added != 0 {
            mtl_pool_replace(del, removed as i32, add, sizes, added as i32);
        }
        if count != 0 && (*v).registered == 0 {
            mtl_sparse_alias_delta(1);
            (*v).registered = 1;
        }
        if count > old.len() && count >= 1024 && count.is_power_of_two() {
            dm_log(
                c"[dm] [nvn] virtual pool %p: %d separate mapped runs".as_ptr(),
                (*v).pool,
                count as i32,
            );
        }
        free((*v).run.cast_mut());
        (*v).run = next.cast();
        (*v).runs = count as i32;
    }
}

// Retire the host page only if all its guest pages still have the same
// unmapped lineage. A mapping issued after the deferred unmap must win.
unsafe fn defer(v: *mut Reservation, offset: u64, length: u64) {
    unsafe {
        let state = &feo_nvn_map_state;
        let count = state.pending.cast_mut();
        if *count as usize == DEFERRED {
            (*state.lost).fetch_add(1, SeqCst);
            return;
        }
        let entry = Retired {
            reservation: v,
            offset,
            length,
            generation: g_nvn_vp_gen.load(SeqCst),
            fence: mtl_last_fence().wrapping_add(1),
        };
        feo_nvn_vm_state.retired.add(*count as usize).write(entry);
        *count += 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_map_collect() {
    unsafe {
        let done = mtl_completed_fence();
        let page = getpagesize() as u64;
        let state = &feo_nvn_map_state;
        let pending = state.pending.cast_mut();
        let retired = feo_nvn_vm_state.retired;
        let mut i = 0usize;
        while i < *pending as usize {
            let entry = retired.add(i).read();
            if entry.fence > done {
                i += 1;
                continue;
            }
            *pending -= 1;
            retired.add(i).write(retired.add(*pending as usize).read());
            let v = entry.reservation;
            if v.is_null() || !pools().contains(&v) {
                continue;
            }
            let mut offset = entry.offset.next_multiple_of(page);
            let end = (*v).length.min(entry.offset + entry.length);
            while offset + page <= end {
                let bytes = offset..offset + page;
                let mut group = bytes.step_by(PAGE as usize);
                let clean = group.clone().all(|a| {
                    let e = page_at(v, a);
                    e.is_null() || ((*e).physical.is_null() && (*e).generation <= entry.generation)
                });
                if clean {
                    let addr = (*v).base.wrapping_add(offset as usize).cast();
                    if mmap(addr, page as usize, 0, MAP_ANON_PRIVATE | MAP_FIXED, -1, 0).addr()
                        != usize::MAX
                    {
                        for a in &mut group {
                            let e = page_at(v, a);
                            if !e.is_null() {
                                (*e).live = 0;
                            }
                        }
                        (*state.released).fetch_add(1, SeqCst);
                    }
                }
                offset += page;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_map_apply(v: *mut Reservation, request: *const Request) -> i32 {
    unsafe {
        let r = request.read_unaligned();
        let page = getpagesize() as u64;
        let off = r.virtual_offset as u64;
        let size = r.size;
        let pa = r.physical_offset as u64;
        if range_end(r.virtual_offset, size).is_none_or(|end| end > (*v).size) {
            dm_log(
                c"[dm] [RED] virtual pool %p: request at %#llx+%#llx is beyond the pool's %#llx"
                    .as_ptr(),
                (*v).pool,
                off,
                size,
                (*v).size,
            );
            return 0;
        }
        if (off | size | pa) & (PAGE - 1) != 0 {
            dm_log(
                c"[dm] [RED] virtual pool %p: request %#llx+%#llx (physical offset %#llx) is not 4 KB aligned".as_ptr(),
                (*v).pool, off, size, pa,
            );
            return 0;
        }
        let ph = r.physical;
        let source = if ph.is_null() {
            ptr::null()
        } else {
            if (*ph).memory.is_null()
                || range_end(r.physical_offset, size).is_none_or(|end| end > (*ph).size)
            {
                dm_log(
                    c"[dm] [RED] virtual pool %p: physical pool %p (%#llx bytes, storage %p) cannot supply %#llx+%#llx".as_ptr(),
                    (*v).pool, ph, (*ph).size, (*ph).memory, pa, size,
                );
                return 0;
            }
            (*ph).memory.wrapping_add(pa as usize).cast_const()
        };
        let end = off + size;
        let address = (*v).base.wrapping_add(off as usize);
        let misaligned = end > (*v).length
            || (address.addr() as u64 | off | size | source.addr() as u64) & (page - 1) != 0;
        if misaligned && !ph.is_null() && feo_nvn_map_shadow(v, &r, source) != 0 {
            return 1;
        }
        feo_nvn_vm_pages(v, off, size, source);
        if (*v).extra.shadow_count != 0 {
            feo_nvn_vm_cut(v, off, end);
        }
        if misaligned {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Relaxed) {
                let reason = if end > (*v).length {
                    c"beyond the reservation"
                } else {
                    c"not aligned to the host page"
                };
                let action = if ph.is_null() { c"unmap" } else { c"map" };
                dm_log(
                    c"[dm] [nvn] virtual pool %p: a request %s (%s %#llx+%#llx) is kept in the page table only (later cases are not logged)".as_ptr(),
                    (*v).pool, reason.as_ptr(), action.as_ptr(), off, size,
                );
            }
            return 1;
        }
        if ph.is_null() {
            (*feo_nvn_map_state.kept).fetch_add(1, SeqCst);
            feo_nvn_vm_runs(v, off, end, 0);
            defer(v, off, size);
            return 1;
        }
        let mut mapped = address.addr();
        let (mut cur, mut max) = (0, 0);
        let task = mach_task_self_;
        let result = vm_remap(
            task,
            &mut mapped,
            size as usize,
            0,
            VM_FLAGS_OVERWRITE,
            task,
            source.addr(),
            0,
            &mut cur,
            &mut max,
            VM_INHERIT_NONE,
        );
        if result != 0 || mapped != address.addr() {
            dm_log(
                c"[dm] [RED] virtual pool remap %#lx → %p (%#llx bytes) failed: %d".as_ptr(),
                source.addr(),
                mapped as Ptr,
                size,
                result,
            );
            return 0;
        }
        // The source can be write-protected by the CPU dirty tracker.
        mprotect(address.cast(), size as usize, 3);
        feo_nvn_vm_runs(v, off, end, 1);
        if end >> 27 > (*v).top >> 27 {
            dm_log(
                c"[dm] [nvn] virtual pool %p: mapped up to %#llx (%d runs)".as_ptr(),
                (*v).pool,
                end,
                (*v).runs,
            );
        }
        (*v).top = (*v).top.max(end);
        1
    }
}

#[cfg(feo_nvn_vm_fixture)]
#[path = "checks/nvn_vm.rs"]
mod tests;

#[path = "nvn_shadow.rs"]
mod shadow;
