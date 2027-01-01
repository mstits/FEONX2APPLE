// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN present screenshots and render-target diagnostics. The present thread
//! draws the source exactly as the window does. Async requests keep their
//! texture and staging buffer alive across *both* Metal command completions.
use crate::metal_library::{
    Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs::File,
    io::Write,
    mem::{MaybeUninit, offset_of},
    os::unix::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{
            AtomicI32, AtomicU64,
            Ordering::{Release, SeqCst},
        },
    },
};

type Text = *const c_char;
type Ref = *const c_void;
type Callback = unsafe extern "C" fn(Id, Id);
type Completed = unsafe extern "C" fn(Id, i32);
type Lock = *mut u32;

const RGBA: usize = 70;
const BGRA: usize = 80;
const DEPTH_STENCIL: usize = 260;
const TWO_D: usize = 2;
const ARRAY: usize = 3;
const CUBE: usize = 5;
const CUBE_ARRAY: usize = 6;
const THREE_D: usize = 7;
const READ: usize = 1;
const TARGET: usize = 4;
const PRIVATE: usize = 2;
const COMPLETED: usize = 4;
const SHOTS: i32 = 8;
const PATH_MAX: usize = 1024;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size(usize, usize, usize);

#[repr(C)]
struct Range(usize, usize);

#[repr(C)]
struct Shot {
    frame: u64,
    path: [c_char; PATH_MAX],
}

// This is a table of addresses, never copies of ARC or atomic storage.
// The game thread, present thread and nvn_teardown keep sharing these slots.
#[repr(C)]
struct State {
    dev: *const Id,
    q4: *const Id,
    readbacks: *const Id,
    suspended: *const AtomicI32,
    present: *const u64,
    frame: *const AtomicU64,
    pass: *const u64,
    mu: Id,
    shots: *mut Shot,
    nshot: *mut i32,
    cap_id: *mut u64,
    pending: *const AtomicI32,
    target: *mut i64,
    lframe: *mut i64,
    path: *mut Text,
    list: *mut Id,
    done: *mut i32,
    layers: *mut i32,
    count: *mut i32,
    width: *mut u32,
    height: *mut u32,
    snap: *mut Id,
    nsnap: *mut i32,
    colors: *const *const Texture,
    ncolors: *const i32,
    info: *const u64,
    ninfo: *const i32,
    pso: *const u32,
    warm: *const u32,
    cps: *const u32,
    cwarm: *const u32,
    dss: *const u32,
    shaders: *const Id,
    c1_lock: Lock,
    banks: *const Id,
    allocated: *const u64,
    used: *const u64,
    smu: Lock,
    pool_mu: Lock,
    pools: *const *const Pool,
    npool: *const i32,
    adds: *const u64,
    rmu: Lock,
    reg: *const *const Entry,
    nreg: *const i32,
    views: *const *const Id,
    nview: *const i32,
    pages: *const Pages,
    updates: *const *const Update,
    writes: *const Writes,
    write_lock: Lock,
    completed: *const AtomicU64,
    gmem: *const Id,
    window: *mut Id,
}

unsafe extern "C" {
    #[link_name = "feo_m8_capture"]
    static HOST: State;
    fn dm_log(fmt: Text, ...);
    fn getenv(key: Text) -> *mut c_char;
    fn setenv(key: Text, value: Text, replace: i32) -> i32;
    fn sscanf(text: Text, format: Text, ...) -> i32;
    fn snprintf(buf: *mut c_char, size: usize, format: Text, ...) -> i32;
    fn atoll(text: Text) -> i64;
    fn atoi(text: Text) -> i32;
    fn strlcpy(dst: *mut c_char, src: Text, len: usize) -> usize;
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn os_unfair_lock_lock(lock: Lock);
    fn os_unfair_lock_unlock(lock: Lock);
    fn os_unfair_lock_trylock(lock: Lock) -> bool;
    fn dispatch_group_enter(group: Id);
    fn dispatch_group_leave(group: Id);
    fn objc_storeStrong(slot: *mut Id, value: Id);
    fn feo_present_shape(w: *mut f64, h: *mut f64);
    fn feo_present_crop(w: usize, h: usize, crop: *const i32, rect: *mut usize) -> i32;
    fn feo_capture_m4(
        src: Id,
        crop: *const i32,
        out: Id,
        fx: i32,
        done: Completed,
        context: Id,
    ) -> i32;
    fn feo_capture_commit(cb: Id, done: Completed, context: Id);
    fn feo_window_image(image: Id, ctx: Id);
    fn feo_capture_cb() -> Id;
    fn feo_capture_encode(cb: Id, src: Id, out: Id, crop: *const i32) -> i32;
    fn feo_capture_wait(src: Id, crop: *const i32, out: Id) -> i32;
    fn feo_capture_live() -> u32;
    fn feo_capture_meets(addr: u64) -> i32;
    fn feo_capture_tex(serial: u64) -> Id;
    fn feo_capture_finish();
    fn feo_capture_end();
    fn feo_capture_lib(src: Id, error: *mut Id) -> Id;
    fn feo_capture_pipeline(desc: Id, error: *mut Id) -> Id;
    fn feo_capture_copy(src: Id, dst: Id, level: usize, size: Size);
    fn mtl_pf_bytes(format: usize) -> usize;
    fn mtl_last_fence() -> u64;
    fn gwi_first(writes: *const core::ffi::c_void, address: u64) -> i32;
    fn nvn_dirty_slot_stats(live: *mut i32, used: *mut i32, added: *mut u64);
    fn nvn_vpool_note(address: u64, buf: *mut c_char, n: usize);

    static UTTypePNG: Id;
    static kCGColorSpaceSRGB: Ref;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    fn CGBitmapContextCreate(
        data: Id,
        w: usize,
        h: usize,
        bits: usize,
        stride: usize,
        color: Ref,
        info: u32,
    ) -> Ref;
    fn CGBitmapContextCreateImage(bitmap: Ref) -> Ref;
    fn CFURLCreateFromFileSystemRepresentation(
        alloc: Ref,
        path: *const u8,
        size: isize,
        dir: u8,
    ) -> Ref;
    fn CGImageDestinationCreateWithURL(url: Ref, format: Ref, count: usize, options: Ref) -> Ref;
    fn CGImageDestinationAddImage(dst: Ref, image: Ref, props: Ref);
    fn CGImageDestinationFinalize(dst: Ref) -> bool;
    fn CFRelease(obj: Ref);
}

macro_rules! log {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ", $fmt, "\0").as_ptr().cast() $(, $arg)*)
    };
}

#[unsafe(no_mangle)]
extern "C" fn mtl_present_count() -> u64 {
    unsafe { HOST.present.read() }
}

struct Guard(Lock);
impl Guard {
    unsafe fn new(lock: Lock) -> Self {
        unsafe { os_unfair_lock_lock(lock) };
        Self(lock)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) }
    }
}

#[repr(C)]
#[derive(Default)]
struct Counts {
    pso: u32,
    cps: u32,
    shaders: u32,
    dss: u32,
    views: u32,
    slots: u32,
    live: u32,
    samplers: u32,
    pools: u32,
    adds: u64,
    banks: u32,
    allocated: u64,
    used: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_res_snapshot(out: *mut Counts) {
    unsafe {
        let h = &HOST;
        out.write_bytes(0, 1);
        let c = &mut *out;
        c.pso = (*h.pso).wrapping_add(*h.warm);
        c.cps = (*h.cps).wrapping_add(*h.cwarm);
        c.shaders = send!(*h.shaders, c"count"; usize) as u32;
        c.dss = *h.dss;
        {
            let _guard = Guard::new(h.c1_lock);
            c.banks = send!(*h.banks, c"count"; usize) as u32;
            c.allocated = *h.allocated;
            c.used = *h.used;
        }
        {
            let _guard = Guard::new(h.smu);
            c.live = feo_capture_live();
        }
        {
            let _guard = Guard::new(h.pool_mu);
            c.pools = *h.npool as u32;
            c.adds = *h.adds;
        }
        let _guard = Guard::new(h.rmu);
        c.slots = *h.nreg as u32;
        for i in 0..*h.nreg {
            c.views += u32::from(!(*(*h.reg).add(i as usize)).view.is_null());
        }
        for i in 0..*h.nview {
            c.samplers += u32::from(!(*h.views).add(i as usize).read().is_null());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_res_counts(tick: u32, why: Text) {
    unsafe {
        let mut c = Counts::default();
        mtl_res_snapshot(&mut c);
        let (mut live, mut used, mut adds) = (0, 0, 0);
        nvn_dirty_slot_stats(&mut live, &mut used, &mut adds);
        dm_log(c"[dm] [nvn] resource counts tick %u %s: render_pipelines %u compute_pipelines %u shaders %u depth_stencil_states %u views_nonnull %u view_slots %u live_textures %u pools_live %u pools_total %llu sampler_views_nonnull %u dirty_ranges_live %d dirty_ranges_total %llu c1_buffers %u c1_bytes %llu c1_used %llu".as_ptr(),
            tick, why, c.pso, c.cps, c.shaders, c.dss, c.views, c.slots, c.live,
            c.pools, c.adds, c.samplers, live, adds, c.banks, c.allocated, c.used);
    }
}

// Only the layout fields needed by diagnostics are materialized. The backing
// registry is held under rmu except in the process's best-effort crash dump.
#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: u32,
    flags: u32,
    samples: i32,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    layout: [MaybeUninit<u8>; 12],
    size: u64,
    layer: u64,
    align: u32,
    layers: u32,
    bpb: u32,
    tile_height: u32,
    tile_depth: u32,
    storage: usize,
    metadata: [MaybeUninit<u8>; 24],
    serial: u64,
}
#[repr(C)]
struct Entry {
    ok: i32,
    packaged: i32,
    view: Id,
    metadata: [MaybeUninit<u8>; 72],
    tex: Texture,
    rest: [MaybeUninit<u8>; 384],
}
#[repr(C)]
struct Pool {
    lo: u64,
    hi: u64,
    rest: [MaybeUninit<u8>; 88],
}
#[repr(C, align(128))]
struct Pages {
    page: [AtomicU64; 7],
    fence: [AtomicU64; 7],
    overflow: AtomicU64,
}
#[repr(C)]
struct Update {
    page: u64,
    fence: u64,
    overlay: [MaybeUninit<u8>; 12296],
}
#[repr(C)]
struct RangeWrite {
    lo: u64,
    hi: u64,
    fence: u64,
}
#[repr(C)]
struct Writes {
    values: *const RangeWrite,
    n: i32,
    cap: i32,
    max: u64,
}
const _: () = {
    assert!(size_of::<State>() == 432 && size_of::<WindowSize>() == 16);
    assert!(size_of::<Counts>() == 72 && size_of::<Entry>() == 600);
    assert!(offset_of!(Entry, tex.width) == 108 && offset_of!(Entry, tex.tile_height) == 164);
    assert!(offset_of!(Entry, tex.serial) == 208 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Pool>() == 104 && size_of::<Pages>() == 128 && size_of::<Update>() == 12312);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_texlist(target: i32) {
    unsafe {
        let _guard = Guard::new(HOST.rmu);
        for i in 0..*HOST.nreg {
            let entry = &*(*HOST.reg).add(i as usize);
            let t = &entry.tex;
            if entry.ok != 0 && t.target == target {
                log!(
                    "[texlist] tid=%d ser=%llu target %d %ux%ux%u format %#x levels %u flags %#x storage %p size %#llx block height/depth log2 %u/%u",
                    i,
                    t.serial,
                    target,
                    t.width,
                    t.height,
                    t.depth,
                    t.format,
                    t.levels,
                    t.flags,
                    t.storage as Id,
                    t.size,
                    t.tile_height,
                    t.tile_depth
                );
            }
        }
    }
}

// Use the caller's bounded buffer and try-lock the reallocating interval
// table. This can run from the crash reporter with other threads suspended.
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_addr_note(a: u64, buf: *mut c_char, n: usize) {
    if n == 0 {
        return;
    }
    unsafe {
        let mut offset = 0;
        *buf = 0;
        macro_rules! note {
            ($fmt:expr $(, $arg:expr)*) => {
                if offset < n {
                    let w = snprintf(buf.add(offset), n - offset, $fmt.as_ptr() $(, $arg)*);
                    offset += w.max(0) as usize;
                }
            };
        }
        let pools = *HOST.pools;
        if !pools.is_null() {
            for i in 0..*HOST.npool {
                let p = pools.add(i as usize);
                if (*p).lo <= a && a < (*p).hi {
                    note!(
                        c" memory pool %#lx..%#lx (+%#llx)",
                        (*p).lo,
                        (*p).hi,
                        a.wrapping_sub((*p).lo)
                    );
                    break;
                }
            }
        }
        let reg = *HOST.reg;
        if !reg.is_null() {
            let mut shown = 0;
            for i in 0..*HOST.nreg {
                let entry = reg.add(i as usize);
                let t = &raw const (*entry).tex;
                let m = (*t).storage as u64;
                if (*entry).ok != 0 && m != 0 && m <= a && a < m.wrapping_add((*t).size) {
                    note!(
                        c" texture ser=%llu %ux%u format %#x storage +%#llx",
                        (*t).serial,
                        (*t).width,
                        (*t).height,
                        (*t).format,
                        a - m
                    );
                    shown += 1;
                    if shown == 2 {
                        break;
                    }
                }
            }
        }
        let page = a >> 12;
        let hash = page.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let done = (*HOST.completed).load(SeqCst);
        let pages = &*HOST.pages.add((hash >> 49) as usize);
        let mut fence = 0;
        for i in 0..pages.page.len() {
            if pages.page[i].load(SeqCst) == page {
                fence = fence.max(pages.fence[i].load(SeqCst));
            }
        }
        let updates = *HOST.updates;
        if !updates.is_null() {
            let update = updates.add(((hash >> 40) & 255) as usize);
            if (*update).page == page {
                fence = fence.max((*update).fence);
            }
        }
        let overflow = pages.overflow.load(SeqCst);
        if fence != 0 || overflow != 0 {
            let suffix = if overflow > fence {
                c" (shared set)"
            } else {
                c""
            };
            note!(
                c" GPU write recorded on the page%s: fence %llu (completed %llu, last %llu)",
                suffix.as_ptr(),
                fence.max(overflow),
                done,
                mtl_last_fence()
            );
        }
        if os_unfair_lock_trylock(HOST.write_lock) {
            let _guard = Guard(HOST.write_lock);
            let i = gwi_first(HOST.writes.cast(), a);
            if i < (*HOST.writes).n {
                let v = &*(*HOST.writes).values.add(i as usize);
                if v.lo <= a && a < v.hi {
                    note!(
                        c" in a large GPU write %#llx..%#llx: fence %llu",
                        v.lo,
                        v.hi,
                        v.fence
                    );
                }
            }
        } else {
            note!(c" (large GPU writes busy)");
        }
        let gm = *HOST.gmem;
        if !gm.is_null() {
            let entries = send!(gm, c"contents"; *const u64);
            let mut hit = 0;
            for i in 1..16384 {
                let e = entries.add(i * 4);
                if *e == u64::MAX {
                    break;
                }
                if *e <= a && a < *e.add(1) {
                    hit = i as i32;
                    break;
                }
            }
            if hit != 0 {
                note!(c" raw memory table entry %d", hit);
            } else {
                note!(
                    c" in no raw memory table entry (a raw load reads 0, a store is dropped)%s",
                    if feo_capture_meets(a) != 0 {
                        c""
                    } else {
                        c"; no pool address given in it"
                    }
                    .as_ptr()
                );
            }
        }
        let mut extra = [0; 200];
        nvn_vpool_note(a, extra.as_mut_ptr(), extra.len());
        if offset < n {
            strlcpy(buf.add(offset), extra.as_ptr(), n - offset);
        }
    }
}

// A pending callback may immediately post or cancel another request. Return
// the displaced callback under the queue lock, then run it outside the lock.
#[derive(Clone, Copy)]
struct Request {
    callback: Callback,
    context: Id,
}

impl Request {
    unsafe fn deliver(self, image: Ref) {
        unsafe { (self.callback)(image.cast_mut(), self.context) }
    }
}

static mut CLEAN: Option<Request> = None;

unsafe fn exchange(request: Option<Request>, cancel: u64) -> (u64, Option<Request>) {
    unsafe {
        pthread_mutex_lock(HOST.mu);
        let mut id = 0;
        let mut previous = None;
        if cancel == 0 || cancel == *HOST.cap_id {
            if request.is_some() {
                id = (*HOST.cap_id).wrapping_add(1);
                *HOST.cap_id = id;
            }
            previous = (&raw mut CLEAN).replace(request);
            (*HOST.pending).store(i32::from(request.is_some()), Release);
        }
        pthread_mutex_unlock(HOST.mu);
        (id, previous)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_capture_next(cb: Option<Callback>, context: Id) -> u64 {
    unsafe {
        let (id, previous) = exchange(cb.map(|callback| Request { callback, context }), 0);
        if let Some(request) = previous {
            request.deliver(null());
        }
        id
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_capture_cancel(id: u64) {
    unsafe {
        if let Some(request) = exchange(None, id).1 {
            request.deliver(null());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_shot_at(delay: i64, path: Text) {
    unsafe {
        pthread_mutex_lock(HOST.mu);
        let n = *HOST.nshot;
        if n < SHOTS {
            let shot = HOST.shots.add(n as usize);
            (*shot).frame = mtl_present_count().wrapping_add(delay.max(0) as u64);
            strlcpy((&raw mut (*shot).path).cast(), path, PATH_MAX);
            *HOST.nshot += 1;
        } else {
            log!(
                "[RED] more than %d screenshot requests; dropping %s",
                SHOTS,
                path
            );
        }
        pthread_mutex_unlock(HOST.mu);
    }
}

fn eight_bit(format: usize) -> bool {
    matches!(format, 70 | 71 | 80 | 81)
}

// Anamorphic crops expand along one axis to retain every source pixel.
// Ignore sub-percent differences due to rounding, as the viewport does.
fn native_size(mut w: usize, mut h: usize, sw: f64, sh: f64) -> Option<(usize, usize)> {
    if sw > 0.0 && sh > 0.0 {
        let want = sw / sh;
        let have = w as f64 / h as f64;
        if (have / want - 1.0).abs() >= 0.01 {
            if have < want {
                w = (h as f64 * want).round() as usize;
            } else {
                h = (w as f64 / want).round() as usize;
            }
        }
    }
    (w != 0 && h != 0).then_some((w, h))
}

unsafe fn dimensions(t: Id, level: usize) -> (usize, usize) {
    unsafe {
        let w = send!(t, c"width"; usize);
        let h = send!(t, c"height"; usize);
        if level == 0 {
            (w, h)
        } else {
            ((w >> (level & 63)).max(1), (h >> (level & 63)).max(1))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn present_capture_size(
    src: Id,
    crop: *const i32,
    w: *mut usize,
    h: *mut usize,
) -> i32 {
    unsafe {
        let (width, height) = dimensions(src, 0);
        let mut rect = [0; 4];
        if feo_present_crop(width, height, crop, rect.as_mut_ptr()) == 0 {
            return 0;
        }
        let (mut sw, mut sh) = (0.0, 0.0);
        feo_present_shape(&mut sw, &mut sh);
        let Some((ow, oh)) = native_size(rect[2], rect[3], sw, sh) else {
            return 0;
        };
        w.write(ow);
        h.write(oh);
        1
    }
}

unsafe fn texture(w: usize, h: usize, format: usize, levels: usize) -> Owned {
    unsafe {
        let desc = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),
            c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
            usize => format, usize => w, usize => h, bool => levels > 1; Id);
        let usage = if levels == 0 { TARGET | READ } else { READ };
        send!(desc, c"setUsage:", usize => usage; ());
        send!(desc, c"setStorageMode:", usize => PRIVATE; ());
        if levels != 0 {
            send!(desc, c"setMipmapLevelCount:", usize => levels; ());
        }
        Owned(send!(*HOST.dev, c"newTextureWithDescriptor:", Id => desc; Id))
    }
}

unsafe fn wait(cb: Id) {
    unsafe {
        send!(cb, c"commit"; ());
        send!(cb, c"waitUntilCompleted"; ());
    }
}

// A single contiguous staging buffer for PNGs, snapshots and volume readback.
// The all-slices mode maps depth slices to source z, and array/cube layers to
// sourceSlice. A volume copy submits the entire depth in one blit.
struct Buffer {
    obj: Owned,
    width: usize,
    height: usize,
    row: usize,
    image: usize,
    count: usize,
}
impl Buffer {
    unsafe fn new(width: usize, height: usize, bpp: usize, count: usize) -> Option<Self> {
        let row = width.checked_mul(bpp)?;
        let image = row.checked_mul(height)?;
        let size = image.checked_mul(count)?;
        if size == 0 || size > isize::MAX as usize {
            return None;
        }
        let obj = unsafe {
            Owned(send!(*HOST.dev, c"newBufferWithLength:options:", usize => size, usize => 0; Id))
        };
        (!obj.0.is_null()).then_some(Self {
            obj,
            width,
            height,
            row,
            image,
            count,
        })
    }

    unsafe fn data(&self) -> *mut u8 {
        unsafe { send!(self.obj.0, c"contents"; *mut u8) }
    }

    unsafe fn encode(&self, src: Id, level: usize, mode: CopyMode) -> Owned {
        unsafe {
            let cb = Owned(feo_capture_cb());
            let blit = send!(cb.0, c"blitCommandEncoder"; Id);
            let options = usize::from(
                mode != CopyMode::Image && send!(src, c"pixelFormat"; usize) == DEPTH_STENCIL,
            );
            let depth = if mode == CopyMode::Volume {
                self.count
            } else {
                1
            };
            let size = Size(self.width, self.height, depth);
            for i in 0..self.count / depth {
                let (slice, z) = if mode == CopyMode::Planes {
                    (0, i)
                } else {
                    (i, 0)
                };
                send!(blit, c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:options:",
                    Id => src, usize => slice, usize => level, Size => Size(0,0,z), Size => size,
                    Id => self.obj.0, usize => self.image*i, usize => self.row, usize => self.image, usize => options; ());
            }
            send!(blit, c"endEncoding"; ());
            cb
        }
    }

    unsafe fn read(&self, src: Id, level: usize, mode: CopyMode) -> bool {
        unsafe {
            let cb = self.encode(src, level, mode);
            wait(cb.0);
            send!(cb.0, c"status"; usize) == COMPLETED
        }
    }

    unsafe fn bitmap(&self, bgra: bool) -> Cf {
        unsafe {
            let color = Cf(CGColorSpaceCreateWithName(kCGColorSpaceSRGB));
            // AlphaNoneSkipFirst + ByteOrder32Little for BGRA, SkipLast for RGBA.
            let info = if bgra { 6 | (2 << 12) } else { 5 };
            Cf(CGBitmapContextCreate(
                self.data().cast(),
                self.width,
                self.height,
                8,
                self.row,
                color.0,
                info,
            ))
        }
    }

    unsafe fn save(&self, path: &CStr, header: &str) {
        let name = std::ffi::OsStr::from_bytes(path.to_bytes());
        if let Ok(mut file) = File::create(name) {
            let data = unsafe { std::slice::from_raw_parts(self.data(), self.image * self.count) };
            if file.write_all(header.as_bytes()).is_ok() {
                let _ = file.write_all(data);
            }
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum CopyMode {
    Image,
    Layers,
    Planes,
    Volume,
}

struct Cf(Ref);
impl Cf {
    unsafe fn image(&self) -> Self {
        Self(if self.0.is_null() {
            null()
        } else {
            unsafe { CGBitmapContextCreateImage(self.0) }
        })
    }
}
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

struct Capture {
    request: Request,
    target: Owned,
    buffer: Buffer,
    group: Id,
}

unsafe extern "C" fn finish_capture(ctx: Id, ok: i32) {
    unsafe {
        // Each submitted command invokes its completion exactly once. Failure
        // before submission transfers the same ownership here synchronously.
        let capture = Box::from_raw(ctx.cast::<Capture>());
        let image = if ok != 0 {
            capture.buffer.bitmap(true).image()
        } else {
            Cf(null())
        };
        capture.request.deliver(image.0);
        drop(image);
        dispatch_group_leave(capture.group);
    }
}

unsafe extern "C" fn read_capture(ctx: Id, ok: i32) {
    unsafe {
        if ok == 0 || (*HOST.suspended).load(SeqCst) != 0 {
            finish_capture(ctx, 0);
            return;
        }
        let capture = &*ctx.cast::<Capture>();
        let cb = capture.buffer.encode(capture.target.0, 0, CopyMode::Image);
        if cb.0.is_null() {
            finish_capture(ctx, 0);
        } else {
            feo_capture_commit(cb.0, finish_capture, ctx);
        }
    }
}

unsafe fn grab(src: Id, crop: *const i32, width: usize, height: usize, fx: i32, request: Request) {
    unsafe {
        let out = if width != 0 && height != 0 {
            texture(width, height, BGRA, 0)
        } else {
            Owned(null_mut())
        };
        let Some(buffer) = (!out.0.is_null())
            .then(|| Buffer::new(width, height, 4, 1))
            .flatten()
        else {
            log!(
                "[RED] screenshot capture: cannot create output (%zux%zu)",
                width,
                height
            );
            request.deliver(null());
            return;
        };
        let group = *HOST.readbacks;
        let target = out.0;
        let ctx = Box::into_raw(Box::new(Capture {
            request,
            target: out,
            buffer,
            group,
        }))
        .cast();
        dispatch_group_enter(group);
        if !(*HOST.q4).is_null() {
            if feo_capture_m4(src, crop, target, fx, read_capture, ctx) == 0 {
                finish_capture(ctx, 0);
            }
        } else {
            let cb = Owned(feo_capture_cb());
            if cb.0.is_null() || feo_capture_encode(cb.0, src, target, crop) == 0 {
                finish_capture(ctx, 0);
            } else {
                feo_capture_commit(cb.0, read_capture, ctx);
            }
        }
    }
}

#[repr(C)]
struct WindowSize(f64, f64);

// The strong ObjC slot holds one +1 reference. The mutex transfers that
// ownership to the next caller, to teardown, or to feo_window_image when
// the asynchronous readback finishes. Release displaced blocks unlocked.
unsafe fn swap_window(block: Id) -> Id {
    unsafe {
        pthread_mutex_lock(HOST.mu);
        let previous = HOST.window.replace(block);
        pthread_mutex_unlock(HOST.mu);
        previous
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_grab_next_present(block: Id) {
    unsafe {
        let copied = send!(block, c"copy"; Id);
        drop(Owned(swap_window(copied)));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn grab_present(src: Id, crop: *const i32, size: WindowSize) {
    unsafe {
        let context = swap_window(null_mut());
        if !context.is_null() {
            let request = Request {
                callback: feo_window_image,
                context,
            };
            grab(src, crop, size.0 as usize, size.1 as usize, 1, request);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn grab_capture(src: Id, crop: *const i32) {
    unsafe {
        if let Some(request) = exchange(None, 0).1 {
            let (mut w, mut h) = (0, 0);
            if present_capture_size(src, crop, &mut w, &mut h) == 0 {
                request.deliver(null());
            } else {
                // Native clean screenshots skip the display's MetalFX scaler.
                grab(src, crop, w, h, 0, request);
            }
        }
    }
}

fn output_size(value: &CStr) -> Option<(usize, usize)> {
    let (mut w, mut h) = (0i32, 0i32);
    let (mut sep, mut extra) = (0i8, 0i8);
    let count = unsafe {
        sscanf(
            value.as_ptr(),
            c"%d%c%d%c".as_ptr(),
            &mut w,
            &mut sep,
            &mut h,
            &mut extra,
        )
    };
    (count == 3 && sep == b'x' as i8 && w > 0 && h > 0).then_some((w as usize, h as usize))
}

fn flip_rows(data: &mut [u8], row: usize) {
    let rows = data.len() / row;
    let (first, last) = data.split_at_mut((rows / 2) * row);
    for (top, bottom) in first.chunks_exact_mut(row).zip(last.rchunks_exact_mut(row)) {
        top.swap_with_slice(bottom);
    }
}

unsafe fn env(key: &CStr) -> Option<CString> {
    unsafe {
        let p = getenv(key.as_ptr());
        (!p.is_null()).then(|| CStr::from_ptr(p).to_owned())
    }
}

unsafe fn write_png(path: &CStr, bitmap: Cf) -> bool {
    unsafe {
        let image = bitmap.image();
        let url = Cf(CFURLCreateFromFileSystemRepresentation(
            null(),
            path.as_ptr().cast(),
            path.count_bytes() as isize,
            0,
        ));
        let dst = Cf(if url.0.is_null() {
            null()
        } else {
            CGImageDestinationCreateWithURL(url.0, send!(UTTypePNG, c"identifier"; Ref), 1, null())
        });
        let error = if bitmap.0.is_null() {
            c"cannot create the bitmap context"
        } else if image.0.is_null() {
            c"cannot get the image"
        } else if dst.0.is_null() {
            c"cannot write (directory missing or not writable)"
        } else {
            CGImageDestinationAddImage(dst.0, image.0, null());
            return CGImageDestinationFinalize(dst.0);
        };
        log!(
            "[RED] screenshot %s failed: %s",
            path.as_ptr(),
            error.as_ptr()
        );
        false
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_shot(
    src: Id,
    path: Text,
    screen: i32,
    crop: *const i32,
    lower_left: i32,
) {
    static OVERRIDE: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    unsafe {
        let dim =
            *OVERRIDE.get_or_init(|| env(c"DM_NVN_SHOT_OUT").as_deref().and_then(output_size));
        let (width, height) = dimensions(src, 0);
        let format = send!(src, c"pixelFormat"; usize);
        let mut rect = [0; 4];
        let cropped = screen != 0
            && dim.is_none()
            && feo_present_crop(width, height, crop, rect.as_mut_ptr()) != 0
            && rect != [0, 0, width, height];
        // Crops and HDR are encoded through the presentation route. An
        // uncropped SDR texture goes directly to readback, preserving bytes.
        let out;
        let (read, w, h, pf) = if screen != 0 && (dim.is_some() || cropped || !eight_bit(format)) {
            let (w, h) = dim.unwrap_or((width, height));
            out = texture(w, h, BGRA, 0);
            if out.0.is_null() {
                log!(
                    "[RED] cannot create the screenshot output texture %lux%lu",
                    w,
                    h
                );
                return;
            }
            if !(*HOST.q4).is_null() {
                if feo_capture_wait(src, crop, out.0) == 0 {
                    return;
                }
            } else {
                let cb = Owned(feo_capture_cb());
                if feo_capture_encode(cb.0, src, out.0, crop) == 0 {
                    return;
                }
                wait(cb.0);
            }
            (out.0, w, h, BGRA)
        } else {
            (src, width, height, format)
        };
        if !eight_bit(pf) {
            log!("[RED] screenshot does not support format %lu", pf);
            return;
        }
        let Some(buffer) = Buffer::new(w, h, 4, 1).filter(|b| b.read(read, 0, CopyMode::Image))
        else {
            log!("[RED] screenshot %s: Metal readback did not complete", path);
            return;
        };
        if screen != 0 && read == src && lower_left != 0 {
            flip_rows(
                std::slice::from_raw_parts_mut(buffer.data(), buffer.image),
                buffer.row,
            );
        }
        let ok = write_png(CStr::from_ptr(path), buffer.bitmap(matches!(pf, BGRA | 81)));
        log!(
            "screenshot %zux%zu format %lu → %s %s",
            w,
            h,
            pf,
            path,
            if ok { c"ok" } else { c"failed" }.as_ptr()
        );
    }
}

// Render target collection. nvn_teardown and nvn_replay access the same
// array, target frame and completion state. Its NSArray elements retain
// attachments until the first pass of the next frame flushes them to disk.
unsafe fn item(list: Id, index: usize) -> Id {
    unsafe { send!(list, c"objectAtIndexedSubscript:", usize => index; Id) }
}
unsafe fn color(pd: Id, index: usize) -> Id {
    unsafe { item(send!(pd, c"colorAttachments"; Id), index) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    serial: u64,
    level: usize,
    slice: usize,
}

impl Key {
    unsafe fn from_array(entry: Id) -> Self {
        unsafe {
            Self {
                serial: send!(item(entry,1), c"unsignedLongLongValue"; u64),
                level: send!(item(entry,2), c"unsignedIntegerValue"; usize),
                slice: send!(item(entry,3), c"unsignedIntegerValue"; usize),
            }
        }
    }

    unsafe fn add(self, texture: Id, pass: Option<i32>) {
        unsafe {
            let list = *HOST.list;
            if pass.is_none() {
                for i in 0..send!(list, c"count"; usize) {
                    let entry = item(list, i);
                    if send!(entry, c"count"; usize) < 5 && Self::from_array(entry) == self {
                        return;
                    }
                }
            }
            let number = objc_getClass(c"NSNumber".as_ptr());
            let values = [
                texture,
                send!(number, c"numberWithUnsignedLongLong:", u64 => self.serial; Id),
                send!(number, c"numberWithUnsignedInteger:", usize => self.level; Id),
                send!(number, c"numberWithUnsignedInteger:", usize => self.slice; Id),
                pass.map_or(
                    null_mut(),
                    |v| send!(number, c"numberWithInt:", i32 => v; Id),
                ),
            ];
            let count = if pass.is_some() { 5 } else { 4 };
            let array = send!(objc_getClass(c"NSArray".as_ptr()), c"arrayWithObjects:count:",
                *const Id => values.as_ptr(), usize => count; Id);
            send!(list, c"addObject:", Id => array; ());
        }
    }

    fn index(self, raw: bool) -> i32 {
        // The original raw snapshot is slice 0 even on an array attachment.
        let slice = if raw { 0 } else { self.slice };
        (self.serial as i32)
            .wrapping_mul(100)
            .wrapping_add((slice as i32).wrapping_mul(10))
            .wrapping_add(self.level as i32)
    }
}

static DUMP_PATH: Mutex<Option<CString>> = Mutex::new(None);
unsafe fn new_list(path: Option<CString>) {
    unsafe {
        let mut saved = DUMP_PATH.lock().unwrap_or_else(|e| e.into_inner());
        *saved = path;
        *HOST.path = saved.as_deref().map_or(null(), CStr::as_ptr);
        objc_storeStrong(
            HOST.list,
            send!(objc_getClass(c"NSMutableArray".as_ptr()), c"array"; Id),
        );
    }
}

unsafe fn init_dump() {
    unsafe {
        let h = &HOST;
        *h.target = -1;
        let mut path = None;
        if let Some(setting) = env(c"DM_NVN_TEXDUMP")
            && let Some(colon) = setting.as_bytes().iter().position(|b| *b == b':')
        {
            let e = setting.as_ptr();
            path = Some(CStr::from_ptr(e.add(colon + 1)).to_owned());
            *h.target = atoll(e);
            if setting.as_bytes().starts_with(b"size=")
                && sscanf(e.add(5), c"%ux%u".as_ptr(), h.width, h.height) == 2
            {
                *h.target = i64::MAX;
            } else if setting.as_bytes().starts_with(b"layers=") {
                *h.layers = atoi(e.add(7));
                *h.target = (*h.frame).load(SeqCst) as i64;
            }
        }
        new_list(path);
    }
}

unsafe fn count_layer(t: Id, level: usize) {
    unsafe {
        if matches!(send!(t, c"textureType"; usize), ARRAY | CUBE) && dimensions(t, level).0 <= 64 {
            *HOST.count += 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn td_note(pd: Id, nc: usize) {
    unsafe {
        let h = &HOST;
        if *h.target == -2 {
            init_dump();
        }
        if *h.target < 0 || *h.done != 0 {
            return;
        }
        let f = (*h.frame).load(SeqCst) as i64;
        if *h.layers != 0 {
            if f != *h.lframe {
                if *h.lframe >= 0 && *h.count >= *h.layers {
                    log!(
                        "[texdump] frame %ld: %d draws into small array / cube layers",
                        *h.lframe,
                        *h.count
                    );
                    *h.target = *h.lframe;
                    td_dump();
                    return;
                }
                *h.lframe = f;
                *h.target = f;
                *h.count = 0;
                send!(*h.list, c"removeAllObjects"; ());
            }
            if nc != 0 {
                let a = color(pd, 0);
                count_layer(send!(a, c"texture"; Id), send!(a, c"level"; usize));
            }
        }
        if *h.target == i64::MAX && nc != 0 {
            let a = color(pd, 0);
            let t = send!(a, c"texture"; Id);
            if !t.is_null()
                && dimensions(t, send!(a, c"level"; usize))
                    == (*h.width as usize, *h.height as usize)
            {
                *h.target = f;
                log!(
                    "[texdump] first %ux%u render target at frame %ld: dumping this frame",
                    *h.width,
                    *h.height,
                    f
                );
            }
        }
        if f > *h.target {
            td_dump();
        } else if f == *h.target {
            for i in 0..nc.min(8) {
                let a = color(pd, i);
                let t = send!(a, c"texture"; Id);
                if t.is_null() {
                    continue;
                }
                let source = *h.colors.add(i);
                let serial = if i < *h.ncolors as usize && !source.is_null() {
                    (*source).serial
                } else {
                    0
                };
                let level = send!(a, c"level"; usize);
                let slice = if send!(t, c"textureType"; usize) == ARRAY {
                    send!(a, c"slice"; usize)
                } else {
                    0
                };
                Key {
                    serial,
                    level,
                    slice,
                }
                .add(t, None);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn td_note_layer(t: Id, serial: u64, level: usize, slice: usize) {
    unsafe {
        let h = &HOST;
        if *h.target < 0
            || *h.done != 0
            || *h.target == i64::MAX
            || (*h.frame).load(SeqCst) as i64 != *h.target
            || t.is_null()
        {
            return;
        }
        if *h.layers != 0 {
            count_layer(t, level);
        }
        let slice = if send!(t, c"textureType"; usize) == ARRAY {
            slice
        } else {
            0
        };
        Key {
            serial,
            level,
            slice,
        }
        .add(t, None);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_texdump_next(path: Text) {
    unsafe {
        if *HOST.target == -2 {
            td_note(null_mut(), 0);
        }
        new_list(Some(CStr::from_ptr(path).to_owned()));
        *HOST.done = 0;
        *HOST.target = (*HOST.frame).load(SeqCst).wrapping_add(1) as i64;
    }
}

// The replay stream alone advances pass indices and copies attachments.
// The strong texture slots themselves are cleared in the renderer's teardown.
struct Snapshots {
    first: u64,
    frame: u64,
    active: i32,
    serial: [u64; 8],
    level: [usize; 8],
}
static mut SNAP: Snapshots = Snapshots {
    first: 0,
    frame: u64::MAX,
    active: 0,
    serial: [0; 8],
    level: [0; 8],
};

// Each numeric conversion stops at the next comma. Keep a NUL-terminated
// suffix for libc, including the zero-valued empty fields between commas.
fn fields(list: &CStr) -> impl Iterator<Item = &CStr> {
    let mut remaining = list;
    std::iter::from_fn(move || {
        let current = remaining;
        let bytes = current.to_bytes();
        if bytes.is_empty() {
            return None;
        }
        let next = bytes
            .iter()
            .position(|&b| b == b',')
            .map_or(bytes.len(), |i| i + 1);
        // SAFETY: every suffix ends in the same single NUL as the input.
        remaining =
            unsafe { CStr::from_bytes_with_nul_unchecked(&current.to_bytes_with_nul()[next..]) };
        Some(current)
    })
}

fn parse_indices(list: &CStr) -> Vec<i32> {
    fields(list)
        .take(64)
        .map(|field| unsafe { atoi(field.as_ptr()) })
        .collect()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ts_note(pd: Id, nc: usize) {
    static INDICES: OnceLock<Vec<i32>> = OnceLock::new();
    unsafe {
        let indices = INDICES.get_or_init(|| {
            env(c"DM_NVN_TEXSNAP")
                .as_deref()
                .map(parse_indices)
                .unwrap_or_default()
        });
        let h = &HOST;
        SNAP.active = 0;
        if indices.is_empty() || *h.target < 0 || *h.done != 0 {
            return;
        }
        let f = (*h.frame).load(SeqCst);
        if f != SNAP.frame {
            SNAP.frame = f;
            SNAP.first = *h.pass;
        }
        if f as i64 != *h.target {
            return;
        }
        let idx = (*h.pass).wrapping_sub(SNAP.first) as i32;
        *h.nsnap = 0;
        if !indices.contains(&idx) {
            return;
        }
        SNAP.active = idx.wrapping_add(1);
        for i in 0..nc.min(8) {
            let a = color(pd, i);
            let t = send!(a, c"texture"; Id);
            if !t.is_null() {
                let slot = *h.nsnap as usize;
                let source = *h.colors.add(i);
                objc_storeStrong(h.snap.add(slot), t);
                SNAP.serial[slot] = if source.is_null() {
                    0
                } else {
                    (*source).serial
                };
                SNAP.level[slot] = send!(a, c"level"; usize);
                *h.nsnap += 1;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ts_after() {
    unsafe {
        if SNAP.active == 0 {
            return;
        }
        for i in 0..*HOST.nsnap as usize {
            let t = *HOST.snap.add(i);
            if !matches!(send!(t, c"textureType"; usize), TWO_D | ARRAY) {
                continue;
            }
            let (w, h) = dimensions(t, 0);
            let copy = texture(
                w,
                h,
                send!(t, c"pixelFormat"; usize),
                send!(t, c"mipmapLevelCount"; usize),
            );
            if copy.0.is_null() {
                continue;
            }
            let level = SNAP.level[i];
            let (w, h) = dimensions(t, level);
            // This must stay on the replay encoder. A classic command buffer
            // could otherwise finish before the render pass was submitted.
            feo_capture_copy(t, copy.0, level, Size(w, h, 1));
            Key {
                serial: SNAP.serial[i],
                level,
                slice: 0,
            }
            .add(copy.0, Some(SNAP.active.wrapping_sub(1)));
        }
        SNAP.active = 0;
    }
}

// The diagnostic pattern supports one printf integer and escaped percents.
// Check the conversion before passing a user path to the variadic formatter.
fn integer_pattern(bytes: &[u8]) -> bool {
    let mut found = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            i += 1;
            if bytes.get(i) != Some(&b'%') {
                if found {
                    return false;
                }
                found = true;
                while bytes.get(i).is_some_and(|b| b"-+ #.0123456789".contains(b)) {
                    i += 1;
                }
                if !bytes.get(i).is_some_and(|b| b"diuoxX".contains(b)) {
                    return false;
                }
            }
        }
        i += 1;
    }
    true
}

fn path_for(pattern: &CStr, index: i32) -> Vec<u8> {
    if !integer_pattern(pattern.to_bytes()) {
        return pattern.to_bytes()[..pattern.count_bytes().min(PATH_MAX - 1)].to_vec();
    }
    let mut bytes = [0; PATH_MAX];
    unsafe {
        snprintf(bytes.as_mut_ptr(), bytes.len(), pattern.as_ptr(), index);
        CStr::from_ptr(bytes.as_ptr()).to_bytes().to_vec()
    }
}

fn dump_path(pattern: &CStr, key: Key, pass: Option<i32>, raw: bool) -> CString {
    let idx = if pass.is_some() && !raw {
        0
    } else {
        key.index(raw)
    };
    let mut bytes = path_for(pattern, idx);
    if let Some(pass) = pass {
        if raw {
            bytes.extend_from_slice(format!("_s{pass:03}").as_bytes());
        } else {
            let mut ext = bytes
                .iter()
                .rposition(|b| *b == b'.')
                .map_or_else(Vec::new, |dot| bytes.split_off(dot));
            ext.truncate(15);
            bytes.extend_from_slice(format!("_s{pass:03}_{}_{}", key.serial, key.level).as_bytes());
            bytes.extend_from_slice(&ext);
        }
    }
    if raw {
        bytes.extend_from_slice(b".raw");
    }
    bytes.truncate(PATH_MAX - 1);
    CString::new(bytes).expect("NUL-free dump filename")
}

fn slice_count(kind: usize, depth: usize, layers: usize) -> usize {
    match kind {
        THREE_D => depth.max(1),
        CUBE | CUBE_ARRAY => layers.max(1).saturating_mul(6),
        _ => layers.max(1),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_gfx_texraw(serial: u64, path: Text) {
    unsafe {
        let tex = Owned(feo_capture_tex(serial));
        let t = tex.0;
        if t.is_null() {
            log!("[texraw] ser=%llu: no host texture", serial);
            return;
        }
        feo_capture_finish();
        let pf = send!(t, c"pixelFormat"; usize);
        if send!(t, c"storageMode"; usize) == 3 || pf == 0 {
            return;
        }
        let (w, h) = dimensions(t, 0);
        let kind = send!(t, c"textureType"; usize);
        let count = slice_count(
            kind,
            send!(t, c"depth"; usize),
            send!(t, c"arrayLength"; usize),
        );
        let mode = if kind == THREE_D {
            CopyMode::Planes
        } else {
            CopyMode::Layers
        };
        // Six cube faces per layer. A 16-byte pitch per texel accommodates
        // every uncompressed format and retains the original header layout.
        let Some(buf) = Buffer::new(w, h, 16, count).filter(|b| b.read(t, 0, mode)) else {
            log!(
                "[RED] texraw: Metal readback did not complete for %llu",
                serial
            );
            return;
        };
        let row = buf.row;
        let header = if count > 1 {
            format!("{w} {h} {pf} {row} {count}\n")
        } else {
            format!("{w} {h} {pf} {row}\n")
        };
        buf.save(CStr::from_ptr(path), &header);
        let p = buf.data().cast::<[u8; 8]>().read();
        log!(
            "[texraw] ser=%llu %lux%lu format %lu type %lu → %s; first bytes %02x %02x %02x %02x %02x %02x %02x %02x",
            serial,
            w,
            h,
            pf,
            kind,
            path,
            p[0] as u32,
            p[1] as u32,
            p[2] as u32,
            p[3] as u32,
            p[4] as u32,
            p[5] as u32,
            p[6] as u32,
            p[7] as u32
        );
    }
}

unsafe fn dump_volume(pattern: &CStr, serial: u64) {
    unsafe {
        let tex = Owned(feo_capture_tex(serial));
        let t = tex.0;
        if t.is_null() {
            log!("[texraw] ser=%llu not in the serial table", serial);
            return;
        }
        let (w, h) = dimensions(t, 0);
        let depth = send!(t, c"depth"; usize);
        let pf = send!(t, c"pixelFormat"; usize);
        let bytes = mtl_pf_bytes(pf);
        let bpp = if bytes != 0 { bytes } else { 4 };
        let Some(buf) = Buffer::new(w, h, bpp, depth).filter(|b| b.read(t, 0, CopyMode::Volume))
        else {
            log!(
                "[RED] texraw: Metal readback did not complete for %llu",
                serial
            );
            return;
        };
        let mut path = path_for(pattern, serial as i32);
        path.extend_from_slice(b".raw");
        path.truncate(PATH_MAX - 1);
        let path = CString::new(path).expect("NUL-free raw filename");
        buf.save(&path, &format!("{w} {h} {depth} {pf} {}\n", buf.row));
        log!(
            "[texraw] ser=%llu %lux%lux%lu format %lu → %s",
            serial,
            w,
            h,
            depth,
            pf,
            path.as_ptr()
        );
    }
}

unsafe fn dump_volumes(pattern: &CStr) {
    unsafe {
        let Some(list) = env(c"DM_NVN_TEXRAW") else {
            return;
        };
        for item in fields(&list) {
            if item.to_bytes().starts_with(b"info") {
                let n = (*HOST.ninfo).max(0) as usize;
                if n != 0 {
                    let serials = std::slice::from_raw_parts(HOST.info, n);
                    let expanded = CString::new(
                        serials
                            .iter()
                            .map(u64::to_string)
                            .collect::<Vec<_>>()
                            .join(","),
                    )
                    .unwrap();
                    setenv(c"DM_NVN_TEXRAW".as_ptr(), expanded.as_ptr(), 1);
                    log!("[texraw] info → %s", expanded.as_ptr());
                    for &serial in serials {
                        dump_volume(pattern, serial);
                    }
                    break;
                }
            } else {
                dump_volume(pattern, atoll(item.as_ptr()) as u64);
            }
        }
    }
}

// Keep compilation behind the renderer's existing serialization gate. The
// diagnostic shader samples a single mip/slice and clamps into RGBA8.
const SHADER: &CStr = c"#include <metal_stdlib>
using namespace metal;
struct V { float4 p [[position]]; float2 uv; };
vertex V vs(uint id [[vertex_id]]) {
    float2 uv = float2((id << 1) & 2, id & 2);
    V o;
    o.p = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = uv;
    return o;
}
fragment float4 fs(V in [[stage_in]], texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) {
    float4 c = t.sample(s, in.uv);
    return float4(c.rgb, 1);
}
";

struct Pipeline {
    render: Owned,
    sampler: Owned,
}
// MTLRenderPipelineState and MTLSamplerState are immutable, thread-safe
// objects held at +1 for the lifetime of the renderer.
unsafe impl Send for Pipeline {}
unsafe impl Sync for Pipeline {}

impl Pipeline {
    unsafe fn get() -> Option<&'static Self> {
        static PIPELINE: OnceLock<Pipeline> = OnceLock::new();
        unsafe {
            if let Some(p) = PIPELINE.get() {
                return Some(p);
            }
            let mut error = null_mut();
            let library = Owned(feo_capture_lib(string(SHADER), &mut error));
            let descriptor =
                Owned(send!(objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr()), c"new"; Id));
            let vs = Owned(send!(library.0, c"newFunctionWithName:", Id => string(c"vs"); Id));
            let fs = Owned(send!(library.0, c"newFunctionWithName:", Id => string(c"fs"); Id));
            send!(descriptor.0, c"setVertexFunction:", Id => vs.0; ());
            send!(descriptor.0, c"setFragmentFunction:", Id => fs.0; ());
            send!(color(descriptor.0,0), c"setPixelFormat:", usize => RGBA; ());
            let render = Owned(feo_capture_pipeline(descriptor.0, &mut error));
            let sd = Owned(send!(objc_getClass(c"MTLSamplerDescriptor".as_ptr()), c"new"; Id));
            let sampler =
                Owned(send!(*HOST.dev, c"newSamplerStateWithDescriptor:", Id => sd.0; Id));
            if render.0.is_null() {
                let desc = send!(error, c"localizedDescription"; Id);
                log!(
                    "[RED] TEXDUMP pipeline failed %s",
                    send!(desc, c"UTF8String"; Text)
                );
                return None;
            }
            let _ = PIPELINE.set(Self { render, sampler });
            PIPELINE.get()
        }
    }

    unsafe fn draw(&self, t: Id, key: Key, pf: usize, w: usize, h: usize) -> Owned {
        unsafe {
            let view = Owned(
                send!(t, c"newTextureViewWithPixelFormat:textureType:levels:slices:",
                usize => pf, usize => TWO_D, Range => Range(key.level,1), Range => Range(key.slice,1); Id),
            );
            let out = texture(w, h, RGBA, 0);
            let cb = Owned(feo_capture_cb());
            let rp = send!(objc_getClass(c"MTLRenderPassDescriptor".as_ptr()), c"renderPassDescriptor"; Id);
            let target = color(rp, 0);
            send!(target, c"setTexture:", Id => out.0; ());
            send!(target, c"setLoadAction:", usize => 0; ());
            send!(target, c"setStoreAction:", usize => 1; ());
            let encoder = send!(cb.0, c"renderCommandEncoderWithDescriptor:", Id => rp; Id);
            send!(encoder, c"setRenderPipelineState:", Id => self.render.0; ());
            send!(encoder, c"setFragmentTexture:atIndex:", Id => view.0, usize => 0; ());
            send!(encoder, c"setFragmentSamplerState:atIndex:", Id => self.sampler.0, usize => 0; ());
            send!(encoder, c"drawPrimitives:vertexStart:vertexCount:", usize => 3, usize => 0, usize => 3; ());
            send!(encoder, c"endEncoding"; ());
            wait(cb.0);
            out
        }
    }

    unsafe fn dump(&self, pattern: &CStr, entry: Id, snapraw: bool) {
        unsafe {
            let t = item(entry, 0);
            let key = Key::from_array(entry);
            let Key {
                serial,
                level,
                slice,
            } = key;
            let pass =
                (send!(entry, c"count"; usize) > 4).then(|| send!(item(entry,4), c"intValue"; i32));
            let kind = send!(t, c"textureType"; usize);
            if !matches!(kind, TWO_D | ARRAY) {
                log!("[texdump] ser=%llu type %lu skipped", serial, kind);
                return;
            }
            let pf = send!(t, c"pixelFormat"; usize);
            let (w, h) = dimensions(t, level);
            if snapraw {
                let bpp = mtl_pf_bytes(pf);
                if bpp == 0 {
                    log!(
                        "[texdump] ser=%llu format %lu unsupported for SNAPRAW, skipping raw file",
                        serial,
                        pf
                    );
                } else if let Some(buf) =
                    Buffer::new(w, h, bpp, 1).filter(|b| b.read(t, level, CopyMode::Image))
                {
                    buf.save(
                        &dump_path(pattern, key, pass, true),
                        &format!("{w} {h} {pf} {}\n", buf.row),
                    );
                } else {
                    log!(
                        "[RED] texdump: Metal readback did not complete for %llu",
                        serial
                    );
                }
            }
            let out = self.draw(t, key, pf, w, h);
            let path = dump_path(pattern, key, pass, false);
            log!(
                "[texdump] ser=%llu lv=%lu layer %lu format %lu %lux%lu",
                serial,
                level,
                slice,
                pf,
                w,
                h
            );
            feo_m8_shot(out.0, path.as_ptr(), 0, null(), 0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn td_dump() {
    unsafe {
        let h = &HOST;
        *h.done = 1;
        feo_capture_end();
        feo_capture_finish();
        let Some(pipeline) = Pipeline::get() else {
            return;
        };
        let path = {
            let _guard = DUMP_PATH.lock().unwrap_or_else(|e| e.into_inner());
            if (*h.path).is_null() {
                return;
            }
            CStr::from_ptr(*h.path).to_owned()
        };
        let n = send!(*h.list, c"count"; usize);
        log!("[texdump] frame %ld: %lu color targets", *h.target, n);
        dump_volumes(&path);
        let raw =
            env(c"DM_NVN_SNAPRAW").is_some_and(|s| !matches!(s.as_bytes(), b"" | b"0" | b"off"));
        for i in 0..n {
            pipeline.dump(&path, item(*h.list, i), raw);
        }
        send!(*h.list, c"removeAllObjects"; ());
    }
}
