// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Submission hazards and CPU-readable uniform shadows. The replay thread
// owns the tables and arena. Snapshot the GPU watermark before copying
// mapped memory, so a completion during that copy cannot hide an update.
use core::{ffi::c_void, mem::offset_of, ptr, slice};

const PAGE: usize = 4096;
const SLOTS: usize = 256;
const REPORTS: usize = 4096;
const HASH: u64 = 0x9e37_79b9_7f4a_7c15;

unsafe extern "C" {
    fn calloc(n: usize, size: usize) -> *mut u8;
    fn feo_hz_write(lo: u64, hi: u64, fence: u64, done: u64, report: i32);
    fn feo_hz_check(lo: u64, hi: u64, cached: i32) -> i32;
    fn feo_hz_reserve(bytes: usize, gpu: *mut u64, done: *mut u64) -> *mut u8;
    fn feo_hz_defer() -> i32;
    fn feo_hz_wait(ready: u64);
    fn feo_hz_copy(dst: *mut u8, src: *const u8, size: usize) -> u64;
    fn feo_hz_after_copy();
    fn feo_hz_source(update: *const Update) -> *const u8;
}

#[repr(C)]
struct Report {
    addr: u64,
    fence: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_sub_hits(entries: *const u64, n: i32, lo: u64, hi: u64) -> i32 {
    let entries = unsafe { slice::from_raw_parts(entries, n as usize) };
    i32::from(entries.iter().any(|&a| a < hi && lo < a.wrapping_add(16)))
}

// The page table has rejected reports on other pages. Walk the ring from
// its newest submission until we find a matching 16-byte record, or reach
// completed work. Fences increase monotonically in insertion order.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_report_fence(
    ring: *const Report,
    end: u64,
    lo: u64,
    hi: u64,
    since: u64,
) -> u64 {
    for i in (end.saturating_sub(REPORTS as u64)..end).rev() {
        let r = unsafe { &*ring.add(i as usize % REPORTS) };
        if r.fence <= since {
            break;
        }
        if lo < r.addr.wrapping_add(16) && r.addr < hi {
            return r.fence;
        }
    }
    0
}

// Publish all reports to the ring or conservatively mark their pages.
// Checking the newest replaced record is sufficient for the entire batch.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_publish(
    ring: *mut Report,
    next: *mut u64,
    overflow: *mut u64,
    addresses: *const u64,
    n: i32,
    fence: u64,
    done: u64,
) -> u64 {
    if n <= 0 {
        return 0;
    }
    let records = unsafe { slice::from_raw_parts(addresses, n as usize) };
    let start = unsafe { *next };
    let end = start.wrapping_add(records.len() as u64);
    let newest = end.wrapping_sub(1) as usize % REPORTS;
    let keep = records.len() <= REPORTS && unsafe { (*ring.add(newest)).fence } <= done;
    let mut evicted = 0;
    for (i, &addr) in records.iter().enumerate() {
        if keep {
            let r = unsafe { &mut *ring.add((start as usize).wrapping_add(i) % REPORTS) };
            evicted = evicted.max(r.fence);
            *r = Report { addr, fence };
        }
        unsafe {
            feo_hz_write(addr, addr.wrapping_add(16), fence, done, i32::from(keep));
        }
    }
    if keep {
        unsafe { *next = end };
    } else {
        unsafe { *overflow = fence };
    }
    evicted
}

#[repr(C)]
struct Page {
    number: u64,
    fence: u64,
    base: u64,
    offsets: [u16; PAGE],
    bytes: [u8; PAGE],
}
const _: () = {
    assert!(size_of::<Page>() == 12312 && offset_of!(Page, bytes) == 8216);
    assert!(size_of::<Report>() == 16);
};
fn slot(page: u64) -> usize {
    (page.wrapping_mul(HASH) >> 40) as usize & (SLOTS - 1)
}

// Walking page-sized slices instead of rounding the top address up avoids
// wrapping to address zero on the final, partially addressable page.
fn pieces(lo: u64, hi: u64) -> impl Iterator<Item = (u64, u64)> {
    let mut at = lo;
    core::iter::from_fn(move || {
        if at >= hi {
            return None;
        }
        let start = at;
        at = (at | 4095).saturating_add(1).min(hi);
        Some((start, at))
    })
}
impl Page {
    fn threshold(&self, done: u64) -> u16 {
        done.saturating_sub(self.base) as u16
    }
    fn record(&mut self, number: u64, fence: u64, done: u64, evicted: &mut u64) -> bool {
        let replace = self.number != number;
        if replace {
            if self.fence > done {
                return false;
            }
            *evicted = (*evicted).max(self.fence);
        }
        if fence <= self.base || fence - self.base > u64::from(u16::MAX) {
            if self.fence.max(fence) - done > u64::from(u16::MAX) {
                return false;
            }
            if self.fence <= done {
                self.offsets.fill(0);
            } else {
                // Keep every byte still in flight when the 16-bit window moves.
                let old = self.base;
                for offset in &mut self.offsets {
                    let f = old.wrapping_add(u64::from(*offset));
                    *offset = if *offset != 0 && f > done {
                        (f - done) as u16
                    } else {
                        0
                    };
                }
            }
            self.base = done;
        }
        self.number = number;
        self.fence = self.fence.max(fence);
        true
    }

    fn has_bytes(&self, start: usize, len: usize, done: u64) -> bool {
        let offsets = &self.offsets[start..start + len];
        let threshold = self.threshold(done);
        // Check 32 bytes per reduction. Most queries miss on an otherwise
        // live page, e.g. two constant blocks sharing a 4 KiB allocation.
        #[cfg(target_arch = "aarch64")]
        let offsets = unsafe {
            use core::arch::aarch64::*;
            let (chunks, tail) = offsets.as_chunks::<32>();
            for group in chunks {
                let p = group.as_ptr();
                let x = vmaxq_u16(vld1q_u16(p), vld1q_u16(p.add(8)));
                let y = vmaxq_u16(vld1q_u16(p.add(16)), vld1q_u16(p.add(24)));
                if vmaxvq_u16(vmaxq_u16(x, y)) > threshold {
                    return true;
                }
            }
            tail
        };
        offsets.iter().any(|&d| d > threshold)
    }

    unsafe fn overlay(&self, start: usize, len: usize, dst: *mut u8, done: u64) {
        let threshold = self.threshold(done);
        let mut i = 0;
        // Select the newer bytes from the remembered page. The caller
        // has already initialized the whole destination synchronously.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            use core::arch::aarch64::*;
            let limit = vdupq_n_u16(threshold);
            while i + 16 <= len {
                let p = self.offsets.as_ptr().add(start + i);
                let a = vcgtq_u16(vld1q_u16(p), limit);
                let b = vcgtq_u16(vld1q_u16(p.add(8)), limit);
                let mask = vcombine_u8(vmovn_u16(a), vmovn_u16(b));
                let values = vld1q_u8(self.bytes.as_ptr().add(start + i));
                let d = dst.add(i);
                vst1q_u8(d, vbslq_u8(mask, values, vld1q_u8(d)));
                i += 16;
            }
        }
        while i < len {
            if self.offsets[start + i] > threshold {
                unsafe {
                    *dst.add(i) = self.bytes[start + i];
                }
            }
            i += 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_put(
    table: *mut *mut Page,
    lo: u64,
    hi: u64,
    src: *const u8,
    fence: u64,
    done: u64,
) -> u64 {
    if fence <= done {
        return 0;
    }
    let mut pages = unsafe { *table };
    if pages.is_null() {
        pages = unsafe { calloc(SLOTS, size_of::<Page>()).cast() };
        if pages.is_null() {
            unsafe { feo_hz_write(lo, hi, fence, done, 0) };
            return 0;
        }
        unsafe { *table = pages };
    }
    let mut evicted = 0;
    for (at, end) in pieces(lo, hi) {
        let page = at >> 12;
        let p = unsafe { &mut *pages.add(slot(page)) };
        if !p.record(page, fence, done, &mut evicted) {
            // A still-running occupant or an unrepresentable fence needs
            // the conservative page-table path for this piece only.
            unsafe { feo_hz_write(at, end, fence, done, 0) };
            continue;
        }
        let start = at as usize & (PAGE - 1);
        let n = (end - at) as usize;
        unsafe {
            ptr::copy_nonoverlapping(
                src.add((at - lo) as usize),
                p.bytes.as_mut_ptr().add(start),
                n,
            );
        }
        p.offsets[start..start + n].fill((fence - p.base) as u16);
    }
    evicted
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_um_fence(table: *const Page, lo: u64, hi: u64, since: u64) -> u64 {
    let mut f = 0;
    if !table.is_null() && hi > lo {
        for page in lo >> 12..=(hi - 1) >> 12 {
            let p = unsafe { &*table.add(slot(page)) };
            if p.number == page && p.fence > since {
                f = f.max(p.fence);
            }
        }
    }
    f
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_live(
    table: *const Page,
    lo: u64,
    hi: u64,
    done: u64,
    exact: i32,
) -> i32 {
    if table.is_null() {
        return 0;
    }
    for (at, end) in pieces(lo, hi) {
        let number = at >> 12;
        let p = unsafe { &*table.add(slot(number)) };
        if p.number == number
            && p.fence > done
            && (exact == 0 || p.has_bytes(at as usize & 4095, (end - at) as usize, done))
        {
            return 1;
        }
    }
    0
}

unsafe fn overlay(table: *const Page, lo: u64, hi: u64, dst: *mut u8, done: u64) {
    for (at, end) in pieces(lo, hi) {
        let number = at >> 12;
        let p = unsafe { &*table.add(slot(number)) };
        if p.number == number && p.fence > done {
            unsafe {
                p.overlay(
                    at as usize & 4095,
                    (end - at) as usize,
                    dst.add((at - lo) as usize),
                    done,
                );
            }
        }
    }
}

// Read-only view of metal_pending's index. Its owner sizes the scratch
// array for the node count (including the same write in multiple buckets).
#[repr(C)]
struct Update {
    lo: u64,
    offset: usize,
    buffer: *const c_void,
    cpu: *const u8,
}
#[repr(C)]
struct Node {
    entry: i32,
    next: i32,
}
#[repr(C)]
struct Pending {
    lo: *const u64,
    hi: *const u64,
    kind: *const u8,
    updates: *const u32,
    descriptors: *const Update,
    nodes: *const Node,
    indices: *mut i32,
    min: u64,
    max: u64,
    len: i32,
    cap: i32,
    node_len: i32,
    node_cap: i32,
    over: i32,
    levels: u32,
    generation: u32,
    heads: [i32; 8192],
    tags: [u32; 8192],
}
const _: () = {
    assert!(size_of::<Update>() == 32 && size_of::<Node>() == 8);
    assert!(size_of::<Pending>() == 65640 && offset_of!(Pending, heads) == 100);
};

impl Pending {
    fn span(&self, i: usize) -> (u64, u64) {
        unsafe { (*self.lo.add(i), *self.hi.add(i)) }
    }
    fn update(&self, i: usize) -> Option<&Update> {
        unsafe {
            let slot = (*self.updates.add(i)).checked_sub(1)?;
            Some(&*self.descriptors.add(slot as usize))
        }
    }
    unsafe fn since(&self, lo: u64, hi: u64, since: i32, out: *mut i32) -> i32 {
        if self.over != 0 {
            return -1;
        }
        if since >= self.len || self.levels == 0 || lo >= self.max || hi <= self.min {
            return 0;
        }
        let mut n = 0;
        let shift = |level: u32| 12 + 3 * level;
        let first = shift(self.levels.trailing_zeros());
        let limit = if self.len - since > 32 { 64 } else { 8 };
        let last = hi.wrapping_sub(1);
        let hits = |i: i32| {
            let (x, y) = self.span(i as usize);
            x < hi && lo < y
        };
        let linear = || {
            let mut k = 0;
            for i in (since..self.len).rev() {
                if hits(i) {
                    unsafe {
                        *out.add(k) = i;
                    }
                    k += 1;
                }
            }
            k as i32
        };
        // A follow-up draw often has only one new write. Scanning a few
        // contiguous entries avoids the page hash and duplicate removal.
        if (hi > lo && self.len - since <= 8) || (last >> first).wrapping_sub(lo >> first) >= limit
        {
            return linear();
        }
        let mut levels = self.levels;
        while levels != 0 {
            let level = levels.trailing_zeros();
            levels &= levels - 1;
            let size = shift(level);
            for granule in lo >> size..=last >> size {
                let key = granule * 16 + u64::from(level);
                let bucket = (key.wrapping_mul(HASH) >> 51) as usize;
                if self.tags[bucket] != self.generation {
                    continue;
                }
                let mut k = self.heads[bucket];
                while k >= 0 {
                    let node = unsafe { &*self.nodes.add(k as usize) };
                    if node.entry < since {
                        break;
                    }
                    if hits(node.entry) {
                        if n == self.node_cap as usize {
                            return linear();
                        }
                        unsafe {
                            *out.add(n) = node.entry;
                        }
                        n += 1;
                    }
                    k = node.next;
                }
            }
        }
        if n <= 1 {
            return n as i32;
        }
        let results = unsafe { slice::from_raw_parts_mut(out, n) };
        results.sort_unstable_by(|a, b| b.cmp(a));
        let mut unique = 1;
        for i in 1..n {
            if results[i] != results[unique - 1] {
                results[unique] = results[i];
                unique += 1;
            }
        }
        unique as i32
    }

    // Keep visible writes newest first. A hidden GPU-only update is safe to
    // omit. Once 64 disjoint ranges are full, accept no further such proof.
    unsafe fn visible(&self, lo: u64, hi: u64, n: usize) -> Result<usize, i32> {
        let mut ranges = [(0, 0); 64];
        let mut count = 0;
        let mut exact = true;
        let mut kept = 0;
        for i in 0..n {
            let e = unsafe { *self.indices.add(i) };
            let (start, end) = self.span(e as usize);
            let x = start.max(lo);
            let y = end.min(hi);
            let mut k = 0;
            if exact {
                while k < count && ranges[k].1 < x {
                    k += 1;
                }
                if k < count && ranges[k].0 <= x && ranges[k].1 >= y {
                    continue;
                }
            }
            if unsafe { *self.kind.add(e as usize) } != 1 || self.update(e as usize).is_none() {
                return Err(3);
            }
            unsafe {
                *self.indices.add(kept) = e;
            }
            kept += 1;
            if exact {
                let (mut a, mut b) = (x, y);
                let mut m = k;
                while m < count && ranges[m].0 <= y {
                    a = a.min(ranges[m].0);
                    b = b.max(ranges[m].1);
                    m += 1;
                }
                if k == m && count == ranges.len() {
                    exact = false;
                    continue;
                }
                if k + 1 != m {
                    ranges.copy_within(m..count, k + 1);
                }
                ranges[k] = (a, b);
                count = count - (m - k) + 1;
                if count == 1 && (a, b) == (lo, hi) {
                    break;
                }
            }
        }
        Ok(kept)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_since(
    p: *const Pending,
    lo: u64,
    hi: u64,
    since: i32,
    out: *mut i32,
) -> i32 {
    unsafe { (*p).since(lo, hi, since, out) }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Shadow {
    lo: u64,
    hi: u64,
    gpu: u64,
    cpu: *mut u8,
    pending: i32,
    generation: u32,
    storage: u32,
    ready: u64,
}
#[repr(C)]
struct Cache {
    entries: [Shadow; 16],
    ready: u64,
    next: u32,
}
const _: () = {
    assert!(size_of::<Shadow>() == 56 && offset_of!(Shadow, ready) == 48);
    assert!(size_of::<Cache>() == 912);
};

impl Cache {
    // A cached range already includes all running submissions. Its next
    // revision only needs the pending changes since the previous lookup.
    unsafe fn resolve(
        &mut self,
        p: &Pending,
        table: *const Page,
        lo: u64,
        hi: u64,
        storage: u32,
        over: bool,
    ) -> Result<(usize, i32), i32> {
        if hi <= lo || hi - lo > 65536 {
            return Err(0);
        }
        if over {
            return Err(1);
        }
        if p.over != 0 {
            return Err(4);
        }
        let hit = self
            .entries
            .iter()
            .position(|c| c.lo == lo && c.hi == hi && c.generation == p.generation);
        if hit.is_none_or(|i| self.entries[i].storage != storage) {
            let reason = unsafe { feo_hz_check(lo, hi, i32::from(hit.is_some())) };
            if reason != 0 {
                return Err(reason);
            }
            if let Some(i) = hit {
                self.entries[i].storage = storage;
            }
        }
        let since = hit.map_or(0, |i| self.entries[i].pending);
        let n = unsafe { p.since(lo, hi, since, p.indices) };
        if n < 0 {
            return Err(4);
        }
        if let Some(i) = hit
            && n == 0
        {
            self.entries[i].pending = p.len;
            return Ok((i, 2));
        }
        let kept = match n {
            0 => 0,
            1 => {
                let index = unsafe { *p.indices } as usize;
                if unsafe { *p.kind.add(index) } != 1 || p.update(index).is_none() {
                    return Err(3);
                }
                1
            }
            _ => unsafe { p.visible(lo, hi, n as usize)? },
        };
        let bytes = (hi - lo) as usize;
        let mut gpu = 0;
        let mut done = 0;
        let dst = unsafe { feo_hz_reserve(bytes, &mut gpu, &mut done) };
        let has_overlay = hit.is_none() && unsafe { feo_hz_live(table, lo, hi, done, 1) } != 0;
        let defer = bytes >= 512 && unsafe { feo_hz_defer() } != 0 && !has_overlay;
        let src = hit.map_or(lo as *const u8, |i| self.entries[i].cpu.cast_const());
        let mut ready = 0;
        unsafe {
            if defer {
                ready = feo_hz_copy(dst, src, bytes);
            } else {
                if let Some(i) = hit {
                    feo_hz_wait(self.entries[i].ready);
                }
                ptr::copy_nonoverlapping(src, dst, bytes);
            }
            feo_hz_after_copy();
            if has_overlay {
                overlay(table, lo, hi, dst, done);
            }
        }
        // Oldest first. The ordered copy worker must see the base copy
        // before these patches and the caller waits on its final ticket.
        for i in (0..kept).rev() {
            let e = unsafe { *p.indices.add(i) } as usize;
            let (a, b) = p.span(e);
            let (from, to) = (lo.max(a), hi.min(b));
            let u = p.update(e).ok_or(3)?;
            unsafe {
                let input = if u.cpu.is_null() {
                    feo_hz_source(u)
                } else {
                    u.cpu
                };
                let input = input.add((from - u.lo) as usize);
                let out = dst.add((from - lo) as usize);
                let size = (to - from) as usize;
                if defer {
                    ready = feo_hz_copy(out, input, size);
                } else {
                    ptr::copy_nonoverlapping(input, out, size);
                }
            }
        }
        let i = hit.unwrap_or_else(|| {
            let i = self.next as usize % 16;
            self.next = self.next.wrapping_add(1);
            i
        });
        self.entries[i] = Shadow {
            lo,
            hi,
            gpu,
            cpu: dst,
            pending: p.len,
            generation: p.generation,
            storage,
            ready,
        };
        Ok((i, 1))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_shadow(
    cache: *mut Cache,
    p: *const Pending,
    table: *const Page,
    lo: u64,
    hi: u64,
    storage: u32,
    over: i32,
    gpu: *mut u64,
    cpu: *mut *const u8,
) -> i32 {
    let cache = unsafe { &mut *cache };
    match unsafe { cache.resolve(&*p, table, lo, hi, storage, over != 0) } {
        Err(reason) => -1 - reason,
        Ok((i, status)) => {
            let entry = &cache.entries[i];
            cache.ready = entry.ready;
            unsafe {
                *gpu = entry.gpu;
                *cpu = entry.cpu;
            }
            status
        }
    }
}

// Completion records can hold unretained host pointers. The scheduler only
// moves whole records, and never combines writes across another operation.
#[repr(C)]
#[derive(Clone, Copy)]
struct Post {
    kind: i32,
    value: *mut u32,
    mode: u32,
    data: u32,
    addr: u64,
    ty: u32,
    visibility: *mut c_void,
    segment: u32,
    end: u64,
}
const SHADOW_WRITE: i32 = 5;
const _: () = {
    assert!(size_of::<Post>() == 64 && offset_of!(Post, addr) == 24 && offset_of!(Post, end) == 56);
};

// Absorb a destination into a recent compatible record. Copies only
// extend the tail, writebacks may combine with the last eight writebacks.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_extend(
    ops: *mut Post,
    count: usize,
    kind: i32,
    addr: u64,
    end: u64,
) -> i32 {
    let search = if kind == SHADOW_WRITE { 8 } else { 1 };
    for i in (count.saturating_sub(search)..count).rev() {
        let op = unsafe { &mut *ops.add(i) };
        if op.kind != kind {
            break;
        }
        if op.addr <= end && addr <= op.end {
            op.addr = op.addr.min(addr);
            op.end = op.end.max(end);
            return 1;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_coalesce(ops: *mut Post, count: usize) -> usize {
    if count < 2 {
        return count;
    }
    let ops = unsafe { slice::from_raw_parts_mut(ops, count) };
    let mut out = 0;
    let mut begin = 0;
    while begin < count {
        let mut end = begin + 1;
        if ops[begin].kind == SHADOW_WRITE {
            while end < count && ops[end].kind == SHADOW_WRITE {
                end += 1;
            }
            ops[begin..end].sort_unstable_by_key(|op| op.addr);
        }
        ops[out] = ops[begin];
        out += 1;
        for i in begin + 1..end {
            if ops[i].addr > ops[out - 1].end {
                ops[out] = ops[i];
                out += 1;
            } else {
                ops[out - 1].end = ops[out - 1].end.max(ops[i].end);
            }
        }
        begin = end;
    }
    out
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    lo: u64,
    hi: u64,
}
#[repr(C)]
struct Copies {
    generation: u64,
    lo: u64,
    hi: u64,
    ranges: [Range; 64],
    n: u32,
}
const _: () = assert!(size_of::<Copies>() == 1056);

// Pending destinations persist across runs until command buffer commit.
// Retain a conservative envelope even after exact ranges overflow.
impl Copies {
    fn note(&mut self, generation: u64, mut lo: u64, mut hi: u64) {
        if self.generation != generation {
            self.generation = generation;
            self.lo = u64::MAX;
            self.hi = 0;
            self.n = 0;
        }
        self.lo = self.lo.min(lo);
        self.hi = self.hi.max(hi);
        if self.n as usize > self.ranges.len() {
            return;
        }
        let mut i = 0;
        while i < (self.n as usize) {
            let r = self.ranges[i];
            if lo > r.hi || r.lo > hi {
                i += 1;
            } else {
                lo = lo.min(r.lo);
                hi = hi.max(r.hi);
                self.n -= 1;
                self.ranges[i] = self.ranges[self.n as usize];
            }
        }
        if let Some(slot) = self.ranges.get_mut(self.n as usize) {
            *slot = Range { lo, hi };
        }
        self.n += 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_copy_hits(state: *const Copies, lo: u64, n: u64) -> i32 {
    let state = unsafe { &*state };
    let hi = lo.wrapping_add(n);
    if lo >= state.hi || hi <= state.lo {
        return 0;
    }
    let Some(active) = state.ranges.get(..state.n as usize) else {
        return 1;
    };
    i32::from(active.iter().any(|r| lo < r.hi && r.lo < hi))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_copy_note(
    state: *mut Copies,
    generation: u64,
    lo: u64,
    n: u64,
    starts: *mut u64,
    ends: *mut u64,
    len: *mut i32,
    overflow: *mut i32,
) {
    let hi = lo.wrapping_add(n);
    unsafe {
        (*state).note(generation, lo, hi);
        let count = *len as usize;
        if count != 0 {
            let last_lo = &mut *starts.add(count - 1);
            let last_hi = &mut *ends.add(count - 1);
            let intersects = lo <= *last_hi && *last_lo <= hi;
            if count == 4096 || intersects {
                if !intersects {
                    *overflow = 1;
                }
                *last_lo = (*last_lo).min(lo);
                *last_hi = (*last_hi).max(hi);
                return;
            }
        }
        *starts.add(count) = lo;
        *ends.add(count) = hi;
        *len += 1;
    }
}

// Deferred uniform updates live in the renderer's retained upload blocks.
// The first overlapping record encountered backwards determines whether
// an arena copy can be skipped. No earlier record can hide a later patch.
#[repr(C)]
struct Deferred {
    lo: u64,
    hi: u64,
    physical_lo: u64,
    physical_hi: u64,
    gpu: u64,
    offset: usize,
    buffer: *const c_void,
}
const _: () = assert!(size_of::<Deferred>() == 56 && offset_of!(Deferred, buffer) == 48);
unsafe extern "C" {
    fn feo_hz_contents(e: *const Deferred) -> *const u8;
    fn feo_hz_allocate(n: usize, cpu: *mut *mut u8) -> u64;
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_hz_deferred(
    entries: *const Deferred,
    n: i32,
    lo: u64,
    hi: u64,
    mut dst: *mut u8,
) -> u64 {
    let entries = unsafe { slice::from_raw_parts(entries, n as usize) };
    let mut gpu = 0;
    if dst.is_null() {
        for e in entries.iter().rev() {
            if e.lo <= lo && hi <= e.hi {
                let g = e.gpu.wrapping_add(lo - e.lo);
                if g & 15 == 0 {
                    return g;
                }
                break;
            }
            if lo < e.hi && e.lo < hi {
                break;
            }
        }
        gpu = unsafe { feo_hz_allocate((hi - lo) as usize, &mut dst) };
    }
    for e in entries {
        let (a, b) = (e.lo.max(lo), e.hi.min(hi));
        if a < b {
            unsafe {
                let src = feo_hz_contents(e).add((a - e.lo) as usize);
                ptr::copy_nonoverlapping(src, dst.add((a - lo) as usize), (b - a) as usize);
            }
        }
    }
    gpu
}
