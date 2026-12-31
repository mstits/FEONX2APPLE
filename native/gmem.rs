// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Raw global memory directories for Metal. The two-level directory lives in
//! the caller's buffer. A wider address span needs a separate radix tree
//! whose offsets are relative to the start of the final GPU buffer.

use core::{ffi::c_void, ptr, slice};

// dmsh_abi.h reserves the first of these entries for a miss.
const ENTRIES: usize = 16_384;
const ENTRY_BYTES: usize = 32;
const PAGE: u64 = 1 << 12;
const CELL: u64 = 1 << 20;
const MAX_SPAN: u64 = 1 << 40;
const VA_END: u64 = 1 << 48;
// The exclusive end packed into a leaf must itself fit in 48 bits.
const MAX_VA: u64 = VA_END - PAGE;

// The shader consumes two little-endian 64-bit fields. The C caller may
// supply storage aligned only to a 32-bit word, even for a full block.
#[derive(Clone, Copy)]
#[repr(C, packed(4))]
struct Leaf(u64, u64);
type Block = [Leaf; (CELL / PAGE) as usize];
const BLOCK_WORDS: usize = size_of::<Block>() / size_of::<u32>();

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Range {
    lo: u64,
    hi: u64,
    delta: u64,
    map_idx: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Plan {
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

const _: () = {
    assert!(size_of::<Range>() == 32 && align_of::<Range>() == 8);
    assert!(size_of::<Plan>() == 72 && align_of::<Plan>() == 8);
    assert!(BLOCK_WORDS == 1024 && align_of::<Block>() == align_of::<u32>());
};

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_gmem_coalesce(
    input: *const Range,
    n: usize,
    out: *mut Range,
) -> usize {
    if input.is_null() || out.is_null() || n > ENTRIES {
        return 0;
    }
    let mut count = 0;
    // Input and output can be identical. Read the entire range before
    // updating any output and never write beyond the current input.
    for i in 0..n {
        let mut r = unsafe { input.add(i).read() };
        if r.hi > r.lo && r.lo < MAX_VA {
            r.hi = r.hi.min(MAX_VA);
            let merge = count != 0
                && unsafe {
                    let prev = &*out.add(count - 1);
                    prev.map_idx == r.map_idx && prev.hi == r.lo && prev.delta == r.delta
                };
            if merge {
                unsafe {
                    (*out.add(count - 1)).hi = r.hi;
                }
            } else {
                unsafe { out.add(count).write(r) };
                count += 1;
            }
        }
    }
    count
}

impl Range {
    // Both passes visit a leading partial cell, a run of whole cells sharing
    // one block, then a trailing partial cell. A short range can touch one or
    // two partial cells even when there is no whole cell in between.
    #[inline]
    fn visit(&self, mut part: impl FnMut(u64, u64, bool)) {
        let hi = self.hi.min(MAX_VA);
        if self.lo >= hi {
            return;
        }
        let first = self.lo.next_multiple_of(CELL);
        let end = hi & !(CELL - 1);
        if self.lo < first {
            part(self.lo, first.min(hi), false);
        }
        if first < end {
            part(first, end, true);
        }
        if first <= end && end < hi {
            part(end, hi, false);
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_gmem_plan(
    ranges: *const Range,
    n: usize,
    tail_word_off: u32,
    out: *mut Plan,
) {
    if out.is_null() {
        return;
    }
    let mut plan = Plan {
        l1_word_off: tail_word_off,
        ..Plan::default()
    };
    if !ranges.is_null() && (1..=ENTRIES).contains(&n) {
        // Coalescing produced n sorted, disjoint ranges.
        let ranges = unsafe { slice::from_raw_parts(ranges, n) };
        let base = ranges[0].lo & !(CELL - 1);
        let end = ranges[n - 1].hi.checked_next_multiple_of(CELL).unwrap_or(0);
        let span = end.saturating_sub(base);
        if (1..=MAX_SPAN).contains(&span) {
            plan.l1_base = base;
            plan.l1_span = span;
            plan.l1_ncells = (span / CELL) as u32;
            plan.l1l2_valid = 1;
            let mut last_partial = u64::MAX;
            for r in ranges {
                r.visit(|lo, _, full| {
                    if full || last_partial != lo / CELL {
                        plan.l2_blocks += 1;
                    }
                    if !full {
                        last_partial = lo / CELL;
                    }
                });
            }
        } else {
            plan.need_radix = 1;
        }
    }
    // Even empty and radix maps need one zero cell and the shared miss block.
    // At most three blocks per input range. Only the wire offsets are 32-bit.
    plan.l1_words = plan.l1_ncells.max(1) as usize;
    let after_l1 = tail_word_off as usize + plan.l1_words;
    let l2_start = after_l1.next_multiple_of(4);
    plan.l2_pad_words = l2_start - after_l1;
    plan.l2_word_off = l2_start as u32;
    plan.l2_words = (plan.l2_blocks as usize + 1) * BLOCK_WORDS;
    plan.total_words = plan.l1_words + plan.l2_pad_words + plan.l2_words;
    unsafe { out.write(plan) };
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_gmem_fill(
    plan: *const Plan,
    ranges: *const Range,
    n: usize,
    zero_bank_gpu: u64,
    l2_gpu_addr: u64,
    radix_word_off: u32,
    header: *mut u32,
    tail: *mut u32,
) {
    if plan.is_null() || header.is_null() || tail.is_null() {
        return;
    }
    let p = unsafe { &*plan };
    if p.l1_words != p.l1_ncells.max(1) as usize
        || p.l1_words > (MAX_SPAN / CELL) as usize
        || p.l2_pad_words > 3
        || p.l2_blocks as usize > 3 * ENTRIES
        || p.l2_words != (p.l2_blocks as usize + 1) * BLOCK_WORDS
        || p.total_words != p.l1_words + p.l2_pad_words + p.l2_words
    {
        return;
    }
    // The host supplies separate writable regions for the 12-word header
    // and the planned tail. Initialize padding, gaps and the miss block.
    unsafe {
        header.cast::<[u32; 12]>().write([
            zero_bank_gpu as u32,
            (zero_bank_gpu >> 32) as u32,
            p.l1_base as u32,
            (p.l1_base >> 32) as u32,
            p.l1_span as u32,
            (p.l1_span >> 32) as u32,
            p.l1_word_off,
            l2_gpu_addr as u32,
            (l2_gpu_addr >> 32) as u32,
            radix_word_off,
            0,
            0,
        ]);
        tail.write_bytes(0, p.total_words);
    }
    if p.l1l2_valid == 0 || ranges.is_null() || n == 0 || n > ENTRIES {
        return;
    }
    let ranges = unsafe { slice::from_raw_parts(ranges, n) };
    let l1 = unsafe { slice::from_raw_parts_mut(tail, p.l1_words) };
    let l2 = unsafe {
        let start = tail.add(p.l1_words + p.l2_pad_words).cast::<Block>();
        slice::from_raw_parts_mut(start, p.l2_blocks as usize + 1)
    };
    let mut next_block = 0;
    for r in ranges {
        let hi = r.hi.min(MAX_VA);
        let leaf = Leaf(
            r.delta,
            hi | (u64::from(r.map_idx & (ENTRIES as u32 - 1)) << 48),
        );
        r.visit(|lo, end, full| {
            let first = (lo.wrapping_sub(p.l1_base) / CELL) as usize;
            if full {
                let last = (end.wrapping_sub(p.l1_base) / CELL) as usize;
                let Some(cells) = l1.get_mut(first..last) else {
                    return;
                };
                next_block += 1;
                cells.fill(next_block);
                if let Some(block) = l2.get_mut(next_block as usize) {
                    block.fill(leaf);
                }
            } else if let Some(cell) = l1.get_mut(first) {
                if *cell == 0 {
                    next_block += 1;
                    *cell = next_block;
                }
                if let Some(block) = l2.get_mut(*cell as usize) {
                    let begin = ((lo % CELL) / PAGE) as usize;
                    let finish = (((end - 1) % CELL) / PAGE) as usize;
                    if begin == finish {
                        block[begin] = leaf;
                    } else {
                        block[begin..=finish].fill(leaf);
                    }
                }
            }
        });
    }
}

unsafe extern "C" {
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

const NODE: usize = 512;
const REGION: u64 = 1 << 21;
const DIRECT: u32 = 1 << 31;

struct Radix {
    data: *mut u32,
    len: usize,
    capacity: usize,
    base: u32,
}

impl Drop for Radix {
    fn drop(&mut self) {
        unsafe { free(self.data.cast()) };
    }
}

impl Radix {
    // Preserve indices across realloc. Only words stored in the table carry
    // absolute offsets, whose high bit is reserved for direct entry indices.
    fn allocate(&mut self) -> Option<usize> {
        let start = self.len;
        let end = start.checked_add(NODE)?;
        if end > (DIRECT - self.base) as usize {
            return None;
        }
        if end > self.capacity {
            let capacity = self.capacity.checked_mul(2)?.max(4096);
            let bytes = capacity.checked_mul(size_of::<u32>())?;
            let data = unsafe { realloc(self.data.cast(), bytes) };
            if data.is_null() {
                return None;
            }
            self.data = data.cast();
            self.capacity = capacity;
        }
        unsafe { self.data.add(start).write_bytes(0, NODE) };
        self.len = end;
        Some(start)
    }

    fn words(&mut self) -> &mut [u32] {
        // Only the prefix of allocated, zero-initialized nodes is visible.
        unsafe { slice::from_raw_parts_mut(self.data, self.len) }
    }

    fn child(&mut self, pos: usize) -> Option<usize> {
        let word = self.words()[pos];
        if word != 0 {
            return Some((word - self.base) as usize);
        }
        let node = self.allocate()?;
        self.words()[pos] = self.base + node as u32;
        Some(node)
    }

    fn fill_pages(&mut self, node: usize, region: u64, [lo, hi]: [u64; 2], entry: u32) {
        let lo = lo.max(region);
        let hi = hi.min(region + REGION);
        if lo < hi {
            let start = ((lo - region) / PAGE) as usize;
            let last = ((hi - 1 - region) / PAGE) as usize;
            self.words()[node + start..=node + last].fill(DIRECT | entry);
        }
    }

    unsafe fn build(&mut self, entries: *const u8, n: u32) -> Option<()> {
        self.allocate()?; // L0
        // The packed entry table may be unaligned. Read only the two address
        // fields. Each direct index below was written from this same table.
        let bounds = |k: u32| unsafe {
            entries
                .add(k as usize * ENTRY_BYTES)
                .cast::<[u64; 2]>()
                .read_unaligned()
        };
        for k in 1..n {
            let [lo, hi] = bounds(k);
            let hi = hi.min(VA_END);
            if lo >= hi {
                continue;
            }
            for cell in lo / REGION..=(hi - 1) / REGION {
                let cell = cell as usize;
                let l1 = self.child(cell >> 18)?;
                let l2 = self.child(l1 + ((cell >> 9) & (NODE - 1)))?;
                let pos = l2 + (cell & (NODE - 1));
                let slot = self.words()[pos];
                if slot == 0 {
                    self.words()[pos] = DIRECT | k;
                    continue;
                }
                // A second entry in this 2 MiB region needs a page table.
                // Populate the original mapping before overlaying the new one.
                let region = cell as u64 * REGION;
                let l3 = if slot & DIRECT != 0 {
                    let prev = slot & (ENTRIES as u32 - 1);
                    let node = self.allocate()?;
                    self.words()[pos] = self.base + node as u32;
                    self.fill_pages(node, region, bounds(prev), prev);
                    node
                } else {
                    (slot - self.base) as usize
                };
                self.fill_pages(l3, region, [lo, hi], k);
            }
        }
        Some(())
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_gmem_radix_build(
    entries: *const u8,
    n: i32,
    base: u32,
    out_words: *mut usize,
) -> *mut u32 {
    if out_words.is_null() {
        return ptr::null_mut();
    }
    unsafe { out_words.write(0) };
    if base == 0 || base >= DIRECT || n > ENTRIES as i32 || (entries.is_null() && n > 1) {
        return ptr::null_mut();
    }
    let mut tree = Radix {
        data: ptr::null_mut(),
        len: 0,
        capacity: 0,
        base,
    };
    if unsafe { tree.build(entries, n.max(0) as u32) }.is_none() {
        return ptr::null_mut();
    }
    // Hand the libc allocation to the renderer, which calls free after copy.
    unsafe { out_words.write(tree.len) };
    core::mem::replace(&mut tree.data, ptr::null_mut())
}
