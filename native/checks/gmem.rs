//! Match the shader-visible directory word for word against nvn_gmem_map.h.
mod parity;
use parity::Rng;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    slice,
};

const PAGE: u64 = 1 << 12;
const TIB: u64 = 1 << 40;
const LIMIT: u64 = 1 << 48;
const ENTRIES: usize = 16384;
const ENTRY_BYTES: usize = 32;
const HEADER: usize = 12;
const TAIL: u32 = (ENTRIES * ENTRY_BYTES / 4 + HEADER) as u32;
const TRIALS: usize = 512;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Range {
    lo: u64,
    hi: u64,
    delta: u64,
    map_idx: u32,
}

#[repr(C)]
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    l1_base: u64,
    l1_span: u64,
    l1_ncells: u32,
    l2_blocks: u32,
    l1_word_off: u32,
    l2_word_off: u32,
    l1_words: usize,
    l2_pad_words: usize,
    l2_words: usize,
    total_words: usize,
    l1l2_valid: i32,
    need_radix: i32,
}

parity::paired! {
    fn nvn_gmem_coalesce(src: *const Range, count: usize, dst: *mut Range) -> usize;
    fn nvn_gmem_plan(src: *const Range, count: usize, offset: u32, plan: *mut Plan);
    fn nvn_gmem_fill(plan: *const Plan, src: *const Range, count: usize, zero: u64, l2: u64,
                     radix: u32, header: *mut u32, tail: *mut u32);
    fn nvn_gmem_radix_build(src: *const u8, count: i32, base: u32, words: *mut usize) -> *mut u32;
}

unsafe extern "C" {
    fn free(p: *mut c_void);
}

fn compare_words(actual: &[u32], expected: &[u32]) {
    assert_eq!(actual.len(), expected.len());
    if let Some(i) = actual.iter().zip(expected).position(|(a, b)| a != b) {
        panic!("word {i}: {:#x} != {:#x}", actual[i], expected[i]);
    }
}

fn radix(raw: &[Range], base: u32, shift: usize) {
    // The host packs records by byte, with slot zero reserved. Exercise
    // unaligned loads and non-zero reserved fields as well as aligned inputs.
    let count = raw.len() + 1;
    let mut entries = vec![0xa5; count * ENTRY_BYTES + shift];
    let table = &mut entries[shift..];
    table[..ENTRY_BYTES].fill(0);
    for (dst, r) in table[ENTRY_BYTES..].chunks_exact_mut(ENTRY_BYTES).zip(raw) {
        dst[..8].copy_from_slice(&r.lo.to_ne_bytes());
        dst[8..16].copy_from_slice(&r.hi.to_ne_bytes());
        dst[16..24].copy_from_slice(&r.delta.to_ne_bytes());
    }
    let src = table.as_ptr();
    let (mut n, mut m) = (usize::MAX, usize::MAX);
    // SAFETY: both functions get count complete records. Each successful
    // call returns its own malloc allocation with the reported word count.
    unsafe {
        let a = native::nvn_gmem_radix_build(src, count as i32, base, &mut n);
        let b = reference::nvn_gmem_radix_build(src, count as i32, base, &mut m);
        assert_eq!(n, m);
        assert!(!a.is_null() && !b.is_null() && n >= 512);
        compare_words(slice::from_raw_parts(a, n), slice::from_raw_parts(b, m));
        free(a.cast());
        free(b.cast());
    }
}

fn trial(raw: &[Range], offset: u32) {
    let mut a = vec![Range::default(); raw.len()];
    let mut b = a.clone();
    let mut actual = Plan::default();
    let mut expected = Plan::default();
    let src = if raw.is_empty() { null() } else { raw.as_ptr() };
    // SAFETY: coalescing only shrinks the input. The planner receives sorted,
    // disjoint ranges and determines the exact size of each fill destination.
    unsafe {
        let n = native::nvn_gmem_coalesce(src, raw.len(), a.as_mut_ptr());
        let m = reference::nvn_gmem_coalesce(src, raw.len(), b.as_mut_ptr());
        assert_eq!(n, m);
        assert_eq!(a, b);
        let mut in_place = raw.to_vec();
        let dst = in_place.as_mut_ptr();
        assert_eq!(native::nvn_gmem_coalesce(dst, raw.len(), dst), m);
        assert_eq!(in_place[..m], b[..m]);
        let ranges = if n == 0 { null() } else { a.as_ptr() };
        native::nvn_gmem_plan(ranges, n, offset, &mut actual);
        let original = if m == 0 { null() } else { b.as_ptr() };
        reference::nvn_gmem_plan(original, m, offset, &mut expected);
        assert_eq!(actual, expected);
        let root = offset.wrapping_add(expected.total_words as u32);
        let radix_off = if expected.need_radix != 0 { root } else { 0 };
        let zero = 0x9911_0022_3344_5000;
        let l2 = 0xaabb_ccdd_1234_0000 + u64::from(expected.l2_word_off) * 4;
        let mut hdr_a = [0x5555_5555; HEADER];
        let mut hdr_b = [0xaaaa_aaaa; HEADER];
        let mut tail_a = vec![0x5555_5555; expected.total_words];
        let mut tail_b = vec![0xaaaa_aaaa; expected.total_words];
        native::nvn_gmem_fill(
            &actual,
            ranges,
            n,
            zero,
            l2,
            radix_off,
            hdr_a.as_mut_ptr(),
            tail_a.as_mut_ptr(),
        );
        reference::nvn_gmem_fill(
            &expected,
            original,
            m,
            zero,
            l2,
            radix_off,
            hdr_b.as_mut_ptr(),
            tail_b.as_mut_ptr(),
        );
        assert_eq!(hdr_a, hdr_b);
        compare_words(&tail_a, &tail_b);
        // Also force the radix path on narrow maps to exercise repeated
        // collisions and promotion of a direct slot to an L3 page table.
        radix(raw, root, offset as usize % 8);
    }
}

fn boundaries() {
    let entry = |lo, hi, map_idx| Range {
        lo,
        hi,
        delta: u64::MAX,
        map_idx,
    };
    let first = entry(0, PAGE, 1);
    trial(&[], TAIL);
    trial(&[first], u32::MAX);
    for hi in [TIB - PAGE, TIB, TIB + PAGE, LIMIT, u64::MAX] {
        let lo = hi.min(LIMIT) - 2 * PAGE;
        trial(&[first, entry(lo, hi, u32::MAX)], TAIL);
    }
    // Merging stops at a changed map index or delta. Empty, reversed and
    // out-of-bounds ranges must not contribute to the two-level layout.
    trial(
        &[
            first,
            entry(PAGE, 2 * PAGE, 1),
            entry(2 * PAGE, 3 * PAGE, 2),
            Range {
                delta: 0,
                ..entry(3 * PAGE, 4 * PAGE, 2)
            },
            entry(4 * PAGE, 4 * PAGE, 3),
            entry(5 * PAGE, PAGE, 4),
            entry(LIMIT - PAGE, LIMIT, 5),
            entry(LIMIT, u64::MAX, 6),
        ],
        TAIL,
    );
    let full: Vec<_> = (1..ENTRIES as u32)
        .map(|map_idx| {
            let lo = u64::from(map_idx) * PAGE;
            entry(lo, lo + PAGE, map_idx)
        })
        .collect();
    trial(&full, TAIL);
    radix(&[], 0x7fff_fe00, 0); // the last possible 512-word root
    invalid_inputs(first);
}

fn invalid_inputs(first: Range) {
    // Rust rejects invalid pointers, impossible lengths and offsets that
    // collide with the shader's high-bit leaf tag. These are outside C's ABI.
    let entries = [[0_u64; 4], [0, PAGE, 0, 0]];
    let src = entries.as_ptr().cast();
    unsafe {
        let mut empty = Plan::default();
        reference::nvn_gmem_plan(null(), 0, TAIL, &mut empty);
        for (p, n) in [(null(), 1), (&first, ENTRIES + 1)] {
            let mut dst = Range::default();
            assert_eq!(native::nvn_gmem_coalesce(p, n, &mut dst), 0);
            let mut plan = Plan::default();
            native::nvn_gmem_plan(p, n, TAIL, &mut plan);
            assert_eq!(plan, empty);
        }
        let mut header = [123; HEADER];
        let mut tail = vec![456; empty.total_words];
        empty.total_words -= 1;
        native::nvn_gmem_fill(
            &empty,
            null(),
            0,
            0,
            0,
            0,
            header.as_mut_ptr(),
            tail.as_mut_ptr(),
        );
        assert_eq!(header, [123; HEADER]);
        assert!(tail.iter().all(|&word| word == 456));
        assert_eq!(native::nvn_gmem_coalesce(&first, 1, null_mut()), 0);
        assert!(native::nvn_gmem_radix_build(src, 2, TAIL, null_mut()).is_null());
        for (p, count, off) in [
            (null(), 2, TAIL),
            (src, ENTRIES as i32 + 1, TAIL),
            (src, 2, 0),
            (src, 2, 0x7fff_fe00),
            (src, 2, 0x8000_0000),
            (src, 2, u32::MAX),
        ] {
            let mut words = usize::MAX;
            assert!(native::nvn_gmem_radix_build(p, count, off, &mut words).is_null());
            assert_eq!(words, 0);
        }
    }
}

fn main() {
    boundaries();
    let mut rng = Rng(0x362f_e043);
    for pass in 0..TRIALS {
        let mut lo = u64::from(rng.word()) * PAGE;
        let mut raw = Vec::new();
        for i in 0..(8 + rng.word() % 40) {
            if pass % 2 == 1 && i % 4 == 3 {
                lo += TIB;
            }
            let pages = [1, 2, 255, 256, 257, 512, 2048, rng.word() % 1024 + 1];
            let end = lo + PAGE * u64::from(pages[rng.word() as usize % pages.len()]);
            let delta = (u64::from(rng.word()) << 32) | u64::from(rng.word());
            let mut r = Range {
                lo,
                hi: end,
                delta,
                map_idx: i + 1,
            };
            if i % 5 == 0 {
                r.hi -= u64::from(rng.word()) % PAGE;
            } else if i % 3 == 0 && end - lo > PAGE {
                // Matching fragments must be joined before counting blocks.
                raw.push(Range { hi: lo + PAGE, ..r });
                r.lo += PAGE;
            }
            raw.push(r);
            lo = end + PAGE * u64::from(rng.word() % 4);
        }
        trial(&raw, TAIL + (pass as u32 / 2 % 8));
    }
    println!("Global memory maps matched {TRIALS} trials and boundary cases");
}
