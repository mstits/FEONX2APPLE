// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Lazy snapshots for writes into sparse mappings which do not align to a
//! Mac page. Readback compares against these pages to distinguish writes by
//! the GPU from concurrent changes to the physical memory by the guest.
use super::{
    Locked, Reservation, Shadow, entries, exhausted, feo_nvn_vm_state, free, getpagesize, locate,
    pools, zeroed,
};
use core::{
    ptr,
    sync::atomic::Ordering::{Acquire, Relaxed, Release},
};

unsafe extern "C" {
    fn malloc(bytes: usize) -> super::Ptr;
}

#[unsafe(no_mangle)]
extern "C" fn nvn_shadow_sub_begin(fence: u64, sub: u64) {
    unsafe {
        (*feo_nvn_vm_state.current_fence).store(fence, Relaxed);
        (*feo_nvn_vm_state.current_sub).store(sub, Relaxed);
    }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_shadow_sub_end() {
    unsafe {
        (*feo_nvn_vm_state.current_fence).store(0, Relaxed);
    }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_shadow_gen() -> u64 {
    unsafe { (*feo_nvn_vm_state.snap_generation).load(Acquire) }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_shadow_active() -> i32 {
    unsafe { i32::from((*feo_nvn_vm_state.shadow_bytes).load(Relaxed) != 0) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_shadow_stats(shadow: *mut u64, snap: *mut u64) {
    unsafe {
        if !shadow.is_null() {
            shadow.write_unaligned((*feo_nvn_vm_state.shadow_bytes).load(Relaxed));
        }
        if !snap.is_null() {
            snap.write_unaligned((*feo_nvn_vm_state.snap_bytes).load(Relaxed));
        }
    }
}

// Called under the pool lock by both the guest-memory writer and the
// completion tracking paths. Once a page is armed, its comparison point
// stays fixed until the page is retired or updated by writeback.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_sparse_arm(
    v: *const Reservation,
    entry: *mut Shadow,
    lo: u64,
    hi: u64,
) {
    unsafe {
        let s = &feo_nvn_vm_state;
        let e = &mut *entry;
        let fence = (*s.current_fence).load(Relaxed);
        let sub = (*s.current_sub).load(Relaxed);
        if fence == 0 {
            e.fence = u64::MAX;
        } else {
            e.fence = e.fence.max(fence);
            e.sub = e.sub.max(sub);
        }
        if e.armed == e.pages || hi <= lo {
            return;
        }
        let page = getpagesize() as usize;
        let src = e.source.addr();
        let start = src & !(page - 1);
        let first = (src - start + (lo - e.offset) as usize) / page;
        let last = (src - start + (hi - e.offset) as usize - 1) / page;
        if e.snap.is_null() {
            e.snap = zeroed(e.pages as usize);
            (*s.snap_bytes).fetch_add(u64::from(e.pages) * size_of::<*mut u8>() as u64, Relaxed);
        }
        for index in first..(last + 1).min(e.pages as usize) {
            let slot = e.snap.add(index);
            if !(*slot).is_null() {
                continue;
            }
            let data = malloc(page).cast::<u8>();
            if data.is_null() {
                exhausted();
            }
            slot.write(data);
            e.armed += 1;
            (*s.snap_bytes).fetch_add(page as u64, Relaxed);
            // A partial page must preserve physical bytes outside this
            // mapping, even if two shadow runs share the same host page.
            let low = start + index * page;
            let physical = if e.alias_base.is_null() {
                e.source.with_addr(low)
            } else {
                e.alias_base.add(index * page).cast_const()
            };
            ptr::copy_nonoverlapping(physical, data, page);
            let a = low.max(src);
            let b = (low + page).min(src + e.size as usize);
            if a < b {
                let mapped = (*v).base.add(e.offset as usize + (a - src));
                ptr::copy_nonoverlapping(mapped, data.add(a - low), b - a);
            }
        }
    }
}

// The sorted list has no overlapping entries. For a cold GML range we
// still report overlap without arming it, so completion checks its log.
unsafe fn overlap(v: *const Reservation, lo: u64, hi: u64, arm: bool) -> bool {
    unsafe {
        let count = (*v).extra.shadow_count;
        let shadows = (*v).extra.shadows;
        let first = entries(shadows, count).partition_point(|e| e.offset + e.size <= lo);
        let mut found = false;
        for index in first..count {
            let e = shadows.add(index);
            let start = (*e).offset;
            if start >= hi {
                break;
            }
            if !arm {
                return true;
            }
            feo_nvn_sparse_arm(v, e, lo.max(start), hi.min(start + (*e).size));
            found = true;
        }
        found
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_shadow_arm(address: u64, size: u64) -> i32 {
    if nvn_shadow_active() == 0 || size == 0 {
        return 0;
    }
    let end = address.saturating_add(size);
    let mut hit = false;
    let _lock = Locked::acquire();
    unsafe {
        for &v in &pools()[locate(address)..] {
            let base = (*v).base.addr() as u64;
            if base >= end {
                break;
            }
            if (*v).extra.shadow_count == 0 || address >= base + (*v).size {
                continue;
            }
            hit |= overlap(
                v,
                address.saturating_sub(base),
                (end - base).min((*v).size),
                true,
            );
        }
    }
    i32::from(hit)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_shadow_arm_gml(
    los: *const u64,
    his: *const u64,
    flags: *const u8,
    count: i32,
) -> i32 {
    if nvn_shadow_active() == 0 || count <= 0 {
        return 0;
    }
    let count = count as usize;
    let mut hit = false;
    let mut next = 0;
    let _lock = Locked::acquire();
    unsafe {
        for &v in pools() {
            if next == count {
                break;
            }
            if (*v).extra.shadow_count == 0 {
                continue;
            }
            let base = (*v).base.addr() as u64;
            let end = base + (*v).length;
            while next < count && his.add(next).read_unaligned() <= base {
                next += 1;
            }
            let mut j = next;
            while j < count {
                let lo = los.add(j).read_unaligned();
                if lo >= end {
                    break;
                }
                let hi = his.add(j).read_unaligned();
                hit |= overlap(
                    v,
                    lo.saturating_sub(base),
                    hi.min(end) - base,
                    *flags.add(j) != 0,
                );
                if hi <= end {
                    next = j + 1;
                }
                j += 1;
            }
        }
    }
    i32::from(hit)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_shadow_drop(entry: *mut Shadow, page: u64) {
    unsafe {
        let e = &mut *entry;
        if e.snap.is_null() {
            return;
        }
        let bytes = u64::from(e.pages) * size_of::<*mut u8>() as u64 + u64::from(e.armed) * page;
        for &p in entries(e.snap, e.pages as usize) {
            free(p.cast());
        }
        free(e.snap.cast());
        e.snap = ptr::null_mut();
        e.armed = 0;
        e.fence = 0;
        e.sub = 0;
        let s = &feo_nvn_vm_state;
        (*s.snap_bytes).fetch_sub(bytes, Relaxed);
        (*s.snap_generation).fetch_add(1, Release);
        (*s.overlap).fetch_add(1, Release);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_shadow_trim(done: u64, current: u64, idle: u64) -> u64 {
    unsafe {
        let bytes = &*feo_nvn_vm_state.snap_bytes;
        if bytes.load(Relaxed) == 0 {
            return 0;
        }
        let page = getpagesize() as u64;
        let before = bytes.load(Relaxed);
        let lock = Locked::acquire();
        for &v in pools() {
            for i in 0..(*v).extra.shadow_count {
                let e = (*v).extra.shadows.add(i);
                if (*e).snap.is_null() || (*e).fence == 0 || (*e).fence > done {
                    continue;
                }
                if idle != 0 && current.saturating_sub((*e).sub) < idle {
                    continue;
                }
                feo_nvn_shadow_drop(e, page);
            }
        }
        drop(lock);
        before.saturating_sub(bytes.load(Relaxed))
    }
}
