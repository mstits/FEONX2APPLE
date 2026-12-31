// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Command-ordered NVN report counters, ported from nxnative's nvn_mtl.m.
//! Replay owns one table until teardown. The only cross-thread state is the
//! completion fence, published by the renderer after CPU post effects land.
use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

type Fallback = unsafe extern "C" fn(u64, u32, *mut u8) -> u8;

struct Gpu {
    complete: &'static AtomicU64,
    epoch: u64,
    fence: u64,
    dirty: bool,
}

impl Gpu {
    #[inline]
    fn done(&self, fence: u64) -> bool {
        fence == 0 || fence <= self.complete.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct Report {
    addr: u64,
    fence: u64,
    value: [u8; 8],
    report_fence: u64,
    epoch: u64,
    next: u32,
    block_next: u32,
    known: u8,
    dirty: bool,
    readable: bool,
    reported: bool,
    report_dirty: bool,
    unreliable: bool,
    operand: bool,
    opaque_unreliable: bool,
    opaque_later: bool,
    conservative: bool,
}

impl Report {
    fn apply_opaque(&mut self) {
        if self.opaque_later {
            self.known = 0;
            self.opaque_later = false;
        }
        self.unreliable |= self.opaque_unreliable;
    }

    fn query_operand(&mut self) {
        if !self.operand {
            self.operand = true;
            self.apply_opaque();
        }
    }

    fn gpu_unknown(&mut self, gpu: &Gpu) -> bool {
        if !self.operand || self.epoch == gpu.epoch {
            return false;
        }
        // Unbounded GPU writers may race reports landed by the CPU. Only
        // unreported comparison words can recover on fence completion alone.
        if self.reported || gpu.dirty || !gpu.done(gpu.fence) {
            return true;
        }
        self.epoch = gpu.epoch;
        false
    }

    fn pending(&self, gpu: &Gpu) -> bool {
        self.reported && (self.report_dirty || !gpu.done(self.report_fence))
    }

    fn touch(&mut self, index: usize, gpu: &Gpu, dirty: &mut Vec<usize>) {
        self.fence = 0;
        self.epoch = gpu.epoch;
        if !self.dirty {
            self.dirty = true;
            dirty.push(index);
        }
    }

    // SAFETY: the driver keeps registered report words readable while replay
    // uses them. Preserve a single volatile load on naturally aligned words.
    fn landed(&self) -> [u8; 8] {
        let p = self.addr as *const u64;
        if p.is_aligned() {
            unsafe { p.read_volatile().to_ne_bytes() }
        } else {
            unsafe { p.cast::<[u8; 8]>().read_volatile() }
        }
    }
}

// Mix out low alignment bits before the address lookup. These are integer
// keys only, hashed once per conditional operand on the replay hot path.
#[derive(Default)]
struct AddressHash(u64);
impl Hasher for AddressHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write_u64(&mut self, x: u64) {
        let v = x.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = v ^ (v >> 32);
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(self.0 ^ u64::from(byte));
        }
    }
}

const END: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Page {
    number: u64,
    head: u32,
    // Most writes touch a fraction of a dense report page. Block lists
    // let these operations visit just the intersecting 256-byte spans.
    blocks: [u32; 16],
}

struct Reports {
    gpu: Gpu,
    fallback: Fallback,
    by_addr: HashMap<u64, usize, BuildHasherDefault<AddressHash>>,
    records: Vec<Report>,
    pages: Vec<Page>,
    dirty: Vec<usize>,
}

#[derive(Clone, Copy)]
enum Write {
    Gpu,
    Copy(u64),
    Data(*const u8, u64),
}

impl Reports {
    fn ensure(&mut self, addr: u64) -> usize {
        let slot = match self.by_addr.entry(addr) {
            std::collections::hash_map::Entry::Occupied(old) => return *old.get(),
            std::collections::hash_map::Entry::Vacant(new) => new,
        };
        let number = addr >> 12;
        let at = self.pages.partition_point(|page| page.number < number);
        if self.pages.get(at).is_none_or(|page| page.number != number) {
            self.pages.insert(
                at,
                Page {
                    number,
                    head: END,
                    blocks: [END; 16],
                },
            );
        }
        // Numeric links stay valid when either vector grows. Newest first
        // within a page matters for overlapping, unaligned records.
        let index = self.records.len();
        assert!(index < END as usize);
        let block = (addr >> 8) as usize & 15;
        self.records.push(Report {
            addr,
            epoch: self.gpu.epoch,
            readable: true,
            next: self.pages[at].head,
            block_next: self.pages[at].blocks[block],
            ..Report::default()
        });
        self.pages[at].head = index as u32;
        self.pages[at].blocks[block] = index as u32;
        slot.insert(index);
        index
    }

    fn note(&mut self, addr: u64, kind: i32, value: u64) {
        let index = self.ensure(addr);
        if kind == 2 {
            self.records[index].query_operand();
            if addr >= 16 {
                let prev = self.ensure(addr - 16);
                self.records[prev].query_operand();
            }
            let next = self.ensure(addr.wrapping_add(16));
            self.records[next].query_operand();
        }
        let r = &mut self.records[index];
        r.conservative = kind == 3;
        r.value = value.to_ne_bytes();
        r.known = if kind == 1 { 255 } else { 0 };
        r.readable = kind != 3;
        r.reported = true;
        r.report_dirty = true;
        r.report_fence = 0;
        r.unreliable = false;
        r.opaque_unreliable = false;
        r.opaque_later = false;
        r.touch(index, &self.gpu, &mut self.dirty);
    }

    fn commit(&mut self, fence: u64) {
        for &index in &self.dirty {
            let r = &mut self.records[index];
            r.fence = fence;
            r.dirty = false;
            if r.report_dirty {
                r.report_fence = fence;
                r.report_dirty = false;
            }
        }
        self.dirty.clear();
        if self.gpu.dirty {
            self.gpu.fence = fence;
            self.gpu.dirty = false;
        }
    }

    // Include starts up to seven bytes before the range, even across a page.
    #[inline]
    fn pages_for(&self, start: u64, end: u64) -> std::ops::Range<usize> {
        let first = start.saturating_sub(7) >> 12;
        let last = end >> 12;
        if self.pages.is_empty()
            || last < self.pages[0].number
            || first > self.pages[self.pages.len() - 1].number
        {
            return 0..0;
        }
        let lo = self.pages.partition_point(|page| page.number < first);
        let mut hi = lo;
        while hi < self.pages.len() && self.pages[hi].number <= last {
            hi += 1;
        }
        lo..hi
    }

    fn containing(&self, addr: u64) -> Option<usize> {
        for page in self.pages_for(addr, addr) {
            let page = &self.pages[page];
            // On a block boundary retain page-wide newest-first ordering.
            let block = addr & 255 >= 7;
            let mut i = if block {
                page.blocks[(addr >> 8) as usize & 15]
            } else {
                page.head
            };
            while i != END {
                let r = &self.records[i as usize];
                if addr >= r.addr && addr - r.addr < 8 {
                    return Some(i as usize);
                }
                i = if block { r.block_next } else { r.next };
            }
        }
        None
    }

    // The fallback consults pending writes, storage hazards and host mapping
    // for spans outside the report table. Never substitute stale CPU bytes.
    fn source(&mut self, addr: u64, out: &mut [u8], unreliable: &mut bool) -> u8 {
        let mut known = 0;
        let mut i = 0;
        while i < out.len() {
            let p = addr.wrapping_add(i as u64);
            let Some(index) = self.containing(p) else {
                let first = i;
                i += 1;
                while i < out.len() && self.containing(addr.wrapping_add(i as u64)).is_none() {
                    i += 1;
                }
                known |=
                    unsafe { (self.fallback)(p, (i - first) as u32, out[first..].as_mut_ptr()) }
                        << first;
                continue;
            };
            let r = &mut self.records[index];
            *unreliable |= r.unreliable || r.opaque_unreliable || r.pending(&self.gpu);
            if !r.opaque_later {
                let off = (p - r.addr) as usize;
                if (r.reported && r.epoch != self.gpu.epoch) || r.gpu_unknown(&self.gpu) {
                    *unreliable = true;
                } else if !r.dirty && self.gpu.done(r.fence) {
                    if r.readable && !r.unreliable && !r.opaque_unreliable {
                        out[i] = unsafe { (p as *const u8).read_volatile() };
                        known |= 1 << i;
                    }
                } else if r.known & (1 << off) != 0 {
                    out[i] = r.value[off];
                    known |= 1 << i;
                }
            }
            i += 1;
        }
        known
    }

    fn value(&mut self, addr: u64, out: *mut u64) -> bool {
        if let Some(&index) = self.by_addr.get(&addr) {
            let r = &mut self.records[index];
            if r.conservative || r.gpu_unknown(&self.gpu) {
                return false;
            }
            if r.dirty || !self.gpu.done(r.fence) {
                unsafe { out.write(u64::from_ne_bytes(r.value)) };
                return r.known == 255;
            }
            if !r.readable || r.unreliable {
                return false;
            }
            unsafe { out.write(u64::from_ne_bytes(r.landed())) };
            return true;
        }
        let mut word = [0; 8];
        let mut unreliable = false;
        if self.source(addr, &mut word, &mut unreliable) != 255 || unreliable {
            return false;
        }
        unsafe { out.write(u64::from_ne_bytes(word)) };
        true
    }

    fn overwrite(&mut self, index: usize, dst: u64, end: u64, write: Write) {
        let r = &mut self.records[index];
        let lo = r.addr.max(dst);
        let hi = r.addr.wrapping_add(8).min(end);
        if hi <= lo {
            return;
        }
        if matches!(write, Write::Gpu) && !r.operand {
            if r.reported {
                r.opaque_later = true;
                r.opaque_unreliable = true;
            }
            return;
        }
        let mut unreliable = r.pending(&self.gpu);
        r.apply_opaque();
        if (r.reported && r.epoch != self.gpu.epoch) || r.gpu_unknown(&self.gpu) {
            r.known = 0;
            r.unreliable |= r.reported;
        }
        if matches!(write, Write::Gpu) {
            r.unreliable |= unreliable;
            r.known = 0;
            r.touch(index, &self.gpu, &mut self.dirty);
            return;
        }
        if !r.dirty && self.gpu.done(r.fence) {
            if r.readable && !r.unreliable && !r.gpu_unknown(&self.gpu) {
                r.value = r.landed();
                r.known = 255;
            } else {
                r.known = 0;
            }
        }
        let at = (lo - r.addr) as usize;
        let n = (hi - lo) as usize;
        let mask = (((1u16 << n) - 1) << at) as u8;
        match write {
            Write::Data(data, period) => {
                for (b, byte) in r.value[at..at + n].iter_mut().enumerate() {
                    let offset = lo - dst + b as u64;
                    let pos = if period == 0 { offset } else { offset % period };
                    *byte = unsafe { data.add(pos as usize).read() };
                }
                r.known |= mask;
            }
            Write::Copy(src) => {
                // A source can overlap this very record. Observe its current
                // metadata before merging any copied bytes into the value.
                let mut bytes = [0; 8];
                let known =
                    self.source(src.wrapping_add(lo - dst), &mut bytes[..n], &mut unreliable);
                let r = &mut self.records[index];
                for (i, &byte) in bytes[..n].iter().enumerate() {
                    if known & (1 << i) != 0 {
                        r.value[at + i] = byte;
                    }
                }
                r.known = (r.known & !mask) | (known << at);
            }
            Write::Gpu => unreachable!(),
        }
        let r = &mut self.records[index];
        r.readable |= r.known == 255;
        if unreliable {
            r.unreliable = true;
        } else if n == 8 {
            r.unreliable = false;
            r.opaque_unreliable = false;
            r.opaque_later = false;
        }
        r.touch(index, &self.gpu, &mut self.dirty);
    }

    fn change_page(&mut self, page: usize, dst: u64, end: u64, write: Write) {
        if dst >= end {
            return;
        }
        let base = self.pages[page].number << 12;
        let first = (dst.saturating_sub(7).saturating_sub(base) >> 8) as usize;
        let last = ((end - 1).saturating_sub(base) >> 8).min(15) as usize;
        // Copy forwarding observes overlapping sources in insertion order.
        // Keep the complete chain for multi-block copies and broad writes.
        if last >= first + 8 || (first != last && matches!(write, Write::Copy(_))) {
            let mut i = self.pages[page].head;
            while i != END {
                self.overwrite(i as usize, dst, end, write);
                i = self.records[i as usize].next;
            }
        } else {
            for block in first..=last {
                let mut i = self.pages[page].blocks[block];
                while i != END {
                    self.overwrite(i as usize, dst, end, write);
                    i = self.records[i as usize].block_next;
                }
            }
        }
    }

    fn change(&mut self, dst: u64, n: u64, write: Write) {
        if n != 0 {
            let end = dst.wrapping_add(n);
            for page in self.pages_for(dst, end.wrapping_sub(1)) {
                self.change_page(page, dst, end, write);
            }
        }
    }

    fn ranges(&mut self, los: &[u64], his: &[u64]) {
        if los.len() < self.pages.len() {
            for (&lo, &hi) in los.iter().zip(his) {
                self.change(lo, hi.wrapping_sub(lo), Write::Gpu);
            }
            return;
        }
        for i in 0..self.pages.len() {
            let start = self.pages[i].number << 12;
            let end = start.saturating_add(4103);
            let mut at = his.partition_point(|&hi| hi <= start);
            while at < los.len() && los[at] < end {
                self.change_page(i, los[at], his[at], Write::Gpu);
                at += 1;
            }
        }
    }
}

// Renderer ABI. Replay serializes all table access. Report handles returned
// by find are valid only until the next table mutation. Fallback never
// reenters the tracker. Input spans and aligned output words live for a call.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_new(complete: *const AtomicU64, fallback: Fallback) -> *mut Reports {
    Box::into_raw(Box::new(Reports {
        gpu: Gpu {
            complete: unsafe { &*complete },
            epoch: 0,
            fence: 0,
            dirty: false,
        },
        fallback,
        by_addr: HashMap::default(),
        records: Vec::new(),
        dirty: Vec::new(),
        pages: Vec::new(),
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_drop(table: *mut Reports) {
    if !table.is_null() {
        drop(unsafe { Box::from_raw(table) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_note(table: *mut Reports, addr: u64, kind: i32, value: u64) {
    unsafe { (*table).note(addr, kind, value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_find(table: *mut Reports, addr: u64) -> *mut Report {
    let Some(t) = (unsafe { table.as_mut() }) else {
        return ptr::null_mut();
    };
    match t.by_addr.get(&addr) {
        Some(&index) => &mut t.records[index],
        None => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_query_operand(r: *mut Report) {
    if let Some(report) = unsafe { r.as_mut() } {
        report.query_operand();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_commit(table: *mut Reports, fence: u64) {
    unsafe { (*table).commit(fence) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_source(
    table: *mut Reports,
    addr: u64,
    n: u32,
    out: *mut u8,
    unreliable: *mut i32,
) -> u8 {
    if n > 8 {
        return 0;
    }
    let mut word = [0; 8];
    let mut bad = false;
    let known = unsafe { (*table).source(addr, &mut word[..n as usize], &mut bad) };
    for (i, &byte) in word[..n as usize].iter().enumerate() {
        if known & (1 << i) != 0 {
            unsafe { out.add(i).write(byte) };
        }
    }
    if bad {
        unsafe { unreliable.write(1) };
    }
    known
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_value(table: *mut Reports, addr: u64, out: *mut u64) -> i32 {
    i32::from(unsafe { (*table).value(addr, out) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_write(
    table: *mut Reports,
    dst: u64,
    n: u64,
    data: *const u8,
    period: u32,
    src: u64,
) {
    let write = if data.is_null() {
        Write::Copy(src)
    } else {
        Write::Data(data, period.into())
    };
    unsafe { (*table).change(dst, n, write) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_gpu_write(table: *mut Reports, dst: u64, n: u64) {
    let t = unsafe { &mut *table };
    if n == 0 {
        t.gpu.epoch = t.gpu.epoch.wrapping_add(1);
        t.gpu.dirty = true;
    } else {
        t.change(dst, n, Write::Gpu);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_rc_ranges(table: *mut Reports, los: *const u64, his: *const u64, n: i32) {
    if n > 0 {
        unsafe {
            (*table).ranges(
                std::slice::from_raw_parts(los, n as usize),
                std::slice::from_raw_parts(his, n as usize),
            )
        };
    }
}
