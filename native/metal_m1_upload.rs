// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Submit-thread uniform updates and ordered fills. Arena buffers are
//! resident until the submission completes. Deferred copies keep borrowed
//! handles and offsets, so the hot path takes no ARC references.
use core::{
    ffi::{c_char, c_void},
    ptr::{self, null_mut},
    slice,
};
type Ptr = *mut c_void;

#[repr(C)]
struct Arena {
    offset: usize,
    cpu: *mut u8,
    gpu: u64,
}

#[repr(C)]
struct Descriptor {
    address: u64,
    offset: usize,
    buffer: Ptr,
    cpu: *mut u8,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Deferred {
    lo: u64,
    hi: u64,
    physical_lo: u64,
    physical_hi: u64,
    gpu: u64,
    offset: usize,
    buffer: Ptr,
}

#[repr(C)]
struct Upload {
    descriptors: *const *mut Descriptor,
    updates: *const *mut u32,
    count: *mut i32,
    entries: *mut Deferred,
    len: *mut i32,
    alias: *const i32,
    overflow: *const i32,
    version: *mut u64,
    deferred: *mut u64,
    handles: *mut u64,
    epoch: *mut u64,
    open: unsafe extern "C" fn() -> i32,
    lazy: unsafe extern "C" fn() -> i32,
    active_blit: unsafe extern "C" fn() -> i32,
    enabled: unsafe extern "C" fn() -> i32,
    reserve: unsafe extern "C" fn(usize, *mut Ptr) -> Arena,
    note: unsafe extern "C" fn(u64, u64, i32, *mut u64, *mut u64),
    hits: unsafe extern "C" fn(u64, u64) -> i32,
    add: unsafe extern "C" fn(u64, u64),
    hazard: unsafe extern "C" fn(u64, u64, u32),
    write: unsafe extern "C" fn(u64, u64, *const c_void, u32),
    shadow: unsafe extern "C" fn(u64, u64),
    pending: unsafe extern "C" fn(u64, u64, i32) -> i32,
}

const _: () = {
    assert!(size_of::<Upload>() == 23 * 8);
    assert!(size_of::<Deferred>() == 56);
    assert!(size_of::<Descriptor>() == 32);
    assert!(size_of::<Arena>() == 24);
};

unsafe extern "C" {
    static feo_m1_upload: Upload;
    fn dm_log(fmt: *const c_char, ...);
    fn mtl_addr(address: u64, size: u64, buffer: *mut Ptr, offset: *mut u64) -> i32;
    fn feo_m1_encode_copy(dst: u64, n: u64, buffer: Ptr, offset: u64, src: Ptr, start: usize);
    fn feo_m1_fill_byte(dst: u64, n: u64, buffer: Ptr, offset: u64, byte: u8);
    fn feo_m1_pattern(n: usize, value: u32, offset: *mut usize) -> Ptr;
    fn CFRelease(buffer: *const c_void);
}

const MAX: i32 = 512;
const STORAGE: u32 = 3;
const PATTERN: u64 = 64 << 10;

fn lookup(dst: u64, n: u64, update: bool) -> (Ptr, u64) {
    unsafe {
        let (mut db, mut offset) = (null_mut(), 0);
        if mtl_addr(dst, n, &mut db, &mut offset) == 0 {
            let what = if update {
                c"uniform update target"
            } else {
                c"buffer fill address"
            };
            dm_log(
                c"[dm] [nvn-mtl] FATAL %s is in no memory pool dst=%#llx n=%#llx".as_ptr(),
                what.as_ptr(),
                dst,
                n,
            );
            std::process::abort();
        }
        (db, offset)
    }
}

// A new write can supersede all the earlier entries it fully covers.
// If the last overlapping entry has exactly this range, replacement in
// place avoids moving any trailing descriptors. Physical aliases must
// retain strict write order and always take the stable compaction path.
fn merge(entries: &mut [Deferred], next: Deferred, alias: bool) -> (usize, bool) {
    if !alias
        && let Some(last) = entries
            .iter_mut()
            .rev()
            .find(|e| next.lo < e.hi && e.lo < next.hi)
        && last.lo == next.lo
        && last.hi == next.hi
    {
        *last = next;
        return (entries.len(), false);
    }
    let mut keep = 0;
    for i in 0..entries.len() {
        if next.lo > entries[i].lo || entries[i].hi > next.hi {
            if i != keep {
                entries[keep] = entries[i];
            }
            keep += 1;
        }
    }
    (keep, true)
}

impl Upload {
    unsafe fn defer(&self, mut next: Deferred) {
        unsafe {
            let mut n = *self.len as usize;
            (self.note)(
                next.lo,
                next.hi,
                i32::from(n == 0),
                &mut next.physical_lo,
                &mut next.physical_hi,
            );
            let mut append = true;
            if n > 0 && (*self.overflow != 0 || (self.hits)(next.lo, next.hi) != 0) {
                let entries = slice::from_raw_parts_mut(self.entries, n);
                (n, append) = merge(entries, next, *self.alias != 0);
            }
            if append {
                self.entries.add(n).write(next);
                *self.len = n as i32 + 1;
                (self.add)(next.lo, next.hi);
            }
            *self.version = (*self.version).wrapping_add(1);
            *self.deferred = (*self.deferred).wrapping_add(1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_update(data: *const c_void, dst: u64, n: u64) {
    if n == 0 {
        return;
    }
    unsafe {
        let q = &feo_m1_upload;
        (q.hazard)(dst, n, STORAGE);
        (q.write)(dst, n, data, 0);
        (q.shadow)(dst, n);
        let pending = (q.pending)(dst, n, 1);
        let (db, offset) = lookup(dst, n, true);
        let defer = ((q.open)() != 0 || ((q.lazy)() != 0 && (q.active_blit)() == 0))
            && *q.len < MAX
            && (q.enabled)() != 0;
        let mut buffer = null_mut();
        let arena = (q.reserve)(n as usize, &mut buffer);
        ptr::copy_nonoverlapping(data.cast(), arena.cpu, n as usize);
        if pending >= 0 {
            (*q.descriptors).add(*q.count as usize).write(Descriptor {
                address: dst,
                offset: arena.offset,
                buffer,
                cpu: arena.cpu,
            });
            *q.count += 1;
            (*q.updates).add(pending as usize).write(*q.count as u32);
        }
        if defer {
            q.defer(Deferred {
                lo: dst,
                hi: dst.wrapping_add(n),
                physical_lo: 0,
                physical_hi: 0,
                gpu: arena.gpu,
                offset: arena.offset,
                buffer,
            });
        } else {
            *q.handles = (*q.handles).wrapping_add(1);
            feo_m1_encode_copy(dst, n, db, offset, buffer, arena.offset);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_fill(dst: u64, n: u64, value: u32, db: Ptr, offset: u64) {
    unsafe {
        let q = &feo_m1_upload;
        (q.hazard)(dst, n, STORAGE);
        (q.write)(dst, n, (&raw const value).cast(), 4);
        (q.shadow)(dst, n);
        (q.pending)(dst, n, 3);
        *q.epoch = (*q.epoch).wrapping_add(1);
        let byte = value as u8;
        if value == u32::from_ne_bytes([byte; 4]) {
            feo_m1_fill_byte(dst, n, db, offset, byte);
            return;
        }
        // Reuse a single resident tile, including a short final copy.
        let mut start = 0;
        let pattern = feo_m1_pattern(n.min(PATTERN) as usize, value, &mut start);
        let mut pos = 0;
        while pos < n {
            let size = (n - pos).min(PATTERN);
            feo_m1_encode_copy(
                dst.wrapping_add(pos),
                size,
                db,
                offset.wrapping_add(pos),
                pattern,
                start,
            );
            pos += size;
        }
        if !pattern.is_null() {
            CFRelease(pattern);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_fill(dst: u64, n: u64, value: u32) {
    if n != 0 {
        let (buffer, offset) = lookup(dst, n, false);
        unsafe { feo_m1_fill(dst, n, value, buffer, offset) }
    }
}
