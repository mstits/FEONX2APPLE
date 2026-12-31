// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal pool occupancy and raw-buffer touches. The renderer serializes
//! each table with its pool lock and owns the storage through teardown.
//! Keep C allocation and the existing replay-map layout for that owner.

use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use core::{
    ffi::{CStr, c_char, c_void},
    ptr, slice,
};

unsafe extern "C" {
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn dm_log(format: *const c_char, ...);
}

#[cold]
fn allocation_failure(name: &CStr) -> ! {
    unsafe {
        dm_log(
            c"[dm] [nvn-mtl] FATAL no memory for %s".as_ptr(),
            name.as_ptr(),
        )
    };
    std::process::abort()
}

// n, cap are uint32_t for individual cells, size_t for entire tables.
// The initialized prefix alone is exposed as a slice. No references may
// span a reallocation, including when the first insertion starts from NULL.
#[repr(C)]
struct List<T, N = usize> {
    data: *mut T,
    n: N,
    cap: N,
}

impl<T: Copy, N: Copy + TryInto<usize> + TryFrom<usize>> List<T, N> {
    fn len(&self) -> usize {
        self.n.try_into().unwrap_or_else(|_| unreachable!())
    }

    fn items(&self) -> &[T] {
        if self.len() == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(self.data, self.len()) }
        }
    }

    fn grow(&mut self, initial: usize, name: &CStr) {
        let cap = self.cap.try_into().unwrap_or_else(|_| unreachable!());
        if self.len() < cap {
            return;
        }
        if cap > (isize::MAX as usize / size_of::<T>()) / 2 {
            allocation_failure(name);
        }
        let next = initial.max(2 * cap);
        let capacity = next.try_into().unwrap_or_else(|_| allocation_failure(name));
        let p = unsafe { realloc(self.data.cast(), next * size_of::<T>()) };
        if p.is_null() {
            allocation_failure(name);
        }
        self.data = p.cast();
        self.cap = capacity;
    }

    fn push(&mut self, value: T, initial: usize, name: &CStr) {
        self.grow(initial, name);
        unsafe { self.data.add(self.len()).write(value) };
        self.n = (self.len() + 1)
            .try_into()
            .unwrap_or_else(|_| unreachable!());
    }

    fn swap_remove(&mut self, i: usize) {
        let last = self.len() - 1;
        let item = self.items()[last];
        unsafe { self.data.add(i).write(item) };
        self.n = last.try_into().unwrap_or_else(|_| unreachable!());
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Span {
    lo: usize,
    hi: usize,
}

impl Span {
    fn overlaps(self, lo: usize, hi: usize) -> bool {
        self.lo < hi && self.hi > lo
    }
}

// Both disjoint tables merge adjacent ranges. One unmap may remove
// thousands of entries. Move the surviving tail just once, even then.
impl List<Span> {
    fn splice(&mut self, start: usize, end: usize, spans: &[Span], initial: usize) {
        let tail = self.n - end;
        let dest = start + spans.len();
        if dest > end {
            // Each insert or split adds at most one entry.
            self.grow(
                initial,
                if initial == 256 {
                    c"the addressed range table"
                } else {
                    c"the virtual buffer-touch table"
                },
            );
        }
        unsafe {
            if tail != 0 && dest != end {
                ptr::copy(self.data.add(end), self.data.add(dest), tail);
            }
            ptr::copy_nonoverlapping(spans.as_ptr(), self.data.add(start), spans.len());
        }
        self.n = dest + tail;
    }

    fn insert(&mut self, mut span: Span, initial: usize) -> bool {
        let a = self.items();
        let mut i = a.partition_point(|entry| entry.hi <= span.lo);
        if i < a.len() && a[i].lo <= span.lo && a[i].hi >= span.hi {
            return false;
        }
        if i > 0 && a[i - 1].hi == span.lo {
            i -= 1;
        }
        let mut j = i;
        while j < a.len() && a[j].lo <= span.hi {
            span.lo = span.lo.min(a[j].lo);
            span.hi = span.hi.max(a[j].hi);
            j += 1;
        }
        self.splice(i, j, &[span], initial);
        true
    }

    fn remove(&mut self, span: Span, initial: usize) -> bool {
        let a = self.items();
        let i = a.partition_point(|entry| entry.hi <= span.lo);
        if i == a.len() || a[i].lo >= span.hi {
            return false;
        }
        let j = i + 1 + a[i + 1..].partition_point(|entry| entry.lo < span.hi);
        let mut keep = [span; 2];
        let mut n = 0;
        if a[i].lo < span.lo {
            keep[n] = Span {
                lo: a[i].lo,
                hi: span.lo,
            };
            n += 1;
        }
        if a[j - 1].hi > span.hi {
            keep[n] = Span {
                lo: span.hi,
                hi: a[j - 1].hi,
            };
            n += 1;
        }
        self.splice(i, j, &keep[..n], initial);
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_overlaps(data: *const Span, n: usize, lo: usize, hi: usize) -> i32 {
    if n == 0 {
        return 0;
    }
    let rows = unsafe { slice::from_raw_parts(data, n) };
    let i = rows.partition_point(|entry| entry.hi <= lo);
    i32::from(i < n && rows[i].lo < hi)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pool_update(
    data: *mut *mut Span,
    n: *mut usize,
    cap: *mut usize,
    lo: usize,
    hi: usize,
    touch: i32,
    remove: i32,
) -> i32 {
    if (touch != 0 || remove != 0) && hi <= lo {
        return 0;
    }
    let mut table = unsafe {
        List {
            data: *data,
            n: *n,
            cap: *cap,
        }
    };
    let initial = if touch != 0 { 64 } else { 256 };
    let span = Span { lo, hi };
    let changed = if remove != 0 {
        table.remove(span, initial)
    } else {
        table.insert(span, initial)
    };
    if changed {
        unsafe {
            *data = table.data;
            *n = table.n;
            *cap = table.cap;
        }
    }
    changed.into()
}

// Overlapping ranges are indexed both by key and by 4 MiB address cell.
// Very wide entries live in one side list to bound registration costs.
const SHIFT: u32 = 22;
const LARGE_CELLS: usize = 64;

impl Span {
    fn cells(self) -> Option<core::ops::RangeInclusive<usize>> {
        let first = self.lo >> SHIFT;
        let last = (self.hi - 1) >> SHIFT;
        (last - first < LARGE_CELLS).then_some(first..=last)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Item {
    key: u64,
    span: Span,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    key: u64,
    pool: *const c_void,
    span: Span,
}

type Cell = List<Item, u32>;

#[repr(C)]
struct Table {
    entries: List<Entry>,
    map: Map,
    cells: Map,
    large: List<Item>,
}

const _: () = {
    assert!(size_of::<Span>() == 16 && size_of::<Item>() == 24);
    assert!(size_of::<Cell>() == 16 && size_of::<Entry>() == 32);
    assert!(size_of::<Table>() == 112);
    assert!(core::mem::offset_of!(Table, map) == 24);
    assert!(core::mem::offset_of!(Table, cells) == 56);
    assert!(core::mem::offset_of!(Table, large) == 88);
};

impl Table {
    fn index(&self, key: u64) -> Option<usize> {
        let slot = unsafe { nvn_hm_get(&self.map, ptr::from_ref(&key).cast()) };
        let i = slot.addr().wrapping_sub(1);
        (i < self.entries.n).then_some(i)
    }

    fn set_index(&mut self, key: u64, i: usize) {
        unsafe {
            nvn_hm_put(
                &mut self.map,
                ptr::from_ref(&key).cast(),
                ptr::without_provenance_mut(i + 1),
            )
        };
    }

    fn cell_ptr(&self, id: usize) -> *mut Cell {
        unsafe { nvn_hm_get(&self.cells, ptr::from_ref(&id).cast()).cast() }
    }

    fn items(&self, id: usize) -> &[Item] {
        unsafe { self.cell_ptr(id).as_ref() }.map_or(&[], Cell::items)
    }

    fn add(&mut self, entry: Entry) {
        let item = Item {
            key: entry.key,
            span: entry.span,
        };
        let Some(cells) = entry.span.cells() else {
            self.large
                .push(item, 16, c"the virtual pool large range list");
            return;
        };
        for id in cells {
            let mut cell = self.cell_ptr(id);
            if cell.is_null() {
                unsafe {
                    cell = realloc(ptr::null_mut(), size_of::<Cell>()).cast();
                    if cell.is_null() {
                        allocation_failure(c"the virtual pool range cell");
                    }
                    cell.write_bytes(0, 1);
                    nvn_hm_put(&mut self.cells, ptr::from_ref(&id).cast(), cell.cast());
                }
            }
            unsafe { &mut *cell }.push(item, 4, c"the virtual pool range cell entries");
        }
    }

    fn unlink(&mut self, entry: Entry) {
        let matches = |item: &Item| item.key == entry.key;
        let Some(cells) = entry.span.cells() else {
            if let Some(i) = self.large.items().iter().position(matches) {
                self.large.swap_remove(i);
            }
            return;
        };
        for id in cells {
            let Some(cell) = (unsafe { self.cell_ptr(id).as_mut() }) else {
                continue;
            };
            if let Some(i) = cell.items().iter().position(matches) {
                cell.swap_remove(i);
            }
            if cell.n == 0 {
                unsafe {
                    nvn_hm_del(&mut self.cells, ptr::from_ref(&id).cast());
                    free(cell.data.cast());
                    free(ptr::from_mut(cell).cast());
                }
            }
        }
    }

    fn put(&mut self, entry: Entry) -> bool {
        if let Some(i) = self.index(entry.key) {
            let old = self.entries.items()[i];
            if old.pool == entry.pool
                && old.span.lo == entry.span.lo
                && old.span.hi == entry.span.hi
            {
                return false;
            }
            self.unlink(old);
            unsafe { self.entries.data.add(i).write(entry) };
        } else {
            let i = self.entries.n;
            self.entries
                .push(entry, 64, c"the virtual pool range table");
            self.set_index(entry.key, i);
        }
        self.add(entry);
        true
    }

    fn remove(&mut self, i: usize) -> Span {
        let old = self.entries.items()[i];
        self.unlink(old);
        unsafe { nvn_hm_del(&mut self.map, ptr::from_ref(&old.key).cast()) };
        self.entries.swap_remove(i);
        if i < self.entries.n {
            self.set_index(self.entries.items()[i].key, i);
        }
        old.span
    }

    fn remove_if(&mut self, predicate: impl Fn(Entry) -> bool) {
        let mut i = 0;
        while i < self.entries.n {
            if predicate(self.entries.items()[i]) {
                self.remove(i);
            } else {
                i += 1;
            }
        }
    }

    fn drop_range(&mut self, span: Span) {
        let hits = |s: Span| s.overlaps(span.lo, span.hi);
        let Some(cells) = span.cells() else {
            self.remove_if(|e| hits(e.span));
            return;
        };
        // A deletion can release the cell or move another item into its
        // slot. Reacquire the slice after each mutation and retry the slot.
        for id in cells {
            let mut j = 0;
            loop {
                let items = self.items(id);
                while j < items.len() && !hits(items[j].span) {
                    j += 1;
                }
                if j == items.len() {
                    break;
                }
                self.remove(self.index(items[j].key).unwrap());
            }
        }
        let mut j = 0;
        while j < self.large.n {
            let item = self.large.items()[j];
            if hits(item.span) {
                self.remove(self.index(item.key).unwrap());
            } else {
                j += 1;
            }
        }
    }

    fn overlaps(&self, span: Span) -> bool {
        let Some(cells) = span.cells() else {
            return self
                .entries
                .items()
                .iter()
                .any(|e| e.span.overlaps(span.lo, span.hi));
        };
        let hits = |item: &Item| item.span.overlaps(span.lo, span.hi);
        self.large.items().iter().any(hits)
            || cells.into_iter().any(|id| self.items(id).iter().any(hits))
    }

    fn find(&self, addr: usize) -> Option<(Span, usize)> {
        let mut best = Span { lo: addr, hi: 0 };
        let mut min_lo = usize::MAX;
        for items in [self.items(addr >> SHIFT), self.large.items()] {
            for &Item { span, .. } in items {
                if span.lo <= addr && span.hi > addr {
                    min_lo = min_lo.min(span.lo);
                    if span.hi > best.hi || (span.hi == best.hi && span.lo < best.lo) {
                        best = span;
                    }
                }
            }
        }
        (best.hi > addr).then_some((best, min_lo))
    }

    fn covers(&self, mut start: usize, end: usize) -> bool {
        let mut previous_cell = None;
        while start < end {
            let before = start;
            let cell = start >> SHIFT;
            // Extend the covered prefix while scanning. On revisiting a
            // cell, scan backwards so that descending registrations also
            // take linear time. Arbitrary order can require more passes.
            for items in [self.items(cell), self.large.items()] {
                let extend = |item: &Item| {
                    if item.span.lo <= start {
                        start = start.max(item.span.hi);
                    }
                    start >= end
                };
                let covered = if previous_cell == Some(cell) {
                    items.iter().rev().any(extend)
                } else {
                    items.iter().any(extend)
                };
                if covered {
                    return true;
                }
            }
            if start == before {
                return false;
            }
            previous_cell = Some(cell);
        }
        false
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_put(
    t: *mut Table,
    key: u64,
    pool: *const c_void,
    lo: usize,
    hi: usize,
) -> i32 {
    i32::from(
        hi > lo
            && unsafe { &mut *t }.put(Entry {
                key,
                pool,
                span: Span { lo, hi },
            }),
    )
}

unsafe fn report(span: Span, lo: *mut usize, hi: *mut usize) {
    unsafe {
        if !lo.is_null() {
            lo.write(span.lo);
        }
        if !hi.is_null() {
            hi.write(span.hi);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_del(t: *mut Table, key: u64, lo: *mut usize, hi: *mut usize) -> i32 {
    let t = unsafe { &mut *t };
    let Some(i) = t.index(key) else {
        return 0;
    };
    let span = t.remove(i);
    unsafe { report(span, lo, hi) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_drop_pool(t: *mut Table, pool: *const c_void) -> i32 {
    let t = unsafe { &mut *t };
    let n = t.entries.n;
    t.remove_if(|entry| entry.pool == pool);
    i32::from(t.entries.n != n)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_drop_range(t: *mut Table, lo: usize, hi: usize) -> i32 {
    let t = unsafe { &mut *t };
    let n = t.entries.n;
    if hi > lo && n != 0 {
        t.drop_range(Span { lo, hi });
    }
    i32::from(t.entries.n != n)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_overlaps(t: *const Table, lo: usize, hi: usize) -> i32 {
    let t = unsafe { &*t };
    i32::from(hi > lo && t.entries.n != 0 && t.overlaps(Span { lo, hi }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_find_max_ex(
    t: *const Table,
    addr: usize,
    lo: *mut usize,
    hi: *mut usize,
    min_lo: *mut usize,
) -> i32 {
    let t = unsafe { &*t };
    if t.entries.n == 0 {
        return 0;
    }
    let Some((span, minimum)) = t.find(addr) else {
        return 0;
    };
    unsafe {
        report(span, lo, hi);
        if !min_lo.is_null() {
            min_lo.write(minimum);
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_find_max(
    t: *const Table,
    addr: usize,
    lo: *mut usize,
    hi: *mut usize,
) -> i32 {
    unsafe { vrange_find_max_ex(t, addr, lo, hi, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vrange_covers(t: *const Table, lo: usize, hi: usize) -> i32 {
    let t = unsafe { &*t };
    i32::from(hi > lo && t.entries.n != 0 && t.covers(lo, hi))
}
