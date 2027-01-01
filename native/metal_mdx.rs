// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Indirect draw masks. The renderer owns and serializes the backing ranges
//! and tag tables. No borrow of their storage survives a call or allocation.

use core::{
    ffi::{c_char, c_void},
    slice,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct Span {
    lo: u64,
    hi: u64,
}

type Grow = unsafe extern "C" fn(*mut c_void, usize, *const c_char) -> *mut c_void;

// The renderer filters absent records and zero lengths before calling.
// A missing backing address or wrap invalidates the whole tag on any update.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_mdx_rng_add(
    data: &mut *mut Span,
    len: &mut i32,
    cap: &mut i32,
    lo: &mut u64,
    hi: &mut u64,
    start: u64,
    bytes: u64,
    grow: Grow,
) -> i32 {
    let Some(end) = start.checked_add(bytes) else {
        return 1;
    };
    if start == 0 {
        return 1;
    }
    *lo = (*lo).min(start);
    *hi = (*hi).max(end);
    let n = *len as usize;
    if n != 0 {
        // Only the initialized prefix is readable. Coalesce consecutive
        // records immediately, including records visited in reverse order.
        let last = unsafe { &mut *data.add(n - 1) };
        if start <= last.hi && end >= last.lo {
            last.lo = last.lo.min(start);
            last.hi = last.hi.max(end);
            return 0;
        }
    }
    if *len == *cap {
        // At most two spans per record/count pair. The two tag tables
        // together hold far fewer entries than i32::MAX / 2.
        *cap = 64.max(*cap * 2);
        *data = unsafe {
            grow(
                data.cast(),
                *cap as usize * size_of::<Span>(),
                c"indirect-count mask backing ranges".as_ptr(),
            )
            .cast()
        };
    }
    unsafe { data.add(n).write(Span { lo: start, hi: end }) };
    *len += 1;
    0
}

// Adding a span updates the global hull even when the span is coalesced.
// Neither sorting nor merging changes its extrema.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_mdx_rng_finish(data: *mut Span, len: i32) -> i32 {
    if len <= 1 {
        return len;
    }
    let a = unsafe { slice::from_raw_parts_mut(data, len as usize) };
    if a.windows(2).all(|pair| pair[0].hi < pair[1].lo) {
        return len;
    }
    a.sort_unstable_by_key(|span| span.lo);
    let mut last = 0;
    for i in 1..a.len() {
        let next = a[i];
        if next.lo <= a[last].hi {
            a[last].hi = a[last].hi.max(next.hi);
        } else {
            last += 1;
            a[last] = next;
        }
    }
    (last + 1) as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_mdx_rng_hits(data: *const Span, len: i32, lo: u64, hi: u64) -> i32 {
    // The caller has rejected empty tables and misses outside the hull.
    let a = unsafe { slice::from_raw_parts(data, len as usize) };
    let index = a.partition_point(|span| span.hi <= lo);
    i32::from(index < a.len() && a[index].lo < hi)
}

// Strides are signed. The last record's displacement must fit a positive
// int64_t even when scanning backwards. Leave both outputs alone on failure.
#[unsafe(no_mangle)]
unsafe extern "C" fn mdx_multi_span(
    ind: u64,
    stride: i64,
    count: u32,
    width: u64,
    lo: *mut u64,
    span: *mut u64,
) -> i32 {
    if ind == 0 || count == 0 {
        return 0;
    }
    let Some(distance) = stride.unsigned_abs().checked_mul(u64::from(count - 1)) else {
        return 0;
    };
    if distance > i64::MAX as u64 {
        return 0;
    }
    let Some(base) = ind.checked_sub(if stride < 0 { distance } else { 0 }) else {
        return 0;
    };
    let Some(bytes) = distance.checked_add(width) else {
        return 0;
    };
    if base.checked_add(bytes).is_none() {
        return 0;
    }
    unsafe {
        lo.write(base);
        span.write(bytes);
    }
    1
}

#[repr(C)]
struct Range {
    ind: u64,
    cnt: u64,
    out: u64,
    tag: u64,
    ibuf: u64,
    ib_gpu: u64,
    ib_len: u64,
    icb_range_gpu: u64,
    icb: *mut c_void,
    stride: i64,
    max_n: u32,
    words: u32,
    itype: u8,
    prim: u8,
    use_icb: u8,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_mdxr_find(
    ranges: *const Range,
    len: i32,
    tag: u64,
    ind: u64,
    cnt: u64,
    stride: i64,
    max_n: u32,
    words: u32,
    ibuf: u64,
    itype: u8,
    prim: u8,
    use_icb: u8,
) -> *const Range {
    let ranges = unsafe { slice::from_raw_parts(ranges, len as usize) };
    for e in ranges {
        if e.tag == tag
            && e.ind == ind
            && e.cnt == cnt
            && e.stride == stride
            && e.max_n == max_n
            && e.words == words
            && e.ibuf == ibuf
            && e.itype == itype
            && e.prim == prim
            && e.use_icb == use_icb
        {
            return e;
        }
    }
    core::ptr::null()
}

#[repr(C)]
struct Draw {
    ind: u64,
    cnt: u64,
    out: u64,
    tag: u64,
    ibuf: u64,
    ib_gpu: u64,
    ib_len: u64,
    words: u32,
    index: u32,
    itype: u8,
}

#[repr(C)]
struct Mesh {
    ind: u64,
    site: u64,
    gpu: u64,
    tag: u64,
    buf: *mut c_void,
    cpu: *mut u8,
}

const SLOTS: usize = 1 << 16;
const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;
const SECOND: u64 = 0xd6e8_feb8_6659_fd93;
const MIX: u64 = 0xbf58_476d_1ce4_e5b9;

const _: () = {
    assert!(size_of::<Span>() == 16);
    assert!(size_of::<Range>() == 96);
    assert!(size_of::<Draw>() == 72);
    assert!(size_of::<Mesh>() == 48);
};

// One prescan inserts at most a quarter of the table. A tag is retired
// before it can fill the table, so probing always finds a match or stale slot.
#[inline]
fn slot(hash: u64, matches: impl Fn(usize) -> bool) -> usize {
    let mut i = (hash.wrapping_mul(GOLDEN) >> 48) as usize;
    while !matches(i) {
        i = (i + 1) & (SLOTS - 1);
    }
    i
}

#[unsafe(no_mangle)]
extern "C" fn feo_mdx_slot_ib(
    entries: &[Draw; SLOTS],
    tag: u64,
    ind: u64,
    cnt: u64,
    words: u32,
    index: u32,
    ibuf: u64,
    itype: u8,
) -> usize {
    let ib = if ibuf == 0 {
        0
    } else {
        ibuf ^ (u64::from(itype) << 56)
    };
    let draw = (u64::from(index) << 32) | u64::from(words);
    let hash = ind
        ^ cnt.wrapping_mul(SECOND)
        ^ draw.wrapping_mul(MIX)
        ^ ib.wrapping_mul(0x94d0_49bb_1331_11eb);
    slot(hash, |i| {
        let e = &entries[i];
        e.tag != tag
            || (e.ind == ind
                && e.cnt == cnt
                && e.words == words
                && e.index == index
                && e.ibuf == ibuf
                && e.itype == itype)
    })
}

#[unsafe(no_mangle)]
extern "C" fn feo_mdx_c0_slot(entries: &[Mesh; SLOTS], tag: u64, ind: u64, site: u64) -> usize {
    slot(ind ^ site.wrapping_mul(SECOND), |i| {
        let e = &entries[i];
        e.tag != tag || (e.ind == ind && e.site == site)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mdx_site(p: *const u8, ret: *const *const u8, depth: i32) -> u64 {
    let mut hash = (p as u64).wrapping_mul(GOLDEN) ^ (u64::from(depth as u32) << 32);
    if depth > 0 {
        for &address in unsafe { slice::from_raw_parts(ret, depth as usize) } {
            hash = (hash ^ address as u64).wrapping_mul(MIX);
            hash ^= hash >> 27;
        }
    }
    hash.max(1)
}

#[cfg(feo_host_msl)]
#[path = "metal_m6_mdx.rs"]
mod mask;
