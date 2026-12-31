// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Ordered index assembly for the Metal draw and geometry capture paths.
// The caller owns input and output storage. Reads tolerate unaligned guest
// indices. No heap allocation, synchronization or temporary index buffers.

#[unsafe(no_mangle)]
pub(crate) extern "C" fn nvn_quad_strip_triangles(n: usize) -> usize {
    (n / 2).saturating_sub(1) * 2
}

// Keep A as the provoking vertex in both triangles. The quad strip uses
// diagonal A-D while independent quads use diagonal A-C.
#[inline]
fn strip(a: u32, b: u32, c: u32, d: u32) -> [u32; 6] {
    [a, b, d, a, d, c]
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_quad_strip_emit(out: *mut u32, a: u32, b: u32, c: u32, d: u32) {
    if !out.is_null() {
        unsafe { out.cast::<[u32; 6]>().write_unaligned(strip(a, b, c, d)) }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn nvn_geo_topology(prim: i32) -> i32 {
    match prim {
        0 => 0,
        1..=3 => 1,
        10 | 11 => 2,
        4..=8 => 3,
        12 => 4,
        _ => -1,
    }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn nvn_geo_width(topology: i32) -> i32 {
    [1, 2, 4, 3, 6].get(topology as usize).copied().unwrap_or(0)
}

fn run_words(prim: i32, n: usize) -> Option<usize> {
    match prim {
        0 => Some(n),
        1 => Some(n / 2 * 2),
        2 => {
            if n < 2 {
                Some(0)
            } else {
                n.checked_mul(2)
            }
        }
        3 => n.saturating_sub(1).checked_mul(2),
        4 => Some(n / 3 * 3),
        5 | 6 => n.saturating_sub(2).checked_mul(3),
        7 => (n / 4).checked_mul(6),
        8 => nvn_quad_strip_triangles(n).checked_mul(3),
        10 => Some(n / 4 * 4),
        11 => n.saturating_sub(3).checked_mul(4),
        12 => Some(n / 6 * 6),
        _ => None,
    }
}

// The dispatch is outside each inner loop. Index sources are specialized
// once per draw for sequential vertices or 8-, 16- and 32-bit words.
#[inline]
unsafe fn emit(prim: i32, n: usize, words: usize, read: impl Fn(usize) -> u32, out: *mut u32) {
    if words == 0 {
        return;
    }
    // run_words bounds each index access and output group.
    unsafe {
        match prim {
            2 | 3 => {
                for i in 0..n - 1 {
                    out.cast::<[u32; 2]>()
                        .add(i)
                        .write_unaligned([read(i), read(i + 1)]);
                }
                if prim == 2 {
                    out.cast::<[u32; 2]>()
                        .add(n - 1)
                        .write_unaligned([read(n - 1), read(0)])
                }
            }
            5 => {
                for i in 0..n - 2 {
                    let odd = i & 1;
                    out.cast::<[u32; 3]>().add(i).write_unaligned([
                        read(i + odd),
                        read(i + 1 - odd),
                        read(i + 2),
                    ]);
                }
            }
            6 => {
                let first = read(0);
                for i in 0..n - 2 {
                    out.cast::<[u32; 3]>().add(i).write_unaligned([
                        first,
                        read(i + 1),
                        read(i + 2),
                    ]);
                }
            }
            7 | 8 => {
                for i in 0..words / 6 {
                    let base = if prim == 8 { 2 * i } else { 4 * i };
                    let (a, b, c, d) = (read(base), read(base + 1), read(base + 2), read(base + 3));
                    let indices = if prim == 8 {
                        strip(a, b, c, d)
                    } else {
                        [a, b, c, a, c, d]
                    };
                    out.cast::<[u32; 6]>().add(i).write_unaligned(indices);
                }
            }
            11 => {
                for i in 0..n - 3 {
                    out.cast::<[u32; 4]>().add(i).write_unaligned([
                        read(i),
                        read(i + 1),
                        read(i + 2),
                        read(i + 3),
                    ]);
                }
            }
            _ => {
                for i in 0..words {
                    out.add(i).write_unaligned(read(i))
                }
            }
        }
    }
}

// On arm64, SHRN keeps the middle eight bits of each pair of bytes.
// The low and high nibbles are the even and odd lanes respectively.
// A set nibble marks one index, in the same order as the input.
#[inline]
fn marker_mask(flags: [u8; 16]) -> u64 {
    use core::arch::aarch64::{
        vget_lane_u64, vld1q_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };
    // SAFETY: NEON is baseline on Apple silicon. The only load reads
    // exactly sixteen initialized bytes from the local array.
    unsafe {
        let pairs = vreinterpretq_u16_u8(vld1q_u8(flags.as_ptr()));
        vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(pairs)))
    }
}

// Retain a scalar prefix for dense restarts. For longer runs LLVM compares
// indices in their native width. Narrow lanes can locate the first match
// directly. On 32-bit indices a scalar replay of the hit block is cheaper.
#[inline]
fn run_end<T: PartialEq>(mut i: usize, n: usize, stop: T, read: impl Fn(usize) -> T) -> usize {
    let narrow = size_of::<T>() < 4;
    let prefix = if narrow { 8 } else { 12 };
    for _ in 0..prefix {
        if i == n || read(i) == stop {
            return i;
        }
        i += 1;
    }
    while n - i >= 16 {
        if narrow {
            let flags = core::array::from_fn(|j| 0u8.wrapping_sub(u8::from(read(i + j) == stop)));
            let mask = marker_mask(flags);
            if mask != 0 {
                return i + mask.trailing_zeros() as usize / 4;
            }
        } else {
            let mut hit = false;
            for j in 0..16 {
                hit |= read(i + j) == stop;
            }
            if hit {
                break;
            }
        }
        i += 16;
    }
    while i < n && read(i) != stop {
        i += 1;
    }
    i
}

#[inline]
unsafe fn assemble<T: Copy + TryFrom<u32> + Into<u32> + PartialEq>(
    prim: i32,
    n: usize,
    read: impl Fn(usize) -> T,
    marker: Option<u32>,
    out: *mut u32,
    capacity: usize,
) -> Option<usize> {
    // An out-of-range marker cannot equal a zero-extended source index.
    let marker = marker.and_then(|value| T::try_from(value).ok());
    let mut begin = 0;
    let mut used = 0usize;
    while begin < n {
        let end = marker.map_or(n, |stop| run_end(begin, n, stop, &read));
        let words = run_words(prim, end - begin)?;
        let total = used.checked_add(words)?;
        if total > capacity {
            return None;
        }
        if !out.is_null() && words != 0 {
            unsafe {
                emit(
                    prim,
                    end - begin,
                    words,
                    |i| read(begin + i).into(),
                    out.add(used),
                )
            }
        }
        used = total;
        if end == n {
            break;
        }
        begin = end + 1;
    }
    Some(used)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_expand_primitive(
    out: *mut u32,
    src: *const u8,
    count: u32,
    bytes: u32,
    prim: u32,
    restart: i32,
    index: u32,
) -> u32 {
    let prim = match prim {
        4 | 6 | 8 => prim as i32,
        _ => 7,
    };
    let n = count as usize;
    // This entry point has no capacity argument. The caller reserves space
    // for the full draw before passing out. Removing restarts can only shrink it.
    if out.is_null() || run_words(prim, n).is_none_or(|w| w > u32::MAX as usize) {
        return 0;
    }
    let marker = (restart != 0).then_some(index);
    let written = unsafe {
        if src.is_null() {
            assemble(prim, n, |i| i as u32, marker, out, u32::MAX as usize)
        } else {
            match bytes {
                1 => assemble(prim, n, |i| *src.add(i), marker, out, u32::MAX as usize),
                2 => assemble(
                    prim,
                    n,
                    |i| src.cast::<u16>().add(i).read_unaligned(),
                    marker,
                    out,
                    u32::MAX as usize,
                ),
                _ => assemble(
                    prim,
                    n,
                    |i| src.cast::<u32>().add(i).read_unaligned(),
                    marker,
                    out,
                    u32::MAX as usize,
                ),
            }
        }
    };
    written.unwrap_or(0) as u32
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_geo_assemble(
    prim: i32,
    src: *const u32,
    n: usize,
    restart: i32,
    index: u32,
    out: *mut u32,
    capacity: usize,
) -> usize {
    if nvn_geo_topology(prim) < 0 {
        return usize::MAX;
    }
    if restart == 0 && out.is_null() {
        return run_words(prim, n).unwrap_or(usize::MAX);
    }
    const MAX_WORDS: usize = isize::MAX as usize / 4;
    if n > MAX_WORDS || (n != 0 && src.is_null()) {
        return usize::MAX;
    }
    let marker = (restart != 0).then_some(index);
    let read = |i: usize| unsafe { src.add(i).read_unaligned() };
    // Preflight before any store, even when several runs precede the failure.
    let words = if marker.is_none() {
        run_words(prim, n)
    } else {
        unsafe { assemble(prim, n, read, marker, core::ptr::null_mut(), usize::MAX) }
    };
    let Some(words) = words else {
        return usize::MAX;
    };
    if out.is_null() || words == 0 {
        return words;
    }
    if words > capacity || words > MAX_WORDS {
        return usize::MAX;
    }
    if marker.is_none() && matches!(prim, 0 | 1 | 4 | 10 | 12) {
        unsafe { core::ptr::copy(src.cast::<u8>(), out.cast::<u8>(), words * 4) };
        return words;
    }
    unsafe { assemble(prim, n, read, marker, out, words) }.unwrap_or(usize::MAX)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_geo_capture_runs(ids: *const u32, n: usize) -> usize {
    if n == 0 || ids.is_null() || n > isize::MAX as usize / 4 {
        return 0;
    }
    let ids = unsafe { core::slice::from_raw_parts(ids, n) };
    1 + ids
        .windows(2)
        .filter(|v| v[0].wrapping_add(1) != v[1])
        .count()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_geo_compact_map(
    map: *const u32,
    words: usize,
    lo: u32,
    ids: *const u32,
    n: usize,
    out: *mut u32,
) -> i32 {
    if words == 0 {
        return 1;
    }
    if ids.is_null() || map.is_null() || out.is_null() || n.max(words) > isize::MAX as usize / 4 {
        return 0;
    }
    let ids = unsafe { core::slice::from_raw_parts(ids, n) };
    for i in 0..words {
        let key = unsafe { map.add(i).read_unaligned() }.wrapping_add(lo);
        let pos = ids.partition_point(|&value| value < key);
        if ids.get(pos) != Some(&key) || pos > u32::MAX as usize {
            return 0;
        }
        unsafe { out.add(i).write_unaligned(pos as u32) }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::run_end;

    #[test]
    fn wide_restart_marker_does_not_truncate() {
        let indices = [u8::MAX; 96];
        for bytes in [1, 2] {
            let mut out = [0u32; 48];
            // SAFETY: 48 indices fit at either width. With the index list
            // already in triangles, expansion writes at most 48 words.
            let n = unsafe {
                super::nvn_expand_primitive(
                    out.as_mut_ptr(),
                    indices.as_ptr(),
                    48,
                    bytes,
                    4,
                    1,
                    u32::MAX,
                )
            };
            assert_eq!(n, 48);
            assert_eq!(out, [if bytes == 1 { 0xff } else { 0xffff }; 48]);
        }
    }

    #[test]
    fn restart_at_every_lane_and_tail() {
        let mut indices = [1u8; 96];
        for begin in 0..16 {
            for len in 0..=80 {
                let end = begin + len;
                for first in begin..=end {
                    // Include adjacent markers. Indexing the exact slice also
                    // checks the no-marker case at each possible tail length.
                    indices.fill(1);
                    indices[first..(first + 2).min(end)].fill(0);
                    let input = &indices[begin..end];
                    assert_eq!(run_end(begin, end, 0, |i| input[i - begin]), first);
                    assert_eq!(
                        run_end(begin, end, 0, |i| u16::from(input[i - begin])),
                        first
                    );
                    assert_eq!(
                        run_end(begin, end, 0, |i| u32::from(input[i - begin])),
                        first
                    );
                }
            }
        }
    }
}
