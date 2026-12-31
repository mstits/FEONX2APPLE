// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! nn::codec video. The caller queues compressed packets and takes sync
//! handles. One worker per decoder owns the codec and delivers pictures to
//! released buffers in order. Global locks nest registry -> decoder -> pool
//! or sync points. The worker never needs the registry.
use crate::{
    force::{Entry, dm_bigstack_enter},
    video::{Picture, feo_video_nv12, feo_video_rgba},
};
use std::{
    arch::aarch64::*,
    collections::{HashMap, VecDeque},
    ffi::{c_char, c_void},
    ptr::{self, null_mut},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, Once, TryLockError,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
    },
    thread::{Builder, JoinHandle},
};

type Ptr = *mut c_void;
type Text = *const c_char;
const MAGIC: u32 = 0x5643_6d44;
const SYNC: u32 = 0x5343_6d44;
const INVALID: u32 = 0x6f | (2004 << 9);
const BUSY: u32 = 0x6f | (3603 << 9);
const NONE: u32 = 0x6f | (3604 << 9);
const PAGE: usize = 0x4000;
const BLANK: u32 = 1 << 31;
const BUFFERS: usize = 32;
// A ready notification in flight may still submit after we clear the event.
// Leave room for these packets before returning the SDK retry result.
const READY: usize = 4;
const HOLD: usize = 12;
const VP8: u8 = 0;
const VP9: u8 = 1;
const H264: u8 = 2;
const AV1: u8 = 3;
fn name(codec: u8) -> Text {
    [c"VP8", c"VP9", c"H.264", c"AV1"][codec as usize].as_ptr()
}

unsafe extern "C" {
    fn dm_bigstack_enter_n();
    fn dm_log(fmt: Text, ...);
    fn guest_sym(name: Text) -> Ptr;
    fn now_ns() -> u64;
    fn dm_host_helper_qos(q: u32);
    fn hle_bind_system_event(event: Ptr, auto: i32);
    fn hle_clear_system_event(event: Ptr);
    fn hle_signal_system_event(event: Ptr);
    fn dm_movie_picture(dec: *const c_void, lib: Text, ts: i64, hz: i32, ns: u64);
    fn dm_movie_stopped(dec: *const c_void);
    fn movie_vt_cancel(control: Ptr);
    fn movie_vt_continue(control: Ptr);
    fn mavc_new(control: Ptr) -> Ptr;
    fn mavc_free(a: Ptr);
    fn mavc_param_sets(a: Ptr, p: *const u8, n: usize);
    fn mavc_drop(a: Ptr);
    fn mavc_decode(a: Ptr, p: *const u8, n: i32, ts: i64) -> i32;
    fn mavc_take_picture(a: Ptr, flush: i32, out: *mut Nv12<()>) -> i32;
    fn mav1_new(control: Ptr) -> Ptr;
    fn mav1_free(a: Ptr);
    fn mav1_reset(a: Ptr);
    fn mav1_backend(a: Ptr) -> Text;
    fn mav1_decode(a: Ptr, p: *const u8, n: usize, ts: i64, out: *mut Nv12<i32>) -> i32;
    fn mav1_next(a: Ptr, drain: i32, out: *mut Nv12<i32>) -> i32;
    fn md_vpx_open(ctx: Ptr, vp9: i32, w: u32, h: u32) -> i32;
    fn vpx_codec_decode(ctx: Ptr, p: *const u8, n: u32, user: Ptr, deadline: i64) -> i32;
    fn vpx_codec_destroy(ctx: Ptr) -> i32;
    fn vpx_codec_error(ctx: Ptr) -> Text;
    fn vpx_codec_error_detail(ctx: Ptr) -> Text;
    fn vpx_codec_get_frame(ctx: Ptr, it: *mut Ptr) -> Ptr;
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(base: Ptr, len: usize) -> i32;
}

// Match dm_host_mutex_lock and dm_host_thread_join. Increment the existing
// Darwin TLV only while blocked so the guest can hand off its core. Preserve
// enclosing native work. See os_host.rs for the arm64 TLV calling convention.
fn blocked<T>(wait: impl FnOnce() -> T) -> T {
    let address: *const AtomicI32;
    unsafe {
        core::arch::asm!(
            "adrp x0, _dm_host_work@TLVPPAGE",
            "ldr x0, [x0, _dm_host_work@TLVPPAGEOFF]",
            "ldr x9, [x0]",
            "blr x9",
            lateout("x0") address, lateout("x9") _,lateout("x16") _,lateout("x17") _,lateout("x30") _,
        );
        (*address).fetch_add(1, Ordering::SeqCst);
        let result = wait();
        (*address).fetch_sub(1, Ordering::SeqCst);
        result
    }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => blocked(|| m.lock().unwrap_or_else(|e| e.into_inner())),
    }
}
fn fatal(msg: Text) -> ! {
    unsafe { dm_log(c"[dm] FATAL %s".as_ptr(), msg) };
    std::process::abort()
}
fn lookup(symbol: Text, msg: Text) -> Ptr {
    let f = unsafe { guest_sym(symbol) };
    if f.is_null() {
        fatal(msg)
    }
    f
}
fn destroy_event(event: Ptr) {
    let f = lookup(
        c"_ZN2nn2os18DestroySystemEventEPNS0_15SystemEventTypeE".as_ptr(),
        c"nn::os::DestroySystemEvent missing".as_ptr(),
    );
    unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr)>(f)(event) }
}
fn clear(event: usize) {
    unsafe { hle_clear_system_event(event as Ptr) }
}
fn signal(event: usize) {
    unsafe { hle_signal_system_event(event as Ptr) }
}

// The SDK stores one opaque token at offset zero. Compare tokens under the
// registry lock instead of dereferencing a possibly finalized host pointer.
fn token(t: Ptr) -> usize {
    if t.is_null() {
        0
    } else {
        unsafe { t.cast::<usize>().read_unaligned() }
    }
}
fn set_token(t: Ptr, value: usize) {
    unsafe { t.cast::<usize>().write_unaligned(value) }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Preference {
    w: u16,
    h: u16,
    fmt: u32,
    mode: u32,
    magic: u32,
    pad: [u32; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Handle {
    magic: u32,
    dec: u32,
    idx: u32,
    generation: u32,
}
#[repr(C)]
struct Point {
    magic: u32,
    armed: u32,
    want: Handle,
}
const _: () =
    assert!(size_of::<Preference>() == 24 && size_of::<Handle>() == 16 && size_of::<Point>() == 24);
static EVENTS: Mutex<[usize; 64]> = Mutex::new([0; 64]);
fn point(event: usize) -> *mut Point {
    (event as *mut u8).wrapping_add(0x40).cast()
}

fn fire(id: u32, idx: u32, generation: u32) {
    for slot in lock(&EVENTS).iter_mut().filter(|e| **e != 0) {
        let event = *slot;
        let p = point(event);
        let want = unsafe { (*p).want };
        if want.dec == id && want.idx == idx && generation >= want.generation {
            unsafe { (*p).armed = 0 };
            *slot = 0;
            signal(event);
        }
    }
}
fn unarm(event: usize) {
    let mut entries = lock(&EVENTS);
    for slot in entries.iter_mut().filter(|v| **v == event) {
        *slot = 0;
    }
    unsafe { (*point(event)).armed = 0 }
}
fn reached(s: Handle) -> bool {
    if s.magic != SYNC {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| if s.magic!=0||s.dec!=0{
            unsafe{dm_log(c"[dm] [RED] nn::codec: a sync handle the host did not make (%#x): signalled".as_ptr(),s.magic)}
        });
        return true;
    }
    let r = lock(&REGISTRY);
    let Some(Some(worker)) = r.decoders.get(s.dec.wrapping_sub(1) as usize) else {
        return true;
    };
    let q = lock(&worker.decoder.queue);
    q.buffers
        .get(s.idx as usize)
        .is_none_or(|b| b.filled && b.generation >= s.generation)
}
unsafe extern "C" fn trywait(s: *const Handle) -> bool {
    reached(unsafe { s.read_unaligned() })
}
unsafe extern "C" fn spt_create(event: Ptr) -> u32 {
    unsafe {
        event.write_bytes(0, 0x58);
        hle_bind_system_event(event, 0);
        (*point(event as usize)).magic = SYNC;
    }
    0
}
unsafe extern "C" fn spt_holder(holder: Ptr, event: Ptr) {
    let f = lookup(
        c"_ZN2nn2os25InitializeMultiWaitHolderEPNS0_19MultiWaitHolderTypeEPNS0_15SystemEventTypeE"
            .as_ptr(),
        c"nn::os::InitializeMultiWaitHolder(SystemEventType) missing".as_ptr(),
    );
    unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr, Ptr)>(f)(holder, event) }
}
unsafe extern "C" fn spt_request(event: Ptr, s: *const Handle) -> u32 {
    let e = event as usize;
    let want = unsafe { s.read_unaligned() };
    unarm(e);
    clear(e);
    {
        let mut entries = lock(&EVENTS);
        unsafe {
            (*point(e)).want = want;
            (*point(e)).armed = 1;
        }
        let Some(slot) = entries.iter_mut().find(|v| **v == 0) else {
            unsafe {
                dm_log(
                    c"[dm] [RED] nn::syncpt: more than 64 armed events: signalled at once".as_ptr(),
                )
            };
            signal(e);
            return 0;
        };
        *slot = e;
    }
    // Follow registration with a check in case the worker already signalled.
    if reached(want) {
        unarm(e);
        signal(e);
    }
    0
}
unsafe extern "C" fn spt_cancel(event: Ptr) {
    unarm(event as usize);
    clear(event as usize)
}
unsafe extern "C" fn spt_trywait(event: Ptr) -> bool {
    let f = lookup(
        c"_ZN2nn2os18TryWaitSystemEventEPNS0_15SystemEventTypeE".as_ptr(),
        c"nn::os::TryWaitSystemEvent missing".as_ptr(),
    );
    unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr) -> u32>(f)(event) & 255 != 0 }
}
unsafe extern "C" fn spt_destroy(event: Ptr) {
    unarm(event as usize);
    destroy_event(event);
    unsafe { (*point(event as usize)).magic = 0 }
}

// Only the libvpx descriptor prefix through stride is needed. A decoder
// recycles picture data on its next call, so copy into owned planar storage.
#[repr(C)]
struct VpxFrame {
    fmt: u32,
    cs: u32,
    range: u32,
    storage: [u32; 3],
    w: u32,
    h: u32,
    render_chroma: [u32; 4],
    planes: [*const u8; 4],
    stride: [i32; 4],
}
#[repr(C)]
#[derive(Default)]
struct Nv12<R> {
    y: *const u8,
    uv: *const u8,
    ystride: usize,
    uvstride: usize,
    w: i32,
    h: i32,
    matrix: i32,
    full: R,
    ts: i64,
}
const _: () = assert!(
    size_of::<VpxFrame>() == 96 && size_of::<Nv12<()>>() == 56 && size_of::<Nv12<i32>>() == 56
);

struct Image {
    w: usize,
    h: usize,
    cs: u32,
    full: bool,
    data: Vec<u8>,
}
impl Image {
    fn new(w: usize, h: usize, cs: u32, full: bool) -> Option<Self> {
        if w == 0 || h == 0 {
            return None;
        }
        let size = w
            .checked_mul(h)?
            .checked_add(2 * w.div_ceil(2) * h.div_ceil(2))?;
        let mut data = Vec::new();
        data.try_reserve_exact(size).ok()?;
        Some(Self {
            w,
            h,
            cs,
            full,
            data,
        })
    }
    fn view(&self, height: u16) -> Picture {
        let y = self.data.as_ptr();
        let u = y.wrapping_add(self.w * self.h);
        let v = u.wrapping_add(self.w.div_ceil(2) * self.h.div_ceil(2));
        let chroma = self.w.div_ceil(2) as i32;
        Picture {
            planes: [y, u, v],
            stride: [self.w as i32, chroma, chroma],
            width: self.w as u32,
            height: self.h as u32,
            full: self.full.into(),
            bt709: (self.cs == 2 || (self.cs == 0 && height >= 720)).into(),
        }
    }
    unsafe fn vpx(src: &VpxFrame) -> Option<Self> {
        let mut image = Self::new(src.w as usize, src.h as usize, src.cs, src.range == 1)?;
        let mut pos = 0;
        for p in 0..3 {
            let (w, h) = if p == 0 {
                (image.w, image.h)
            } else {
                (image.w.div_ceil(2), image.h.div_ceil(2))
            };
            if src.planes[p].is_null() || (src.stride[p].unsigned_abs() as usize) < w {
                return None;
            }
            for row in 0..h {
                unsafe {
                    ptr::copy_nonoverlapping(
                        src.planes[p].offset(row as isize * src.stride[p] as isize),
                        image.data.as_mut_ptr().add(pos),
                        w,
                    );
                }
                pos += w;
            }
        }
        // All three planes have now been written, including odd edges.
        unsafe { image.data.set_len(pos) };
        Some(image)
    }
    unsafe fn nv12<R>(src: &Nv12<R>, full: bool) -> Option<Self> {
        if src.w <= 0 || src.h <= 0 || src.y.is_null() || src.uv.is_null() {
            return None;
        }
        let (w, h) = (src.w as usize, src.h as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if src.ystride < w || src.uvstride < 2 * cw {
            return None;
        }
        let cs = match src.matrix {
            2 => 2,
            5 => 5,
            _ => 1,
        };
        let mut image = Self::new(w, h, cs, full)?;
        // VideoToolbox and dav1d lend these planes until the next call.
        // Split UV with one interleaved NEON load per 16 chroma samples.
        unsafe {
            let dst = image.data.as_mut_ptr();
            for y in 0..h {
                ptr::copy_nonoverlapping(src.y.add(y * src.ystride), dst.add(y * w), w)
            }
            for y in 0..ch {
                let uv = src.uv.add(y * src.uvstride);
                let u = dst.add(w * h + y * cw);
                let v = u.add(cw * ch);
                let mut x = 0;
                while x + 16 <= cw {
                    let pair = vld2q_u8(uv.add(2 * x));
                    vst1q_u8(u.add(x), pair.0);
                    vst1q_u8(v.add(x), pair.1);
                    x += 16;
                }
                for i in x..cw {
                    *u.add(i) = *uv.add(2 * i);
                    *v.add(i) = *uv.add(2 * i + 1);
                }
            }
            image.data.set_len(w * h + 2 * cw * ch);
        }
        Some(image)
    }
}
#[derive(Clone, Copy)]
struct Layout {
    w: u32,
    h: u32,
    stride: u32,
    size: usize,
    mem: usize,
}
impl Layout {
    fn new(w: u32, h: u32, pixel: u32, mem: usize) -> Self {
        let stride = w.wrapping_mul(pixel).wrapping_add(63) & !63;
        let size = (stride as usize * h as usize).wrapping_add(PAGE - 1) & !(PAGE - 1);
        Self {
            w,
            h,
            stride,
            size,
            mem,
        }
    }
}
struct Blank(Layout);
impl Drop for Blank {
    fn drop(&mut self) {
        unsafe {
            munmap(self.0.mem as Ptr, self.0.size);
        }
    }
}

struct Pool {
    layout: Layout,
    count: u32,
    capacity: usize,
    native: AtomicBool,
    images: Mutex<HashMap<u32, Image>>,
}
impl Pool {
    fn layout(&self, index: u32) -> Option<Layout> {
        let mut l = self.layout;
        if index >= self.count
            || l.mem == 0
            || l.size.checked_mul(index as usize + 1)? > self.capacity
        {
            return None;
        }
        l.mem = l.mem.checked_add(l.size * index as usize)?;
        Some(l)
    }
    fn store(&self, index: u32, image: Image) {
        if index >= self.count {
            return;
        }
        let mut entries = lock(&self.images);
        if self.native.load(Ordering::Acquire)
            && let Some(l) = self.layout(index)
        {
            unsafe {
                feo_video_rgba(
                    &image.view(l.h as u16),
                    l.mem as *mut u8,
                    l.w as i32,
                    l.h as i32,
                    l.stride as usize,
                )
            };
        }
        entries.insert(index, image);
    }
}
struct Registry {
    decoders: [Option<Worker>; 16],
    opening: [bool; 16],
    pools: Vec<Arc<Pool>>,
    native: [usize; 256],
    blanks: [Option<Blank>; 32],
}
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    decoders: [const { None }; 16],
    opening: [false; 16],
    pools: Vec::new(),
    native: [0; 256],
    blanks: [const { None }; 32],
});
impl Registry {
    fn pool(&self, key: usize) -> Option<&Arc<Pool>> {
        self.pools.iter().find(|p| Arc::as_ptr(*p) as usize == key)
    }
    fn decoder_index(&self, t: Ptr) -> Option<usize> {
        let key = token(t);
        self.decoders
            .iter()
            .position(|w| w.as_ref().is_some_and(|w| w.decoder.key() == key))
    }
    fn decoder(&self, t: Ptr) -> Option<Arc<Decoder>> {
        let i = self.decoder_index(t)?;
        Some(self.decoders[i].as_ref()?.decoder.clone())
    }
}
fn decoder(t: Ptr) -> Option<Arc<Decoder>> {
    lock(&REGISTRY).decoder(t)
}
fn pool(t: Ptr) -> Option<Arc<Pool>> {
    let r = lock(&REGISTRY);
    r.pool(token(t)).cloned()
}

unsafe extern "C" fn success() -> u32 {
    0
}
unsafe extern "C" fn pref(w: u64, h: u64, fmt: u32, mode: u32) -> Preference {
    Preference {
        w: w as u16,
        h: h as u16,
        fmt,
        mode,
        magic: MAGIC,
        pad: [0; 2],
    }
}
unsafe extern "C" fn poolsize(
    size: *mut usize,
    align: *mut usize,
    p: *const Preference,
    n: u32,
) -> u32 {
    let p = unsafe { p.read_unaligned() };
    unsafe {
        *size = Layout::new(p.w.into(), p.h.into(), 4, 0)
            .size
            .wrapping_mul(n.max(1) as usize);
        *align = PAGE;
    }
    0
}
unsafe extern "C" fn pool_init(t: Ptr, mem: Ptr, size: usize, p: *const Preference, n: u32) -> u32 {
    let p = unsafe { p.read_unaligned() };
    let count = n.max(1);
    let pool = Arc::new(Pool {
        layout: Layout::new(p.w.into(), p.h.into(), 4, mem as usize),
        count,
        capacity: size,
        native: AtomicBool::new(false),
        images: Mutex::new(HashMap::new()),
    });
    let mut r = lock(&REGISTRY);
    set_token(t, Arc::as_ptr(&pool) as usize);
    r.pools.push(pool);
    static ONCE: Once = Once::new();
    ONCE.call_once(||unsafe{dm_log(c"[dm] [codec] image pool %ux%u format %u, tiling or mode %u, %u picture(s): the host keeps the decoded pictures".as_ptr(),p.w as u32,p.h as u32,p.fmt,p.mode,count)});
    0
}
unsafe extern "C" fn pool_mode(
    t: Ptr,
    mem: Ptr,
    size: usize,
    p: *const Preference,
    n: u32,
    _: u32,
) -> u32 {
    unsafe { pool_init(t, mem, size, p, n) }
}
unsafe extern "C" fn poolfin(t: Ptr) {
    let mut r = lock(&REGISTRY);
    let key = token(t);
    let Some(index) = r.pools.iter().position(|p| Arc::as_ptr(p) as usize == key) else {
        return;
    };
    // A registered buffer outlives its pool. Keep its place in both queues.
    for worker in r.decoders.iter().flatten() {
        for b in &mut lock(&worker.decoder.queue).buffers {
            if b.pool
                .as_ref()
                .is_some_and(|p| Arc::as_ptr(p) as usize == key)
            {
                b.pool = None;
            }
        }
    }
    for slot in r.native.iter_mut().filter(|v| **v == key) {
        *slot = 0;
    }
    r.pools.swap_remove(index);
    set_token(t, 0);
}
unsafe extern "C" fn native(t: Ptr, i: u32) -> u32 {
    let mut r = lock(&REGISTRY);
    let key = token(t);
    let Some(pool) = r.pool(key) else { return 0 };
    if i >= pool.count {
        return 0;
    }
    let Some(k) = r
        .native
        .iter()
        .position(|&v| v == key)
        .or_else(|| r.native.iter().position(|&v| v == 0))
    else {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            dm_log(c"[dm] [RED] nn::codec: more than 256 pools with native images".as_ptr())
        });
        return 0;
    };
    pool.native.store(true, Ordering::Release);
    r.native[k] = key;
    ((k as u32 + 1) << 8) | i
}
#[unsafe(no_mangle)]
extern "C" fn dm_native_image_blank(w: u32, h: u32) -> u32 {
    let mut layout = Layout::new(w, h, 16, 0);
    if layout.size == 0 {
        return 0;
    }
    layout.mem = unsafe { mmap(null_mut(), layout.size, 3, 0x1002, -1, 0) } as usize;
    if layout.mem == usize::MAX {
        return 0;
    }
    let blank = Blank(layout);
    let mut r = lock(&REGISTRY);
    let Some(i) = r.blanks.iter().position(Option::is_none) else {
        unsafe { dm_log(c"[dm] [RED] native images: more than 32 blank images".as_ptr()) };
        return 0;
    };
    r.blanks[i] = Some(blank);
    BLANK | (i as u32 + 1)
}
#[unsafe(no_mangle)]
extern "C" fn dm_native_image_blank_free(handle: u32) {
    if handle & BLANK != 0
        && let Some(slot) = lock(&REGISTRY)
            .blanks
            .get_mut((handle & !BLANK).wrapping_sub(1) as usize)
    {
        *slot = None
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_native_image(
    handle: u32,
    mem: *mut *mut u8,
    size: *mut usize,
    w: *mut u32,
    h: *mut u32,
    stride: *mut u32,
) -> i32 {
    let r = lock(&REGISTRY);
    let l = if handle & BLANK != 0 {
        r.blanks
            .get((handle & !BLANK).wrapping_sub(1) as usize)
            .and_then(Option::as_ref)
            .map(|b| b.0)
    } else {
        r.native
            .get((handle >> 8).wrapping_sub(1) as usize)
            .and_then(|&k| r.pool(k))
            .and_then(|p| p.layout(handle & 255))
    };
    let Some(l) = l else { return 0 };
    unsafe {
        *mem = l.mem as *mut u8;
        *size = l.size;
        *w = l.w;
        *h = l.h;
        *stride = l.stride;
    }
    1
}
fn fill_bytes(p: *mut u8, v: u8, n: usize) {
    if n != 0 {
        unsafe { p.write_bytes(v, n) }
    }
}
unsafe extern "C" fn rgbahdr(
    _: Ptr,
    _: u32,
    _: u64,
    _: u64,
    _: u64,
    _: u64,
    dst: *mut u8,
    _: usize,
    n: usize,
) -> u32 {
    static ONCE: Once = Once::new();
    ONCE.call_once(||unsafe{dm_log(c"[dm] [RED] nn::codec::ReadDecoderOutputImageRgbaHdr: HDR pictures are not served, black".as_ptr())});
    fill_bytes(dst, 0, n);
    0
}
unsafe extern "C" fn rgba(
    t: Ptr,
    i: u32,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    dst: *mut u8,
    stride: usize,
    n: usize,
) -> u32 {
    let pool = pool(t);
    let entries = pool.as_ref().map(|p| lock(&p.images));
    let Some(image) = entries.as_ref().and_then(|items| items.get(&i)) else {
        fill_bytes(dst, 0, n);
        return 0;
    };
    if x != 0 || y != 0 || stride != w as usize * 4 || n < stride * h as usize {
        static ONCE: Once = Once::new();
        ONCE.call_once(||unsafe{dm_log(c"[dm] [RED] nn::codec::ReadDecoderOutputImageRgba: region %u,%u stride %llu: only whole tight pictures are served".as_ptr(),x as u32,y as u32,stride)});
        return 0;
    }
    unsafe { feo_video_rgba(&image.view(h), dst, w.into(), h.into(), stride) };
    0
}
unsafe extern "C" fn nv12(
    t: Ptr,
    i: u32,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    yd: *mut u8,
    ys: usize,
    yn: usize,
    uv: *mut u8,
    us: usize,
    un: usize,
) -> u32 {
    let pixels = w as usize * h as usize;
    if x != 0 || y != 0 || ys != w as usize || us != ys || yn < pixels || un < pixels / 2 {
        static ONCE: Once = Once::new();
        ONCE.call_once(||unsafe{dm_log(c"[dm] [RED] nn::codec::ReadDecoderOutputImageNv12: region %u,%u strides %llu / %llu: only whole tight pictures are served".as_ptr(),x as u32,y as u32,ys,us)});
        return 0;
    }
    let pool = pool(t);
    let entries = pool.as_ref().map(|p| lock(&p.images));
    if let Some(image) = entries.as_ref().and_then(|items| items.get(&i)) {
        unsafe { feo_video_nv12(&image.view(h), yd, uv, w.into(), h.into()) };
    } else {
        fill_bytes(yd, 16, yn);
        fill_bytes(uv, 128, un);
    }
    0
}
#[derive(Default)]
struct Buffer {
    pool: Option<Arc<Pool>>,
    index: u32,
    registered: bool,
    filled: bool,
    generation: u32,
    w: u16,
    h: u16,
    ts: i64,
    eos: bool,
}
struct Packet {
    data: Vec<u8>,
    ts: i64,
    eos: bool,
}
struct Frame {
    image: Image,
    ts: i64,
    eos: bool,
}
#[derive(Default)]
struct Times {
    n: u64,
    ns: u64,
    longest: u64,
    late: u64,
}
impl Times {
    fn log(&self, d: &Decoder, what: Text) {
        let avg = self.ns as f64 / 1e6 / self.n.max(1) as f64;
        unsafe {
            dm_log(c"[dm] [codec] %s decoder %u: %s%llu packets decoded in %.2f ms each, %.2f ms the longest; %llu pictures came after their buffer was released".as_ptr(),name(d.codec),d.id,what,self.n,avg,self.longest as f64/1e6,self.late)
        }
    }
}
#[derive(Default)]
struct Queue {
    buffers: [Buffer; BUFFERS],
    fifo: VecDeque<usize>,
    pending: VecDeque<usize>,
    held: VecDeque<Frame>,
    packets: VecDeque<Packet>,
    eos: Option<i64>,
    last: i64,
    quit: bool,
    busy: bool,
    reopen: bool,
    epoch: u32,
    submits: u64,
    pictures: u64,
    current: Times,
    total: Times,
    decode_ns: u64,
}
impl Queue {
    fn sum(&mut self) {
        let s = std::mem::take(&mut self.current);
        self.total.n += s.n;
        self.total.ns = self.total.ns.wrapping_add(s.ns);
        self.total.longest = self.total.longest.max(s.longest);
        self.total.late += s.late;
    }
    fn stat(&mut self, d: &Decoder, ns: u64) {
        self.current.n += 1;
        self.current.ns = self.current.ns.wrapping_add(ns);
        self.current.longest = self.current.longest.max(ns);
        if self.current.n >= 600 {
            if self.current.late > self.buffers.iter().filter(|b| b.registered).count() as u64 {
                self.current
                    .log(d, c"the decoder is behind the movie: of the last ".as_ptr());
            }
            self.sum();
        }
    }
    fn load(&self) -> usize {
        self.held.len() + self.packets.len() + usize::from(self.busy)
    }
    fn ready(&self, d: &Decoder, before: usize, took: bool) {
        if self.load() >= READY {
            clear(d.event)
        } else if took || before >= READY {
            signal(d.event)
        }
    }
    fn enqueue(&mut self, d: &Decoder, i: usize, register: bool) {
        let b = &mut self.buffers[i];
        b.generation = b.generation.wrapping_add(1);
        b.filled = false;
        self.pending.retain(|&v| v != i);
        self.pending.push_back(i);
        if register {
            self.fifo.retain(|&v| v != i)
        }
        if self.fifo.len() < 8 {
            self.fifo.push_back(i)
        } else {
            let action = if register { c"register" } else { c"release" };
            unsafe {
                dm_log(
                    c"[dm] [RED] nn::codec: acquirable queue full at %s %u".as_ptr(),
                    action.as_ptr(),
                    i as u32,
                )
            };
        }
        let before = self.load();
        self.fill(d, false);
        self.ready(d, before, false);
    }
    fn fill(&mut self, d: &Decoder, decoded: bool) {
        let had = self.held.len();
        while (!self.held.is_empty() || self.eos.is_some())
            && let Some(i) = self.pending.pop_front()
        {
            let b = &mut self.buffers[i];
            if let Some(frame) = self.held.pop_front() {
                b.w = frame.image.w as u16;
                b.h = frame.image.h as u16;
                b.ts = frame.ts;
                self.last = b.ts;
                b.eos = frame.eos;
                if let Some(pool) = &b.pool {
                    pool.store(b.index, frame.image);
                }
                if self.pictures == 0 {
                    unsafe {
                        dm_log(
                            c"[dm] [codec] %s decoder %u: first picture %ux%u into buffer %u"
                                .as_ptr(),
                            name(d.codec),
                            d.id,
                            b.w as u32,
                            b.h as u32,
                            i as u32,
                        )
                    };
                }
                self.pictures += 1;
                unsafe {
                    dm_movie_picture(
                        d.ptr(),
                        c"nn::codec".as_ptr(),
                        b.ts,
                        0,
                        if decoded { self.decode_ns } else { 0 },
                    )
                };
                self.current.late += u64::from(decoded);
            } else {
                // A negative EOS timestamp must not precede the last picture.
                b.w = 0;
                b.h = 0;
                b.ts = self.eos.take().unwrap().max(self.last);
                b.eos = true;
            }
            if b.eos {
                unsafe {
                    dm_log(
                        c"[dm] [codec] %s decoder %u: end of stream after %llu pictures".as_ptr(),
                        name(d.codec),
                        d.id,
                        self.pictures,
                    )
                };
            }
            b.filled = true;
            fire(d.id, i as u32, b.generation);
        }
        if had >= HOLD && self.held.len() < HOLD {
            d.work.notify_one()
        }
    }
}
struct Decoder {
    id: u32,
    codec: u8,
    w: u16,
    h: u16,
    event: usize,
    csd: Vec<u8>,
    control: AtomicI32,
    queue: Mutex<Queue>,
    work: Condvar,
}
struct Worker {
    decoder: Arc<Decoder>,
    thread: JoinHandle<Backend>,
}
impl Decoder {
    fn ptr(&self) -> *const c_void {
        ptr::from_ref(self).cast()
    }
    fn key(&self) -> usize {
        self.ptr() as usize
    }
    fn control(&self) -> Ptr {
        self.control.as_ptr().cast()
    }
    fn stop(&self) {
        lock(&self.queue).quit = true;
        self.work.notify_one();
    }
    fn wait<'a>(&self, q: MutexGuard<'a, Queue>) -> MutexGuard<'a, Queue> {
        self.work.wait(q).unwrap_or_else(|e| e.into_inner())
    }
    fn run(&self, mut backend: Backend) -> Backend {
        unsafe { dm_host_helper_qos(0x19) }; // QOS_CLASS_USER_INITIATED
        let mut q = lock(&self.queue);
        loop {
            while !q.quit && (q.packets.is_empty() || q.held.len() >= HOLD) {
                q = self.wait(q);
            }
            if q.quit {
                break;
            }
            let packet = q.packets.pop_front().unwrap();
            let mut out = Output {
                d: self,
                epoch: q.epoch,
                last: None,
                stop: false,
                waited: 0,
            };
            let reopen = std::mem::take(&mut q.reopen);
            q.busy = true;
            if reopen {
                unsafe { movie_vt_continue(self.control()) }
            }
            drop(q);
            if reopen {
                backend.open(self)
            }
            let start = unsafe { now_ns() };
            backend.decode(&packet, &mut out);
            let ns = unsafe { now_ns() }
                .wrapping_sub(start)
                .wrapping_sub(out.waited);
            drop(packet.data);
            q = lock(&self.queue);
            if out.last.is_some() {
                q = out.room(q)
            }
            let before = q.load();
            q.busy = false;
            q.decode_ns = ns;
            if q.quit {
                break;
            }
            if q.epoch == out.epoch {
                if let Some(mut frame) = out.last {
                    frame.eos = packet.eos;
                    q.held.push_back(frame);
                } else if packet.eos {
                    q.eos = Some(packet.ts)
                }
                q.fill(self, true);
            }
            q.ready(self, before, false);
            q.stat(self, ns);
        }
        backend
    }
}
// Delay one frame per packet until the EOS bit can be assigned to its last
// picture. A multi-frame decode can wait for a release without losing frames.
struct Output<'a> {
    d: &'a Decoder,
    epoch: u32,
    last: Option<Frame>,
    stop: bool,
    waited: u64,
}
impl Output<'_> {
    fn room<'a>(&mut self, mut q: MutexGuard<'a, Queue>) -> MutexGuard<'a, Queue> {
        let full = |q: &Queue| q.held.len() >= HOLD && !q.quit && q.epoch == self.epoch;
        if full(&q) {
            let start = unsafe { now_ns() };
            while full(&q) {
                q = self.d.wait(q)
            }
            self.waited += unsafe { now_ns() }.wrapping_sub(start);
        }
        q
    }
    fn put(&mut self, image: Option<Image>, ts: i64) {
        let Some(image) = image else { return };
        if let Some(frame) = self.last.replace(Frame {
            image,
            ts,
            eos: false,
        }) {
            let mut q = self.room(lock(&self.d.queue));
            if q.quit || self.epoch != q.epoch {
                self.stop = true
            } else {
                q.held.push_back(frame);
                q.fill(self.d, true);
            }
        }
    }
}

// The pinned 64-bit vpx_codec_ctx_t occupies seven machine words. Keep it
// stationary across worker handoff. The C comparison checks this ABI.
enum Backend {
    Vpx(Box<[usize; 7]>, bool),
    Avc(Ptr),
    Av1(Ptr),
}
// SAFETY: the initializing thread transfers exclusive ownership to its
// worker, which returns it for destruction only when joined.
unsafe impl Send for Backend {}
impl Drop for Backend {
    fn drop(&mut self) {
        unsafe {
            match self {
                Self::Vpx(ctx, true) => {
                    vpx_codec_destroy(ctx.as_mut_ptr().cast());
                }
                Self::Avc(a) if !a.is_null() => mavc_free(*a),
                Self::Av1(a) if !a.is_null() => mav1_free(*a),
                _ => {}
            }
        }
    }
}
impl Backend {
    fn open(&mut self, d: &Decoder) {
        unsafe {
            match self {
                Self::Av1(a) => {
                    if a.is_null() {
                        *a = mav1_new(d.control())
                    } else {
                        mav1_reset(*a)
                    }
                }
                Self::Avc(a) => {
                    if a.is_null() {
                        *a = mavc_new(d.control())
                    } else {
                        mavc_drop(*a)
                    }
                    if !d.csd.is_empty() {
                        mavc_param_sets(*a, d.csd.as_ptr(), d.csd.len())
                    }
                }
                Self::Vpx(ctx, ok) => {
                    let ctx = ctx.as_mut_ptr().cast();
                    if *ok {
                        vpx_codec_destroy(ctx);
                    }
                    *ok = md_vpx_open(ctx, (d.codec == VP9).into(), d.w.into(), d.h.into()) == 0;
                    if !*ok {
                        dm_log(
                            c"[dm] [RED] nn::codec %s decoder: libvpx init failed".as_ptr(),
                            name(d.codec),
                        )
                    }
                }
            }
        }
    }
    fn decode(&mut self, p: &Packet, out: &mut Output<'_>) {
        let (data, n) = (p.data.as_ptr(), p.data.len());
        unsafe {
            match self {
                Self::Avc(a) if !a.is_null() => {
                    static ERRORS: AtomicU32 = AtomicU32::new(0);
                    if n > 0
                        && mavc_decode(*a, data, n as i32, p.ts / 1000) < 0
                        && ERRORS.fetch_add(1, Ordering::Relaxed) < 4
                    {
                        let b: [u32; 8] = std::array::from_fn(|i| {
                            p.data.get(i).copied().unwrap_or_default().into()
                        });
                        dm_log(c"[dm] [RED] nn::codec H.264: VideoToolbox could not decode a packet (%llu bytes: %02x %02x %02x %02x %02x %02x %02x %02x)".as_ptr(),n,b[0],b[1],b[2],b[3],b[4],b[5],b[6],b[7]);
                    }
                    let mut pic = Nv12::default();
                    while !out.stop && mavc_take_picture(*a, p.eos.into(), &mut pic) == 1 {
                        out.put(Image::nv12(&pic, false), pic.ts.wrapping_mul(1000));
                    }
                }
                Self::Av1(a) => {
                    let mut pic = Nv12::default();
                    let mut result = if n != 0 {
                        mav1_decode(*a, data, n, p.ts, &mut pic)
                    } else {
                        0
                    };
                    while result == 1 && !out.stop {
                        out.put(Image::nv12(&pic, pic.full != 0), pic.ts);
                        result = mav1_next(*a, 0, &mut pic);
                    }
                    // dav1d can have several delayed pictures. Once a drain
                    // starts it must finish even if another packet arrives.
                    if !out.stop && (p.eos || lock(&out.d.queue).packets.is_empty()) {
                        while mav1_next(*a, 1, &mut pic) == 1 {
                            if !out.stop {
                                out.put(Image::nv12(&pic, pic.full != 0), pic.ts)
                            }
                        }
                    }
                }
                Self::Vpx(ctx, true) if n != 0 => {
                    let ctx = ctx.as_mut_ptr().cast();
                    static ERRORS: AtomicU32 = AtomicU32::new(0);
                    if vpx_codec_decode(ctx, data, n as u32, null_mut(), 0) != 0
                        && ERRORS.fetch_add(1, Ordering::Relaxed) < 4
                    {
                        let detail = vpx_codec_error_detail(ctx);
                        dm_log(
                            c"[dm] [RED] nn::codec %s: %s (%s)".as_ptr(),
                            name(out.d.codec),
                            vpx_codec_error(ctx),
                            if detail.is_null() {
                                c"".as_ptr()
                            } else {
                                detail
                            },
                        );
                    }
                    let mut it = null_mut();
                    while let Some(src) = vpx_codec_get_frame(ctx, &mut it)
                        .cast::<VpxFrame>()
                        .as_ref()
                    {
                        if out.stop {
                            break;
                        }
                        out.put(Image::vpx(src), p.ts);
                    }
                }
                _ => {}
            }
        }
    }
}
unsafe extern "C" fn work(size: *mut usize, align: *mut usize, _: usize, _: u16, _: u16) -> u32 {
    unsafe {
        *size = 4096;
        *align = 4096;
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn initialize(
    t: Ptr,
    codec: u8,
    w: u64,
    h: u64,
    input: u32,
    output: u32,
    data: *const u8,
    n: usize,
) -> u32 {
    let csd = if codec == H264 && !data.is_null() && (1..1 << 20).contains(&n) {
        unsafe { std::slice::from_raw_parts(data, n) }.to_vec()
    } else {
        Vec::new()
    };
    // Reserve a slot, then release the lock before calling the SDK's
    // event constructor, which can itself enter host services.
    let i = {
        let mut r = lock(&REGISTRY);
        let Some(i) = (0..r.decoders.len()).find(|&i| !r.opening[i] && r.decoders[i].is_none())
        else {
            fatal(c"nn::codec: more than 16 video decoders".as_ptr())
        };
        r.opening[i] = true;
        i
    };
    let d = Arc::new(Decoder {
        id: i as u32 + 1,
        codec,
        w: w as u16,
        h: h as u16,
        event: t.wrapping_byte_add(0x100) as usize,
        csd,
        control: AtomicI32::new(0),
        queue: Mutex::new(Queue::default()),
        work: Condvar::new(),
    });
    let mut backend = match codec {
        AV1 => Backend::Av1(null_mut()),
        H264 => Backend::Avc(null_mut()),
        _ => Backend::Vpx(Box::default(), false),
    };
    backend.open(&d);
    let which = match backend {
        Backend::Av1(a) => unsafe { mav1_backend(a) },
        Backend::Avc(_) => c"VideoToolbox".as_ptr(),
        _ => c"libvpx".as_ptr(),
    };
    unsafe { hle_bind_system_event(d.event as Ptr, 0) }
    signal(d.event);
    let decoder = d.clone();
    let thread = Builder::new()
        .name("dm codec video".into())
        .stack_size(1 << 20)
        .spawn(move || decoder.run(backend))
        .unwrap_or_else(|_| fatal(c"nn::codec: cannot start a video decoder's thread".as_ptr()));
    let sets = if d.csd.is_empty() {
        c""
    } else {
        c", with parameter sets"
    };
    unsafe {
        dm_log(c"[dm] [codec] %s decoder %u: %ux%u, input format %u, output format %u%s (%s on the host)".as_ptr(),name(codec),d.id,d.w as u32,d.h as u32,input,output,sets.as_ptr(),which)
    }
    let mut r = lock(&REGISTRY);
    r.opening[i] = false;
    set_token(t, d.key());
    r.decoders[i] = Some(Worker { decoder: d, thread });
    0
}
// The guest gives every stacked argument a full word. Use u64 even for
// narrow values after x7, and mask the high bits on guest dimensions.
// Only H.264 supplies trailing parameter sets. Do not read absent slots.
macro_rules! initializers {
    ($init:ident,$init2:ident,$tm:ident,$rm:ident,$rm19:ident $(,$data:ident,$len:ident)?)=>{
        unsafe extern "C" fn $init<const C:u8>(t:Ptr,_:Ptr,_:usize,_:usize,w:u64,h:u64,_:u32,input:u32,out:u64 $(,$data:*const u8,$len:usize)?)->u32{
            initialize(t,C,w,h,input,out as u32,initializers!(@ptr $($data)?),initializers!(@len $($len)?))
        }
        unsafe extern "C" fn $init2<const C:u8>(t:Ptr,_:usize,w:u64,h:u64,_:u32,input:u32,out:u32 $(,$data:*const u8,$len:usize)?)->u32{
            initialize(t,C,w,h,input,out,initializers!(@ptr $($data)?),initializers!(@len $($len)?))
        }
        unsafe extern "C" fn $tm<const C:u8>(t:Ptr,_:Ptr,_:usize,_:usize,w:u64,h:u64,_:u32,input:u32,out:u64,_:u64 $(,$data:*const u8,$len:usize)?)->u32{
            initialize(t,C,w,h,input,out as u32,initializers!(@ptr $($data)?),initializers!(@len $($len)?))
        }
        unsafe extern "C" fn $rm<const C:u8>(t:Ptr,_:usize,w:u64,h:u64,_:u32,input:u32,out:u32,_:u32 $(,$data:*const u8,$len:usize)?)->u32{
            initialize(t,C,w,h,input,out,initializers!(@ptr $($data)?),initializers!(@len $($len)?))
        }
        unsafe extern "C" fn $rm19<const C:u8>(t:Ptr,_:usize,_:usize,w:u64,h:u64,_:u32,input:u32,out:u32 $(,$data:*const u8,$len:usize)?)->u32{
            initialize(t,C,w,h,input,out,initializers!(@ptr $($data)?),initializers!(@len $($len)?))
        }
    };
    (@ptr)=>{ptr::null()};(@len)=>{0};
    (@ptr $p:ident)=>{$p};(@len $n:ident)=>{$n};
}
initializers!(init, init2, tm, rm, rm19);
initializers!(avc_init, avc_init2, avc_tm, avc_rm, avc_rm19, csd, len);

unsafe extern "C" fn finalize(t: Ptr) -> u32 {
    let Worker { decoder: d, thread } = {
        let mut r = lock(&REGISTRY);
        let Some(i) = r.decoder_index(t) else {
            return 0;
        };
        set_token(t, 0);
        let worker = r.decoders[i].take().unwrap();
        worker.decoder.stop();
        worker
    };
    unsafe { movie_vt_cancel(d.control()) }
    let backend = blocked(|| thread.join());
    unsafe { dm_movie_stopped(d.ptr()) };
    {
        let mut q = lock(&d.queue);
        q.sum();
        if q.total.n != 0 {
            q.total.log(&d, c"".as_ptr())
        }
    }
    drop(backend);
    destroy_event(d.event as Ptr);
    0
}
unsafe extern "C" fn register(t: Ptr, i: u32, p: Ptr, index: u32) -> u32 {
    let r = lock(&REGISTRY);
    let Some(d) = r.decoder(t).filter(|_| i < BUFFERS as u32) else {
        unsafe {
            dm_log(
                c"[dm] [RED] nn::codec::Register…DecoderBuffer index %u".as_ptr(),
                i,
            )
        }
        return INVALID;
    };
    let mut q = lock(&d.queue);
    let b = &mut q.buffers[i as usize];
    b.pool = r.pool(token(p)).cloned();
    b.index = index;
    b.registered = true;
    q.enqueue(&d, i as usize, true);
    0
}
unsafe extern "C" fn unregister(t: Ptr, index: u32) -> u32 {
    let Some(d) = decoder(t) else { return INVALID };
    let mut q = lock(&d.queue);
    let i = index as usize;
    let Some(b) = q.buffers.get_mut(i) else {
        return INVALID;
    };
    b.pool = None;
    b.registered = false;
    b.filled = false;
    b.generation = b.generation.wrapping_add(1);
    q.pending.retain(|&v| v != i);
    q.fifo.retain(|&v| v != i);
    0
}
unsafe extern "C" fn reset<const STOP: bool>(t: Ptr) -> u32 {
    let Some(d) = decoder(t) else { return 0 };
    let mut q = lock(&d.queue);
    if STOP {
        unsafe { dm_movie_stopped(d.ptr()) }
    }
    q.packets.clear();
    q.held.clear();
    q.eos = None;
    q.last = 0;
    q.epoch = q.epoch.wrapping_add(1);
    q.reopen = true;
    unsafe { movie_vt_cancel(d.control()) }
    q.sum();
    d.work.notify_one();
    signal(d.event);
    0
}
unsafe extern "C" fn start(t: Ptr) -> u32 {
    let Some(d) = decoder(t) else { return INVALID };
    let q = lock(&d.queue);
    if q.load() < READY {
        signal(d.event)
    }
    0
}
unsafe extern "C" fn ev22(t: Ptr) -> Ptr {
    decoder(t).map_or(null_mut(), |d| d.event as Ptr)
}
unsafe extern "C" fn event(out: *mut Ptr, t: Ptr) -> u32 {
    let ev = unsafe { ev22(t) };
    unsafe { *out = ev };
    if ev.is_null() { INVALID } else { 0 }
}
unsafe extern "C" fn submit(
    out: *mut u64,
    t: Ptr,
    data: *const u8,
    size: usize,
    ts: i64,
    eos: bool,
) -> u32 {
    let Some(d) = decoder(t) else { return INVALID };
    let mut q = lock(&d.queue);
    let mut copy = Vec::new();
    if q.load() >= HOLD || copy.try_reserve_exact(size).is_err() {
        static BUSIES: AtomicU32 = AtomicU32::new(0);
        if BUSIES.fetch_add(1, Ordering::Relaxed) < 4 {
            unsafe {
                dm_log(c"[dm] nn::codec %s: busy (result 3603), a packet refused with %d pictures waiting for a released buffer and %u packets to decode".as_ptr(),name(d.codec),q.held.len() as i32,q.packets.len() as u32+u32::from(q.busy))
            }
        }
        clear(d.event);
        return BUSY;
    }
    if size != 0 {
        copy.extend_from_slice(unsafe { std::slice::from_raw_parts(data, size) })
    }
    q.packets.push_back(Packet {
        data: copy,
        ts,
        eos,
    });
    q.submits = q.submits.wrapping_add(1);
    unsafe { *out = q.submits };
    q.ready(&d, 0, true);
    d.work.notify_one();
    0
}
unsafe extern "C" fn encrypted() -> u32 {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        dm_log(
            c"[dm] [RED] nn::codec: an encrypted input buffer: protected streams are not served"
                .as_ptr(),
        )
    });
    INVALID
}
unsafe extern "C" fn acquire(index: *mut u32, s: *mut Handle, t: Ptr) -> u32 {
    let Some(d) = decoder(t) else { return INVALID };
    let mut q = lock(&d.queue);
    let Some(i) = q.fifo.pop_front() else {
        return NONE;
    };
    unsafe {
        *index = i as u32;
        s.write_unaligned(Handle {
            magic: SYNC,
            dec: d.id,
            idx: i as u32,
            generation: q.buffers[i].generation,
        });
    }
    0
}
unsafe extern "C" fn release(t: Ptr, i: u32, _: Handle) {
    if let Some(d) = decoder(t) {
        let mut q = lock(&d.queue);
        if q.buffers.get(i as usize).is_some_and(|b| b.registered) {
            q.enqueue(&d, i as usize, false);
            return;
        }
    }
    unsafe {
        dm_log(
            c"[dm] [RED] nn::codec::Release…DecoderOutputBuffer index %u".as_ptr(),
            i,
        )
    }
}
unsafe extern "C" fn props(
    w: *mut u16,
    h: *mut u16,
    cw: *mut u16,
    ch: *mut u16,
    ts: *mut i64,
    eos: *mut bool,
    t: Ptr,
    i: u32,
) -> u32 {
    let Some(d) = decoder(t) else { return INVALID };
    let q = lock(&d.queue);
    let Some(b) = q.buffers.get(i as usize) else {
        return INVALID;
    };
    if !b.filled {
        return NONE;
    }
    unsafe {
        *cw = b.w;
        *w = b.w;
        *ch = b.h;
        *h = b.h;
        *ts = b.ts;
        *eos = b.eos;
    }
    0
}
unsafe extern "C" fn props19(
    w: *mut u16,
    h: *mut u16,
    cw: *mut u16,
    ch: *mut u16,
    cs: *mut u32,
    ts: *mut i64,
    eos: *mut bool,
    t: Ptr,
    i: u64,
) -> u32 {
    unsafe {
        *cs = 0;
        props(w, h, cw, ch, ts, eos, t, i as u32)
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_codec_video_stop_all() {
    for w in lock(&REGISTRY).decoders.iter().flatten() {
        w.decoder.stop();
    }
}
#[unsafe(no_mangle)]
extern "C" fn dm_codec_video_teardown_post() {
    let workers = {
        let mut r = lock(&REGISTRY);
        r.native.fill(0);
        std::mem::take(&mut r.decoders)
    };
    for Worker { decoder, thread } in workers.into_iter().flatten() {
        decoder.stop();
        unsafe { movie_vt_cancel(decoder.control()) };
        let _ = thread.join();
    }
    // Guest storage is no longer accessible here. Drop host allocations
    // without going through SDK destruction or rewriting guest tokens.
    let mut r = lock(&REGISTRY);
    r.pools.clear();
    r.blanks.fill_with(|| None);
    lock(&EVENTS).fill(0);
}

// Naked branches preserve x8 for indirect Preference returns and x0..x7
// for the guest ABI. Stacked arguments occupy 8-byte slots rounded to 16.
macro_rules! entry {
    ($function:path,$name:expr,$why:expr)=>{
        {
            #[unsafe(naked)]
            unsafe extern "C" fn shim(){
                core::arch::naked_asm!(
                    "adrp x16, {func}@PAGE","add x16, x16, {func}@PAGEOFF","b {enter}",
                    func=sym $function,enter=sym dm_bigstack_enter,
                )
            }
            Entry::new($name,shim as *const c_void,$why)
        }
    };
    ($function:path,$name:expr,$why:expr,$bytes:literal)=>{
        {
            const _:()=assert!(matches!($bytes,16|32));
            #[unsafe(naked)]
            unsafe extern "C" fn shim(){
                core::arch::naked_asm!(
                    "adrp x16, {func}@PAGE","add x16, x16, {func}@PAGEOFF","mov x17, #{bytes}","b {enter}",
                    func=sym $function,bytes=const $bytes,enter=sym dm_bigstack_enter_n,
                )
            }
            Entry::new($name,shim as *const c_void,$why)
        }
    };
}
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
#[rustfmt::skip]
static feo_codec_video_services:[Entry;101]=[
    entry!(success, c"_ZN2nn5codec5video10InitializeEv", c"the decoder service is the host's (hle_codec_video.c)"),
    entry!(success, c"_ZN2nn5codec5video8FinalizeEv", c"the decoder service is the host's"),
    entry!(pref, c"_ZN2nn5codec25MakeDecodeImagePreferenceEttNS0_24VideoDecoderOutputFormatENS0_9CodecModeE", c"the preference only carries the size and format to the host's pool"),
    entry!(pref, c"_ZN2nn5codec25MakeDecodeImagePreferenceEttNS0_24VideoDecoderOutputFormatENS0_15ImageTilingModeE", c"the preference only carries the size and format to the host's pool (SDK 22's name)"),
    entry!(poolsize, c"_ZN2nn5codec31CalculateDecoderImagePoolBufferEPmS1_RKNS0_27VideoDecoderImagePreferenceEj", c"pool memory: room for RGBA pictures (a native image's texture is made over it; otherwise the host keeps its own copies)"),
    entry!(pool_mode, c"_ZN2nn5codec26InitializeDecoderImagePoolEPNS0_25VideoDecoderImagePoolTypeEPvmRKNS0_27VideoDecoderImagePreferenceEjNS0_9CodecModeE", c"a host pool of decoded pictures"),
    entry!(pool_init, c"_ZN2nn5codec26InitializeDecoderImagePoolEPNS0_25VideoDecoderImagePoolTypeEPvmRKNS0_27VideoDecoderImagePreferenceEj", c"a host pool of decoded pictures (SDK 22's name)"),
    entry!(poolfin, c"_ZN2nn5codec24FinalizeDecoderImagePoolEPNS0_25VideoDecoderImagePoolTypeE", c"frees the host pool"),
    entry!(native, c"_ZN2nn5codec36GetDecoderImagePoolNativeImageHandleEPKNS0_25VideoDecoderImagePoolTypeEj", c"a handle the host's nvnNativeImage knows; the pool keeps its pictures as RGBA from now on"),
    entry!(rgbahdr, c"_ZN2nn5codec29ReadDecoderOutputImageRgbaHdrEPKNS0_25VideoDecoderImagePoolTypeEjttttPvmm", c"HDR pictures are not served: black", 16),
    entry!(rgba, c"_ZN2nn5codec26ReadDecoderOutputImageRgbaEPKNS0_25VideoDecoderImagePoolTypeEjttttPvmm", c"converts the host's picture (md_rgba)", 16),
    entry!(nv12, c"_ZN2nn5codec26ReadDecoderOutputImageNv12EPKNS0_25VideoDecoderImagePoolTypeEjttttPvmmS4_mm", c"converts the host's picture (md_nv12)", 32),
    entry!(work, c"_ZN2nn5codec29CalculateVp9DecoderWorkBufferEPmS1_mtt", c"the host decoder needs no work memory"),
    entry!(init::<VP9>, c"_ZN2nn5codec20InitializeVp9DecoderEPNS0_14Vp9DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host", 16),
    entry!(init2::<VP9>, c"_ZN2nn5codec20InitializeVp9DecoderEPNS0_14Vp9DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host"),
    entry!(finalize, c"_ZN2nn5codec18FinalizeVp9DecoderEPNS0_14Vp9DecoderTypeE", c"frees the host decoder"),
    entry!(register, c"_ZN2nn5codec24RegisterVp9DecoderBufferEPNS0_14Vp9DecoderTypeEjPNS0_25VideoDecoderImagePoolTypeEj", c"a buffer of the host decoder, acquirable at once"),
    entry!(unregister, c"_ZN2nn5codec26UnregisterVp9DecoderBufferEPNS0_14Vp9DecoderTypeEj", c"the buffer leaves the host decoder"),
    entry!(start, c"_ZN2nn5codec15StartVp9DecoderEPNS0_14Vp9DecoderTypeE", c"the host decoder takes packets from here on"),
    entry!(reset::<true>, c"_ZN2nn5codec14StopVp9DecoderEPNS0_14Vp9DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(reset::<false>, c"_ZN2nn5codec15FlushVp9DecoderEPNS0_14Vp9DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(event, c"_ZN2nn5codec33GetVp9DecoderSubmissionReadyEventEPPNS_2os15SystemEventTypeEPNS0_14Vp9DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(submit, c"_ZN2nn5codec27SubmitVp9DecoderInputBufferEPmPNS0_14Vp9DecoderTypeEPKvmNS_8TimeSpanEb", c"queues the packet for the host decoder's thread"),
    entry!(encrypted, c"_ZN2nn5codec36SubmitEncryptedVp9DecoderInputBufferEPmPNS0_14Vp9DecoderTypeEPKNS0_18EncryptionPropertyEPKvmNS_8TimeSpanEb", c"protected streams are not served"),
    entry!(acquire, c"_ZN2nn5codec29AcquireVp9DecoderOutputBufferEPjPNS_2gs16NativeSyncHandleEPNS0_14Vp9DecoderTypeE", c"the oldest acquirable buffer and its sync handle"),
    entry!(release, c"_ZN2nn5codec29ReleaseVp9DecoderOutputBufferEPNS0_14Vp9DecoderTypeEjNS_2gs16NativeSyncHandleE", c"the buffer waits for the next picture and is acquirable again"),
    entry!(props, c"_ZN2nn5codec35GetVp9DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_8TimeSpanEPbPNS0_14Vp9DecoderTypeEj", c"the filled buffer's picture size, time and end of stream"),
    entry!(work, c"_ZN2nn5codec29CalculateVp8DecoderWorkBufferEPmS1_mtt", c"the host decoder needs no work memory"),
    entry!(init::<VP8>, c"_ZN2nn5codec20InitializeVp8DecoderEPNS0_14Vp8DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host", 16),
    entry!(init2::<VP8>, c"_ZN2nn5codec20InitializeVp8DecoderEPNS0_14Vp8DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host"),
    entry!(finalize, c"_ZN2nn5codec18FinalizeVp8DecoderEPNS0_14Vp8DecoderTypeE", c"frees the host decoder"),
    entry!(register, c"_ZN2nn5codec24RegisterVp8DecoderBufferEPNS0_14Vp8DecoderTypeEjPNS0_25VideoDecoderImagePoolTypeEj", c"a buffer of the host decoder, acquirable at once"),
    entry!(unregister, c"_ZN2nn5codec26UnregisterVp8DecoderBufferEPNS0_14Vp8DecoderTypeEj", c"the buffer leaves the host decoder"),
    entry!(start, c"_ZN2nn5codec15StartVp8DecoderEPNS0_14Vp8DecoderTypeE", c"the host decoder takes packets from here on"),
    entry!(reset::<true>, c"_ZN2nn5codec14StopVp8DecoderEPNS0_14Vp8DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(reset::<false>, c"_ZN2nn5codec15FlushVp8DecoderEPNS0_14Vp8DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(event, c"_ZN2nn5codec33GetVp8DecoderSubmissionReadyEventEPPNS_2os15SystemEventTypeEPNS0_14Vp8DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(submit, c"_ZN2nn5codec27SubmitVp8DecoderInputBufferEPmPNS0_14Vp8DecoderTypeEPKvmNS_8TimeSpanEb", c"queues the packet for the host decoder's thread"),
    entry!(encrypted, c"_ZN2nn5codec36SubmitEncryptedVp8DecoderInputBufferEPmPNS0_14Vp8DecoderTypeEPKNS0_18EncryptionPropertyEPKvmNS_8TimeSpanEb", c"protected streams are not served"),
    entry!(acquire, c"_ZN2nn5codec29AcquireVp8DecoderOutputBufferEPjPNS_2gs16NativeSyncHandleEPNS0_14Vp8DecoderTypeE", c"the oldest acquirable buffer and its sync handle"),
    entry!(release, c"_ZN2nn5codec29ReleaseVp8DecoderOutputBufferEPNS0_14Vp8DecoderTypeEjNS_2gs16NativeSyncHandleE", c"the buffer waits for the next picture and is acquirable again"),
    entry!(props, c"_ZN2nn5codec35GetVp8DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_8TimeSpanEPbPNS0_14Vp8DecoderTypeEj", c"the filled buffer's picture size, time and end of stream"),
    entry!(work, c"_ZN2nn5codec30CalculateH264DecoderWorkBufferEPmS1_mtt", c"the host decoder needs no work memory"),
    entry!(avc_init::<H264>, c"_ZN2nn5codec21InitializeH264DecoderEPNS0_15H264DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatEPKvm", c"decoded on the host", 32),
    entry!(avc_init2::<H264>, c"_ZN2nn5codec21InitializeH264DecoderEPNS0_15H264DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatEPKvm", c"decoded on the host", 16),
    entry!(finalize, c"_ZN2nn5codec19FinalizeH264DecoderEPNS0_15H264DecoderTypeE", c"frees the host decoder"),
    entry!(register, c"_ZN2nn5codec25RegisterH264DecoderBufferEPNS0_15H264DecoderTypeEjPNS0_25VideoDecoderImagePoolTypeEj", c"a buffer of the host decoder, acquirable at once"),
    entry!(unregister, c"_ZN2nn5codec27UnregisterH264DecoderBufferEPNS0_15H264DecoderTypeEj", c"the buffer leaves the host decoder"),
    entry!(start, c"_ZN2nn5codec16StartH264DecoderEPNS0_15H264DecoderTypeE", c"the host decoder takes packets from here on"),
    entry!(reset::<true>, c"_ZN2nn5codec15StopH264DecoderEPNS0_15H264DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(reset::<false>, c"_ZN2nn5codec16FlushH264DecoderEPNS0_15H264DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(event, c"_ZN2nn5codec34GetH264DecoderSubmissionReadyEventEPPNS_2os15SystemEventTypeEPNS0_15H264DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(submit, c"_ZN2nn5codec28SubmitH264DecoderInputBufferEPmPNS0_15H264DecoderTypeEPKvmNS_8TimeSpanEb", c"queues the packet for the host decoder's thread"),
    entry!(encrypted, c"_ZN2nn5codec37SubmitEncryptedH264DecoderInputBufferEPmPNS0_15H264DecoderTypeEPKNS0_18EncryptionPropertyEPKvmNS_8TimeSpanEb", c"protected streams are not served"),
    entry!(acquire, c"_ZN2nn5codec30AcquireH264DecoderOutputBufferEPjPNS_2gs16NativeSyncHandleEPNS0_15H264DecoderTypeE", c"the oldest acquirable buffer and its sync handle"),
    entry!(release, c"_ZN2nn5codec30ReleaseH264DecoderOutputBufferEPNS0_15H264DecoderTypeEjNS_2gs16NativeSyncHandleE", c"the buffer waits for the next picture and is acquirable again"),
    entry!(props, c"_ZN2nn5codec36GetH264DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_8TimeSpanEPbPNS0_15H264DecoderTypeEj", c"the filled buffer's picture size, time and end of stream"),
    entry!(work, c"_ZN2nn5codec29CalculateAv1DecoderWorkBufferEPmS1_mtt", c"the host decoder needs no work memory"),
    entry!(init::<AV1>, c"_ZN2nn5codec20InitializeAv1DecoderEPNS0_14Av1DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host", 16),
    entry!(init2::<AV1>, c"_ZN2nn5codec20InitializeAv1DecoderEPNS0_14Av1DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host"),
    entry!(finalize, c"_ZN2nn5codec18FinalizeAv1DecoderEPNS0_14Av1DecoderTypeE", c"frees the host decoder"),
    entry!(register, c"_ZN2nn5codec24RegisterAv1DecoderBufferEPNS0_14Av1DecoderTypeEjPNS0_25VideoDecoderImagePoolTypeEj", c"a buffer of the host decoder, acquirable at once"),
    entry!(unregister, c"_ZN2nn5codec26UnregisterAv1DecoderBufferEPNS0_14Av1DecoderTypeEj", c"the buffer leaves the host decoder"),
    entry!(start, c"_ZN2nn5codec15StartAv1DecoderEPNS0_14Av1DecoderTypeE", c"the host decoder takes packets from here on"),
    entry!(reset::<true>, c"_ZN2nn5codec14StopAv1DecoderEPNS0_14Av1DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(reset::<false>, c"_ZN2nn5codec15FlushAv1DecoderEPNS0_14Av1DecoderTypeE", c"drops undecoded packets and undelivered pictures"),
    entry!(event, c"_ZN2nn5codec33GetAv1DecoderSubmissionReadyEventEPPNS_2os15SystemEventTypeEPNS0_14Av1DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(submit, c"_ZN2nn5codec27SubmitAv1DecoderInputBufferEPmPNS0_14Av1DecoderTypeEPKvmNS_8TimeSpanEb", c"queues the packet for the host decoder's thread"),
    entry!(encrypted, c"_ZN2nn5codec36SubmitEncryptedAv1DecoderInputBufferEPmPNS0_14Av1DecoderTypeEPKNS0_18EncryptionPropertyEPKvmNS_8TimeSpanEb", c"protected streams are not served"),
    entry!(acquire, c"_ZN2nn5codec29AcquireAv1DecoderOutputBufferEPjPNS_2gs16NativeSyncHandleEPNS0_14Av1DecoderTypeE", c"the oldest acquirable buffer and its sync handle"),
    entry!(release, c"_ZN2nn5codec29ReleaseAv1DecoderOutputBufferEPNS0_14Av1DecoderTypeEjNS_2gs16NativeSyncHandleE", c"the buffer waits for the next picture and is acquirable again"),
    entry!(props, c"_ZN2nn5codec35GetAv1DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_8TimeSpanEPbPNS0_14Av1DecoderTypeEj", c"the filled buffer's picture size, time and end of stream"),
    entry!(avc_tm::<H264>, c"_ZN2nn5codec21InitializeH264DecoderEPNS0_15H264DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeEPKvm", c"decoded with VideoToolbox on the host", 32),
    entry!(tm::<VP9>, c"_ZN2nn5codec36InitializeVp9DecoderByTransferMemoryEPNS0_14Vp9DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeE", c"decoded on the host", 16),
    entry!(rm::<VP9>, c"_ZN2nn5codec34InitializeVp9DecoderByRemoteMemoryEPNS0_14Vp9DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeE", c"decoded on the host"),
    entry!(ev22, c"_ZN2nn5codec33GetVp9DecoderSubmissionReadyEventEPNS0_14Vp9DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(tm::<VP8>, c"_ZN2nn5codec36InitializeVp8DecoderByTransferMemoryEPNS0_14Vp8DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeE", c"decoded on the host", 16),
    entry!(rm::<VP8>, c"_ZN2nn5codec34InitializeVp8DecoderByRemoteMemoryEPNS0_14Vp8DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeE", c"decoded on the host"),
    entry!(ev22, c"_ZN2nn5codec33GetVp8DecoderSubmissionReadyEventEPNS0_14Vp8DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(tm::<AV1>, c"_ZN2nn5codec36InitializeAv1DecoderByTransferMemoryEPNS0_14Av1DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeE", c"decoded on the host", 16),
    entry!(rm::<AV1>, c"_ZN2nn5codec34InitializeAv1DecoderByRemoteMemoryEPNS0_14Av1DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeE", c"decoded on the host"),
    entry!(ev22, c"_ZN2nn5codec33GetAv1DecoderSubmissionReadyEventEPNS0_14Av1DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(avc_tm::<H264>, c"_ZN2nn5codec37InitializeH264DecoderByTransferMemoryEPNS0_15H264DecoderTypeEPvmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeEPKvm", c"decoded with VideoToolbox on the host", 32),
    entry!(avc_rm::<H264>, c"_ZN2nn5codec35InitializeH264DecoderByRemoteMemoryEPNS0_15H264DecoderTypeEmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatENS0_22VideoDecoderOutputModeEPKvm", c"decoded with VideoToolbox on the host", 16),
    entry!(ev22, c"_ZN2nn5codec34GetH264DecoderSubmissionReadyEventEPNS0_15H264DecoderTypeE", c"signalled while the host decoder takes packets"),
    entry!(rm19::<VP9>, c"_ZN2nn5codec20InitializeVp9DecoderEPNS0_14Vp9DecoderTypeEmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host"),
    entry!(props19, c"_ZN2nn5codec35GetVp9DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_5movie10ColorSpaceEPNS_8TimeSpanEPbPNS0_14Vp9DecoderTypeEj", c"the filled buffer's picture size, time and end of stream; colour space 0", 16),
    entry!(rm19::<VP8>, c"_ZN2nn5codec20InitializeVp8DecoderEPNS0_14Vp8DecoderTypeEmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host"),
    entry!(props19, c"_ZN2nn5codec35GetVp8DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_5movie10ColorSpaceEPNS_8TimeSpanEPbPNS0_14Vp8DecoderTypeEj", c"the filled buffer's picture size, time and end of stream; colour space 0", 16),
    entry!(rm19::<AV1>, c"_ZN2nn5codec20InitializeAv1DecoderEPNS0_14Av1DecoderTypeEmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatE", c"decoded on the host"),
    entry!(props19, c"_ZN2nn5codec35GetAv1DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_5movie10ColorSpaceEPNS_8TimeSpanEPbPNS0_14Av1DecoderTypeEj", c"the filled buffer's picture size, time and end of stream; colour space 0", 16),
    entry!(avc_rm19::<H264>, c"_ZN2nn5codec21InitializeH264DecoderEPNS0_15H264DecoderTypeEmmttjNS0_23VideoDecoderInputFormatENS0_24VideoDecoderOutputFormatEPKvm", c"decoded with VideoToolbox on the host", 16),
    entry!(props19, c"_ZN2nn5codec36GetH264DecoderOutputBufferPropertiesEPtS1_S1_S1_PNS_5movie10ColorSpaceEPNS_8TimeSpanEPbPNS0_15H264DecoderTypeEj", c"the filled buffer's picture size, time and end of stream; colour space 0", 16),
    entry!(pref, c"_ZN2nn5codec3sdk34MakeDecodeImagePreferenceForCompatEttNS0_24VideoDecoderOutputFormatENS0_9CodecModeE", c"the preference only carries the size and format to the host's pool (SDK 19)"),
    entry!(trywait, c"_ZN2nn2gs17TryWaitNativeSyncERKNS0_16NativeSyncHandleE", c"decoder sync handles are the host's (hle_codec_video.c)"),
    entry!(spt_create, c"_ZN2nn6syncpt3sdk20CreateSyncPointEventEPNS1_18SyncPointEventTypeE", c"a host-bound SystemEvent inside the event type"),
    entry!(spt_holder, c"_ZN2nn6syncpt3sdk25InitializeMultiWaitHolderEPNS_2os19MultiWaitHolderTypeEPNS1_18SyncPointEventTypeE", c"links the event's SystemEvent"),
    entry!(spt_request, c"_ZN2nn6syncpt3sdk21RequestSyncPointEventEPNS1_18SyncPointEventTypeERKNS1_15SyncPointHandleE", c"signalled when the decoder fills the awaited buffer"),
    entry!(spt_cancel, c"_ZN2nn6syncpt3sdk20CancelSyncPointEventEPNS1_18SyncPointEventTypeE", c"disarms the event"),
    entry!(spt_trywait, c"_ZN2nn6syncpt3sdk21TryWaitSyncPointEventEPKNS1_18SyncPointEventTypeE", c"the event's SystemEvent is signalled"),
    entry!(spt_destroy, c"_ZN2nn6syncpt3sdk21DestroySyncPointEventEPNS1_18SyncPointEventTypeE", c"destroys the event's SystemEvent"),
];
