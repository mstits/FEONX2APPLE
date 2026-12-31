// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Deferred uniform updates in NVN replay. The submit thread owns the
//! index, its zero-initialized storage and the list of unlanded writes.
//! Each call borrows those objects only for its duration. Metal retains
//! the buffers and performs the copies. Their contents are opaque here.

use core::{
    ffi::c_void,
    sync::atomic::{AtomicU64, Ordering},
};

const MAX: usize = 512;
const RUNS: usize = 128;
const SLOTS: usize = 1024;
const PAGES: u64 = 1 << 21;
const DIRTY: usize = 2048;
const BASE: u64 = 0x70_0000_0000;
const MULTIPLIER: u64 = 0x9e37_79b9_7f4a_7c15;

unsafe extern "C" {
    static g_nvn_vp_gen: AtomicU64;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Span {
    lo: u64,
    hi: u64,
}

impl Span {
    fn overlaps(self, other: Self) -> bool {
        self.lo < other.hi && other.lo < self.hi
    }

    fn covers(self, other: Self) -> bool {
        self.lo <= other.lo && other.hi <= self.hi
    }
}

#[repr(C)]
struct Entry {
    addr: Span,
    physical: Span,
    gpu: u64,
    offset: usize,
    buffer: *mut c_void,
}

#[repr(C)]
struct Memo {
    addr: Span,
    version: u64,
    generation: u64,
    shadow: u64,
    hits: i8,
    covers: i8,
    physical: i8,
    alias: i8,
}

#[repr(C)]
struct Storage {
    pages: [u64; SLOTS],
    bitmap: [u64; PAGES as usize / 64],
    dirty: [u32; DIRTY],
    coverage: [Span; MAX],
    memo: [Memo; MAX],
}

#[repr(C)]
struct Index<'a> {
    envelope: Span,
    base: u64,
    version: u64,
    hits: u64,
    wide: i32,
    anchored: i32,
    dirty_count: i32,
    dirty_overflow: i32,
    occupied: i32,
    full: i32,
    count: i32,
    overflow: i32,
    data: &'a mut Storage,
}

const _: () = {
    assert!(size_of::<Entry>() == 56 && size_of::<Span>() == 16);
    assert!(size_of::<Index>() == 80 && size_of::<Memo>() == 48);
    assert!(size_of::<Storage>() == 311_296);
};

impl Index<'_> {
    // The union absorbs adjoining spans too. Merging a chain requires
    // only one tail move, even if a write replaces hundreds of entries.
    fn insert(&mut self, mut span: Span) {
        if self.overflow != 0 {
            return;
        }
        let n = self.count as usize;
        let table = &mut self.data.coverage;
        let ranges = &table[..n];
        let first = ranges.partition_point(|s| s.hi < span.lo);
        if ranges.get(first).is_some_and(|s| s.covers(span)) {
            return;
        }
        let mut end = first;
        while end < n && ranges[end].lo <= span.hi {
            span.lo = span.lo.min(ranges[end].lo);
            span.hi = span.hi.max(ranges[end].hi);
            end += 1;
        }
        let new_len = n - (end - first) + 1;
        if new_len > MAX {
            self.overflow = 1;
            return;
        }
        if end != first + 1 && end < n {
            table.copy_within(end..n, first + 1);
        }
        table[first] = span;
        self.count = new_len as i32;
    }

    // Open addressing outside the 8 GiB window. At most half the slots
    // are occupied, so even a cluster wrapping past the end terminates.
    fn slot(&self, page: u64) -> usize {
        let mut i = (page.wrapping_mul(MULTIPLIER) >> 54) as usize;
        while self.data.pages[i] != 0 && self.data.pages[i] != page + 1 {
            i = (i + 1) & (SLOTS - 1);
        }
        i
    }

    fn add(&mut self, span: Span) {
        if span.hi <= span.lo {
            return;
        }
        self.envelope.lo = self.envelope.lo.min(span.lo);
        self.envelope.hi = self.envelope.hi.max(span.hi);
        self.insert(span);
        if self.anchored == 0 {
            self.base = span.lo & !((PAGES << 12) - 1);
            self.anchored = 1;
        }
        let start = span.lo >> 12;
        let last = (span.hi - 1) >> 12;
        if self.wide != 0 || last - start > 16 {
            self.wide = 1;
            return;
        }
        for page in start..=last {
            let bit = page.wrapping_sub(self.base >> 12);
            if bit < PAGES {
                let i = (bit >> 6) as usize;
                let word = &mut self.data.bitmap[i];
                if *word == 0 {
                    if let Some(slot) = self.data.dirty.get_mut(self.dirty_count as usize) {
                        *slot = i as u32;
                        self.dirty_count += 1;
                    } else {
                        self.dirty_overflow = 1;
                    }
                }
                *word |= 1 << (bit & 63);
            } else if self.full == 0 {
                let i = self.slot(page);
                if self.data.pages[i] == 0 {
                    if self.occupied as usize >= SLOTS / 2 {
                        self.full = 1;
                    } else {
                        self.data.pages[i] = page + 1;
                        self.occupied += 1;
                    }
                }
            }
        }
    }

    // Keep the common single-page miss in the lookup itself.
    #[inline(always)]
    fn possible(&self, span: Span) -> bool {
        if span.hi <= span.lo || !span.overlaps(self.envelope) {
            return false;
        }
        let start = span.lo >> 12;
        let last = (span.hi - 1) >> 12;
        if self.wide != 0 || last - start > 16 {
            return true;
        }
        let base = self.base >> 12;
        if start >= base && last - base < PAGES {
            // A filtered range fits in one or two words. Mask the edge
            // bits so neighboring pages in the word cannot cause hits.
            let a = (start - base) as usize;
            let b = (last - base) as usize;
            if a == b {
                return self.data.bitmap[a >> 6] & (1 << (a & 63)) != 0;
            }
            let head = self.data.bitmap[a >> 6] & (u64::MAX << (a & 63));
            let tail = u64::MAX >> (63 - (b & 63));
            return if a >> 6 == b >> 6 {
                head & tail != 0
            } else {
                head != 0 || self.data.bitmap[b >> 6] & tail != 0
            };
        }
        for page in start..=last {
            let bit = page.wrapping_sub(base);
            if bit < PAGES {
                if self.data.bitmap[(bit >> 6) as usize] & (1 << (bit & 63)) != 0 {
                    return true;
                }
            } else if self.full != 0 || self.data.pages[self.slot(page)] != 0 {
                return true;
            }
        }
        false
    }

    fn reset(&mut self) {
        if self.dirty_overflow != 0 {
            self.data.bitmap.fill(0);
        } else {
            for &i in &self.data.dirty[..self.dirty_count as usize] {
                self.data.bitmap[i as usize] = 0;
            }
        }
        if self.occupied != 0 {
            self.data.pages.fill(0);
        }
        self.envelope = Span {
            lo: u64::MAX,
            hi: 0,
        };
        self.base = BASE;
        self.wide = 0;
        self.anchored = 0;
        self.dirty_count = 0;
        self.dirty_overflow = 0;
        self.occupied = 0;
        self.full = 0;
        self.count = 0;
        self.overflow = 0;
    }

    fn candidate(&self, lo: u64) -> Option<Span> {
        let ranges = &self.data.coverage[..self.count as usize];
        ranges.get(ranges.partition_point(|s| s.hi <= lo)).copied()
    }

    #[inline]
    fn memo(&mut self, addr: Span) -> usize {
        let generation = unsafe { g_nvn_vp_gen.load(Ordering::Acquire) };
        let hash = addr.lo.wrapping_mul(MULTIPLIER) ^ addr.hi.wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
        let i = (hash >> 55) as usize;
        let m = &mut self.data.memo[i];
        if m.version != self.version
            || m.generation != generation
            || m.addr.lo != addr.lo
            || m.addr.hi != addr.hi
        {
            *m = Memo {
                addr,
                version: self.version,
                generation,
                shadow: 0,
                hits: -1,
                covers: -1,
                physical: -1,
                alias: -1,
            };
        }
        i
    }

    fn scan(&self, entries: &[Entry], addr: Span) -> bool {
        if self.overflow != 0 {
            entries.iter().any(|e| e.addr.overlaps(addr))
        } else {
            self.candidate(addr.lo).is_some_and(|s| s.lo < addr.hi)
        }
    }

    fn covers(&self, entries: &[Entry], addr: Span) -> bool {
        if !self.envelope.covers(addr) {
            return false;
        }
        if self.overflow == 0 {
            return self.candidate(addr.lo).is_some_and(|s| s.covers(addr));
        }
        // An overfull union leaves the actual writes authoritative.
        // Walk the furthest connected endpoint in any insertion order.
        let mut at = addr.lo;
        while at < addr.hi {
            let mut next = at;
            for e in entries {
                if e.addr.lo <= at {
                    next = next.max(e.addr.hi);
                }
            }
            if next == at {
                return false;
            }
            at = next;
        }
        true
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_ubd_add(index: &mut Index, lo: u64, hi: u64) {
    index.add(Span { lo, hi });
}

#[unsafe(no_mangle)]
extern "C" fn feo_ubd_reset(index: &mut Index) {
    index.reset();
}

// The renderer may populate the returned slot's physical lookup or
// shadow address before the next lookup or version change.
#[unsafe(no_mangle)]
extern "C" fn feo_ubd_memo(index: &mut Index, lo: u64, hi: u64) -> *mut Memo {
    let i = index.memo(Span { lo, hi });
    &raw mut index.data.memo[i]
}

#[unsafe(no_mangle)]
extern "C" fn feo_ubd_scan(
    index: &Index,
    entries: &[Entry; MAX],
    n: usize,
    lo: u64,
    hi: u64,
) -> i32 {
    let addr = Span { lo, hi };
    (index.possible(addr) && index.scan(&entries[..n], addr)) as i32
}

#[unsafe(no_mangle)]
extern "C" fn feo_ubd_hits(
    index: &mut Index,
    entries: &[Entry; MAX],
    n: usize,
    lo: u64,
    hi: u64,
) -> i32 {
    let addr = Span { lo, hi };
    if !index.possible(addr) {
        return 0;
    }
    let i = index.memo(addr);
    if index.data.memo[i].hits < 0 {
        if index.overflow == 0 {
            let span = index.candidate(lo).filter(|s| s.lo < hi);
            index.data.memo[i].hits = span.is_some() as i8;
            index.data.memo[i].covers = span.is_some_and(|s| s.covers(addr)) as i8;
        } else {
            index.data.memo[i].hits = index.scan(&entries[..n], addr) as i8;
        }
    }
    let hit = index.data.memo[i].hits != 0;
    index.hits = index.hits.wrapping_add(hit as u64);
    hit as i32
}

#[unsafe(no_mangle)]
extern "C" fn feo_ubd_covers(
    index: &mut Index,
    entries: &[Entry; MAX],
    n: usize,
    lo: u64,
    hi: u64,
) -> i32 {
    if hi <= lo {
        return 1;
    }
    let addr = Span { lo, hi };
    let i = index.memo(addr);
    if index.data.memo[i].covers < 0 {
        index.data.memo[i].covers = index.covers(&entries[..n], addr) as i8;
    }
    index.data.memo[i].covers as i32
}

#[unsafe(no_mangle)]
extern "C" fn feo_ubd_physical(
    entries: &[Entry; MAX],
    n: usize,
    runs: &[Span; RUNS],
    nr: usize,
    lo: u64,
    hi: u64,
    alias_only: i32,
    delta: u64,
) -> i32 {
    // A single-run reader can shadow a write at the same mapping.
    // Multi-run aliases have no comparable virtual offset.
    let range = Span { lo, hi };
    let hit = entries[..n].iter().any(|e| {
        e.physical.lo != 0
            && e.physical.overlaps(range)
            && (alias_only == 0 || e.physical.lo.wrapping_sub(e.addr.lo) != delta)
    });
    (hit || runs[..nr].iter().any(|s| s.overlaps(range))) as i32
}
