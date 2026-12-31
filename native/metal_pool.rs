// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Address index over the renderer's memory pools. The caller holds g_mu
//! and owns the two realloc-backed arrays. Only their active prefix is
//! initialized. The renderer invalidates it when changing a pool in place.
use core::{
    ffi::{CStr, c_char, c_void},
    mem::MaybeUninit,
    ptr, slice,
};

const REACH_SPAN: i32 = 3;

// The adapter checks the stride and every field we access. Leave the
// intervening buffer reference, counters and padding opaque.
#[repr(C)]
struct Pool {
    lo: usize,
    hi: usize,
    buffer: [MaybeUninit<u8>; 56],
    reach: i32,
    stats: [MaybeUninit<u8>; 28],
}
const _: () = assert!(size_of::<Pool>() == 104 && core::mem::offset_of!(Pool, reach) == 72);

impl Pool {
    // A single arm64 wide comparison orders starts ascending, then ends
    // descending, without branching on identical start addresses.
    fn key(&self) -> u128 {
        ((self.lo as u128) << 64) | (!self.hi) as u128
    }
}

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn qsort_r(
        data: *mut c_void,
        count: usize,
        width: usize,
        context: *mut c_void,
        cmp: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> i32,
    );
}

unsafe fn grow<T>(data: &mut *mut T, cap: usize, name: &CStr) {
    let bytes = cap * size_of::<T>();
    let next = unsafe { realloc(data.cast(), bytes) };
    if next.is_null() {
        unsafe {
            dm_log(
                c"[dm] [nvn-mtl] FATAL no memory for %s (%zu bytes)".as_ptr(),
                name.as_ptr(),
                bytes,
            );
        }
        std::process::abort();
    }
    *data = next.cast();
}

#[inline]
unsafe fn reserve(order: &mut *mut i32, max_hi: &mut *mut usize, cap: &mut i32, n: i32) {
    if *cap < n {
        *cap = n.saturating_mul(2);
        unsafe {
            grow(order, *cap as usize, c"the memory pool index");
            grow(max_hi, *cap as usize, c"the memory pool index max hi");
        }
    }
}

// Equal ranges may have different reach and ownership. Use Darwin's
// qsort_r for the same tie order as the renderer's qsort, with the pool
// table supplied as context instead of a mutable global.
unsafe extern "C" fn compare(pools: *mut c_void, a: *const c_void, b: *const c_void) -> i32 {
    let pool = |index: *const c_void| unsafe {
        let i = index.cast::<i32>().read_unaligned() as usize;
        &*pools.cast::<Pool>().add(i)
    };
    let a = pool(a);
    let b = pool(b);
    if a.lo == b.lo {
        b.hi.cmp(&a.hi) as i32
    } else if a.lo < b.lo {
        -1
    } else {
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pidx_sort(
    pools: *const Pool,
    count: i32,
    order: &mut *mut i32,
    max_hi: &mut *mut usize,
    cap: &mut i32,
) {
    if count == 0 {
        return;
    }
    let n = count as usize;
    unsafe {
        reserve(order, max_hi, cap, count);
        for i in 0..n {
            order.add(i).write(i as i32);
        }
        // A strictly ordered run needs no rebuild sort. Keep ties on the
        // Darwin path even if adjacent entries already have equal keys.
        let pools_view = slice::from_raw_parts(pools, n);
        if !pools_view
            .windows(2)
            .all(|pair| pair[0].key() < pair[1].key())
        {
            qsort_r(
                order.cast(),
                n,
                size_of::<i32>(),
                pools.cast_mut().cast(),
                compare,
            );
        }
        let mut high = 0;
        for (i, &id) in slice::from_raw_parts(*order, n).iter().enumerate() {
            high = high.max(pools_view[id as usize].hi);
            max_hi.add(i).write(high);
        }
    }
}

#[inline]
fn lower_bound(pools: &[Pool], order: &[i32], id: i32) -> usize {
    let key = pools[id as usize].key();
    order.partition_point(|&i| pools[i as usize].key() < key)
}

// The new pool has already been appended. Shift just the initialized
// suffix, then raise the old prefix maxima only until they catch up.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pidx_insert(
    pools: *const Pool,
    count: i32,
    order: &mut *mut i32,
    max_hi: &mut *mut usize,
    cap: &mut i32,
    id: i32,
) {
    let n = count as usize;
    let pools = unsafe { slice::from_raw_parts(pools, n) };
    unsafe { reserve(order, max_hi, cap, count) };
    let existing = unsafe { slice::from_raw_parts(*order, n - 1) };
    let pos = if existing
        .last()
        .is_some_and(|&i| pools[i as usize].key() < pools[id as usize].key())
    {
        existing.len()
    } else {
        lower_bound(pools, existing, id)
    };
    let tail = n - 1 - pos;
    let mut high = pools[id as usize].hi;
    unsafe {
        if pos > 0 {
            high = high.max(*max_hi.add(pos - 1));
        }
        let dst = order.add(pos);
        let prefix = max_hi.add(pos);
        if tail > 0 {
            ptr::copy(dst, dst.add(1), tail);
            ptr::copy(prefix, prefix.add(1), tail);
        }
        dst.write(id);
        prefix.write(high);
        for value in slice::from_raw_parts_mut(prefix.add(1), tail) {
            if *value >= high {
                break;
            }
            *value = high;
        }
    }
}

#[inline]
fn locate(pools: &[Pool], order: &[i32], id: i32) -> Option<usize> {
    let start = lower_bound(pools, order, id);
    for (offset, &candidate) in order[start..].iter().enumerate() {
        if pools[candidate as usize].lo != pools[id as usize].lo {
            break;
        }
        if candidate == id {
            return Some(start + offset);
        }
    }
    None
}

// A missing slot invalidates the index for a full rebuild. The renderer
// performs its swap immediately after this call, even on invalidation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pidx_remove(
    pools: *const Pool,
    count: i32,
    order: *mut i32,
    max_hi: *mut usize,
    rm: i32,
    last: i32,
) -> i32 {
    let n = count as usize;
    let pools = unsafe { slice::from_raw_parts(pools, n) };
    let order = unsafe { slice::from_raw_parts_mut(order, n) };
    let max_hi = unsafe { slice::from_raw_parts_mut(max_hi, n) };
    let Some(pos) = locate(pools, order, rm) else {
        return 0;
    };
    let moved = if rm != last {
        let Some(slot) = locate(pools, order, last) else {
            return 0;
        };
        Some(slot - usize::from(slot > pos))
    } else {
        None
    };
    order.copy_within(pos + 1.., pos);
    max_hi.copy_within(pos + 1.., pos);
    let mut high = if pos > 0 { max_hi[pos - 1] } else { 0 };
    for k in pos..n - 1 {
        high = high.max(pools[order[k] as usize].hi);
        if max_hi[k] == high {
            break;
        }
        max_hi[k] = high;
    }
    // Delay renumbering until all reads of the old pool table are done.
    if let Some(slot) = moved {
        order[slot] = rm;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pidx_first_base_overlap(
    pools: *const Pool,
    count: i32,
    order: *const i32,
    lo: usize,
) -> i32 {
    if count == 0 {
        return 0;
    }
    let pools = unsafe { slice::from_raw_parts(pools, count as usize) };
    let order = unsafe { slice::from_raw_parts(order, count as usize) };
    let end = order.partition_point(|&i| pools[i as usize].lo <= lo);
    for (k, &id) in order[..end].iter().enumerate().rev() {
        let pool = &pools[id as usize];
        if pool.reach != REACH_SPAN {
            return k as i32 + i32::from(pool.hi <= lo);
        }
    }
    0
}
