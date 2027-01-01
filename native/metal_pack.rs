// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Submit-time snapshots. A submitter alone owns its table payload until seal,
//! then replay owns it through release. Pool and list links are protected by
//! g_ubq_mu. The driver performs Metal calls, waits and destruction outside
//! that mutex, with no Objective-C unwinding through this module.

use core::{
    ffi::c_void,
    ptr::{self, null_mut},
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

const UNIFORM: u32 = 0;
const TEXTURE: u32 = 1;
const STORAGE: u32 = 2;
const UNIFORM_MAX: usize = 4096;
const STORAGE_MAX: usize = 128 << 10;
const STORAGE_BUDGET: usize = 2 << 20;
const SPANS: usize = 8;
const NO_ACCESS: u32 = 1;

unsafe extern "C" {
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

#[repr(C)]
struct Slab {
    next: *mut Slab,
    cpu: *mut u8,
    gpu: u64,
    fence: u64,
    buffer: *mut c_void,
    len: usize,
    used: usize,
    refs: u32,
}

#[repr(C)]
struct Pool {
    head: *mut Slab,
    current: *mut Slab,
    active: *mut Table,
    spare: *mut Table,
    live_bytes: usize,
    made: u64,
    live: u32,
    spares: u32,
}

#[repr(C)]
struct Slot {
    // Keep the entire duplicate-probe key on one cache line.
    address: u64,
    len: u32,
    generation: u32,
    gpu: u64,
    cpu: *mut u8,
    buffer: *mut c_void,
    copied: u32,
    state: u8,
}

#[repr(C)]
struct Image {
    address: u64,
    len: usize,
    off: usize,
    buffer: *mut c_void,
    record: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Span {
    lo: u64,
    hi: u64,
    flags: u32,
    sparse: u32,
}

#[repr(C)]
struct Generations {
    pool: u64,
    sparse: u64,
}

#[repr(C)]
struct Access {
    generations: unsafe extern "C" fn() -> Generations,
    lookup: Lookup,
}

type Lookup = unsafe extern "C" fn(u64, u64, u32, *mut Span) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    addr: u64,
    len: usize,
    copied: usize,
    index: u32,
}

#[repr(C)]
struct Table {
    // Only these links and the immutable fence are read by watermark/release
    // on other threads. Never borrow the entire table during submission.
    active_next: *mut Table,
    free_next: *mut Table,
    done: u64,
    data: Data,
}

#[repr(C)]
struct Data {
    slots: *mut Slot, // Image[] in texture mode
    slabs: *mut *mut Slab,
    cap: u32,
    count: u32,
    generation: u32,
    cursor: u32,
    // End of the C-visible prefix.
    kind: u32,
    nslabs: u32,
    capacity: u32,
    valid: u32,
    next: u32,
    current: *mut Slab,
    bytes: usize,
    pool_generation: u64,
    sparse_generation: u64,
    pending: Request,
    spans: [Span; SPANS],
    access: *const Access,
}

#[repr(C)]
struct Plan {
    pick: *mut Slab,
    drop: *mut Slab,
    want: usize,
    wait: u64,
}

#[repr(C)]
struct Dims {
    width: i32,
    height: i32,
    depth: i32,
    bw: i32,
    bh: i32,
    bpb: i32,
    row: i64,
    image: i64,
}

const _: () = {
    assert!(core::mem::offset_of!(Slot, generation) == 12);
    assert!(size_of::<Slot>() == 48 && size_of::<Image>() == 40);
    assert!(size_of::<Pool>() == 56 && size_of::<Slab>() == 64);
    assert!(size_of::<Span>() == 24 && size_of::<Plan>() == 32 && size_of::<Dims>() == 40);
    assert!(core::mem::offset_of!(Table, data) == 24);
    assert!(core::mem::offset_of!(Data, kind) == 32);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_watermark(pools: *const Pool, mut done: u64) -> u64 {
    unsafe {
        for i in 0..3 {
            let mut p = (*pools.add(i)).active;
            while !p.is_null() {
                done = done.min((*p).done);
                p = (*p).active_next;
            }
        }
    }
    done
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_begin(
    pool: &mut Pool,
    kind: u32,
    done: &AtomicU64,
    access: *const Access,
) -> *mut Table {
    unsafe {
        let mut table = pool.spare;
        if table.is_null() {
            table = calloc(1, size_of::<Table>()).cast();
            if table.is_null() {
                return table;
            }
            let d = &mut (*table).data;
            d.kind = kind;
            if kind != TEXTURE {
                d.cap = if kind == STORAGE { 64 } else { 512 };
                d.slots = calloc(d.cap as usize, size_of::<Slot>()).cast();
                if d.slots.is_null() {
                    free(table.cast());
                    return null_mut();
                }
            }
        } else {
            pool.spare = (*table).free_next;
            (*table).free_next = null_mut();
            pool.spares -= 1;
        }
        (*table).done = done.load(Ordering::Acquire);
        let d = &mut (*table).data;
        d.access = access;
        d.count = 0;
        d.cursor = 0;
        d.bytes = 0;
        d.valid = 0;
        d.next = 0;
        d.spans[0] = Span::default();
        d.pool_generation = 0;
        d.sparse_generation = 0;
        if kind != TEXTURE {
            d.generation = d.generation.wrapping_add(1);
            if d.generation == 0 {
                d.slots.write_bytes(0, d.cap as usize);
                d.generation = 1;
            }
        }
        (*table).active_next = pool.active;
        pool.active = table;
        table
    }
}

fn slab_bytes(kind: u32) -> usize {
    if kind == TEXTURE { 4 << 20 } else { 2 << 20 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_seal(pool: &mut Pool, table: *mut Table) {
    unsafe {
        let d = &mut (*table).data;
        let s = d.current;
        d.current = null_mut();
        if !s.is_null() && pool.current.is_null() {
            let left = (*s).len - (*s).used;
            let reusable = if d.kind == UNIFORM {
                left >= UNIFORM_MAX
            } else {
                (*s).len <= slab_bytes(d.kind) && left >= 64 << 10
            };
            if reusable {
                pool.current = s;
            }
        }
    }
}

// Return any oversized or excess table to the caller for unlocked disposal.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_release(pool: &mut Pool, t: *mut Table, fence: u64) -> i32 {
    unsafe {
        let mut link = &raw mut pool.active;
        while !(*link).is_null() {
            if *link == t {
                *link = (*t).active_next;
                break;
            }
            link = &raw mut (**link).active_next;
        }
        (*t).active_next = null_mut();
        let d = &mut (*t).data;
        for i in 0..d.nslabs {
            // A later submission may already be extending this slab. Only
            // refs and fence are shared under the pool mutex.
            let s = *d.slabs.add(i as usize);
            (*s).fence = fence.max((*s).fence);
            (*s).refs = (*s).refs.saturating_sub(1);
        }
        d.nslabs = 0;
        d.current = null_mut();
        let cap = if d.kind == UNIFORM { 16_384 } else { 4096 };
        if pool.spares >= 8 || d.cap > cap {
            return 1;
        }
        (*t).free_next = pool.spare;
        pool.spare = t;
        pool.spares += 1;
        0
    }
}

impl Pool {
    unsafe fn pick(&mut self, kind: u32, need: usize, done: u64) -> *mut Slab {
        unsafe {
            let cur = self.current;
            self.current = null_mut();
            if !cur.is_null() {
                if (*cur).refs == 0 && (*cur).fence <= done {
                    (*cur).used = 0;
                    (*cur).fence = 0;
                }
                if need <= (*cur).len - (*cur).used {
                    (*cur).refs += 1;
                    return cur;
                }
            }
            let mut best: *mut Slab = null_mut();
            let mut s = self.head;
            while !s.is_null() {
                if (*s).refs == 0
                    && (*s).fence <= done
                    && (*s).len >= need
                    && (best.is_null()
                        || if kind == TEXTURE && (*s).len != (*best).len {
                            (*s).len < (*best).len
                        } else {
                            (*s).fence > (*best).fence
                        })
                {
                    best = s;
                }
                s = (*s).next;
            }
            if !best.is_null() {
                (*best).used = 0;
                (*best).fence = 0;
                (*best).refs = 1;
            }
            best
        }
    }

    unsafe fn retire(
        &mut self,
        kind: u32,
        done: u64,
        fence: u64,
        idle: u64,
        keep: u32,
    ) -> *mut Slab {
        let mut link = &raw mut self.head;
        let mut drop = null_mut();
        unsafe {
            while !(*link).is_null() {
                let s = *link;
                let last = (*s).fence;
                let old = idle == 0 || (last != 0 && fence >= last.wrapping_add(idle));
                let large = kind != UNIFORM && (*s).len > slab_bytes(kind);
                if (*s).refs == 0 && last <= done && old && (large || self.live > keep) {
                    if self.current == s {
                        self.current = null_mut();
                    }
                    *link = (*s).next;
                    self.live -= 1;
                    self.live_bytes -= (*s).len;
                    (*s).next = drop;
                    drop = s;
                } else {
                    link = &raw mut (*s).next;
                }
            }
        }
        drop
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_trim(
    pool: &mut Pool,
    kind: u32,
    done: u64,
    fence: u64,
    idle: u64,
    small: i32,
) -> *mut Slab {
    let keep = if idle == 0 {
        0
    } else if kind == UNIFORM {
        4
    } else if small == 0 {
        2
    } else {
        0
    };
    unsafe { pool.retire(kind, done, fence, idle, keep) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_choose(
    pool: &mut Pool,
    kind: u32,
    need: usize,
    done: u64,
    small: i32,
    retry: i32,
) -> Plan {
    let pick = unsafe { pool.pick(kind, need, done) };
    let mut plan = Plan {
        pick,
        drop: null_mut(),
        want: 0,
        wait: 0,
    };
    if !pick.is_null() {
        return plan;
    }
    if kind == UNIFORM {
        plan.want = need.max(slab_bytes(kind));
        return plan;
    }
    let Some(rounded) = need.checked_add(4095) else {
        return plan;
    };
    plan.want = (rounded & !4095).max(slab_bytes(kind));
    let limit = if kind == STORAGE { 32 << 20 } else { 64 << 20 };
    let limit = limit >> usize::from(small != 0);
    if pool.live_bytes.saturating_add(plan.want) > limit {
        unsafe {
            plan.drop = pool.retire(kind, done, 0, 0, 0);
            if pool.live_bytes.saturating_add(plan.want) > limit {
                // Storage snapshots have a hard budget. Texture uploads
                // can exceed the soft cap after at most one fence wait.
                if kind == STORAGE {
                    plan.want = 0;
                }
                if retry == 0 {
                    let mut s = pool.head;
                    while !s.is_null() {
                        if (*s).refs == 0
                            && (*s).fence > done
                            && (plan.wait == 0 || (*s).fence < plan.wait)
                        {
                            plan.wait = (*s).fence;
                        }
                        s = (*s).next;
                    }
                }
            }
        }
    }
    plan
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_publish(pool: &mut Pool, s: *mut Slab) {
    unsafe {
        (*s).next = pool.head;
        (*s).refs = 1;
        pool.head = s;
        pool.live += 1;
        pool.live_bytes += (*s).len;
        pool.made = pool.made.wrapping_add(1);
    }
}

fn hash(addr: u64, mask: u32) -> u32 {
    ((addr >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as u32 & mask
}

fn grow<T>(p: &mut *mut T, capacity: &mut u32, initial: u32) -> bool {
    let Some(n) = capacity.checked_mul(2) else {
        return false;
    };
    let n = n.max(initial);
    let out = unsafe { realloc(p.cast(), n as usize * size_of::<T>()) };
    if out.is_null() {
        return false;
    }
    *p = out.cast();
    *capacity = n;
    true
}

impl Data {
    #[cold]
    #[inline(never)]
    unsafe fn grow_slots(&mut self) -> bool {
        let Some(n) = self.cap.checked_mul(2) else {
            return false;
        };
        unsafe {
            let dst = calloc(n as usize, size_of::<Slot>()).cast::<Slot>();
            if dst.is_null() {
                return false;
            }
            let mask = n - 1;
            for i in 0..self.cap {
                let old = self.slots.add(i as usize);
                if (*old).generation != self.generation {
                    continue;
                }
                let mut h = hash((*old).address, mask);
                while (*dst.add(h as usize)).generation == self.generation {
                    h = (h + 1) & mask;
                }
                dst.add(h as usize).copy_from_nonoverlapping(old, 1);
            }
            free(self.slots.cast());
            self.slots = dst;
            self.cap = n;
        }
        true
    }

    unsafe fn buffer_slot(&mut self, addr: u64, len: usize) -> Option<u32> {
        unsafe {
            let mask = self.cap - 1;
            let mut h = hash(addr, mask);
            loop {
                let old = &*self.slots.add(h as usize);
                if old.generation != self.generation {
                    return Some(h);
                }
                if old.address == addr {
                    return (len > old.len as usize).then_some(h);
                }
                h = (h + 1) & mask;
            }
        }
    }

    #[inline(always)]
    unsafe fn resolve(&mut self, addr: u64, end: u64, lookup: Lookup) -> Option<Span> {
        let mut span = Span::default();
        if self.kind == UNIFORM {
            for s in &self.spans[..self.valid as usize] {
                if addr >= s.lo && end <= s.hi {
                    return Some(*s);
                }
            }
            if unsafe { lookup(addr, end, self.kind, &mut span) } == 0 {
                return None;
            }
            let i = if self.valid < SPANS as u32 {
                self.valid += 1;
                self.valid - 1
            } else {
                let i = self.next;
                self.next = (i + 1) & (SPANS as u32 - 1);
                i
            };
            self.spans[i as usize] = span;
        } else {
            let s = self.spans[0];
            if addr >= s.lo
                && (if self.kind == TEXTURE {
                    addr < s.hi
                } else {
                    end <= s.hi
                })
            {
                return Some(s);
            }
            if unsafe { lookup(addr, end, self.kind, &mut span) } == 0 {
                self.spans[0] = Span::default();
                return None;
            }
            self.spans[0] = span;
        }
        Some(span)
    }

    // For a full slab the caller gets the requested aligned size, allocates
    // or reuses an additional slab, and resumes the copy exactly once.
    #[inline(always)]
    unsafe fn reserve(&mut self, req: Request) -> usize {
        unsafe {
            let s = self.current;
            if s.is_null() || req.len > (*s).len - (*s).used {
                self.pending = req;
                return req.len;
            }
            self.append(s, req);
            0
        }
    }

    #[inline(always)]
    unsafe fn append(&mut self, s: *mut Slab, req: Request) {
        unsafe {
            let off = (*s).used;
            (*s).used += req.len;
            let dst = (*s).cpu.add(off);
            let src = ptr::with_exposed_provenance::<u8>(req.addr as usize);
            // Small uniforms dominate the encoder. Let LLVM emit paired
            // vector transfers for the common single aligned allocation.
            if req.copied == 256 {
                ptr::copy_nonoverlapping(src, dst, 256);
            } else {
                ptr::copy_nonoverlapping(src, dst, req.copied);
            }
            if self.kind == TEXTURE {
                self.slots
                    .cast::<Image>()
                    .add(self.count as usize)
                    .write(Image {
                        address: req.addr,
                        len: req.copied,
                        off,
                        buffer: (*s).buffer,
                        record: req.index,
                    });
                self.count += 1;
            } else {
                if req.copied != req.len {
                    dst.add(req.copied).write_bytes(0, req.len - req.copied);
                }
                let slot = self.slots.add(req.index as usize);
                self.count += u32::from((*slot).generation != self.generation);
                if self.kind == STORAGE {
                    self.bytes += req.len;
                }
                slot.write(Slot {
                    address: req.addr,
                    gpu: (*s).gpu.wrapping_add(off as u64),
                    cpu: dst,
                    buffer: (*s).buffer,
                    len: req.len as u32,
                    copied: req.copied as u32,
                    generation: self.generation,
                    state: 0,
                });
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_attach(t: *mut Table, slab: *mut Slab) -> i32 {
    unsafe {
        let d = &mut (*t).data;
        if d.nslabs == d.capacity && !grow(&mut d.slabs, &mut d.capacity, 4) {
            return 0;
        }
        *d.slabs.add(d.nslabs as usize) = slab;
        d.nslabs += 1;
        d.current = slab;
        d.append(slab, d.pending);
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_uniform(t: *mut Table, addr: u64, size: usize) -> usize {
    unsafe { buffer::<UNIFORM>(t, addr, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_storage(t: *mut Table, addr: u64, size: usize) -> usize {
    unsafe { buffer::<STORAGE>(t, addr, size) }
}

#[inline(always)]
unsafe fn buffer<const KIND: u32>(t: *mut Table, addr: u64, size: usize) -> usize {
    let limit = if KIND == UNIFORM {
        UNIFORM_MAX
    } else {
        STORAGE_MAX
    };
    if t.is_null() || addr == 0 || size == 0 || size > limit {
        return 0;
    }
    let d = unsafe { &mut (*t).data };
    let len = (size + 255) & !255;
    if KIND == STORAGE && d.bytes + len > STORAGE_BUDGET {
        return 0;
    }
    let Some(end) = addr.checked_add(size as u64) else {
        return 0;
    };
    if d.count >= d.cap / 2 {
        return unsafe { grow_and_capture(d, addr, len, end) };
    }
    let Some(index) = (unsafe { d.buffer_slot(addr, len) }) else {
        return 0;
    };
    unsafe { capture_buffer(d, addr, len, end, index) }
}

#[cold]
unsafe fn grow_and_capture(d: &mut Data, addr: u64, len: usize, end: u64) -> usize {
    if !unsafe { d.grow_slots() } {
        return 0;
    }
    let Some(index) = (unsafe { d.buffer_slot(addr, len) }) else {
        return 0;
    };
    unsafe { capture_buffer(d, addr, len, end, index) }
}

// Keep the frequently repeated (already captured) binding on the short path.
// In particular it needs no temporary span, generation loads or CPU copy.
#[inline(never)]
unsafe fn capture_buffer(d: &mut Data, addr: u64, len: usize, end: u64, index: u32) -> usize {
    let access = unsafe { &*d.access };
    if d.kind == UNIFORM {
        let current = unsafe { (access.generations)() };
        if current.pool != d.pool_generation || current.sparse != d.sparse_generation {
            d.pool_generation = current.pool;
            d.sparse_generation = current.sparse;
            d.valid = 0;
            d.next = 0;
        }
    }
    let Some(span) = (unsafe { d.resolve(addr, end, access.lookup) }) else {
        return 0;
    };
    if span.sparse != 0 || (d.kind == STORAGE && span.flags & NO_ACCESS != 0) || span.hi < end {
        return 0;
    }
    let copied = len.min((span.hi - addr) as usize);
    unsafe {
        d.reserve(Request {
            addr,
            len,
            copied,
            index,
        })
    }
}

impl Dims {
    fn image_bytes(&self) -> Option<usize> {
        if self.width <= 0
            || self.height <= 0
            || self.depth < 0
            || self.bw <= 0
            || self.bh <= 0
            || self.bpb <= 0
            || self.row < 0
            || self.image < 0
        {
            return None;
        }
        let image = if self.image == 0 {
            let row = if self.row == 0 {
                (self.width as usize).div_ceil(self.bw as usize) * self.bpb as usize
            } else {
                self.row as usize
            };
            row.checked_mul((self.height as usize).div_ceil(self.bh as usize))?
        } else {
            self.image as usize
        };
        let bytes = image.checked_mul(self.depth.max(1) as usize)?;
        (bytes != 0 && bytes <= usize::MAX - 256).then_some(bytes)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_texture(t: *mut Table, addr: u64, index: u32, dims: &Dims) -> usize {
    let Some(copied) = dims.image_bytes() else {
        return 0;
    };
    let d = unsafe { &mut (*t).data };
    let Some(span) = (unsafe { d.resolve(addr, addr, (*d.access).lookup) }) else {
        return 0;
    };
    if span.flags & NO_ACCESS != 0
        || span.sparse != 0
        || copied > span.hi.saturating_sub(addr) as usize
    {
        return 0;
    }
    if d.count == d.cap {
        let mut images = d.slots.cast::<Image>();
        if !grow(&mut images, &mut d.cap, 64) {
            return 0;
        }
        d.slots = images.cast();
    }
    let len = (copied + 255) & !255;
    unsafe {
        d.reserve(Request {
            addr,
            len,
            copied,
            index,
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_snap_destroy(t: *mut Table) {
    unsafe {
        free((*t).data.slots.cast());
        free((*t).data.slabs.cast());
        free(t.cast());
    }
}

// Compute snapshots only capture bindings learned to be read-only. Shutdown
// frees the table with the same lock after replay workers drain.
#[repr(C)]
struct MaskCache {
    entries: *mut MaskEntry,
    capacity: u32,
    count: AtomicU32,
    lock: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MaskEntry {
    serial: u64,
    read: u32,
    write: u32,
}

const _: () = {
    assert!(size_of::<MaskCache>() == 24);
    assert!(core::mem::offset_of!(MaskCache, lock) == 16);
    assert!(size_of::<MaskEntry>() == 16);
};

unsafe extern "C" {
    static mut feo_snap_masks: MaskCache;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
}

// Only the atomic counter is queried without the cache lock. In particular
// never create a shared reference to the mutable FFI aggregate.
fn mask_count() -> &'static AtomicU32 {
    let count = unsafe { &raw const feo_snap_masks.count };
    unsafe { &*count }
}

struct MaskLock;

impl MaskLock {
    fn acquire() -> Self {
        unsafe { os_unfair_lock_lock(&raw mut feo_snap_masks.lock) };
        Self
    }

    fn lookup(&self, serial: u64) -> *mut MaskEntry {
        unsafe {
            let mask = feo_snap_masks.capacity - 1;
            let mut h = (serial.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as u32 & mask;
            loop {
                let p = feo_snap_masks.entries.add(h as usize);
                if (*p).serial == 0 || (*p).serial == serial {
                    return p;
                }
                h = (h + 1) & mask;
            }
        }
    }

    fn grow(&self) -> bool {
        unsafe {
            let cap = feo_snap_masks.capacity;
            let Some(n) = cap.checked_mul(2) else {
                return false;
            };
            let n = n.max(256);
            let entries = calloc(n as usize, size_of::<MaskEntry>()).cast::<MaskEntry>();
            if entries.is_null() {
                return false;
            }
            let old = feo_snap_masks.entries;
            feo_snap_masks.entries = entries;
            feo_snap_masks.capacity = n;
            for i in 0..cap {
                let e = *old.add(i as usize);
                if e.serial != 0 {
                    self.lookup(e.serial).write(e);
                }
            }
            free(old.cast());
            true
        }
    }
}

impl Drop for MaskLock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(&raw mut feo_snap_masks.lock) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_cs_sb_learn(serial: u64, read: u32, write: u32) {
    if serial == 0 {
        return;
    }
    let guard = MaskLock::acquire();
    unsafe {
        let count = mask_count();
        let n = count.load(Ordering::Relaxed);
        if n >= feo_snap_masks.capacity / 2 && !guard.grow() {
            return;
        }
        let e = guard.lookup(serial);
        let inserted = (*e).serial == 0;
        e.write(MaskEntry {
            serial,
            read: read & 0xffff,
            write: write & 0xffff,
        });
        if inserted {
            count.store(n + 1, Ordering::Release);
        }
    }
}

fn masks(serial: u64) -> (u32, u32) {
    unsafe {
        let count = mask_count();
        if serial != 0 && count.load(Ordering::Acquire) != 0 {
            let guard = MaskLock::acquire();
            if feo_snap_masks.capacity > 0 {
                let e = *guard.lookup(serial);
                if e.serial != 0 {
                    return (e.read, e.write);
                }
            }
        }
    }
    (0, 0xffff)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_cs_sb_masks(serial: u64, ro: *mut u32, wr: *mut u32) {
    let (read, write) = masks(serial);
    unsafe {
        if !ro.is_null() {
            ro.write(read);
        }
        if !wr.is_null() {
            wr.write(write);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtl_cs_ro_mask(serial: u64) -> u32 {
    masks(serial).0
}
