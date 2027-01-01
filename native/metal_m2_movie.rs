// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN initial texture contents, decoded frame staging and partial writes.
//! The driver retains its ARC objects. Rust owns staging decisions and queues.
//! A decoded frame or reservation never becomes visible before the CPU copy
//! finishes. Never call back to residency or destroy objects under a leaf lock.
use crate::{
    formats::{nvn_fmt_to_mtl, rb_packed_shift, rgb3_comp_bytes},
    layout::{TexDesc, TexLayout, g_nvn_fmt_lut},
};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
};
use std::sync::OnceLock;

type Id = *mut c_void;
type Arg = *const c_void;

#[repr(C, packed)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    swizzle: [MaybeUninit<u8>; 3],
    layout: TexLayout,
    mem: usize,
    pool: Arg,
    offset: i64,
    package: [MaybeUninit<u8>; 8],
    serial: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, layout) == 48);
    assert!(offset_of!(Texture, mem) == 88 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Region>() == 24);
};

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_retain(o: Id) -> Id;
    fn objc_release(o: Id);
    fn objc_storeStrong(slot: *mut Id, o: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(token: Id);
}
unsafe extern "C" {
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn malloc(size: usize) -> Id;
    fn free(p: Id);
    fn nvn_sparse_pool(pool: Arg) -> i32;
    fn tex_need_pfv(base: usize, view: usize) -> i32;
    fn feo_m2_buffer(capacity: usize) -> Id;
    fn feo_m2_failure(what: *const c_char) -> !;
}

// Match the Objective-C ABI of each message. Keep selectors cached on the
// submission hot path. new* methods return +1 and property getters return +0.
macro_rules! send {
    ($target:expr,$selector:literal $(,$ty:ty=>$arg:expr)*;$result:ty)=>{{
        static SELECTOR:OnceLock<usize>=OnceLock::new();
        let sel=*SELECTOR.get_or_init(||sel_registerName($selector.as_ptr()) as usize) as Id;
        let call:unsafe extern "C-unwind" fn(Id,Id $(,$ty)*)->$result=
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call($target,sel $(,$arg)*)
    }};
}

// Use Clang's public ivar offset symbols. The runtime relocates the offsets
// when a superclass grows. Do not assume NSObject size or mirror ARC layouts.
// Never create references to an entire object while the GPU may release a
// lease or the submit thread may update another field.
macro_rules! ivar {
    ($obj:expr, $class:ident.$name:ident, $ty:ty) => {{
        unsafe extern "C" {
            #[link_name=concat!("OBJC_IVAR_$_",stringify!($class),".",stringify!($name))]
            static OFFSET: u32;
        }
        ($obj).byte_add(OFFSET as usize).cast::<$ty>()
    }};
}
macro_rules! pkg {
    ($obj:expr,$field:ident,$ty:ty) => {
        (*ivar!($obj, NvPkg.$field, $ty))
    };
}

struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}
struct AutoPool(Id);
impl AutoPool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for AutoPool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}
struct Guard(Id);
impl Guard {
    unsafe fn lock(m: Id) -> Self {
        unsafe {
            pthread_mutex_lock(m);
        }
        Self(m)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}
fn now() -> u64 {
    // Darwin CLOCK_MONOTONIC
    unsafe { clock_gettime_nsec_np(6) }
}

fn pixel(format: i32) -> Option<u32> {
    let mut pf = 0;
    let ok = unsafe { nvn_fmt_to_mtl(format, &mut pf, [0u8; 4].as_mut_ptr()) };
    (ok != 0 && pf != 0).then_some(pf)
}
fn plain_bpp(format: i32) -> Option<usize> {
    let f = g_nvn_fmt_lut.get(format as usize)?;
    (f.bw == 1 && f.bh == 1 && f.bpb != 0).then_some(f.bpb as usize)
}

// The ownership index in metal_surfaces.rs stores six retained slots plus
// an independently retained latest slot. The latter can be an overflow
// allocation when all six ring buffers are still in GPU use.
#[repr(C)]
struct Movie {
    mem: usize,
    size: u64,
    owner: u64,
    generation: u64,
    uploaded: u64,
    uploaded_serial: u64,
    last_write: u64,
    width: u32,
    height: u32,
    format: u32,
    bpb: u32,
    retired: i32,
    overflow: i32,
    aliases: i32,
    serials: [u64; 8],
    slots: [Id; 6],
    count: i32,
    latest: Id,
}
#[repr(C)]
#[derive(Default)]
struct Notes {
    serials: [u64; 9],
    count: i32,
    epoch: i32,
}
const _: () = {
    assert!(size_of::<Movie>() == 216 && offset_of!(Movie, slots) == 152);
    assert!(offset_of!(Movie, latest) == 208 && size_of::<Notes>() == 80);
};

unsafe extern "C" {
    static mut g_movie_mu: c_void;
    static g_movie_live_n: AtomicU32;
    fn movie_lookup_locked(t: *const Texture) -> *mut Movie;
    fn movie_match_locked(m: *const Movie, t: *const Texture) -> i32;
    fn movie_notes_take_locked(m: *const Movie) -> Notes;
    fn movie_notes_emit(n: *const Notes);
    fn feo_movie_trim(now: u64, idle: u64, all: i32, drops: *mut Id) -> i32;
    fn feo_movie_prepare(t: *const Texture, bpb: u32, old: *mut *mut Movie) -> *mut Movie;
    fn feo_movie_copy(
        dst: Id,
        src: Arg,
        pitch: usize,
        cap: usize,
        row: usize,
        bytes: usize,
        height: usize,
        clear: i32,
    );
    fn feo_movie_read(
        dst: Id,
        src: Arg,
        pitch: usize,
        cap: usize,
        row: usize,
        bpb: usize,
        r: *const Region,
    ) -> i32;
}

fn movie_lock() -> Guard {
    unsafe { Guard::lock(&raw mut g_movie_mu) }
}

#[unsafe(no_mangle)]
extern "C" fn feo_movie_compat(a: u32, b: u32) -> i32 {
    if a == b {
        return 1;
    }
    if rgb3_comp_bytes(a as i32) != 0 || rgb3_comp_bytes(b as i32) != 0 {
        return 0;
    }
    let (Some(pa), Some(pb)) = (pixel(a as i32), pixel(b as i32)) else {
        return 0;
    };
    i32::from(pa == pb || unsafe { tex_need_pfv(pa as usize, pb as usize) } == 0)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_movie_idle(s: Id) -> i32 {
    unsafe {
        i32::from(
            *ivar!(s, NvMovieSlot.writing, u8) == 0
                && (*ivar!(s, NvMovieSlot.in_flight, AtomicI32)).load(Acquire) == 0,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn movie_free_detached(m: *mut Movie) {
    if m.is_null() {
        return;
    }
    unsafe {
        {
            let _pool = AutoPool::new();
            objc_release((*m).latest);
            for i in 0..(*m).count as usize {
                objc_release((*m).slots[i]);
            }
        }
        free(m.cast());
    }
}
fn trim_due(last: &AtomicU64, time: u64, all: i32) -> bool {
    if all == 0 && time.wrapping_sub(last.load(Relaxed)) < 250_000_000 {
        return false;
    }
    last.store(time, Relaxed);
    true
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_movie_trim(all: i32, idle: u64) {
    unsafe {
        if g_movie_live_n.load(Relaxed) == 0 {
            return;
        }
        let time = now();
        if !trim_due(&MOVIE_LAST, time, all) {
            return;
        }
        let mut drops = [null_mut(); 64];
        let n = {
            let _lock = movie_lock();
            feo_movie_trim(time, idle, all, drops.as_mut_ptr())
        };
        if n > 0 {
            let _pool = AutoPool::new();
            for &slot in &drops[..n as usize] {
                objc_release(slot)
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct Frame {
    bpp: usize,
    pitch: usize,
    capacity: usize,
    bytes: usize,
    row: usize,
    height: u32,
}
fn frame(d: TexDesc, width: i32, height: i32, row: usize) -> Option<Frame> {
    if d.target != 1
        || d.samples > 1
        || width <= 0
        || height <= 0
        || width as u32 > d.width
        || height as u32 > d.height
        || d.width.max(d.height) > 16384
        || rb_packed_shift(d.format) != 0
        || rgb3_comp_bytes(d.format) != 0
    {
        return None;
    }
    let bpp = plain_bpp(d.format)?;
    pixel(d.format)?;
    let pitch = d.width as usize * bpp;
    let bytes = width as usize * bpp;
    Some(Frame {
        bpp,
        pitch,
        capacity: pitch * d.height as usize,
        bytes,
        row: if row == 0 { bytes } else { row },
        height: height as u32,
    })
}

unsafe fn reserve_frame(t: &Texture, f: &Frame) -> Option<(Owned, bool)> {
    let mut old = null_mut();
    let mut slot = null_mut();
    unsafe {
        {
            let _lock = movie_lock();
            let mv = feo_movie_prepare(t, f.bpp as u32, &mut old);
            if mv.is_null() {
                feo_m2_failure(c"mtl_tex_movie_write".as_ptr())
            }
            for i in 0..(*mv).count as usize {
                let s = (*mv).slots[i];
                if s != (*mv).latest
                    && feo_movie_idle(s) != 0
                    && *ivar!(s, NvMovieSlot.cap, usize) == f.capacity
                {
                    *ivar!(s, NvMovieSlot.writing, u8) = 1;
                    slot = objc_retain(s);
                    break;
                }
            }
        }
        movie_free_detached(old);
        if !slot.is_null() {
            return Some((Owned(slot), true));
        }
        let buffer = feo_m2_buffer(f.capacity);
        if buffer.is_null() {
            return None;
        }
        let s = send!(objc_getClass(c"NvMovieSlot".as_ptr()),c"new";Id);
        // Transfer the buffer's +1 to the freshly allocated slot's strong ivar.
        *ivar!(s, NvMovieSlot.buf, Id) = buffer;
        *ivar!(s, NvMovieSlot.cap, usize) = f.capacity;
        *ivar!(s, NvMovieSlot.row, usize) = f.pitch;
        *ivar!(s, NvMovieSlot.tw, u32) = t.d.width;
        *ivar!(s, NvMovieSlot.th, u32) = t.d.height;
        *ivar!(s, NvMovieSlot.bpb, u32) = f.bpp as u32;
        *ivar!(s, NvMovieSlot.writing, u8) = 1;
        Some((Owned(s), false))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_movie_write(
    t: *const Texture,
    src: Arg,
    w: i32,
    h: i32,
    row: usize,
) -> i32 {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    if src.is_null() || t.mem == 0 || t.serial == 0 {
        return 0;
    }
    let Some(f) = frame(t.d, w, h, row) else {
        return 0;
    };
    let _pool = AutoPool::new();
    let Some((picked, ring)) = (unsafe { reserve_frame(t, &f) }) else {
        return 0;
    };
    let s = picked.0;
    unsafe {
        let contents = send!(*ivar!(s,NvMovieSlot.buf,Id),c"contents";Id);
        let shrink =
            *ivar!(s, NvMovieSlot.w, u32) > w as u32 || *ivar!(s, NvMovieSlot.h, u32) > h as u32;
        feo_movie_copy(
            contents,
            src,
            f.pitch,
            f.capacity,
            f.row,
            f.bytes,
            f.height as usize,
            i32::from(shrink),
        );
        *ivar!(s, NvMovieSlot.w, u32) = w as u32;
        *ivar!(s, NvMovieSlot.h, u32) = h as u32;
        let time = now();
        let (old, notes) = {
            let _lock = movie_lock();
            let m = movie_lookup_locked(t);
            *ivar!(s, NvMovieSlot.writing, u8) = 0;
            // Reinitialization may have replaced the movie during the copy.
            if m.is_null()
                || (*m).owner != t.serial
                || (*m).width != t.d.width
                || (*m).height != t.d.height
                || (*m).format != t.d.format as u32
                || (*m).size != t.layout.size
            {
                return 1;
            }
            if !ring && ((*m).count as usize) < 6 {
                (*m).slots[(*m).count as usize] = objc_retain(s);
                (*m).count += 1;
            }
            let old = (*m).latest;
            (*m).latest = objc_retain(s);
            (*m).generation = GEN.fetch_add(1, Relaxed).wrapping_add(1);
            (*m).last_write = time;
            (old, movie_notes_take_locked(m))
        };
        objc_release(old);
        movie_notes_emit(&notes);
    }
    1
}

unsafe fn pin_slot(s: Id) -> Owned {
    unsafe {
        (*ivar!(s, NvMovieSlot.in_flight, AtomicI32)).fetch_add(1, AcqRel);
        Owned(objc_retain(s))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_read_texels(
    t: *const Texture,
    level: u32,
    layer: u32,
    r: *const Region,
    dst: Id,
    row: usize,
) -> i32 {
    unsafe {
        if g_movie_live_n.load(Relaxed) == 0 || t.is_null() || (*t).mem == 0 {
            return 0;
        }
        let slot = {
            let _lock = movie_lock();
            let m = movie_lookup_locked(t);
            if movie_match_locked(m, t) == 0 {
                return 0;
            }
            let r = r.read_unaligned();
            if level != 0
                || layer != 0
                || r.z != 0
                || !matches!(r.depth, 0 | 1)
                || (*m).latest.is_null()
            {
                return -1;
            }
            pin_slot((*m).latest)
        };
        // A CPU read can return its pin synchronously. It needs no ARC
        // lease object on the upload list.
        let s = slot.0;
        let src = send!(*ivar!(s,NvMovieSlot.buf,Id),c"contents";Id);
        let result = feo_movie_read(
            dst,
            src,
            *ivar!(s, NvMovieSlot.row, usize),
            *ivar!(s, NvMovieSlot.cap, usize),
            row,
            *ivar!(s, NvMovieSlot.bpb, u32) as usize,
            r,
        );
        (*ivar!(s, NvMovieSlot.in_flight, AtomicI32)).fetch_sub(1, Release);
        result
    }
}

// A partial write first updates the swizzled backing store through its RW
// alias. Only then can the linear patch be published for a Metal blit.
#[repr(C)]
#[derive(Default)]
struct Plan {
    bytes: usize,
    rows: usize,
    depth: usize,
    align: usize,
    pitch: usize,
    image: usize,
    total: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Patch {
    slab: Id,
    pkg: Id,
    offset: usize,
    row: usize,
    image: usize,
    generation: u64,
    own: u64,
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    d: u32,
    level: u16,
    slice: u16,
    flight: u8,
}
#[repr(C)]
struct Bounds {
    tex: Arg,
    coords: [u16; 8],
}
#[repr(C)]
#[derive(Default)]
struct Queue {
    slabs: [Id; 8],
    count: usize,
    current: Id,
    list: *mut Patch,
    len: usize,
    cap: usize,
}
const _: () = {
    assert!(size_of::<Plan>() == 56 && size_of::<Bounds>() == 24);
    assert!(offset_of!(Patch, flight) == 84 && size_of::<Patch>() == 88);
    assert!(size_of::<Queue>() == 104 && offset_of!(Queue, len) == 88);
};
const SLAB_BYTES: usize = 4 << 20;
const ALIAS_BUDGET: usize = 256 << 20;

unsafe extern "C" {
    static mut feo_m2_wt_mu: c_void;
    static mut feo_m2_writes: Queue;
    fn feo_m2_pending(value: i32);
    fn feo_m2_submit() -> i32;
    fn feo_m2_shared(t: *const Texture) -> Id;
    fn feo_m2_alias(pk: Id, time: u64) -> Id;
    fn feo_m2_emit_patches(list: *mut Patch, count: usize);
    fn gws_owned(start: usize, end: usize) -> i32;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_since_span(span: Arg, address: usize, n: usize, stamp: u64) -> i32;
    fn feo_wt_plan(
        t: *const Texture,
        level: u32,
        r: *const Region,
        bw: i32,
        bh: i32,
        bpb: i32,
        out: *mut Plan,
    ) -> i32;
    fn feo_wt_copy(plan: *const Plan, dst: Id, src: Arg, row: usize, image: usize);
    fn wt_bl_check_or_write(
        dst: Id,
        cap: usize,
        t: *const Texture,
        level: u32,
        layer: u32,
        r: *const Region,
        src: Arg,
        row: usize,
        image: usize,
        bw: i32,
        bh: i32,
        bpb: i32,
    ) -> i32;
    fn feo_wt_append(
        list: *mut *mut Patch,
        n: *mut usize,
        cap: *mut usize,
        p: *const Patch,
        volume: i32,
        layer: u32,
    ) -> usize;
    fn feo_wt_take(list: *mut Patch, n: *mut usize, target: Arg, taken: *mut *mut Patch) -> usize;
    fn feo_wt_wave(wave: *mut Bounds, n: *mut i32, p: *const Patch, tex: Id) -> i32;
}

// Only call with the writer guard held. Tie the unique queue borrow
// to the lock scope so no queue reference survives a resize or unlock.
unsafe fn write_queue(_lock: &mut Guard) -> &mut Queue {
    let queue = &raw mut feo_m2_writes;
    unsafe { &mut *queue }
}

fn write_lock() -> Guard {
    unsafe { Guard::lock(&raw mut feo_m2_wt_mu) }
}
#[unsafe(export_name = "g_movie_gen")]
static GEN: AtomicU64 = AtomicU64::new(0);
#[unsafe(export_name = "g_movie_trim_last")]
static MOVIE_LAST: AtomicU64 = AtomicU64::new(0);
#[unsafe(export_name = "g_wt_trim_last")]
static WT_LAST: AtomicU64 = AtomicU64::new(0);
#[unsafe(export_name = "g_wt_blits_total")]
static BLITS: AtomicU64 = AtomicU64::new(0);
#[unsafe(export_name = "g_wt_bytes_total")]
static BYTES: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_wt_stats(blits: *mut u64, bytes: *mut u64) {
    unsafe {
        if !blits.is_null() {
            blits.write(BLITS.load(Relaxed))
        }
        if !bytes.is_null() {
            bytes.write(BYTES.load(Relaxed))
        }
    }
}

fn reserve_offset(used: usize, cap: usize, align: usize, need: usize) -> Option<usize> {
    let off = used.checked_next_multiple_of(align)?;
    (off <= cap && need <= cap - off).then_some(off)
}

// The current slab grows monotonically even while earlier slices are in
// flight. A different slab is reusable from offset zero only after the last
// GPU lease and every pending reservation have retired.
unsafe fn reserve_slab(plan: &Plan, time: u64) -> Option<(Owned, usize)> {
    let need = plan.total.next_multiple_of(plan.align);
    unsafe {
        {
            let mut lock = write_lock();
            let q = write_queue(&mut lock);
            let cur = q.current;
            let at = if cur.is_null() {
                None
            } else {
                reserve_offset(
                    *ivar!(cur, NvWtSlab.used, usize),
                    *ivar!(cur, NvWtSlab.cap, usize),
                    plan.align,
                    need,
                )
            };
            let found = if let Some(off) = at {
                Some((cur, off))
            } else {
                q.slabs[..q.count]
                    .iter()
                    .copied()
                    .find(|&s| {
                        *ivar!(s, NvWtSlab.cap, usize) >= need
                            && (*ivar!(s, NvWtSlab.in_flight, AtomicI32)).load(Acquire) == 0
                    })
                    .map(|s| (s, 0))
            };
            if let Some((s, off)) = found {
                q.current = s;
                *ivar!(s, NvWtSlab.used, usize) = off + need;
                *ivar!(s, NvWtSlab.last_ns, u64) = time;
                (*ivar!(s, NvWtSlab.in_flight, AtomicI32)).fetch_add(1, AcqRel);
                return Some((Owned(objc_retain(s)), off));
            }
        }
        let capacity = SLAB_BYTES.max(need);
        let buffer = feo_m2_buffer(capacity);
        if buffer.is_null() {
            return None;
        }
        let s = send!(objc_getClass(c"NvWtSlab".as_ptr()),c"new";Id);
        *ivar!(s, NvWtSlab.buf, Id) = buffer;
        *ivar!(s, NvWtSlab.cap, usize) = capacity;
        *ivar!(s, NvWtSlab.used, usize) = need;
        *ivar!(s, NvWtSlab.last_ns, u64) = time;
        (*ivar!(s, NvWtSlab.in_flight, AtomicI32)).store(1, Release);
        if capacity == SLAB_BYTES {
            let mut lock = write_lock();
            let q = write_queue(&mut lock);
            if q.count < q.slabs.len() {
                q.slabs[q.count] = objc_retain(s);
                q.count += 1;
                q.current = s;
            }
        }
        Some((Owned(s), 0))
    }
}

unsafe fn writable(pk: Id, t: &Texture) -> bool {
    unsafe {
        if pk.is_null()
            || pkg!(pk, wt_ok, AtomicI32).load(Acquire) == 0
            || pkg!(pk, mem, usize) != t.mem
            || pkg!(pk, size, u64) != t.layout.size
            || gws_owned(t.mem, t.mem.wrapping_add(t.layout.size as usize)) != 0
        {
            return false;
        }
        if pkg!(pk, wt_gen, AtomicU64).load(Acquire) == 0 {
            let stamp = pkg!(pk, wt_stamp, AtomicU64).load(Acquire);
            let span = pkg!(pk, span, Arg);
            if span.is_null()
                || (nvn_dirty_now() != stamp
                    && nvn_dirty_since_span(span, t.mem, t.layout.size as usize, stamp) != 0)
            {
                return false;
            }
        }
        true
    }
}

unsafe fn publish(t: &Texture, mut p: Patch, layer: u32) -> usize {
    let mut lock = write_lock();
    let pk = p.pkg;
    unsafe {
        // Pool finalization can race the CPU copy.
        if pkg!(pk, wt_ok, AtomicI32).load(Acquire) == 0 {
            (*ivar!(p.slab, NvWtSlab.in_flight, AtomicI32)).fetch_sub(1, Release);
            return 0;
        }
        if pkg!(pk, wt_t, *mut Texture).is_null() {
            let copy = malloc(size_of::<Texture>()).cast::<Texture>();
            if !copy.is_null() {
                ptr::copy_nonoverlapping(t, copy, 1);
                let fmt = pkg!(pk, fmt, i32);
                if fmt != 0 {
                    (*copy).d.format = fmt
                }
                pkg!(pk, wt_t, *mut Texture) = copy;
            }
        }
        p.generation = pkg!(pk, wt_gen, AtomicU64)
            .fetch_add(1, AcqRel)
            .wrapping_add(1);
        if feo_m2_submit() != 0 {
            p.own = pkg!(pk, wt_own_gen, AtomicU64)
                .fetch_add(1, AcqRel)
                .wrapping_add(1);
        }
        let q = write_queue(&mut lock);
        let n = feo_wt_append(
            &mut q.list,
            &mut q.len,
            &mut q.cap,
            &p,
            i32::from(t.d.target == 2),
            layer,
        );
        if n == 0 {
            feo_m2_failure(c"WriteTexels patch queue".as_ptr())
        }
        feo_m2_pending(1);
        n
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_write(
    t: *const Texture,
    level: u32,
    layer: u32,
    r: *const Region,
    src: Arg,
    row: usize,
    image: usize,
    bw: i32,
    bh: i32,
    bpb: i32,
) -> i32 {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return 0;
    };
    let mut plan = Plan::default();
    unsafe {
        if src.is_null()
            || t.mem == 0
            || t.serial == 0
            || bpb == 0
            || (!t.pool.is_null() && nvn_sparse_pool(t.pool) != 0)
            || feo_wt_plan(t, level, r, bw, bh, bpb, &mut plan) == 0
        {
            return 0;
        }
        let _pool = AutoPool::new();
        let owner = Owned(feo_m2_shared(t));
        let pk = owner.0;
        let swizzle = |dst| {
            wt_bl_check_or_write(
                dst,
                t.layout.size as usize,
                t,
                level,
                layer,
                r,
                src,
                row,
                image,
                bw,
                bh,
                bpb,
            )
        };
        if !writable(pk, t) || swizzle(null_mut()) != 0 {
            return 0;
        }
        let time = now();
        let alias = Owned(feo_m2_alias(pk, time));
        if alias.0.is_null() {
            return 0;
        }
        let Some((slab, offset)) = reserve_slab(&plan, time) else {
            return 0;
        };
        let contents = send!(*ivar!(slab.0,NvWtSlab.buf,Id),c"contents";Id);
        feo_wt_copy(&plan, contents.byte_add(offset), src, row, image);
        swizzle(*ivar!(alias.0, NvWtAlias.mem, Id));
        let r = r.read_unaligned();
        let patch = Patch {
            slab: slab.0,
            pkg: pk,
            offset,
            row: plan.pitch,
            image: plan.image,
            generation: 0,
            own: 0,
            x: r.x as u32,
            y: r.y as u32,
            z: r.z as u32,
            w: r.width as u32,
            h: r.height as u32,
            d: plan.depth as u32,
            level: level as u16,
            slice: 0,
            flight: 0,
        };
        let n = publish(t, patch, layer);
        if n == 0 {
            return 0;
        }
        BLITS.fetch_add(n as u64, Relaxed);
        BYTES.fetch_add(plan.total as u64, Relaxed);
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_release(p: &Patch) {
    unsafe {
        if p.flight != 0 && !p.slab.is_null() {
            (*ivar!(p.slab, NvWtSlab.in_flight, AtomicI32)).fetch_sub(1, Release);
        }
        objc_release(p.slab);
        objc_release(p.pkg);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_flush(target: Id) {
    unsafe {
        let (list, n, gen_now, own_now) = {
            let mut lock = write_lock();
            let q = write_queue(&mut lock);
            let (list, n, g, o) = if target.is_null() {
                let taken = (q.list, q.len, 0, 0);
                q.list = null_mut();
                q.len = 0;
                q.cap = 0;
                taken
            } else {
                let mut list = null_mut();
                let n = feo_wt_take(q.list, &mut q.len, target, &mut list);
                if n == usize::MAX {
                    feo_m2_failure(c"wt_flush_one_pkg".as_ptr())
                }
                (
                    list,
                    n,
                    pkg!(target, wt_gen, AtomicU64).load(Acquire),
                    pkg!(target, wt_own_gen, AtomicU64).load(Acquire),
                )
            };
            if n != 0 || target.is_null() {
                q.current = null_mut()
            }
            if q.len == 0 {
                feo_m2_pending(0)
            }
            (list, n, g, o)
        };
        if n == 0 && !target.is_null() {
            pkg!(target, wt_flushed, u64) = gen_now;
            pkg!(target, wt_own_flushed, u64) = own_now;
        } else {
            feo_m2_emit_patches(list, n)
        }
    }
}

// Weak package tracking must not retain all streamed textures indefinitely.
// The table itself lives for the lifetime of the driver. Only the writer
// mutex protects access, and the returned aliases keep their own references.
#[unsafe(export_name = "g_wt_alias_pkgs")]
static mut ALIASES: Id = null_mut();
#[unsafe(export_name = "g_wt_alias_va")]
static ALIAS_BYTES: AtomicUsize = AtomicUsize::new(0);
enum Evict {
    Pool(Arg),
    Trim { time: u64, idle: u64, all: bool },
    Others(Id),
}

unsafe fn detach_aliases(mode: Evict) -> Vec<Owned> {
    let mut dropped = Vec::new();
    unsafe {
        let table = ALIASES;
        if table.is_null() || send!(table,c"count";usize) == 0 {
            return dropped;
        }
        // Snapshot weak keys before removing entries from the hash table.
        let objects = send!(table,c"allObjects";Id);
        for i in 0..send!(objects,c"count";usize) {
            let pk = send!(objects,c"objectAtIndex:",usize=>i;Id);
            let alias = pkg!(pk, wt_alias, Id);
            match mode {
                Evict::Pool(pool) => {
                    if pkg!(pk, pool, Arg) != pool {
                        continue;
                    }
                    pkg!(pk, wt_ok, AtomicI32).store(0, Release);
                }
                Evict::Trim { time, idle, all } => {
                    if !alias.is_null()
                        && !all
                        && time.wrapping_sub(*ivar!(alias, NvWtAlias.last_ns, u64)) < idle
                    {
                        continue;
                    }
                }
                Evict::Others(skip) => {
                    if pk == skip {
                        continue;
                    }
                }
            }
            if !alias.is_null() {
                // Transfer the strong ivar reference directly to the drop
                // list to avoid an unmap while the lock is held.
                pkg!(pk, wt_alias, Id) = null_mut();
                dropped.push(Owned(alias));
            }
            send!(table,c"removeObject:",Id=>pk;());
        }
    }
    dropped
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_drop_pool(pool: Arg) {
    if pool.is_null() {
        return;
    }
    let _pool = AutoPool::new();
    let mut removed = Vec::new();
    unsafe {
        let aliases = {
            let mut lock = write_lock();
            let q = write_queue(&mut lock);
            let mut kept = 0;
            for i in 0..q.len {
                let p = q.list.add(i).read();
                if !p.pkg.is_null() && pkg!(p.pkg, pool, Arg) == pool {
                    pkg!(p.pkg, wt_ok, AtomicI32).store(0, Release);
                    removed.push(p);
                } else {
                    q.list.add(kept).write(p);
                    kept += 1;
                }
            }
            q.len = kept;
            if kept == 0 {
                feo_m2_pending(0)
            }
            detach_aliases(Evict::Pool(pool))
        };
        for p in &removed {
            feo_m2_release(p)
        }
        drop(aliases);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_wt_trim(all: i32, idle: u64) {
    let time = now();
    if !trim_due(&WT_LAST, time, all) {
        return;
    }
    let _pool = AutoPool::new();
    let mut drops = [null_mut(); 8];
    let mut count = 0;
    unsafe {
        let aliases = {
            let mut lock = write_lock();
            let q = write_queue(&mut lock);
            let mut kept = 0;
            for i in 0..q.count {
                let s = q.slabs[i];
                let active = (*ivar!(s, NvWtSlab.in_flight, AtomicI32)).load(Acquire) != 0;
                let recent =
                    s == q.current || time.wrapping_sub(*ivar!(s, NvWtSlab.last_ns, u64)) < idle;
                if active || (all == 0 && recent) {
                    q.slabs[kept] = s;
                    kept += 1;
                } else {
                    if s == q.current {
                        q.current = null_mut()
                    }
                    drops[count] = s;
                    count += 1;
                }
            }
            q.count = kept;
            detach_aliases(Evict::Trim {
                time,
                idle,
                all: all != 0,
            })
        };
        for &s in &drops[..count] {
            objc_release(s)
        }
        drop(aliases);
    }
}

unsafe extern "C" {
    static mach_task_self_: u32;
    fn getpagesize() -> i32;
    fn vm_remap(
        dest: u32,
        to: *mut usize,
        size: usize,
        mask: usize,
        flags: i32,
        source: u32,
        from: usize,
        copy: i32,
        cur: *mut i32,
        max: *mut i32,
        inherit: u32,
    ) -> i32;
    fn mprotect(address: Id, len: usize, protection: i32) -> i32;
    fn munmap(address: Id, len: usize) -> i32;
}

fn alias_range(mem: usize, size: usize, page: usize) -> Option<(usize, usize)> {
    let lo = mem & !(page - 1);
    let hi = mem.checked_add(size)?.checked_next_multiple_of(page)?;
    let len = hi.checked_sub(lo)?;
    (len > 0 && len <= ALIAS_BUDGET).then_some((lo, len))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_unmap(base: Id, len: usize) {
    if !base.is_null() {
        unsafe {
            munmap(base, len);
        }
        ALIAS_BYTES.fetch_sub(len, Relaxed);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_map(pk: Id, time: u64) -> Id {
    unsafe {
        {
            let _lock = write_lock();
            let old = pkg!(pk, wt_alias, Id);
            if !old.is_null() {
                *ivar!(old, NvWtAlias.last_ns, u64) = time;
                return objc_retain(old);
            }
        }
        let mem = pkg!(pk, mem, usize);
        let Some((lo, len)) =
            alias_range(mem, pkg!(pk, size, u64) as usize, getpagesize() as usize)
        else {
            return null_mut();
        };
        if ALIAS_BYTES.load(Relaxed) > ALIAS_BUDGET - len {
            let evicted = {
                let _lock = write_lock();
                detach_aliases(Evict::Others(pk))
            };
            drop(evicted);
            if ALIAS_BYTES.load(Relaxed) > ALIAS_BUDGET - len {
                return null_mut();
            }
        }
        // Mirror this texture's backing pages with independent write
        // protection. The original CPU mapping stays read-only for dirty
        // tracking. No copy-on-write and no inheritance into child tasks.
        let mut to = 0;
        let task = mach_task_self_;
        if vm_remap(task, &mut to, len, 0, 1, task, lo, 0, &mut 0, &mut 0, 2) != 0 {
            return null_mut();
        }
        if mprotect(to as Id, len, 3) != 0 {
            munmap(to as Id, len);
            return null_mut();
        }
        let fresh = Owned(send!(objc_getClass(c"NvWtAlias".as_ptr()),c"new";Id));
        *ivar!(fresh.0, NvWtAlias.base, Id) = to as Id;
        *ivar!(fresh.0, NvWtAlias.mem, Id) = (to + (mem - lo)) as Id;
        *ivar!(fresh.0, NvWtAlias.len, usize) = len;
        *ivar!(fresh.0, NvWtAlias.last_ns, u64) = time;
        ALIAS_BYTES.fetch_add(len, Relaxed);
        let _lock = write_lock();
        if pkg!(pk, wt_ok, AtomicI32).load(Acquire) == 0 {
            return null_mut();
        }
        let existing = pkg!(pk, wt_alias, Id);
        if !existing.is_null() {
            *ivar!(existing, NvWtAlias.last_ns, u64) = time;
            return objc_retain(existing);
        }
        objc_storeStrong(ivar!(pk, NvPkg.wt_alias, Id), fresh.0);
        if ALIASES.is_null() {
            ALIASES = objc_retain(
                send!(objc_getClass(c"NSHashTable".as_ptr()),c"weakObjectsHashTable";Id),
            );
        }
        send!(ALIASES,c"addObject:",Id=>pk;());
        objc_retain(fresh.0)
    }
}

// Package replacement and reuse are shared by movie uploads and dirty
// WriteTexels refreshes. Only the replay thread touches these fields.
unsafe extern "C" {
    fn own_object_free(object: Id) -> i32;
    fn own_resolve_ref(serial: u64) -> Id;
    fn own_note(serial: u64);
    fn own_epoch();
    fn tex_put(serial: u64, o: Id);
    fn nvn_dirty_span(addr: usize, len: usize) -> Arg;
    fn feo_m2_done() -> u64;
    fn feo_m2_lost(tex: Id) -> i32;
    fn feo_m2_lost_gen() -> u64;
    fn feo_m2_replace(pkg: Id, tex: Id);
    fn feo_m2_retire(pkg: Id, old: Id, tex: Id);
    fn feo_m2_count_upload(reused: i32);
    fn feo_m2_clean(pkg: Id, t: *const Texture) -> i32;
    fn feo_m2_reupload(pk: Id, reuse: Id, stamp: *mut u64) -> Id;
    fn feo_m2_follow(pkg: Id, snapshot: i32);
    fn feo_m2_blit(p: *const Patch, tex: Id, lease: i32, barrier: i32);
    fn feo_m2_finish_upload();
}

unsafe fn spare(pk: Id, usage: usize) -> Owned {
    unsafe {
        let s = pkg!(pk, spare, Id);
        if !s.is_null()
            && pkg!(pk, spare_fence, u64) <= feo_m2_done()
            && send!(s,c"usage";usize) == usage
            && own_object_free(s) != 0
        {
            Owned(objc_retain(s))
        } else {
            Owned(null_mut())
        }
    }
}

unsafe fn refresh(pk: Id) -> bool {
    unsafe {
        let tex = pkg!(pk, tex, Id);
        let dropped = feo_m2_lost(tex) != 0;
        let stamp = nvn_dirty_now();
        let span = pkg!(pk, span, Arg);
        let mem = pkg!(pk, mem, usize);
        let len = pkg!(pk, size, u64) as usize;
        let t = pkg!(pk, wt_t, *mut Texture);
        let mut changed = span.is_null()
            || (stamp != pkg!(pk, seen, u64)
                && nvn_dirty_since_span(span, mem, len, pkg!(pk, stamp, u64)) != 0);
        if changed && !dropped && !t.is_null() && feo_m2_clean(pk, t) != 0 {
            changed = false
        }
        if (dropped || changed) && !t.is_null() {
            let reuse = spare(pk, send!(tex,c"usage";usize));
            let lost = feo_m2_lost_gen();
            let mut uploaded = 0;
            let nt = Owned(feo_m2_reupload(pk, reuse.0, &mut uploaded));
            if nt.0.is_null() {
                return false;
            }
            let old = Owned(objc_retain(tex));
            feo_m2_replace(pk, nt.0);
            pkg!(pk, movie_gen, u64) = 0;
            pkg!(pk, lost_gen, u64) = lost;
            feo_m2_retire(pk, old.0, nt.0);
            if dropped && !changed {
                own_epoch()
            } else {
                own_note((*t).serial)
            }
            pkg!(pk, stamp, u64) = uploaded;
            pkg!(pk, wt_stamp, AtomicU64).store(uploaded, Release);
            pkg!(pk, span, Arg) = nvn_dirty_span(mem, len);
            pkg!(pk, seen, u64) = uploaded;
            feo_m2_count_upload(1);
            feo_m2_follow(pk, 1);
            true
        } else {
            if !changed {
                pkg!(pk, seen, u64) = stamp
            }
            false
        }
    }
}

#[derive(Default)]
struct Batch {
    keys: [Id; 32],
    len: usize,
}
impl Batch {
    // A full list still takes a lease for an untracked slab. Its reference
    // must never be lost simply because the fast deduplication table filled.
    fn first(&mut self, key: Id) -> bool {
        if self.keys[..self.len].contains(&key) {
            return false;
        }
        if self.len < self.keys.len() {
            self.keys[self.len] = key;
            self.len += 1;
        }
        true
    }
}

fn slices(kind: usize, array: usize) -> usize {
    if matches!(kind, 5 | 6) {
        array * 6
    } else {
        array
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_flush_list(list: *mut Patch, count: usize, used: u32) {
    if count == 0 {
        unsafe { free(list.cast()) };
        return;
    }
    let mut wave = MaybeUninit::<[Bounds; 256]>::uninit();
    let mut wave_len = 0;
    let mut leased = Batch::default();
    let mut flushed = Batch::default();
    // The usual case needs no allocation. Keep the first 64 package
    // results inline, then spill only the additional entries.
    let mut local = [(null_mut(), false); 64];
    let mut checked = 0;
    let mut extra = Vec::new();
    let mut did_upload = false;
    unsafe {
        let patches = core::slice::from_raw_parts(list, count);
        for p in patches {
            let pk = p.pkg;
            if pk.is_null()
                || p.slab.is_null()
                || pkg!(pk, wt_ok, AtomicI32).load(Acquire) == 0
                || pkg!(pk, tex, Id).is_null()
            {
                continue;
            }
            // A refresh from guest storage already contains all earlier
            // linear patches in program order, including direct CPU stores.
            let reloaded =
                if let Some(&(_, v)) = local[..checked].iter().chain(&extra).find(|x| x.0 == pk) {
                    v
                } else {
                    let result = refresh(pk);
                    if checked < local.len() {
                        local[checked] = (pk, result);
                        checked += 1
                    } else {
                        extra.push((pk, result))
                    }
                    result
                };
            if !reloaded {
                let tex = pkg!(pk, tex, Id);
                if tex.is_null()
                    || p.level as usize >= send!(tex,c"mipmapLevelCount";usize)
                    || p.slice as usize
                        >= slices(
                            send!(tex,c"textureType";usize),
                            send!(tex,c"arrayLength";usize),
                        )
                {
                    continue;
                }
                let lease = leased.first(p.slab);
                let barrier = feo_wt_wave(wave.as_mut_ptr().cast(), &mut wave_len, p, tex);
                feo_m2_blit(p, tex, i32::from(lease), barrier);
                flushed.first(pk);
            }
            did_upload = true;
            pkg!(pk, wt_flushed, u64) = p.generation;
            pkg!(pk, wt_own_flushed, u64) = p.own.max(pkg!(pk, wt_own_flushed, u64));
            pkg!(pk, used_tu, u32) = used;
        }
        for &pk in &flushed.keys[..flushed.len] {
            if !pkg!(pk, wt_t, *mut Texture).is_null() && !pkg!(pk, tex, Id).is_null() {
                feo_m2_follow(pk, 0)
            }
        }
        if did_upload {
            feo_m2_finish_upload()
        }
        for p in patches {
            feo_m2_release(p)
        }
        free(list.cast());
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    start: usize,
    count: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Swizzle([u8; 4]);
#[derive(Default)]
struct Snapshot {
    generation: u64,
    owner: u64,
    uploaded: u64,
}
#[repr(C)]
struct Submission {
    serial: u64,
    used: u32,
    walking: i32,
}

unsafe extern "C" {
    fn feo_movie_snapshot(
        t: *const Texture,
        generation: *mut u64,
        owner: *mut u64,
        uploaded: *mut u64,
    ) -> i32;
    fn movie_kept_add(serial: u64);
    fn feo_m2_description(t: *const Texture) -> Id;
    fn feo_m2_device() -> Id;
    fn feo_m2_movie_failed(t: *const Texture, off: i32);
    fn feo_m2_movie_begin(t: *const Texture, mt: Id);
    fn feo_m2_movie_end(mt: Id, lease: Id, start: u64);
    fn feo_m2_submission() -> Submission;
    fn feo_m2_sub_open() -> i32;
    fn feo_m2_view(pk: Id, t: *const Texture, off: i32, owned: *mut Id) -> Id;
    fn feo_m2_share(t: *const Texture, pk: Id);
    fn feo_m2_drop_edges(pk: Id);
    fn objc_autorelease(object: Id) -> Id;
}

unsafe fn package(serial: u64) -> (Owned, bool) {
    unsafe {
        let obj = Owned(objc_retain(own_resolve_ref(serial)));
        if obj.0.is_null() {
            return (obj, false);
        }
        if send!(obj.0,c"isKindOfClass:",Id=>objc_getClass(c"NvPkg".as_ptr());bool) {
            (obj, true)
        } else {
            (Owned(null_mut()), true)
        }
    }
}

unsafe fn fresh_view(t: &Texture, snap: &Snapshot) -> Owned {
    unsafe {
        for (i, serial) in [snap.uploaded, snap.owner].into_iter().enumerate() {
            if serial == 0 || serial == t.serial || (i == 1 && serial == snap.uploaded) {
                continue;
            }
            let (source, _) = package(serial);
            if source.0.is_null() || pkg!(source.0, movie_gen, u64) != snap.generation {
                continue;
            }
            let tex = pkg!(source.0, tex, Id);
            if tex.is_null() {
                continue;
            }
            let d = Owned(feo_m2_description(t));
            if d.0.is_null() {
                continue;
            }
            let parent = send!(tex,c"parentTexture";Id);
            let base = if parent.is_null() { tex } else { parent };
            let view = send!(base,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
                usize=>send!(d.0,c"pixelFormat";usize),usize=>send!(base,c"textureType";usize),
                Range=>Range{start:0,count:send!(base,c"mipmapLevelCount";usize)},
                Range=>Range{start:0,count:send!(base,c"arrayLength";usize)},
                Swizzle=>send!(base,c"swizzle";Swizzle);Id);
            if !view.is_null() {
                return Owned(view);
            }
        }
    }
    Owned(null_mut())
}

unsafe fn movie_upload(t: &Texture, slot: Owned, pk: Id) -> Owned {
    unsafe {
        let usage = if pk.is_null() {
            0
        } else {
            send!(pkg!(pk,tex,Id),c"usage";usize)
        };
        let reuse = if pk.is_null() {
            Owned(null_mut())
        } else {
            spare(pk, usage)
        };
        let mut up = MaybeUninit::<Texture>::uninit();
        ptr::copy_nonoverlapping(t, up.as_mut_ptr(), 1);
        let up = up.assume_init_mut();
        if !pk.is_null() && pkg!(pk, fmt, i32) != 0 {
            up.d.format = pkg!(pk, fmt, i32)
        }
        // The lease outlives local variables once it enters the upload
        // batch. Its ARC deallocator decrements the frame's pin exactly once.
        let lease = Owned(send!(objc_getClass(c"NvMovieLease".as_ptr()),c"new";Id));
        objc_storeStrong(ivar!(lease.0, NvMovieLease.slot, Id), slot.0);
        let start = now();
        let descriptor = Owned(feo_m2_description(up));
        let d = descriptor.0;
        if d.is_null() {
            return Owned(null_mut());
        }
        let flags = send!(d,c"usage";usize) | (usage & (4 | 16));
        send!(d,c"setUsage:",usize=>flags;());
        let width = send!(d,c"width";usize);
        let height = send!(d,c"height";usize);
        let levels = send!(d,c"mipmapLevelCount";usize);
        let fits = !reuse.0.is_null()
            && send!(reuse.0,c"pixelFormat";usize) == send!(d,c"pixelFormat";usize)
            && send!(reuse.0,c"width";usize) == width
            && send!(reuse.0,c"height";usize) == height
            && send!(reuse.0,c"mipmapLevelCount";usize) == levels
            && send!(reuse.0,c"textureType";usize) == send!(d,c"textureType";usize)
            && send!(reuse.0,c"usage";usize) & flags == flags;
        let texture = if fits {
            Owned(objc_retain(reuse.0))
        } else {
            Owned(send!(feo_m2_device(),c"newTextureWithDescriptor:",Id=>d;Id))
        };
        if texture.0.is_null() {
            feo_m2_movie_failed(up, 0);
            return texture;
        }
        feo_m2_movie_begin(up, texture.0);
        if texture.0 != reuse.0 && levels > 1 {
            let image = Image {
                width,
                height,
                depth: 1,
                slices: 1,
                levels,
            };
            let bpp = *ivar!(slot.0, NvMovieSlot.bpb, u32) as usize;
            copy_zero(texture.0, image, bpp, 1);
        }
        feo_m2_movie_end(texture.0, lease.0, start);
        texture
    }
}

// The off-thread path can return an existing texture or an independently
// owned view. It never changes the submit-thread package or issues a blit.
unsafe fn off_thread(t: &Texture, pk: Id, snap: &Snapshot, owned: *mut Id) -> Id {
    unsafe {
        let present = !pk.is_null() && !pkg!(pk, tex, Id).is_null();
        if present && pkg!(pk, movie_gen, u64) == snap.generation {
            return feo_m2_view(pk, t, 1, owned);
        }
        let fresh = fresh_view(t, snap);
        if !fresh.0.is_null() {
            if !owned.is_null() {
                objc_storeStrong(owned, fresh.0);
                return fresh.0;
            }
            if send!(fresh.0,c"parentTexture";Id).is_null() {
                return objc_autorelease(core::mem::ManuallyDrop::new(fresh).0);
            }
        }
        if present {
            return feo_m2_view(pk, t, 1, owned);
        }
        feo_m2_movie_failed(t, 1);
        null_mut()
    }
}

unsafe fn install_movie(
    t: &Texture,
    package: &mut Owned,
    texture: Id,
    sub: &Submission,
    generation: u64,
    view: bool,
) {
    unsafe {
        if package.0.is_null() {
            let pk = send!(objc_getClass(c"NvPkg".as_ptr()),c"new";Id);
            *package = Owned(pk);
            pkg!(pk, mem, usize) = t.mem;
            pkg!(pk, pool, Arg) = t.pool;
            pkg!(pk, size, u64) = t.layout.size;
            pkg!(pk, fmt, i32) = t.d.format;
            pkg!(pk, used_tu, u32) = sub.used;
            pkg!(pk, lost_gen, u64) = feo_m2_lost_gen();
            pkg!(pk, sub, u64) = sub.serial;
            objc_storeStrong(ivar!(pk, NvPkg.tex, Id), texture);
            pkg!(pk, movie_gen, u64) = generation;
            if !view {
                feo_m2_count_upload(0)
            }
            tex_put(t.serial, pk);
            if t.pool.is_null() || nvn_sparse_pool(t.pool) == 0 {
                feo_m2_share(t, pk)
            }
        } else {
            let pk = package.0;
            let old = Owned(objc_retain(pkg!(pk, tex, Id)));
            feo_m2_replace(pk, texture);
            if view {
                pkg!(pk, fmt, i32) = t.d.format
            }
            pkg!(pk, span, Arg) = ptr::null();
            feo_m2_drop_edges(pk);
            pkg!(pk, movie_gen, u64) = generation;
            pkg!(pk, sub, u64) = sub.serial;
            pkg!(pk, wt_ok, AtomicI32).store(0, Release);
            if !view || (!old.0.is_null() && old.0 != texture) {
                feo_m2_retire(pk, old.0, texture)
            }
            if view {
                own_note(t.serial)
            } else {
                feo_m2_count_upload(1)
            }
        }
    }
}

unsafe fn submit_movie(t: &Texture, mut holder: Owned, mut snap: Snapshot, owned: *mut Id) -> Id {
    unsafe {
        let pk = holder.0;
        let sub = feo_m2_submission();
        if !pk.is_null() {
            if sub.walking == 0 {
                pkg!(pk, used_tu, u32) = sub.used
            }
            let lost = feo_m2_lost(pkg!(pk, tex, Id)) != 0;
            let generation = pkg!(pk, movie_gen, u64);
            if !lost && generation == snap.generation {
                pkg!(pk, sub, u64) = sub.serial;
                return feo_m2_view(pk, t, 0, owned);
            }
            if !lost
                && generation != 0
                && feo_m2_sub_open() != 0
                && pkg!(pk, sub, u64) == sub.serial
            {
                movie_kept_add(t.serial);
                return feo_m2_view(pk, t, 0, owned);
            }
        }
        let mut upload = 0;
        let mut notes = Notes::default();
        let slot = {
            let _lock = movie_lock();
            let m = movie_lookup_locked(t);
            if movie_match_locked(m, t) == 0 {
                None
            } else if !(*m).latest.is_null() {
                let s = pin_slot((*m).latest);
                upload = (*m).generation;
                notes = movie_notes_take_locked(m);
                Some(s)
            } else {
                snap.generation = (*m).generation;
                snap.owner = (*m).owner;
                snap.uploaded = if (*m).uploaded == snap.generation {
                    (*m).uploaded_serial
                } else {
                    0
                };
                None
            }
        };
        let Some(slot) = slot else {
            let fresh = fresh_view(t, &snap);
            if fresh.0.is_null() {
                return if !pk.is_null() && !pkg!(pk, tex, Id).is_null() {
                    feo_m2_view(pk, t, 0, owned)
                } else {
                    null_mut()
                };
            }
            install_movie(t, &mut holder, fresh.0, &sub, snap.generation, true);
            if !owned.is_null() {
                objc_storeStrong(owned, fresh.0)
            }
            return fresh.0;
        };
        let tex = movie_upload(t, slot, pk);
        if tex.0.is_null() {
            return if pk.is_null() {
                null_mut()
            } else {
                feo_m2_view(pk, t, 0, owned)
            };
        }
        install_movie(t, &mut holder, tex.0, &sub, upload, false);
        {
            let _lock = movie_lock();
            let m = movie_lookup_locked(t);
            if !m.is_null() && (*m).generation >= upload && upload >= (*m).uploaded {
                (*m).uploaded = upload;
                (*m).uploaded_serial = t.serial;
            }
        }
        movie_notes_emit(&notes);
        feo_m2_view(holder.0, t, 0, owned)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn movie_tex_resolve(t: &Texture, off: i32, owned: *mut Id, out: *mut Id) -> i32 {
    unsafe {
        if g_movie_live_n.load(Relaxed) == 0 || t.mem == 0 {
            return 0;
        }
        let mut s = Snapshot::default();
        {
            let _lock = movie_lock();
            if feo_movie_snapshot(t, &mut s.generation, &mut s.owner, &mut s.uploaded) == 0 {
                return 0;
            }
        }
        let (mut pk, present) = package(t.serial);
        if !present && (t.pool.is_null() || nvn_sparse_pool(t.pool) == 0) {
            pk = Owned(feo_m2_shared(t));
            if !pk.0.is_null() {
                tex_put(t.serial, pk.0)
            }
        }
        *out = if off != 0 {
            off_thread(t, pk.0, &s, owned)
        } else {
            submit_movie(t, pk, s, owned)
        };
        1
    }
}

// Render-target initialization. The replay thread can fold an initial clear
// into a pass while it is collecting attachments. Depth16/Depth32 remain
// bounded row copies for single-sample targets even on large-memory hosts.
#[repr(C)]
struct Pending {
    open: i32,
    count: u32,
    tex: [Id; 16],
    gpu: [u8; 16],
}
#[derive(Clone, Copy, Debug)]
struct Image {
    width: usize,
    height: usize,
    depth: usize,
    slices: usize,
    levels: usize,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Extent(usize, usize, usize);
#[repr(C)]
struct Clear([f64; 4]);
#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    kind: usize,
    pixel: usize,
}
impl Format {
    fn depth(self) -> bool {
        matches!(self.pixel, 250 | 252 | 260)
    }
    fn stencil(self) -> bool {
        matches!(self.pixel, 253 | 260)
    }
    fn multi(self) -> bool {
        matches!(self.kind, 4 | 8)
    }
    fn row_copy(self) -> usize {
        match (self.multi(), self.pixel) {
            (false, 250) => 2,
            (false, 252) => 4,
            _ => 0,
        }
    }
    fn renderable(self) -> bool {
        !matches!(self.pixel, 1 | 93 | 261)
    }
    fn main(self) -> bool {
        !matches!(self.kind, 7 | 9) && self.renderable() && self.row_copy() == 0
    }
    fn fold(self, image: Image, usage: usize) -> bool {
        usage & 4 != 0
            && image.levels == 1
            && image.slices == 1
            && matches!(self.kind, 2 | 4)
            && self.renderable()
            && image.width * image.height < 1 << 24
    }
}

unsafe extern "C" {
    fn mtl_pf_bytes(pf: usize) -> usize;
    fn dm_log(format: *const c_char, ...);
    fn feo_m2_zero_buffer(need: usize) -> Id;
    fn feo_m2_zero_main_ready() -> i32;
    fn feo_m2_zero_begin(main: i32, render: i32);
    fn feo_m2_zero_encode(descriptor: Id, main: i32);
    fn feo_m2_zero_end(tex: Id, render: i32);
    fn feo_m2_zero_note(tex: Id);
    fn feo_m2_zero_blit(
        buffer: Id,
        row: usize,
        image: usize,
        size: Extent,
        tex: Id,
        slice: usize,
        level: usize,
        origin: Extent,
    );
}

fn log_once(flag: &AtomicU32) -> bool {
    flag.load(Relaxed) == 0 && flag.swap(1, Relaxed) == 0
}
impl Image {
    unsafe fn query(tex: Id, kind: usize) -> Self {
        unsafe {
            Self {
                width: send!(tex,c"width";usize),
                height: send!(tex,c"height";usize),
                depth: send!(tex,c"depth";usize),
                slices: slices(kind, send!(tex,c"arrayLength";usize)),
                levels: send!(tex,c"mipmapLevelCount";usize),
            }
        }
    }

    // Limit every blit to one zero buffer. Copy adjacent 3D slices in a
    // single command when a full image fits. Compute dimensions only once
    // per mip rather than querying the Metal texture for each command.
    fn blits(
        self,
        bpp: usize,
        first: usize,
        cap: usize,
        mut emit: impl FnMut(usize, usize, usize, Extent, Extent),
    ) {
        for level in first..self.levels {
            let w = (self.width >> level).max(1);
            let h = (self.height >> level).max(1);
            let z = (self.depth >> level).max(1);
            let row = w * bpp;
            let rows = h.min(cap / row).max(1);
            let planes = z.min(cap / (row * h)).max(1);
            for slice in 0..self.slices {
                for d in (0..z).step_by(planes) {
                    for y in (0..h).step_by(rows) {
                        emit(
                            level,
                            slice,
                            row,
                            Extent(w, rows.min(h - y), planes.min(z - d)),
                            Extent(0, y, d),
                        );
                    }
                }
            }
        }
    }
}

unsafe fn copy_zero(tex: Id, image: Image, bpp: usize, first: usize) -> bool {
    unsafe {
        let buffer = Owned(feo_m2_zero_buffer((image.width >> first).max(1) * bpp));
        if buffer.0.is_null() {
            return false;
        }
        // Movie mip zeroing runs inside an already open upload batch.
        if first == 0 {
            feo_m2_zero_begin(0, 0)
        }
        let cap = send!(buffer.0,c"length";usize);
        image.blits(bpp, first, cap, |level, slice, row, size, origin| {
            feo_m2_zero_blit(buffer.0, row, row * size.1, size, tex, slice, level, origin);
        });
        true
    }
}

unsafe fn attach_zero(att: Id, tex: Id, level: usize, slice: usize) {
    unsafe {
        send!(att,c"setTexture:",Id=>tex;());
        send!(att,c"setLevel:",usize=>level;());
        send!(att,c"setSlice:",usize=>slice;());
        send!(att,c"setLoadAction:",usize=>2;());
        send!(att,c"setStoreAction:",usize=>1;());
    }
}

unsafe fn clear_pass(tex: Id, image: Image, fmt: Format, main: bool) {
    unsafe {
        feo_m2_zero_begin(i32::from(main), 1);
        let class = objc_getClass(c"MTL4RenderPassDescriptor".as_ptr());
        for level in 0..image.levels {
            for slice in 0..if main { 1 } else { image.slices } {
                let pass = Owned(send!(class,c"new";Id));
                if main && image.slices > 1 {
                    send!(pass.0,c"setRenderTargetArrayLength:",usize=>image.slices;());
                }
                if !fmt.depth() && !fmt.stencil() {
                    let colors = send!(pass.0,c"colorAttachments";Id);
                    let c = send!(colors,c"objectAtIndexedSubscript:",usize=>0;Id);
                    attach_zero(c, tex, level, slice);
                    send!(c,c"setClearColor:",Clear=>Clear([0.;4]);());
                }
                if fmt.depth() {
                    let d = send!(pass.0,c"depthAttachment";Id);
                    attach_zero(d, tex, level, slice);
                    send!(d,c"setClearDepth:",f64=>0.;());
                }
                if fmt.stencil() {
                    let s = send!(pass.0,c"stencilAttachment";Id);
                    attach_zero(s, tex, level, slice);
                    send!(s,c"setClearStencil:",u32=>0;());
                }
                feo_m2_zero_encode(pass.0, i32::from(main));
            }
        }
    }
}

unsafe fn zero(tex: Id, gpu: bool) {
    static MAIN: AtomicU32 = AtomicU32::new(0);
    static MSAA: AtomicU32 = AtomicU32::new(0);
    static UNSUPPORTED: AtomicU32 = AtomicU32::new(0);
    static BIG: AtomicU32 = AtomicU32::new(0);
    static COPIED: AtomicU32 = AtomicU32::new(0);
    unsafe {
        if feo_m2_submit() == 0 {
            return;
        }
        let fmt = Format {
            kind: send!(tex,c"textureType";usize),
            pixel: send!(tex,c"pixelFormat";usize),
        };
        let mut image = Image::query(tex, fmt.kind);
        if gpu && fmt.main() && feo_m2_zero_main_ready() != 0 {
            clear_pass(tex, image, fmt, true);
            feo_m2_zero_note(tex);
            if log_once(&MAIN) {
                dm_log(c"[dm] [nvn-mtl] new render targets: zeroed on the main command buffer when no pass is open (first %lux%lu format %lu)".as_ptr(),image.width,image.height,fmt.pixel);
            }
            return;
        }
        feo_m2_zero_note(tex);
        let ms_color = fmt.multi() && !fmt.depth() && !fmt.stencil();
        if ms_color && send!(tex,c"usage";usize) & 4 == 0 {
            return;
        }
        let mut bpp = fmt.row_copy();
        if bpp == 0 && (fmt.depth() || fmt.stencil() || fmt.multi()) {
            clear_pass(tex, image, fmt, false);
            feo_m2_zero_end(tex, 1);
            if ms_color && log_once(&MSAA) {
                dm_log(c"[dm] [nvn-mtl] new-texture zeroing: multisample colour textures are cleared in a render pass (first %lux%lu format %lu, %lu samples)".as_ptr(),image.width,image.height,fmt.pixel,send!(tex,c"sampleCount";usize));
            }
            return;
        }
        if bpp == 0 {
            if fmt.kind == 9 {
                return;
            }
            bpp = mtl_pf_bytes(fmt.pixel);
            if bpp == 0 {
                if log_once(&UNSUPPORTED) {
                    dm_log(c"[dm] [nvn-mtl] new-texture zeroing: pixel format %lu not cleared (compressed / unsupported)".as_ptr(),fmt.pixel)
                }
                return;
            }
            if image.width * bpp * image.height * image.depth > 64 << 20 {
                if log_once(&BIG) {
                    dm_log(c"[dm] [nvn-mtl] new-texture zeroing: %lux%lux%lu exceeds 64 MB, not cleared".as_ptr(),image.width,image.height,image.depth)
                }
                return;
            }
            if fmt.kind != 7 {
                image.depth = 1
            }
        } else {
            image.depth = 1
        }
        if copy_zero(tex, image, bpp, 0) {
            feo_m2_zero_end(tex, 0);
            if log_once(&COPIED) {
                dm_log(c"[dm] [nvn-mtl] new-texture zeroing: on (new Metal textures are undefined; new Switch memory reads 0)".as_ptr());
            }
        }
    }
}

unsafe fn pool_flags(t: &Texture) -> u32 {
    if t.pool.is_null() {
        0
    } else {
        unsafe { t.pool.cast::<u32>().add(1).read_unaligned() }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_zero(queue: *mut Pending, t: *const Texture, tex: Id) {
    unsafe {
        if queue.is_null() {
            zero(tex, false);
            return;
        }
        let flags = t.as_ref().map_or(0, |t| pool_flags(t));
        let kind = send!(tex,c"textureType";usize);
        let usage = send!(tex,c"usage";usize);
        let gpu = flags & 1 != 0 && usage & 4 != 0 && kind != 7;
        let i = (*queue).count as usize;
        if (*queue).open != 0 && i < 16 {
            let fmt = Format {
                kind,
                pixel: send!(tex,c"pixelFormat";usize),
            };
            if fmt.fold(Image::query(tex, kind), usage) {
                (*queue).tex[i] = tex;
                (*queue).gpu[i] = u8::from(gpu);
                (*queue).count += 1;
                return;
            }
        }
        zero(tex, gpu)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_take(q: &mut Pending, tex: Id) -> Id {
    if tex.is_null() || q.count == 0 {
        return null_mut();
    }
    let parent = unsafe { send!(tex,c"parentTexture";Id) };
    for i in 0..q.count as usize {
        let t = q.tex[i];
        if t == tex || (!parent.is_null() && t == parent) {
            q.count -= 1;
            q.tex[i] = q.tex[q.count as usize];
            q.gpu[i] = q.gpu[q.count as usize];
            return t;
        }
    }
    null_mut()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_close(q: *mut Pending) {
    unsafe {
        (*q).open = 0;
        while (*q).count != 0 {
            (*q).count -= 1;
            let i = (*q).count as usize;
            let t = Owned(objc_retain((*q).tex[i]));
            zero(t.0, (*q).gpu[i] != 0);
        }
    }
}

// Initial texture bytes are meaningful in CPU-visible flushed or uncached
// pools. A CPU_NO_ACCESS pool can also start with file data, unless the
// memory needs GPU compression tags. Do not turn stale float NaNs into
// sampled texture content.
unsafe extern "C" {
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(s: *const c_char) -> i32;
    fn nvn_flushed(mem: Arg, size: u64) -> i32;
    fn feo_surface_wait(t: Arg);
    fn nvn_sparse_copy(pool: Arg, dst: *mut u8, start: u64, size: u64) -> u64;
    fn mem_any(mem: *const u8, n: u64) -> i32;
    fn feo_tile_nonfinite(t: *const Texture, pixel: usize, levels: u32, storage: *const u8) -> i32;
    fn feo_m2_init_upload(t: *const Texture, tex: Id) -> i32;
    fn mtl_addr(address: u64, len: u64, buffer: *mut Id, offset: *mut u64) -> i32;
    fn feo_m2_align(n: usize) -> usize;
    fn feo_m2_too_large(t: *const Texture) -> i32;
    fn feo_m2_linear_failed(t: *const Texture, reason: i32, row: usize);
    fn feo_m2_img_usage(t: *const Texture, format: usize) -> usize;
}

fn initial_source(d: TexDesc, flags: u32, sparse: bool, pixel: usize) -> Option<usize> {
    if (flags & 0x200 != 0 && (!sparse || d.flags & 0x20 != 0))
        || d.samples > 1
        || (250..=262).contains(&pixel)
        || (flags & 1 != 0 && d.flags & 8 != 0)
    {
        return None;
    }
    Some(if flags & 1 != 0 {
        0
    } else if flags & 2 != 0 {
        1
    } else {
        2
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_init_fill(t: &Texture, tex: Id) -> i32 {
    static KEEP: OnceLock<bool> = OnceLock::new();
    static STALE: AtomicU64 = AtomicU64::new(0);
    static COUNT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    if t.mem == 0 || t.pool.is_null() || t.has_layout != 0 {
        return 0;
    }
    unsafe {
        let flags = pool_flags(t);
        let sparse = nvn_sparse_pool(t.pool) != 0;
        let pixel = send!(tex,c"pixelFormat";usize);
        let d = t.d;
        let Some(reason) = initial_source(d, flags, sparse, pixel) else {
            return 0;
        };
        let size = t.layout.size;
        if (reason == 2 && nvn_flushed(t.mem as Arg, size) == 0) || feo_m2_submit() == 0 {
            return 0;
        }
        feo_surface_wait(ptr::from_ref(t).cast());
        let storage = if sparse {
            let copy = malloc(size as usize).cast::<u8>();
            if copy.is_null() {
                dm_log(c"[dm] [nvn-mtl] FATAL initial content: sparse texture copy of %llu bytes failed".as_ptr(),size);
                std::process::abort()
            }
            nvn_sparse_copy(t.pool, copy, t.mem as u64, size);
            copy
        } else {
            t.mem as *mut u8
        };
        let keep = *KEEP.get_or_init(|| {
            let env = getenv(c"DM_NVN_STALE_FLOAT".as_ptr());
            !env.is_null() && atoi(env) == 1
        });
        let any = mem_any(storage, size) != 0;
        let stale = any
            && reason == 0
            && !keep
            && feo_tile_nonfinite(
                t,
                pixel,
                send!(tex,c"mipmapLevelCount";usize) as u32,
                storage,
            ) != 0;
        if sparse {
            free(storage.cast())
        }
        if !any {
            return 0;
        }
        if stale {
            let n = STALE.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 8 || n.is_power_of_two() {
                dm_log(c"[dm] [nvn-mtl] initial content: ser=%llu %ux%ux%u format %#x: its storage holds non-finite float texels; starts from zeros (%llu so far; DM_NVN_STALE_FLOAT=1 keeps it)".as_ptr(),
                    t.serial,d.width,d.height,d.depth,d.format,n);
            }
            return 0;
        }
        if feo_m2_init_upload(t, tex) == 0 {
            return 0;
        }
        let n = COUNT[reason].fetch_add(1, Relaxed).wrapping_add(1);
        if n <= 4 {
            let why = [
                c"a CPU_NO_ACCESS pool's",
                c"a CPU_UNCACHED pool's",
                c"flushed by the CPU before its first use",
            ][reason];
            dm_log(c"[dm] [nvn-mtl] initial content: ser=%llu %ux%ux%u format %#x filled from its storage, %s (%llu so far)".as_ptr(),
                t.serial,d.width,d.height,d.depth,d.format,why.as_ptr(),n);
        }
        1
    }
}

// NVN linear and linear render targets can be Metal views on unified memory.
// A sparse run without a mapping must wait, while a misaligned view falls
// back to uploading the backing storage.
#[unsafe(no_mangle)]
unsafe extern "C" fn linear_fit(
    t: &Texture,
    pf: *mut u32,
    buffer: *mut Id,
    offset: *mut u64,
    row: *mut usize,
) -> i32 {
    static ALIGN_LOGS: AtomicU32 = AtomicU32::new(0);
    let d = t.d;
    unsafe {
        if d.flags & 0x50 == 0
            || t.mem == 0
            || t.pool.is_null()
            || d.target != 1
            || d.levels > 1
            || d.samples > 1
            || feo_m2_too_large(t) != 0
        {
            return 0;
        }
        if nvn_fmt_to_mtl(d.format, pf, [0; 4].as_mut_ptr()) == 0 || *pf == 0 {
            return 0;
        }
        let Some(bpp) = plain_bpp(d.format) else {
            return 0;
        };
        let height = d.height.max(1) as u64;
        let pitch = t.layout.layer_size / height;
        *row = pitch as usize;
        if mtl_addr(t.mem as u64, pitch * height, buffer, offset) == 0 {
            if nvn_sparse_pool(t.pool) != 0 {
                return -2;
            }
            feo_m2_linear_failed(t, 64, *row);
            return 0;
        }
        if rgb3_comp_bytes(d.format) != 0 || *row < d.width.max(1) as usize * bpp {
            return -1;
        }
        let align = feo_m2_align(
            send!(feo_m2_device(),c"minimumLinearTextureAlignmentForPixelFormat:",usize=>*pf as usize;usize),
        );
        if !(*offset as usize).is_multiple_of(align) || !pitch.is_multiple_of(align as u64) {
            let n = ALIGN_LOGS.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 4 {
                dm_log(c"[dm] [nvn-mtl] linear texture ser=%llu %ux%u format %#x flags %#x: offset %#llx / row pitch %zu not aligned to %lu bytes (%d so far)".as_ptr(),
                    t.serial,d.width,d.height,d.format,d.flags,*offset,*row,align,n);
            }
            return -1;
        }
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_linear(t: &Texture, unmapped: *mut i32) -> Id {
    let (mut pf, mut b, mut off, mut row) = (0, null_mut(), 0, 0);
    unsafe {
        match linear_fit(t, &mut pf, &mut b, &mut off, &mut row) {
            -2 if !unmapped.is_null() => *unmapped = 1,
            -1 => feo_m2_linear_failed(t, 65, row),
            1 => {
                let desc = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                    usize=>pf as usize,usize=>t.d.width.max(1) as usize,usize=>t.d.height.max(1) as usize,bool=>false;Id);
                send!(desc,c"setResourceOptions:",usize=>send!(b,c"resourceOptions";usize);());
                let usage = 1
                    | feo_m2_img_usage(t, pf as usize)
                    | if t.d.flags & 0x40 != 0 { 4 } else { 0 };
                send!(desc,c"setUsage:",usize=>usage;());
                return send!(b,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>desc,usize=>off as usize,usize=>row;Id);
            }
            _ => {}
        }
        null_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_blits_are_bounded_and_exact() {
        for n in 0..1024usize {
            let image = Image {
                width: 1 + (n * 691 % 4096),
                height: 1 + (n * 103 % 1024),
                depth: 1 + (n % 7),
                slices: 1 + (n % 4),
                levels: 1 + (n % 9),
            };
            let first = n % 2;
            let bpp = 1 << (n % 5);
            let cap = SLAB_BYTES >> (n % 4);
            let mut next = vec![(0, 0); image.levels * image.slices];
            image.blits(bpp, first, cap, |level, slice, row, size, at| {
                let expected = &mut next[level * image.slices + slice];
                assert_eq!(at, Extent(0, expected.0, expected.1));
                assert_eq!(size.0, (image.width >> level).max(1));
                assert_eq!(row, size.0 * bpp);
                assert!(size.1 > 0 && size.2 > 0 && row * size.1 * size.2 <= cap);
                expected.0 += size.1;
                let h = (image.height >> level).max(1);
                assert!(expected.0 <= h);
                if size.2 > 1 {
                    assert_eq!(size.1, h)
                }
                if expected.0 == h {
                    expected.0 = 0;
                    expected.1 += size.2
                }
            });
            for level in 0..image.levels {
                let z = if level < first {
                    0
                } else {
                    (image.depth >> level).max(1)
                };
                for slice in 0..image.slices {
                    assert_eq!(next[level * image.slices + slice], (0, z));
                }
            }
        }
    }

    #[test]
    fn depth_clear_and_pass_folding_limits() {
        for kind in 0..10 {
            for pixel in 0..=262 {
                let f = Format { kind, pixel };
                let img = Image {
                    width: 4096,
                    height: 4096,
                    depth: 1,
                    slices: 1,
                    levels: 1,
                };
                assert!(!f.fold(img, 4));
                let smaller = Image {
                    height: 4095,
                    ..img
                };
                assert!(!f.fold(smaller, 0));
                assert_eq!(
                    f.fold(smaller, 4),
                    matches!(kind, 2 | 4) && !matches!(pixel, 1 | 93 | 261)
                );
                if matches!(pixel, 250 | 252) && !matches!(kind, 4 | 8) {
                    assert_ne!(f.row_copy(), 0);
                    assert!(!f.main());
                }
                if matches!(kind, 7 | 9) {
                    assert!(!f.main())
                }
            }
        }
    }

    #[test]
    fn visible_initial_contents() {
        for n in 0..1024 {
            let d = TexDesc {
                flags: n & 0x28,
                samples: (n >> 4) & 1,
                ..TexDesc::default()
            };
            let pool = (n & 3 | n & 512) as u32;
            let sparse = n & 4 != 0;
            let pixel = if n & 128 != 0 { 260 } else { 70 };
            let content = initial_source(d, pool, sparse, pixel);
            let allowed = pixel == 70
                && (pool < 512 || sparse && d.flags & 32 == 0)
                && (pool & 1 == 0 || d.flags & 8 == 0);
            assert_eq!(content.is_some(), allowed);
            if let Some(source) = content {
                assert_eq!(source, [2, 0, 1, 0][pool as usize & 3]);
            }
        }
    }

    #[test]
    fn aligned_reservations_and_eviction_budget() {
        for i in 0..2048usize {
            let align = 1 + i % 31;
            let used = i * 2473;
            let need = (i * 93) % 4096;
            let offset = reserve_offset(used, SLAB_BYTES, align, need);
            let first = (used..used + align).find(|v| v % align == 0).unwrap();
            assert_eq!(offset, (first + need <= SLAB_BYTES).then_some(first));
            let page = 4096 << (i % 3);
            let length = 1 + i * 135791;
            if let Some((base, len)) = alias_range(used, length, page) {
                assert!(base <= used && used < base + page);
                assert!(used + length <= base + len && used + length > base + len - page);
                assert_eq!((base | len) & (page - 1), 0);
                assert!(len <= ALIAS_BUDGET);
            } else {
                assert!(length + used % page > ALIAS_BUDGET);
            }
        }
        assert_eq!(alias_range(usize::MAX - 1, 16, 4096), None);
    }

    #[test]
    fn decoded_frame_stride_and_lease_capacity() {
        for i in 1..=512 {
            let d = TexDesc {
                target: 1,
                format: 37,
                width: 1024,
                height: 512,
                depth: 1,
                levels: 1,
                ..TexDesc::default()
            };
            assert!(crate::layout::level_info(&d, 0).is_some());
            let bpp = plain_bpp(d.format).unwrap();
            let row = if i % 2 == 0 { 0 } else { 4096 };
            let f = frame(d, i, i, row).unwrap();
            assert_eq!(f.pitch, 1024 * bpp);
            assert_eq!(f.capacity, f.pitch * 512);
            assert_eq!(f.bytes, i as usize * bpp);
            assert_eq!(f.row, if row == 0 { f.bytes } else { row });
            assert!(frame(d, i, 513, row).is_none());
        }
        let mut leases = Batch::default();
        for i in 1..=512 {
            let key = ptr::without_provenance_mut(i);
            assert!(leases.first(key));
            assert_eq!(leases.first(key), i > 32);
        }
    }
}
