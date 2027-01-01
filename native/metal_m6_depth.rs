// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Same-pass render-target feedback. A fragment draw can see pre-draw pixels
//! through either a typed binding or the global texture pool. NVN makes writes
//! visible at barriers. Metal requires a separate view, a tile read, a snapshot
//! or a pass boundary to avoid overlapping render and sample accesses.
//!
//! Replay owns the pass, caches and draw counters. Texture registrations are
//! inspected only under the registry lock, except for atomic lookaside tags.
//! Blits may reenter the write tracker. Never hold a mutable borrow of cache
//! storage over an encoder call. The renderer keeps its normal teardown roots.
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null, null_mut},
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};
use std::sync::OnceLock;

type Id = *mut c_void;
type Opaque<const N: usize> = [MaybeUninit<u8>; N];

#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: i32,
    flags: i32,
    samples: i32,
    shape: Opaque<76>,
    pool: Id,
    offset: i64,
    layout: Opaque<8>,
    serial: u64,
}

#[repr(C)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    levels: u8,
    format: u16,
    layer: u16,
    extra: Opaque<8>,
}

#[repr(C)]
struct Targets {
    n: i32,
    colors: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    view: View,
    has_view: u8,
}

#[repr(C)]
struct Registration {
    ok: i32,
    pkg: i32,
    view: Id,
    family: Opaque<16>,
    rid: u64,
    state: Opaque<48>,
    texture: Texture,
    descriptor: View,
    has_view: i32,
    buffer: Opaque<24>,
    bridges: [Id; 5],
    sources: Opaque<40>,
    ids: [u64; 5],
    views: Opaque<124>,
    gone: i32,
    spare: Opaque<88>,
}

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    ty: u8,
    format: u8,
    slot: u16,
    argument: u16,
    offset: u16,
    n: u16,
    extra: Opaque<4>,
    atomic: u8,
    tail: Opaque<11>,
}

const TEX: u8 = 3;
const IMAGE: u8 = 4;
const UNIFORM: u8 = 13;
const POOL: u8 = 22;
const IMAGE_POOL: u8 = 43;

#[repr(C)]
struct UniformCache {
    probes: [MaybeUninit<u64>; 32],
    probed: u16,
}

#[repr(C)]
struct Pass {
    formats: Opaque<80>,
    serial: u64,
    layered: i32,
    source: Id,
    heap: Id,
    level: i32,
    layer: i32,
    width: usize,
    height: usize,
    bytes: u64,
    omit: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Rect {
    x: u32,
    y: u32,
    right: u32,
    bottom: u32,
}

#[repr(C)]
struct Cache {
    serial: u64,
    barrier: u64,
    texture_barrier: u64,
    sub: u64,
    used: u64,
    draw: u64,
    level: i32,
    layer: i32,
    levels: u32,
    snap: Id,
    view: Id,
    format: u32,
    ty: u8,
    swizzle: [u8; 4],
    root: Id,
    source: Id,
    heap: Id,
    sparse: u64,
    incremental: i32,
    full: i32,
    count: i32,
    rects: [Rect; 16],
}

#[repr(C)]
struct Shape {
    format: usize,
    ty: usize,
    width: usize,
    height: usize,
    array: usize,
    levels: usize,
}
#[repr(C)]
struct ViewKey {
    format: u32,
    level: u32,
    levels: u32,
    layer: u32,
    layers: u32,
    ty: u8,
    swizzle: [u8; 4],
    pad: [u8; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Generations {
    uniform: u64,
    reads: u64,
    deferred: u64,
    pool: u64,
    pending: i32,
    base: i32,
}
#[repr(C)]
struct Negative {
    shader: Id,
    arguments: u64,
    bindings: u64,
    pass: u64,
    targets: u64,
    depth: u64,
    serials: [u64; 8],
    uniform: u64,
    reads: u64,
    deferred: u64,
    pool: u64,
    n: i32,
    pending: i32,
    base: i32,
    mask: u32,
    omit: u8,
}
#[repr(C)]
struct DepthCache {
    arguments: u64,
    bindings: u64,
    serial: u64,
    gens: Generations,
}
#[repr(C)]
struct FastCache {
    pass: u64,
    targets: u64,
    arguments: u64,
    bindings: u64,
    ordinal: u64,
    gens: Generations,
}
#[repr(C)]
struct Shader {
    fs: Id,
    key: *const c_char,
    bindings: *const Binding,
    indices: *const u8,
    depth: *mut DepthCache,
    fast: *mut FastCache,
    mask: *mut u8,
    has_depth: *mut u8,
    count: i32,
    texu_mask: i32,
    texu_ok: i32,
    bindless: i32,
    pool: i32,
    dynamic: i32,
    colors: i32,
}

#[repr(C)]
struct Table {
    buffer: Id,
    ty: i32,
    format: i32,
}

// Addresses, not copies. Flush, deferred clears and argument encoding can
// change these during one call. The table itself is read-only for its lifetime.
#[repr(C)]
struct Feedback {
    cache: *mut Cache,
    pass: *const Pass,
    rt: *const Targets,
    negative: *mut Negative,
    encoder: *const Id,
    clear_d: *const u8,
    clear_s: *const u8,
    prefer: *const u8,
    n: *mut i32,
    rebind: *mut i32,
    mode: *const i32,
    on: *mut i32,
    rect: *mut i32,
    any: *mut i32,
    pool_read: *mut i32,
    tiled: *const i32,
    base: *const i32,
    nlc: *const i32,
    pending: *const i32,
    over: *const i32,
    storage_over: *const i32,
    written: *mut u32,
    read: *mut u32,
    dread: *mut u32,
    dwrote: *mut u32,
    draw: *mut u64,
    seq: *mut u64,
    copies: *mut u64,
    reuse: *mut u64,
    splits: *mut u64,
    pass_num: *const u64,
    stat_pass: *const u64,
    setrt: *const u64,
    bar: *const u64,
    tex_bar: *const u64,
    sub: *const u64,
    agen: *const u64,
    ugen: *const u64,
    slots: *const u64,
    rcg: *const u64,
    ubdv: *const u64,
    tile_seq: *mut u64,
    tiles: *mut u64,
    wait: *const u64,
    dcopies: *mut u64,
    dreuse: *mut u64,
    dsplits: *mut u64,
    split_ser: *mut u64,
    split_bar: *mut u64,
    split_sub: *mut u64,
    split_root: *mut Id,
    snaps: *mut u64,
    whole: *mut u64,
    rects: *mut u64,
    none: *mut u64,
    bytes: *mut u64,
    would_copy: *mut u64,
    sources: *mut Id,
    uses: *mut Id,
    rid: *mut u64,
    types: *mut u8,
    frame: *const AtomicU64,
    fgen: *const AtomicU64,
    sers: *const AtomicU64,
    locs: *const AtomicU64,
    reg: *const AtomicU64,
    storage: *const AtomicU64,
    red: *const AtomicI32,
    sub_reg: *const u64,
    tex_gen: *const u64,
    pool_seq: *mut u64,
    pool_ser: *mut u64,
    pool_bar: *mut u64,
    pool_sub: *mut u64,
    pool_reg: *mut u64,
    pool_storage: *mut u64,
    pool_gen: *mut u64,
    dw_seq: *const u64,
    snap_seq: *mut u64,
    nt: *mut i32,
    pool_base: *mut i32,
    copied: *mut i32,
    tables: *mut Table,
    snapshot: *mut Id,
    root: *mut Id,
    views: *mut Id,
    ids: *mut *mut i32,
    count: *mut i32,
    capacity: *mut i32,
    membership: *mut *mut u8,
    size: *mut i32,
    generation: *mut u64,
    registry: *const *const Registration,
    registered: *const i32,
    lock: *mut u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    start: usize,
    len: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Triple(usize, usize, usize);
#[repr(C)]
struct Swizzle([u8; 4]);
#[repr(C)]
struct ResourceId(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Scissor {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}
#[repr(C)]
#[derive(PartialEq, Eq)]
struct AliasKey([u64; 7]);

const _: () = {
    assert!(size_of::<Feedback>() == 760 && offset_of!(Feedback, views) == 680);
    assert!(size_of::<Cache>() == 400 && offset_of!(Cache, rects) == 140);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, offset) == 104);
    assert!(size_of::<Registration>() == 600 && offset_of!(Registration, bridges) == 264);
    assert!(offset_of!(Registration, gone) == 508 && size_of::<Targets>() == 240);
    assert!(size_of::<Pass>() == 152 && offset_of!(Pass, source) == 96);
    assert!(size_of::<Negative>() == 168 && size_of::<Shader>() == 96);
    assert!(size_of::<DepthCache>() == 64 && size_of::<FastCache>() == 80);
    assert!(size_of::<UniformCache>() == 264 && size_of::<ViewKey>() == 28);
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, atomic) == 16);
};

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn objc_retain(o: Id) -> Id;
    fn objc_release(o: Id);
    fn objc_storeStrong(slot: *mut Id, o: Id);
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
}
unsafe extern "C" {
    static feo_feedback: Feedback;
    static __stderrp: Id;
    fn flockfile(f: Id);
    fn funlockfile(f: Id);
    fn fprintf(f: Id, format: *const c_char, ...) -> i32;
    fn dm_log(format: *const c_char, ...);
    fn realloc(p: Id, bytes: usize) -> Id;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn nvn_sparse_pool(pool: *const c_void) -> i32;
    fn nvn_sparse_gen() -> u64;
    fn own_resolve_ref(serial: u64) -> Id;
    fn rt_sub(t: *const core::ffi::c_void, k: i32, serial: *mut u64, lv: *mut i32, sl: *mut i32);
    fn feo_fb_dup_omit(t: *const Targets, prefer: u8) -> u8;
    fn tex_alias_key(t: *const core::ffi::c_void) -> AliasKey;
    fn feo_fbd_inv(t: Id, color: i32);
    fn feo_fbd_pool_write(t: Id);
    fn feo_fbd_rect(mode: *mut i32) -> i32;
    fn feo_fb_flush(end: i32);
    fn feo_fb_sync();
    fn feo_fb_dirty(all: i32);
    fn feo_fb_before_write(planes: u32);
    fn feo_fb_stencil() -> i32;
    fn feo_fb_enabled() -> i32;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn feo_fb_dump() -> i32;
    fn feo_fb_pool_gen() -> u64;
    fn feo_fb_clear(t: *const Texture, land: i32) -> i32;
    fn feo_fb_defer(t: Id, release: i32);
    fn feo_fb_blit() -> Id;
    fn feo_fb_copy(
        encoder: Id,
        base: Id,
        snap: Id,
        sl: usize,
        lv: usize,
        ds: usize,
        dl: usize,
        origin: Triple,
        size: Triple,
    );
    fn feo_fb_valid(base: Id, snap: Id) -> i32;
    fn feo_fb_snap(
        serial: u64,
        root: Id,
        lv: i32,
        sl: i32,
        shape: *const Shape,
        force: i32,
        image: i32,
        fresh: *mut i32,
    ) -> *mut Cache;
    fn feo_fb_root(t: *const Texture, root: *mut Id) -> Id;
    fn feo_fb_alias(tid: i32, t: *const Texture, root: *mut Id) -> i32;
    fn feo_fb_planes(tid: i32, serial: u64, b: *const Binding) -> u32;
    fn feo_fb_direct(
        u: *mut UniformCache,
        fs: Id,
        t: *const Texture,
        loc: u64,
        root: *mut Id,
        colors: i32,
    ) -> u32;
    fn feo_fb_tid(u: *mut UniformCache, b: *const Binding, handle: *mut u64) -> i32;
    fn feo_fb_texture(tid: i32, image: *const Binding) -> Id;
    fn feo_fb_view(base: Id, key: *const ViewKey, put: Id, pool: Id) -> Id;
    fn feo_fb_reach(
        fs: Id,
        reg: u32,
        sid: i32,
        levels: i32,
        lo: *mut i32,
        hs: *mut i32,
        hi: *mut i32,
    ) -> i32;
    fn feo_fb_tile(pr: Id, wm: u32, tile: *mut u64) -> i32;
    fn feo_fb_tile_mask() -> i32;
    fn feo_fb_want(fs: Id, reg: u32);
    fn feo_fb_pool_read(t: *const Texture) -> i32;
    fn feo_fb_reg(g: u64, tid: *mut i32, samp: *mut i32) -> i32;
    fn feo_fb_table(ty: i32, pf: i32, base: i32, reg: *mut u64, storage: *mut u64) -> *const u8;
    fn feo_fb_take(n: usize) -> Id;
    fn feo_fb_give(b: Id);
    fn feo_fb_allocate(w: usize, h: usize, pf: usize) -> Id;
    fn feo_fb_res_add(t: Id);
    fn feo_fb_lists(fs: Id, shader: *mut Shader);
}

// Cache selectors once per call site. arm64 uses the concrete method ABI,
// including NSRange by value and four-byte MTLTextureSwizzleChannels.
macro_rules! msg {
    ($receiver:expr, $name:literal $(, $t:ty => $a:expr)*; $ret:ty) => {{
        static SEL: OnceLock<usize> = OnceLock::new();
        let sel = *SEL.get_or_init(|| sel_registerName($name.as_ptr()) as usize) as Id;
        let invoke: unsafe extern "C" fn(Id,Id $(,$t)*) -> $ret =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($receiver,sel $(,$a)*)
    }};
}
macro_rules! log {
    ($format:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$format,"\0").as_ptr().cast() $(,$arg)*)
    };
}
macro_rules! red_once {
    ($key:literal,$format:literal $(,$arg:expr)* $(,)?) => {
        if (*feo_feedback.red.add($key)).fetch_add(1,Ordering::Relaxed)==0 {
            dm_log(concat!("[dm] [nvn-mtl] [RED] ",$format,"\0").as_ptr().cast() $(,$arg)*);
        }
    };
}
macro_rules! dump {
    ($format:literal $(,$arg:expr)* $(,)?) => {
        if feo_fb_dump()!=0 {
            let f=__stderrp;
            flockfile(f);
            fprintf(f,concat!("[pass] F%llu ",$format,"\n\0").as_ptr().cast(),(*feo_feedback.frame).load(Ordering::SeqCst) $(,$arg)*);
            funlockfile(f);
        }
    };
}

struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}
struct Lock(*mut u32);
impl Lock {
    unsafe fn registry() -> Self {
        unsafe {
            os_unfair_lock_lock(feo_feedback.lock);
            Self(feo_feedback.lock)
        }
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) }
    }
}

impl Rect {
    fn bounded(bounds: [i64; 4], width: usize, height: usize) -> Option<Self> {
        let [x, y, right, bottom] = bounds;
        let x = x.max(0);
        let y = y.max(0);
        let right = right.min(width as i64);
        let bottom = bottom.min(height as i64);
        if right <= x || bottom <= y {
            return None;
        }
        Some(Self {
            x: x as u32 & !15,
            y: y as u32 & !15,
            right: (((right + 15) & !15) as usize).min(width) as u32,
            bottom: (((bottom + 15) & !15) as usize).min(height) as u32,
        })
    }

    fn overlaps(self, other: Self) -> bool {
        self.x < other.right
            && other.x < self.right
            && self.y < other.bottom
            && other.y < self.bottom
    }

    fn union(self, other: Self) -> Self {
        Self {
            x: self.x.min(other.x),
            y: self.y.min(other.y),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    fn area(self) -> u64 {
        u64::from(self.right - self.x) * u64::from(self.bottom - self.y)
    }
}

impl Cache {
    // Metal 4 can execute blits concurrently. Merge repeatedly until no
    // two rectangles share a tile, including tiles spanned by a new union.
    fn add(&mut self, mut incoming: Rect) {
        let mut count = self.count as usize;
        while let Some(pos) = self.rects[..count]
            .iter()
            .position(|q| q.overlaps(incoming))
        {
            let old = self.rects[pos];
            incoming = old.union(incoming);
            if old == incoming {
                self.count = count as i32;
                return;
            }
            count -= 1;
            self.rects[pos] = self.rects[count];
        }
        if count == self.rects.len() {
            incoming = self.rects.iter().copied().fold(incoming, Rect::union);
            count = 0;
        }
        self.rects[count] = incoming;
        self.count = (count + 1) as i32;
    }
}

fn record(caches: &mut [Cache; 8], source: Id, heap: Id, bounded: Option<(i32, i32, Rect)>) {
    for e in caches {
        if e.incremental == 0 || e.full != 0 {
            continue;
        }
        if e.source != source {
            if !heap.is_null() && heap == e.heap {
                e.full = 1;
            }
        } else if let Some((lv, sl, rect)) = bounded {
            if lv == e.level && sl == e.layer {
                e.add(rect);
            }
        } else {
            e.full = 1;
        }
    }
}

fn clip(sc: Scissor, viewport: Option<[f32; 4]>) -> Option<[i64; 4]> {
    let mut bounds = [
        sc.x as i64,
        sc.y as i64,
        sc.x.wrapping_add(sc.width) as i64,
        sc.y.wrapping_add(sc.height) as i64,
    ];
    // Point sprites bypass viewport clipping (their scissor still applies).
    if let Some(v) = viewport {
        if !v.iter().all(|x| x.abs() <= 1e7) {
            return None;
        }
        let [x, y, w, h] = v.map(f64::from);
        bounds[0] = bounds[0].max(x.min(x + w).floor() as i64 - 8);
        bounds[1] = bounds[1].max(y.min(y + h).floor() as i64 - 8);
        bounds[2] = bounds[2].min(x.max(x + w).ceil() as i64 + 8);
        bounds[3] = bounds[3].min(y.max(y + h).ceil() as i64 + 8);
    }
    Some(bounds)
}

unsafe fn track(bounds: Option<[i64; 4]>) {
    unsafe {
        let f = &feo_feedback;
        let p = &*f.pass;
        if *f.any == 0 || p.source.is_null() {
            return;
        }
        let update = if let Some(b) = bounds {
            let Some(rect) = Rect::bounded(b, p.width, p.height) else {
                return;
            };
            Some((p.level, p.layer, rect))
        } else {
            None
        };
        record(&mut *f.cache.cast(), p.source, p.heap, update);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fbd_add(x: i64, y: i64, right: i64, bottom: i64) {
    unsafe { track(Some([x, y, right, bottom])) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fbd_draw(sc: Scissor, viewport: *const [f32; 4], unbounded: i32) {
    unsafe {
        track(if unbounded != 0 {
            None
        } else {
            clip(sc, viewport.as_ref().copied())
        })
    }
}

unsafe fn root(mut t: Id) -> Id {
    unsafe {
        loop {
            let parent = msg!(t,c"parentTexture";Id);
            if parent.is_null() {
                return t;
            }
            t = parent;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fbd_written(t: Id) {
    unsafe {
        if t.is_null() {
            return;
        }
        let f = &feo_feedback;
        if !(*f.root).is_null() {
            feo_fbd_pool_write(t);
        }
        if *f.any != 0 {
            let base = root(t);
            let heap = msg!(base,c"heap";Id);
            record(&mut *f.cache.cast(), base, heap, None);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fbd_begin(descriptor: Id, main: i32) {
    unsafe {
        if descriptor.is_null() {
            return;
        }
        let depth = msg!(descriptor,c"depthAttachment";Id);
        let stencil = msg!(descriptor,c"stencilAttachment";Id);
        let planes = [depth, stencil];
        let textures = planes.map(|a| msg!(a,c"texture";Id));
        let unbounded = main == 0 || msg!(descriptor,c"renderTargetArrayLength";usize) > 1;
        let resolves = planes.map(|a| msg!(a,c"resolveTexture";Id));
        for t in resolves {
            if !t.is_null() {
                feo_fbd_inv(t, 0);
            }
        }
        if unbounded {
            for t in textures {
                if !t.is_null() {
                    feo_fbd_inv(t, 0);
                }
            }
        }
        let colors = msg!(descriptor,c"colorAttachments";Id);
        for i in 0..8 {
            let attachment = msg!(colors,c"objectAtIndexedSubscript:",usize=>i; Id);
            let resolve = msg!(attachment,c"resolveTexture";Id);
            if !resolve.is_null() {
                feo_fbd_inv(resolve, 1);
            }
            if unbounded {
                let t = msg!(attachment,c"texture";Id);
                if !t.is_null() {
                    feo_fbd_inv(t, 1);
                }
            }
        }
        if *feo_feedback.any == 0 && (*feo_feedback.root).is_null() {
            return;
        }
        for t in resolves {
            feo_fbd_written(t);
        }
        for (a, t) in planes.into_iter().zip(textures) {
            if !t.is_null() && (unbounded || msg!(a,c"loadAction";usize) == 2) {
                feo_fbd_written(t);
            }
        }
    }
}

const D2: usize = 2;
const ARRAY: usize = 3;
const CUBE: usize = 5;
const CUBE_ARRAY: usize = 6;
const MS_ARRAY: usize = 8;

unsafe fn size(t: Id) -> (usize, usize, usize) {
    unsafe {
        (
            msg!(t,c"width";usize),
            msg!(t,c"height";usize),
            msg!(t,c"pixelFormat";usize),
        )
    }
}

unsafe fn root_offset(mut t: Id) -> (Id, usize, usize) {
    unsafe {
        let (mut level, mut slice) = (0, 0);
        loop {
            let parent = msg!(t,c"parentTexture";Id);
            if parent.is_null() {
                return (t, level, slice);
            }
            level += msg!(t,c"parentRelativeLevel";usize);
            slice += msg!(t,c"parentRelativeSlice";usize);
            t = parent;
        }
    }
}

unsafe fn view(
    base: Id,
    format: usize,
    ty: usize,
    levels: Range,
    slices: Range,
    swizzle: [u8; 4],
) -> Owned {
    unsafe {
        Owned(
            msg!(base,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
            usize=>format,usize=>ty,Range=>levels,Range=>slices,Swizzle=>Swizzle(swizzle);Id),
        )
    }
}

const FIRST: Range = Range { start: 0, len: 1 };

unsafe fn identity(t: Id, format: usize, ty: usize, swizzle: [u8; 4]) -> bool {
    unsafe {
        format == msg!(t,c"pixelFormat";usize)
            && ty == msg!(t,c"textureType";usize)
            && swizzle == [2, 3, 4, 5]
    }
}

unsafe fn depth_view(e: *mut Cache, format: usize, ty: u8, swizzle: [u8; 4]) -> Owned {
    unsafe {
        let snap = (*e).snap;
        if identity(snap, format, ty as usize, swizzle) {
            return Owned(objc_retain(snap));
        }
        let old = (*e).view;
        if !old.is_null()
            && (*e).format == format as u32
            && (*e).ty == ty
            && (*e).swizzle == swizzle
        {
            return Owned(objc_retain(old));
        }
        let new = view(snap, format, ty as usize, FIRST, FIRST, swizzle);
        if !new.0.is_null() {
            if !old.is_null() {
                feo_fb_defer(old, 0);
            }
            objc_storeStrong(&raw mut (*e).view, new.0);
            (*e).format = format as u32;
            (*e).ty = ty;
            (*e).swizzle = swizzle;
        }
        new
    }
}

impl Feedback {
    unsafe fn open(&self) -> bool {
        unsafe { !(*self.encoder).is_null() }
    }
    unsafe fn frame(&self) -> u64 {
        unsafe { (*self.frame).load(Ordering::SeqCst) }
    }
    unsafe fn ordinal(&self) -> u64 {
        unsafe { (*self.stat_pass).wrapping_add(u64::from(!self.open())) }
    }
    unsafe fn clears(&self) -> u32 {
        unsafe { u32::from(*self.clear_d != 0) | (u32::from(*self.clear_s != 0) << 1) }
    }
    unsafe fn earlier(&self) -> u32 {
        unsafe {
            if self.open() {
                *self.dwrote
            } else {
                self.clears()
            }
        }
    }
    unsafe fn pending_clear(&self, t: *const Texture, land: bool) -> bool {
        unsafe { *self.nlc != 0 && feo_fb_clear(t, i32::from(land)) != 0 }
    }
    unsafe fn subresource(&self, index: i32) -> (i32, i32) {
        unsafe {
            let (mut serial, mut level, mut layer) = (0, 0, 0);
            rt_sub(self.rt.cast(), index, &mut serial, &mut level, &mut layer);
            (level, layer)
        }
    }
    unsafe fn duplicate(&self, source: Id, ty: u8) -> bool {
        unsafe {
            (0..*self.n as usize).any(|i| {
                *self.sources.add(i) == source
                    && (*self.types.add(i) == 255 || *self.types.add(i) == ty)
            })
        }
    }
    unsafe fn bind(&self, source: Id, t: Id, ty: u8) {
        unsafe {
            let i = *self.n as usize;
            let slot = self.uses.add(i);
            if !(*slot).is_null() && *slot != t {
                feo_fb_defer(*slot, 0);
            }
            *self.sources.add(i) = source;
            objc_storeStrong(slot, t);
            *self.rid.add(i) = msg!(t,c"gpuResourceID";ResourceId).0;
            *self.types.add(i) = ty;
            *self.n += 1;
        }
    }
    unsafe fn stamp(&self, e: *mut Cache, fresh: bool) {
        unsafe {
            if fresh || (*e).barrier == u64::MAX {
                (*e).barrier = *self.bar;
            }
            (*e).texture_barrier = *self.tex_bar;
            (*e).sub = *self.sub;
        }
    }
}

// Capture before fb_snap_shape can reuse or evict the selected cache entry.
struct Previous {
    entry: *mut Cache,
    texture: Id,
    rects: [Rect; 16],
    n: usize,
}
impl Previous {
    unsafe fn find(serial: u64, base: Id, lv: i32, sl: i32) -> Option<Self> {
        unsafe {
            let f = &feo_feedback;
            let generation = nvn_sparse_gen();
            for i in 0..8 {
                let p = f.cache.add(i);
                let e = &*p;
                if e.incremental != 0
                    && !e.snap.is_null()
                    && (e.serial == serial || (e.sub == *f.sub && e.root == base))
                    && e.level == lv
                    && e.layer == sl
                    && e.source == base
                    && e.sparse == generation
                {
                    if e.full != 0 {
                        return None;
                    }
                    return Some(Self {
                        entry: p,
                        texture: e.snap,
                        rects: e.rects,
                        n: e.count as usize,
                    });
                }
            }
            None
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Copies {
    Skip,
    Partial(u64),
    Whole,
}

fn copies(rects: Option<&[Rect]>, pixels: u64) -> Copies {
    let Some(rects) = rects else {
        return Copies::Whole;
    };
    if rects.is_empty() {
        return Copies::Skip;
    }
    let area = rects.iter().map(|r| r.area()).sum::<u64>();
    if rects.len() > 1 && area * 4 >= pixels * 3 {
        Copies::Whole
    } else {
        Copies::Partial(area)
    }
}

unsafe fn report(f: &Feedback) {
    unsafe {
        let n = *f.snaps;
        if matches!(n, 1 | 10 | 100) || (n != 0 && n.is_multiple_of(2000)) {
            log!(
                "depth snapshots by rectangle so far: %llu (%llu by rectangles, %llu with nothing to copy, %llu whole); copied %.1f MB where whole copies would have been %.1f MB",
                n,
                *f.rects,
                *f.none,
                *f.whole,
                *f.bytes as f64 / 1048576.0,
                *f.would_copy as f64 / 1048576.0
            );
        }
    }
}

struct DepthCopy {
    base: Id,
    lv: i32,
    sl: i32,
    shape: Shape,
    bounded: bool,
    sparse: bool,
    previous: Option<Previous>,
}

impl DepthCopy {
    unsafe fn encode(&self, f: &Feedback, e: *mut Cache) -> bool {
        unsafe {
            let rects = self
                .previous
                .as_ref()
                .filter(|p| p.entry == e && p.texture == (*e).snap)
                .map(|p| &p.rects[..p.n]);
            let bytes = match self.shape.format {
                250 => 2,
                260 => 5,
                _ => 4,
            };
            let (w, h) = (self.shape.width, self.shape.height);
            let pixels = (w * h) as u64;
            let plan = copies(rects, pixels);
            if plan == Copies::Skip {
                *f.none += 1;
            } else {
                if f.open() {
                    *f.splits += 1;
                }
                f.pending_clear((*f.rt).depth, true);
                feo_fb_flush(0);
                let encoder = feo_fb_blit();
                let copy = |origin, extent| {
                    feo_fb_copy(
                        encoder,
                        self.base,
                        (*e).snap,
                        self.sl as usize,
                        self.lv as usize,
                        0,
                        0,
                        origin,
                        extent,
                    )
                };
                if let Copies::Partial(area) = plan {
                    *f.rects += 1;
                    for r in rects.unwrap_or_default() {
                        copy(
                            Triple(r.x as usize, r.y as usize, 0),
                            Triple((r.right - r.x) as usize, (r.bottom - r.y) as usize, 1),
                        );
                    }
                    *f.bytes += area * bytes;
                } else {
                    copy(Triple(0, 0, 0), Triple(w, h, 1));
                    if self.bounded {
                        *f.whole += 1;
                        *f.bytes += pixels * bytes;
                    }
                }
                f.stamp(e, true);
                feo_fb_sync();
            }
            if self.bounded && !self.sparse {
                (*e).incremental = 1;
                (*e).source = self.base;
                (*e).heap = msg!(self.base,c"heap";Id);
                (*e).sparse = nvn_sparse_gen();
                (*e).full = 0;
                (*e).count = 0;
                *f.any = 1;
                *f.snaps += 1;
                *f.would_copy += pixels * bytes;
                report(f);
            }
            plan == Copies::Skip
        }
    }
}

fn frequency(n: u64) -> bool {
    matches!(n, 1 | 10 | 1000) || n.is_multiple_of(100000)
}

unsafe fn depth_snapshot(shader: &Shader, b: &Binding, tid: i32, serial: u64, reuse: bool) -> bool {
    unsafe {
        let f = &feo_feedback;
        if *f.n >= 4 || !matches!(b.ty as usize, D2 | ARRAY) {
            return false;
        }
        let depth = (*f.rt).depth;
        if reuse && (*f.mode != 1 || f.clears() != 0 || f.pending_clear(depth, false)) {
            return false;
        }
        let (lv, sl) = f.subresource(8);
        let texture = Owned(feo_fb_texture(tid, null()));
        let t = texture.0;
        let ty = msg!(t,c"textureType";usize);
        if t.is_null()
            || (ty != D2 && (ty != ARRAY || msg!(t,c"arrayLength";usize) != 1))
            || msg!(t,c"sampleCount";usize) != 1
            || msg!(t,c"mipmapLevelCount";usize) != 1
        {
            return false;
        }
        if f.duplicate(t, b.ty) {
            return true;
        }
        let (base, level, layer) = root_offset(t);
        if level != lv as usize || layer != sl as usize {
            return false;
        }
        let (w, h, format) = size(base);
        let (w, h) = ((w >> level).max(1), (h >> level).max(1));
        let init = *f.rect < 0;
        let bounded = !reuse && feo_fbd_rect(f.rect) != 0;
        if init && *f.rect == 0 {
            log!(
                "depth snapshots by rectangle off (DM_NVN_FB_DEPTH_RECT=0): whole depth level copied on each barrier"
            );
        }
        let sparse =
            !depth.is_null() && !(*depth).pool.is_null() && nvn_sparse_pool((*depth).pool) != 0;
        let previous = if bounded
            && !sparse
            && f.clears() == 0
            && !f.pending_clear(depth, false)
            && *f.mode != 2
        {
            Previous::find(serial, base, lv, sl)
        } else {
            None
        };
        let plan = DepthCopy {
            base,
            lv,
            sl,
            bounded,
            sparse,
            previous,
            shape: Shape {
                format,
                ty: D2,
                width: w,
                height: h,
                array: 1,
                levels: 1,
            },
        };
        let mut fresh = 0;
        let e = feo_fb_snap(
            serial,
            base,
            lv,
            sl,
            &plan.shape,
            i32::from(*f.mode == 2),
            0,
            if reuse { null_mut() } else { &mut fresh },
        );
        if e.is_null() {
            return false;
        }
        if fresh != 0 {
            (*e).levels = 1;
        }
        let pf = msg!(t,c"pixelFormat";usize);
        let replacement = depth_view(e, pf, b.ty, msg!(t,c"swizzle";Swizzle).0);
        if replacement.0.is_null() {
            if !reuse {
                (*e).serial = 0;
            }
            red_once!(
                163,
                "same-pass depth sampling: cannot create the snapshot view (format %lu type %u); left as is",
                pf,
                u32::from(b.ty)
            );
            return false;
        }
        let skipped = if fresh != 0 {
            plan.encode(f, e)
        } else {
            *f.dreuse += 1;
            false
        };
        f.bind(t, replacement.0, b.ty);
        if fresh == 0 || skipped {
            dump!(
                "N %llu same-pass depth sampling: depth ser=%llu level %d layer %d: this draw samples the copy taken since the last %s",
                f.ordinal(),
                serial,
                lv,
                sl,
                if skipped { c"write" } else { c"barrier" }.as_ptr()
            );
        } else {
            *f.dcopies += 1;
            if frequency(*f.dcopies) {
                log!(
                    "same-pass depth sampling: copy #%llu, %llu draws reused one (frame %llu pass %llu, shader %s slot %d samples its depth attachment ser=%llu %lux%lu format %lu while writing it)",
                    *f.dcopies,
                    *f.dreuse,
                    f.frame(),
                    f.ordinal(),
                    shader.key,
                    i32::from(b.slot),
                    serial,
                    w,
                    h,
                    format
                );
            }
            dump!(
                "N %llu same-pass depth sampling: depth ser=%llu level %d layer %d copied into a snapshot; this draw samples the snapshot",
                f.ordinal(),
                serial,
                lv,
                sl
            );
        }
        true
    }
}

impl Shader {
    // The shader retains its reflection and compact index array for replay.
    unsafe fn textures(&self) -> impl Iterator<Item = &Binding> {
        (0..self.count as usize)
            .map(|i| unsafe { &*self.bindings.add(*self.indices.add(i) as usize) })
    }
    unsafe fn keepable(&self, f: &Feedback) -> bool {
        unsafe {
            self.texu_ok != 0 && (self.texu_mask == 0 || (*f.over == 0 && *f.storage_over == 0))
        }
    }
    unsafe fn depth_hit(&self, f: &Feedback, serial: u64, generation: u64) -> bool {
        unsafe {
            let cached = &mut *self.depth;
            self.texu_ok != 0
                && serial != 0
                && cached.serial == serial
                && cached.arguments == *f.agen
                && cached.bindings == generation
                && cached.gens.clean(f, self.texu_mask as u16)
        }
    }
}

impl Generations {
    unsafe fn capture(f: &Feedback) -> Self {
        unsafe {
            Self {
                uniform: *f.ugen,
                reads: *f.rcg,
                deferred: *f.ubdv,
                pool: feo_fb_pool_gen(),
                pending: *f.pending,
                base: *f.base,
            }
        }
    }

    unsafe fn clean(&mut self, f: &Feedback, mut mask: u16) -> bool {
        unsafe {
            if mask == 0 {
                return true;
            }
            if *f.over != 0
                || *f.storage_over != 0
                || self.reads != *f.rcg
                || self.deferred != *f.ubdv
                || self.pool != feo_fb_pool_gen()
                || self.pending != *f.pending
                || self.base != *f.base
            {
                return false;
            }
            if self.uniform != *f.ugen {
                while mask != 0 {
                    if *f.slots.add(mask.trailing_zeros() as usize) > self.uniform {
                        return false;
                    }
                    mask &= mask - 1;
                }
                self.uniform = *f.ugen;
            }
            true
        }
    }
}

impl Texture {
    fn location(&self) -> u64 {
        if self.pool.is_null() {
            return 0;
        }
        let tag = (self.pool as u64).wrapping_mul(0x9e3779b97f4a7c15)
            ^ (self.offset as u64).wrapping_mul(0xbf58476d1ce4e5b9);
        (tag ^ (tag >> 30)).max(1)
    }
}

struct Read {
    id: i32,
    image: bool,
    uniform: bool,
    handle: u64,
    serial: u64,
}
impl Read {
    unsafe fn get(b: &Binding, u: &mut UniformCache, colors: bool) -> Option<Self> {
        unsafe {
            let image = b.kind == IMAGE && b.write == 0 && b.atomic == 0 && b.slot < 32;
            let uniform = colors && b.kind == UNIFORM && b.n == 0;
            if !image && !uniform && (b.kind != TEX || b.slot >= 256) {
                return None;
            }
            let mut handle = 0;
            let id = feo_fb_tid(u, b, &mut handle);
            if !(0..1 << 20).contains(&id) {
                return None;
            }
            let serial = (*feo_feedback.sers.add(id as usize)).load(Ordering::Relaxed);
            (serial != 0).then_some(Self {
                id,
                image,
                uniform,
                handle,
                serial,
            })
        }
    }
    unsafe fn location(&self) -> u64 {
        unsafe { (*feo_feedback.locs.add(self.id as usize)).load(Ordering::Relaxed) }
    }
}

unsafe fn depth_rule(s: &Shader, u: &mut UniformCache, writes: u32) {
    unsafe {
        let f = &feo_feedback;
        let target = (*f.rt).depth;
        let serial = (*target).serial;
        let location = (*target).location();
        let generation = (*f.fgen).load(Ordering::Acquire);
        if s.depth_hit(f, serial, generation) {
            return;
        }
        let mut root = null_mut();
        let mut direct = if s.bindless != 0 {
            feo_fb_direct(
                u,
                s.fs,
                target,
                location,
                &mut root,
                i32::from((*f.rt).n > 0),
            )
        } else {
            0
        };
        let mut slots = [None; 4];
        let mut n = 0;
        for b in s.textures() {
            let Some(read) = Read::get(b, u, false) else {
                continue;
            };
            if read.serial != serial
                && (location == 0
                    || read.location() != location
                    || feo_fb_alias(read.id, target, &mut root) == 0)
            {
                continue;
            }
            let planes = if read.image {
                3
            } else {
                feo_fb_planes(read.id, read.serial, b)
            };
            if planes == 0 {
                continue;
            }
            if !read.image && n < slots.len() {
                slots[n] = Some((b, read.id, planes));
                n += 1;
            } else {
                direct |= planes;
            }
        }
        if n == 0 && direct == 0 {
            if serial != 0 && s.keepable(f) {
                *s.depth = DepthCache {
                    arguments: *f.agen,
                    bindings: generation,
                    serial,
                    gens: Generations::capture(f),
                };
            }
            return;
        }
        // A flush can advance the pending-write and UBO epochs.
        u.probed = 0;
        (*s.depth).serial = 0;
        if feo_fb_depth_on() == 0 {
            *f.dread |= 3;
            return;
        }
        let earlier = f.earlier();
        let repeat = *f.mode == 1
            && *f.split_bar == *f.tex_bar
            && *f.split_sub == *f.sub
            && (*f.split_ser == serial
                || (!(*f.split_root).is_null() && *f.split_root == feo_fb_root(target, &mut root)));
        for (b, id, planes) in slots.into_iter().flatten() {
            // Read-only draws use the live copy first. A second split in
            // the same barrier can promote to a copy to avoid ping-pong.
            let captured = if planes & writes != 0 {
                depth_snapshot(s, b, id, serial, false)
            } else {
                f.open()
                    && planes & earlier != 0
                    && direct & planes == 0
                    && (depth_snapshot(s, b, id, serial, true)
                        || (repeat && depth_snapshot(s, b, id, serial, false)))
            };
            if !captured {
                direct |= planes;
            }
        }
        if direct & f.earlier() & !writes != 0 {
            *f.splits += 1;
            *f.dsplits += 1;
            feo_fb_flush(0);
            feo_fb_sync();
            *f.split_ser = serial;
            *f.split_root = feo_fb_root(target, &mut root);
            *f.split_bar = *f.tex_bar;
            *f.split_sub = *f.sub;
            if matches!(*f.dsplits, 1 | 1000) || (*f.dsplits).is_multiple_of(100000) {
                log!(
                    "same-pass depth sampling: pass end #%llu, shader %s samples the depth/stencil plane of ser=%llu written earlier (frame %llu pass %llu)",
                    *f.dsplits,
                    s.key,
                    serial,
                    f.frame(),
                    *f.stat_pass
                );
            }
            dump!(
                "N %llu same-pass depth sampling: this draw samples a plane of ser=%llu written earlier: the pass ended before it",
                *f.stat_pass + 1,
                serial
            );
        }
        *f.dread |= direct;
    }
}

impl Registration {
    fn depth(&self) -> bool {
        self.ok != 0
            && self.gone == 0
            && ((0x31..=0x36).contains(&self.texture.format)
                || (self.has_view != 0
                    && self.descriptor.flags & 4 != 0
                    && (0x31..=0x36).contains(&self.descriptor.format)))
    }
    fn find_view(&self, rid: u64, ty: u8) -> Id {
        if self.rid == rid {
            return self.view;
        }
        let i = match ty as usize {
            D2 => 0,
            ARRAY => 1,
            CUBE => 2,
            CUBE_ARRAY => 3,
            _ => return null_mut(),
        };
        if self.ids[i] == rid {
            self.bridges[i]
        } else {
            null_mut()
        }
    }
}

unsafe fn grow<T>(p: *mut *mut T, n: usize, what: *const c_char) {
    unsafe {
        let bytes = size_of::<T>() * n;
        let new = realloc((*p).cast(), bytes);
        if new.is_null() {
            log!("FATAL no memory for %s (%zu bytes)", what, bytes);
            std::process::abort();
        }
        *p = new.cast();
    }
}

impl Feedback {
    unsafe fn add_depth(&self, id: i32) {
        unsafe {
            if id >= *self.size {
                let next = id + 4096;
                grow(
                    self.membership,
                    next as usize,
                    c"depth descriptor membership".as_ptr(),
                );
                (*self.membership)
                    .add(*self.size as usize)
                    .write_bytes(0, (next - *self.size) as usize);
                *self.size = next;
            }
            let member = (*self.membership).add(id as usize);
            if *member != 0 {
                return;
            }
            *member = 1;
            if *self.count == *self.capacity {
                let next = if *self.capacity == 0 {
                    64
                } else {
                    *self.capacity * 2
                };
                grow(self.ids, next as usize, c"depth descriptors".as_ptr());
                *self.capacity = next;
            }
            *(*self.ids).add(*self.count as usize) = id;
            *self.count += 1;
        }
    }

    // Only append while the registration ring covers every intervening
    // generation. Stale IDs are rechecked against the actual table and the
    // current registration. An overwritten ring forces a full rebuild.
    unsafe fn depth_ids(&self) {
        unsafe {
            let now = (*self.reg).load(Ordering::SeqCst);
            let old = *self.generation;
            if now == old {
                return;
            }
            if old != 0 && now.wrapping_sub(old) < 32768 {
                let known = (old + 1..=now).all(|g| {
                    let (mut id, mut sampler) = (0, 0);
                    if feo_fb_reg(g, &mut id, &mut sampler) == 0 {
                        return false;
                    }
                    if sampler == 0
                        && (0..*self.registered).contains(&id)
                        && (*(*self.registry).add(id as usize)).depth()
                    {
                        self.add_depth(id);
                    }
                    true
                });
                if known {
                    *self.generation = now;
                    return;
                }
            }
            if *self.size > 0 {
                (*self.membership).write_bytes(0, *self.size as usize);
            }
            *self.count = 0;
            for id in 0..*self.registered {
                if (*(*self.registry).add(id as usize)).depth() {
                    self.add_depth(id);
                }
            }
            *self.generation = now;
        }
    }
    unsafe fn required_reg(&self, reg: u64) -> u64 {
        unsafe {
            if *self.sub_reg != 0 {
                *self.sub_reg
            } else {
                reg
            }
        }
    }
}

// A different non-sparse independent backing is a previous lifetime of
// this guest range. It cannot feed back and must retain its original ID.
unsafe fn independent(backing: Id, root: Id) -> bool {
    unsafe {
        if backing.is_null()
            || backing == root
            || msg!(backing,c"isSparse";bool)
            || msg!(root,c"isSparse";bool)
            || !msg!(backing,c"buffer";Id).is_null()
            || !msg!(root,c"buffer";Id).is_null()
        {
            return false;
        }
        let heap = msg!(backing,c"heap";Id);
        heap.is_null() || heap != msg!(root,c"heap";Id)
    }
}

unsafe fn replacement(rid: u64, source: Id, root: Id) -> Option<u64> {
    unsafe {
        let f = &feo_feedback;
        let key =
            msg!(objc_getClass(c"NSNumber".as_ptr()),c"numberWithUnsignedLongLong:",u64=>rid;Id);
        let mut t = msg!(*f.views,c"objectForKeyedSubscript:",Id=>key;Id);
        if t.is_null() {
            let mapped;
            t = if source == root {
                *f.snapshot
            } else {
                mapped = view(
                    *f.snapshot,
                    msg!(source,c"pixelFormat";usize),
                    msg!(source,c"textureType";usize),
                    FIRST,
                    FIRST,
                    msg!(source,c"swizzle";Swizzle).0,
                );
                mapped.0
            };
            if t.is_null() {
                return None;
            }
            msg!(*f.views,c"setObject:forKeyedSubscript:",Id=>t,Id=>key;());
            return Some(msg!(t,c"gpuResourceID";ResourceId).0);
        }
        Some(msg!(t,c"gpuResourceID";ResourceId).0)
    }
}

// A copied buffer stays in the renderer's spare pool if a later alias cannot
// safely be resolved. The published buffer is immutable for previous draws.
unsafe fn copy_table(b: &Binding, depth: *const Texture, base: Id) -> Option<Owned> {
    unsafe {
        let f = &feo_feedback;
        let _guard = Lock::registry();
        let (mut reg, mut storage) = (0, 0);
        let table = feo_fb_table(
            i32::from(b.ty),
            i32::from(b.format),
            *f.base,
            &mut reg,
            &mut storage,
        );
        if table.is_null()
            || reg < f.required_reg((*f.reg).load(Ordering::SeqCst))
            || storage != (*f.storage).load(Ordering::SeqCst)
        {
            dump!(
                "N %llu pool depth snapshot declined: texture table is waiting for registrations or storage changes",
                *f.stat_pass
            );
            return None;
        }
        let n = *table.cast::<u32>() as usize;
        let entries = table.add(16).cast::<u64>();
        let key = tex_alias_key(depth.cast());
        f.depth_ids();
        let mut copy = Owned(null_mut());
        let mut dst = null_mut::<u64>();
        for k in 0..*f.count as usize {
            let id = *(*f.ids).add(k);
            if id < *f.base || id >= *f.registered {
                continue;
            }
            let i = (id - *f.base) as usize;
            if i >= n {
                continue;
            }
            let rid = *entries.add(i);
            if rid == 0 || rid == *entries.add(n) {
                continue;
            }
            let r = &*(*f.registry).add(id as usize);
            if r.ok == 0
                || r.texture.pool != (*depth).pool
                || r.texture.offset != (*depth).offset
                || tex_alias_key((&raw const r.texture).cast()) != key
            {
                continue;
            }
            let source = r.find_view(rid, b.ty);
            let backing = root(source);
            if independent(backing, base) {
                continue;
            }
            if backing != base {
                dump!(
                    "N %llu pool depth snapshot declined: descriptor %d has an unresolved or shared backing",
                    *f.stat_pass,
                    id
                );
                feo_fb_give(copy.0);
                return None;
            }
            let Some(mapped) = replacement(rid, source, base) else {
                feo_fb_give(copy.0);
                return None;
            };
            if copy.0.is_null() {
                let bytes = 16 + 8 * (n + 1);
                copy.0 = feo_fb_take(bytes);
                if copy.0.is_null() {
                    return None;
                }
                let contents = msg!(copy.0,c"contents";*mut u8);
                ptr::copy_nonoverlapping(table, contents, bytes);
                dst = contents.add(16).cast();
            }
            *dst.add(i) = mapped;
        }
        Some(copy)
    }
}

struct Spares {
    textures: [Id; 4],
    used: [u64; 4],
    sequence: u64,
}
impl Spares {
    // Replay-thread allocator. Like the Metal renderer, retain the last four
    // shapes across submissions. A replacement must retire on the GPU fence.
    unsafe fn acquire(target: (usize, usize, usize)) -> Id {
        static mut SPARES: Spares = Spares {
            textures: [null_mut(); 4],
            used: [0; 4],
            sequence: 0,
        };
        unsafe {
            let pool = &raw mut SPARES;
            let mut slot = 0;
            for i in 0..4 {
                let t = (*pool).textures[i];
                if !t.is_null() && size(t) == target {
                    (*pool).sequence += 1;
                    (*pool).used[i] = (*pool).sequence;
                    return t;
                }
                if (*pool).used[i] < (*pool).used[slot] {
                    slot = i;
                }
            }
            let (w, h, pf) = target;
            let new = Owned(feo_fb_allocate(w, h, pf));
            if new.0.is_null() {
                return null_mut();
            }
            let old = (*pool).textures[slot];
            if !old.is_null() {
                feo_fb_defer(old, 1);
            }
            objc_storeStrong(&raw mut (*pool).textures[slot], new.0);
            (*pool).sequence += 1;
            (*pool).used[slot] = (*pool).sequence;
            feo_fb_res_add(new.0);
            new.0
        }
    }
}

unsafe fn pool_depth(s: &Shader, writes: u32) -> bool {
    unsafe {
        let f = &feo_feedback;
        if *f.mode != 1 || feo_fb_depth_on() == 0 || s.dynamic != 0 {
            return false;
        }
        let rt = &*f.rt;
        let depth = rt.depth;
        let v = &rt.view;
        let other = rt.has_view != 0
            && ((v.flags & 8 != 0 && v.target != 1)
                || (v.flags & 4 != 0 && i32::from(v.format) != (*depth).format)
                || (v.flags & 1 != 0 && v.level != 0)
                || (v.flags & 2 != 0 && v.layer != 0));
        if other || (*depth).target != 1 || (*depth).samples > 1 {
            dump!(
                "N %llu pool depth snapshot declined: attachment target %d, samples %d, distinct view %d",
                *f.stat_pass,
                (*depth).target,
                (*depth).samples,
                i32::from(other)
            );
            return false;
        }
        if writes | *f.dwrote | f.clears() == 0 {
            return false;
        }
        let held = Owned(objc_retain(own_resolve_ref((*depth).serial)));
        let t = held.0;
        let ty = msg!(t,c"textureType";usize);
        let levels = msg!(t,c"mipmapLevelCount";usize);
        let format = msg!(t,c"pixelFormat";usize);
        if t.is_null()
            || !msg!(t,c"parentTexture";Id).is_null()
            || ty != D2
            || levels != 1
            || msg!(t,c"sampleCount";usize) != 1
            || !matches!(format, 250 | 252 | 253 | 260)
        {
            dump!(
                "N %llu pool depth snapshot declined: depth texture not a single-level 2D root (type %lu, levels %lu, format %lu)",
                *f.stat_pass,
                ty,
                levels,
                format
            );
            return false;
        }
        let mut typed = false;
        let mut pools = 0;
        for b in s.textures() {
            if b.kind == IMAGE_POOL {
                dump!(
                    "N %llu pool depth snapshot declined: shader %s binds an image pool",
                    *f.stat_pass,
                    s.key
                );
                return false;
            }
            if b.kind == POOL {
                typed = true;
                // Only these types can fit a single-layer 2D root.
                if matches!(b.ty as usize, D2 | ARRAY) {
                    pools += 1;
                }
            }
        }
        if pools == 0 {
            return typed;
        }
        if pools > 8 {
            return false;
        }
        let reg = (*f.reg).load(Ordering::SeqCst);
        let storage = (*f.storage).load(Ordering::SeqCst);
        let sub = *f.sub;
        let target = *f.root != t || *f.pool_ser != (*depth).serial;
        let dimensions = size(t);
        let resize = (*f.snapshot).is_null() || dimensions != size(*f.snapshot);
        let dirty =
            *f.snap_seq != *f.dw_seq || (f.open() && (*f.pass).source == t && *f.dwrote != 0);
        let barrier = *f.pool_bar != *f.tex_bar || *f.pool_sub != sub;
        let fresh =
            target || (barrier && dirty) || f.clears() != 0 || f.pending_clear(depth, false);
        // A clear changes the pixels. Table IDs survive as long as the
        // registration, storage, base and immutable snapshot all match.
        if target
            || resize
            || *f.pool_reg < f.required_reg(reg)
            || *f.pool_storage != storage
            || *f.pool_gen != *f.tex_gen
            || *f.pool_base != *f.base
        {
            for i in 0..*f.nt as usize {
                let p = f.tables.add(i);
                feo_fb_give((*p).buffer);
                objc_storeStrong(&raw mut (*p).buffer, null_mut());
            }
            *f.nt = 0;
            feo_fb_dirty(0);
        }
        if fresh {
            if *f.root != t {
                feo_fb_defer(*f.views, 0);
                let new = Owned(msg!(objc_getClass(c"NSMutableDictionary".as_ptr()),c"new";Id));
                objc_storeStrong(f.views, new.0);
            }
            if resize {
                objc_storeStrong(f.snapshot, Spares::acquire(dimensions));
                if (*f.snapshot).is_null() {
                    return false;
                }
            }
            objc_storeStrong(f.root, t);
            *f.pool_ser = (*depth).serial;
            *f.copied = 0;
        }
        if fresh || barrier {
            *f.pool_bar = *f.tex_bar;
            *f.pool_sub = *f.sub;
        }
        let mut copies = false;
        for b in s
            .textures()
            .filter(|b| b.kind == POOL && matches!(b.ty as usize, D2 | ARRAY))
        {
            let (ty, format) = (i32::from(b.ty), i32::from(b.format));
            let n = *f.nt as usize;
            let i = (0..n)
                .find(|&i| {
                    let table = &*f.tables.add(i);
                    table.ty == ty && table.format == format
                })
                .unwrap_or(n);
            if i == 8 {
                return false;
            }
            let table = f.tables.add(i);
            if i == n {
                let Some(copy) = copy_table(b, depth, t) else {
                    return false;
                };
                objc_storeStrong(&raw mut (*table).buffer, copy.0);
                (*table).ty = ty;
                (*table).format = format;
                *f.nt += 1;
            }
            copies |= !(*table).buffer.is_null();
        }
        if (*f.sub_reg == 0 && reg != (*f.reg).load(Ordering::SeqCst))
            || storage != (*f.storage).load(Ordering::SeqCst)
            || sub != *f.sub
        {
            return false;
        }
        *f.pool_reg = reg;
        *f.pool_storage = storage;
        *f.pool_gen = *f.tex_gen;
        *f.pool_base = *f.base;
        if copies && *f.copied == 0 {
            f.pending_clear(depth, true);
            feo_fb_flush(0);
            feo_fb_copy(
                feo_fb_blit(),
                t,
                *f.snapshot,
                0,
                0,
                0,
                0,
                Triple(0, 0, 0),
                Triple(dimensions.0, dimensions.1, 1),
            );
            feo_fb_sync();
            *f.copied = 1;
            *f.snap_seq = *f.dw_seq;
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 || count.is_multiple_of(1000) {
                log!(
                    "same-pass depth sampling: %llu pool snapshots (frame %llu, shader %s)",
                    count,
                    f.frame(),
                    s.key
                );
            }
        }
        true
    }
}

unsafe fn cached_view(read: &Read, base: Id, t: Id, levels: Range, slices: Range) -> Owned {
    unsafe {
        let f = &feo_feedback;
        let pf = msg!(t,c"pixelFormat";usize);
        let ty = msg!(t,c"textureType";usize);
        let swizzle = msg!(t,c"swizzle";Swizzle).0;
        // pad[0] separates feedback views from descriptor registrations on the root.
        let key = ViewKey {
            format: pf as u32,
            level: levels.start as u32,
            levels: levels.len as u32,
            layer: slices.start as u32,
            layers: slices.len as u32,
            ty: ty as u8,
            swizzle,
            pad: [1, 0, 0],
        };
        {
            let _guard = Lock::registry();
            let existing = feo_fb_view(base, &key, null_mut(), null_mut());
            if !existing.is_null() {
                return Owned(existing);
            }
        }
        let new = view(base, pf, ty, levels, slices, swizzle);
        if !new.0.is_null() {
            let _guard = Lock::registry();
            if (0..*f.registered).contains(&read.id) {
                let r = &*(*f.registry).add(read.id as usize);
                if r.ok != 0 && r.gone == 0 && r.texture.serial == read.serial {
                    feo_fb_view(base, &key, new.0, r.texture.pool);
                }
            }
        }
        new
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Sampling {
    Pinned(usize),
    Below(usize),
    Above,
    Snapshot(i32, i32),
}

// A linear mip filter may fetch the next mip even at weight zero. A
// one-level clamp can safely use that level alone, while an unknown
// mip-chain sampler must preserve the original base and level numbers.
fn sampling(n: i32, attachment: i32, reach: Option<(i32, i32, i32)>) -> Sampling {
    match reach {
        Some((lo, hi, _)) if n != 1 && lo == hi && lo != attachment => {
            Sampling::Pinned(lo as usize)
        }
        Some((lo, _, _)) if lo > attachment => Sampling::Above,
        Some((lo, _, hi)) if attachment <= 0 || lo >= attachment => Sampling::Snapshot(lo, hi),
        _ if attachment > 0 => Sampling::Below(attachment as usize),
        _ => Sampling::Snapshot(0, n - 1),
    }
}

fn fits(ty: usize, want: usize, slices: usize, single: bool) -> bool {
    let compatible = ty == want
        || (ty == ARRAY
            && ((want == CUBE && slices == 6) || (want == CUBE_ARRAY && slices.is_multiple_of(6))))
        || (matches!(ty, CUBE | CUBE_ARRAY) && want == ARRAY);
    compatible && (ty == D2 || (!single && matches!(ty, ARRAY | CUBE | CUBE_ARRAY)))
}

struct Color<'a> {
    shader: &'a Shader,
    binding: &'a Binding,
    read: &'a Read,
    serial: u64,
    index: usize,
}

impl Color<'_> {
    unsafe fn resolve(&self, writes: u32) {
        unsafe {
            let f = &feo_feedback;
            let s = self.shader;
            let b = self.binding;
            let read = self.read;
            let k = self.index;
            let (lv, sl) = f.subresource(k as i32);
            let held = Owned(feo_fb_texture(read.id, if read.image { b } else { null() }));
            let t = held.0;
            if t.is_null() || f.duplicate(t, b.ty) {
                return;
            }
            let (base, level, slice) = root_offset(t);
            let n = msg!(t,c"mipmapLevelCount";usize);
            if !(level..level + n).contains(&(lv as usize)) {
                return;
            }
            let ty = msg!(t,c"textureType";usize);
            let layers = match ty {
                ARRAY | MS_ARRAY => msg!(t,c"arrayLength";usize),
                CUBE_ARRAY => msg!(t,c"arrayLength";usize) * 6,
                CUBE => 6,
                _ => 1,
            };
            if !(slice..slice + layers).contains(&(sl as usize)) {
                return;
            }
            let slices = Range {
                start: slice,
                len: layers,
            };
            let mut lo = 0;
            let mut clamp = n as i32 - 1;
            let mut hi = clamp;
            let known = !read.image
                && !read.uniform
                && feo_fb_reach(
                    s.fs,
                    u32::from(b.slot),
                    (read.handle >> 20) as i32,
                    n as i32,
                    &mut lo,
                    &mut clamp,
                    &mut hi,
                ) != 0;
            if *f.mode == 1 && (writes | *f.written) & (1 << k) == 0 {
                *f.read |= 1 << k;
                return;
            }
            let plan = sampling(
                n as i32,
                lv - level as i32,
                known.then_some((lo, clamp, hi)),
            );
            let (lo, hi) = match plan {
                Sampling::Above => return,
                Sampling::Pinned(index) => {
                    let selected = level + index;
                    let new = cached_view(
                        read,
                        base,
                        t,
                        Range {
                            start: selected,
                            len: 1,
                        },
                        slices,
                    );
                    if new.0.is_null() {
                        red_once!(
                            143,
                            "same-pass feedback sampling: cannot make the view of level %lu that the sampler pins (format %lu); left as is",
                            selected,
                            msg!(t,c"pixelFormat";usize)
                        );
                        return;
                    }
                    f.bind(t, new.0, 255);
                    static ONCE: AtomicI32 = AtomicI32::new(0);
                    if ONCE.swap(1, Ordering::Relaxed) == 0 {
                        log!(
                            "same-pass feedback sampling: shader %s renders level %d of a view of levels %lu+%lu; its sampler pins level %lu, which it samples alone",
                            s.key,
                            lv,
                            level,
                            n,
                            selected
                        );
                    }
                    return;
                }
                Sampling::Below(len) => {
                    let new = cached_view(read, base, t, Range { start: level, len }, slices);
                    if new.0.is_null() {
                        red_once!(
                            82,
                            "same-pass feedback sampling: cannot make the view of levels %lu+%d below the attachment (format %lu); left as is",
                            level,
                            len as i32,
                            msg!(t,c"pixelFormat";usize)
                        );
                        return;
                    }
                    f.bind(t, new.0, 255);
                    static ONCE: AtomicI32 = AtomicI32::new(0);
                    if ONCE.swap(1, Ordering::Relaxed) == 0 {
                        log!(
                            "same-pass feedback sampling: shader %s renders level %d of a view of levels %lu+%lu; it samples a view of the levels below (mip-chain pass)",
                            s.key,
                            lv,
                            level,
                            n
                        );
                    }
                    return;
                }
                Sampling::Snapshot(lo, hi) => (lo, hi),
            };
            let single = n == 1 && layers == 1;
            let want = b.ty as usize;
            if msg!(t,c"sampleCount";usize) != 1 || !fits(ty, want, layers, single) {
                red_once!(
                    80,
                    "same-pass feedback sampling: a sampled view the snapshot cannot stand in for (type %lu as %u, levels %lu+%d, layers %lu+%lu, attachment level %d layer %d, shader %s); left as is",
                    ty,
                    u32::from(b.ty),
                    level,
                    n as i32,
                    slice,
                    layers,
                    lv,
                    sl,
                    s.key
                );
                return;
            }
            let need = (((2u64 << hi) - 1) & !((1u64 << lo) - 1)) as u32;
            let (w, h, format) = size(base);
            let (width, height) = ((w >> level).max(1), (h >> level).max(1));
            let array = if single {
                1
            } else {
                msg!(t,c"arrayLength";usize)
            };
            let shape = Shape {
                format,
                ty,
                width,
                height,
                array,
                levels: n,
            };
            let mut fresh = 0;
            let e = feo_fb_snap(
                self.serial,
                base,
                level as i32,
                slice as i32,
                &shape,
                i32::from(*f.mode == 2),
                i32::from(read.image),
                &mut fresh,
            );
            if e.is_null() {
                return;
            }
            let texture = Owned(objc_retain((*e).snap));
            let snap = texture.0;
            let miss = need & !(*e).levels;
            if miss != 0 {
                f.pending_clear((*f.rt).colors[k], true);
                feo_fb_flush(0);
                if feo_fb_valid(base, snap) != 0 {
                    let blit = feo_fb_blit();
                    let mut remaining = miss;
                    while remaining != 0 {
                        let m = remaining.trailing_zeros() as usize;
                        let extent = Triple((width >> m).max(1), (height >> m).max(1), 1);
                        for q in 0..layers {
                            feo_fb_copy(
                                blit,
                                base,
                                snap,
                                slice + q,
                                level + m,
                                q,
                                m,
                                Triple(0, 0, 0),
                                extent,
                            );
                        }
                        remaining &= remaining - 1;
                    }
                }
                f.stamp(e, fresh != 0);
                (*e).levels |= miss;
            } else if f.open() && *f.read & (1 << k) != 0 {
                feo_fb_flush(1);
            }
            if !f.open() {
                feo_fb_sync();
            }
            let swizzle = msg!(t,c"swizzle";Swizzle).0;
            let pf = msg!(t,c"pixelFormat";usize);
            let new = if identity(snap, pf, want, swizzle) {
                texture
            } else {
                view(
                    snap,
                    pf,
                    want,
                    Range { start: 0, len: n },
                    Range {
                        start: 0,
                        len: layers,
                    },
                    swizzle,
                )
            };
            if new.0.is_null() {
                red_once!(
                    81,
                    "same-pass feedback sampling: cannot create the snapshot view (format %lu); left as is",
                    pf
                );
                return;
            }
            f.bind(t, new.0, b.ty);
            if miss == 0 {
                *f.reuse += 1;
                dump!(
                    "N %llu same-pass feedback sampling: attachment %d ser=%llu level %d layer %d: this draw samples the snapshot taken since the last barrier",
                    f.ordinal(),
                    k as i32,
                    self.serial,
                    lv,
                    sl
                );
                return;
            }
            static ONCE: AtomicI32 = AtomicI32::new(0);
            if !single && ONCE.swap(1, Ordering::Relaxed) == 0 {
                log!(
                    "same-pass feedback sampling: shader %s renders level %d layer %d of a view of levels %lu+%d, layers %lu+%lu; it samples a snapshot of the view (levels %d..%d copied)",
                    s.key,
                    lv,
                    sl,
                    level,
                    n as i32,
                    slice,
                    layers,
                    lo,
                    hi
                );
            }
            *f.copies += 1;
            if frequency(*f.copies) {
                let kind = if read.uniform {
                    c"handle in uniform slot"
                } else if read.image {
                    c"image slot"
                } else {
                    c"slot"
                };
                log!(
                    "same-pass feedback sampling: snapshot #%llu, %llu draws reused one, %llu read the tile (%llu waited for their pipeline), %llu passes ended before a write to an attachment read directly (frame %llu pass %llu, shader %s %s %d samples attachment %d ser=%llu %lux%lu format %lu)",
                    *f.copies,
                    *f.reuse,
                    *f.tiles,
                    *f.wait,
                    *f.splits,
                    f.frame(),
                    f.ordinal(),
                    s.key,
                    kind.as_ptr(),
                    i32::from(b.slot),
                    k as i32,
                    self.serial,
                    width,
                    height,
                    format
                );
            }
            dump!(
                "N %llu same-pass feedback sampling: attachment %d ser=%llu level %d layer %d copied into a snapshot; this draw samples the snapshot",
                f.ordinal(),
                k as i32,
                self.serial,
                lv,
                sl
            );
            if *f.tiled != 0 && !read.image && !read.uniform {
                feo_fb_want(s.fs, u32::from(b.slot));
            }
        }
    }
}

struct Attachment {
    serial: u64,
    location: u64,
    root: Id,
}

unsafe fn colors(s: &Shader, u: &mut UniformCache, omit: u8, writes: u32, tile: &[u64; 4]) -> bool {
    unsafe {
        let f = &feo_feedback;
        let rt = f.rt;
        let n = (*rt).n.clamp(0, 8) as usize;
        let mut keep = s.keepable(f);
        if s.count == 0 {
            return keep;
        }
        let depth = (*rt).depth.as_ref().map_or(0, |t| t.serial);
        let mut min_serial = u64::MAX;
        let mut max_serial = 0;
        let mut min_location = u64::MAX;
        let mut max_location = 0;
        let mut targets = [const {
            Attachment {
                serial: 0,
                location: 0,
                root: null_mut(),
            }
        }; 8];
        for (k, a) in targets[..n].iter_mut().enumerate() {
            let Some(t) = (*rt).colors[k].as_ref() else {
                continue;
            };
            if omit & (1 << k) != 0 {
                continue;
            }
            a.serial = t.serial;
            a.location = t.location();
            min_serial = min_serial.min(a.serial);
            max_serial = max_serial.max(a.serial);
            if a.location != 0 {
                min_location = min_location.min(a.location);
                max_location = max_location.max(a.location);
            }
        }
        for b in s.textures() {
            if *f.n >= 4 {
                break;
            }
            let Some(r) = Read::get(b, u, true) else {
                continue;
            };
            let location = r.location();
            if r.serial == depth
                || (!(min_serial..=max_serial).contains(&r.serial)
                    && !(min_location..=max_location).contains(&location))
            {
                continue;
            }
            for (k, a) in targets[..n].iter_mut().enumerate() {
                if *f.n >= 4 {
                    break;
                }
                if a.serial != r.serial
                    && (a.location == 0
                        || a.location != location
                        || feo_fb_alias(r.id, (*rt).colors[k], &mut a.root) == 0)
                {
                    continue;
                }
                keep = false;
                if !r.image && !r.uniform && (tile[b.slot as usize >> 6] >> (b.slot & 63)) & 1 != 0
                {
                    dump!(
                        "N %llu same-pass feedback sampling: slot %d reads attachment %d ser=%llu from the tile",
                        f.ordinal(),
                        i32::from(b.slot),
                        k as i32,
                        a.serial
                    );
                    continue;
                }
                Color {
                    shader: s,
                    binding: b,
                    read: &r,
                    serial: a.serial,
                    index: k,
                }
                .resolve(writes);
            }
        }
        keep
    }
}

fn packed_channels(mut channels: u32) -> u32 {
    // Reduce eight RGBA nibbles to one write bit per attachment.
    channels = (channels | (channels >> 1)) & 0x5555_5555;
    channels = (channels | (channels >> 2)) & 0x1111_1111;
    channels = (channels | (channels >> 3)) & 0x0303_0303;
    channels = (channels | (channels >> 6)) & 0x000f_000f;
    (channels | (channels >> 12)) & 255
}

unsafe fn serial(t: *const Texture) -> u64 {
    unsafe { t.as_ref().map_or(u64::MAX, |t| t.serial) }
}

impl Negative {
    unsafe fn targets_match(&self, f: &Feedback, generation: u64, omit: u8) -> bool {
        unsafe {
            if self.shader.is_null() || self.omit != omit {
                return false;
            }
            if self.bindings == generation
                && self.pass == (*f.pass).serial
                && self.targets == *f.setrt
                && self.targets != 0
            {
                return true;
            }
            let t = &*f.rt;
            t.n == self.n
                && serial(t.depth) == self.depth
                && (0..t.n.clamp(0, 8) as usize).all(|k| serial(t.colors[k]) == self.serials[k])
        }
    }

    unsafe fn hit(&mut self, s: &Shader, f: &Feedback, generation: u64) -> bool {
        unsafe {
            if self.shader != s.fs
                || self.arguments != *f.agen
                || self.bindings != generation
                || s.texu_ok == 0
            {
                return false;
            }
            let mut gens = Generations {
                uniform: self.uniform,
                reads: self.reads,
                deferred: self.deferred,
                pool: self.pool,
                pending: self.pending,
                base: self.base,
            };
            if !gens.clean(f, s.texu_mask as u16) {
                return false;
            }
            self.uniform = gens.uniform;
            true
        }
    }

    unsafe fn keep(&mut self, s: &Shader, f: &Feedback, generation: u64, mask: u32, omit: u8) {
        unsafe {
            objc_storeStrong(&raw mut self.shader, s.fs);
            self.arguments = *f.agen;
            self.bindings = generation;
            self.pass = (*f.pass).serial;
            self.targets = *f.setrt;
            let g = Generations::capture(f);
            self.uniform = g.uniform;
            self.reads = g.reads;
            self.deferred = g.deferred;
            self.pool = g.pool;
            self.pending = g.pending;
            self.base = g.base;
            let t = &*f.rt;
            self.n = t.n;
            self.mask = mask;
            self.omit = omit;
            self.depth = serial(t.depth);
            for k in 0..t.n.clamp(0, 8) as usize {
                self.serials[k] = serial(t.colors[k]);
            }
        }
    }
}

struct Draw {
    program: Id,
    fs: Id,
    discard: bool,
    depth: bool,
    stencil: bool,
    channels: u32,
}

impl Draw {
    #[inline]
    unsafe fn fast(&self, f: &Feedback, cached: *mut FastCache, flags: u32, outputs: u32) -> bool {
        unsafe {
            if self.fs.is_null() || !f.open() {
                return false;
            }
            let c = &mut *cached;
            if c.pass != (*f.pass).serial
                || c.targets != *f.setrt
                || c.arguments != *f.agen
                || c.bindings != (*f.fgen).load(Ordering::Acquire)
                || c.ordinal != *f.pass_num
                || *f.pass_num != *f.stat_pass
                || (*f.read | *f.dread | *f.rebind as u32) != 0
                || (*f.pool_seq != 0 && *f.pool_seq == *f.draw)
                || !c.gens.clean(f, flags as u16)
            {
                return false;
            }
            *f.draw = (*f.draw).wrapping_add(1);
            *f.n = 0;
            if self.discard {
                return true;
            }
            let mask = (flags >> 16) & 255;
            if mask & !*f.written != 0 {
                *f.written |= mask & packed_channels(self.channels) & outputs;
            }
            let wanted = u32::from(self.depth) | (u32::from(self.stencil) << 1);
            if flags >> 24 != 0 && wanted & !*f.dwrote != 0 {
                if self.depth {
                    *f.dwrote |= 1;
                }
                if *f.dwrote & 2 == 0 && feo_fb_stencil() != 0 {
                    *f.dwrote |= 2;
                }
            }
            true
        }
    }

    #[inline(never)]
    unsafe fn slow(&self) {
        unsafe {
            let f = &feo_feedback;
            let rt = f.rt;
            let active = *f.pool_seq != 0 && *f.pool_seq == *f.draw;
            *f.draw = (*f.draw).wrapping_add(1);
            *f.n = 0;
            if *f.rebind != 0 {
                feo_fb_dirty(1);
                *f.rebind = 0;
            }
            if self.program.is_null()
                || ((*rt).n == 0 && (*rt).depth.is_null())
                || feo_fb_enabled() == 0
            {
                if active {
                    feo_fb_dirty(0);
                }
                return;
            }
            feo_fb_sync();
            let mut writes = 0;
            if !(*rt).depth.is_null() && !self.discard {
                if self.depth {
                    writes |= 1;
                }
                if feo_fb_stencil() != 0 {
                    writes |= 2;
                }
            }
            if self.fs.is_null() {
                if active {
                    feo_fb_dirty(0);
                }
                feo_fb_before_write(writes);
                *f.dwrote |= writes;
                return;
            }
            // A registration racing the scan must invalidate its result.
            let generation = (*f.fgen).load(Ordering::Acquire);
            let omit = if f.open() {
                (*f.pass).omit
            } else {
                feo_fb_dup_omit(rt, *f.prefer)
            };
            let same = (*f.negative).targets_match(f, generation, omit);
            let mask = if same {
                (*f.negative).mask
            } else {
                let mut mask = 0;
                for k in 0..(*rt).n.clamp(0, 8) as usize {
                    if !(*rt).colors[k].is_null() && omit & (1 << k) == 0 {
                        mask |= 1 << k;
                    }
                }
                mask
            };
            let mut raw = MaybeUninit::<Shader>::uninit();
            feo_fb_lists(self.fs, raw.as_mut_ptr());
            let s = raw.assume_init();
            let wm = if self.discard {
                0
            } else {
                mask & packed_channels(self.channels) & s.colors as u32
            };
            if f.open() && wm & *f.read != 0 {
                *f.splits += 1;
                feo_fb_flush(1);
                feo_fb_sync();
            }
            if f.open() && writes & *f.dread != 0 {
                feo_fb_before_write(writes);
            }
            let mut uniform = UniformCache {
                probes: [MaybeUninit::uninit(); 32],
                probed: 0,
            };
            if !(*rt).depth.is_null() {
                depth_rule(&s, &mut uniform, writes);
            }
            if (*rt).n != 0 && !(*rt).depth.is_null() && *f.dread != 3 {
                if s.pool != 0 && feo_fb_pool_read((*rt).depth) != 0 {
                    if pool_depth(&s, writes) {
                        *f.pool_seq = *f.draw;
                    } else {
                        *f.pool_read = 1;
                        *f.dread |= 3;
                    }
                }
                if s.dynamic != 0 {
                    *f.dread |= 3;
                }
            }
            if active != (*f.pool_seq == *f.draw) {
                feo_fb_dirty(0);
            }
            let mut tiles = 0;
            if !(same && (*f.negative).hit(&s, f, generation)) {
                let mut tile = [0; 4];
                tiles = feo_fb_tile(self.program, wm, tile.as_mut_ptr());
                if colors(&s, &mut uniform, omit, wm, &tile) {
                    (*f.negative).keep(&s, f, generation, mask, omit);
                } else {
                    objc_storeStrong(&raw mut (*f.negative).shader, null_mut());
                }
            }
            *f.written |= wm;
            *f.dwrote |= writes;
            if *f.n != 0 {
                *f.seq = *f.draw;
                feo_fb_dirty(1);
                *f.rebind = 1;
            }
            let neg = &*f.negative;
            if *f.rebind == 0
                && !active
                && *f.pool_seq != *f.draw
                && f.open()
                && *f.mode == 1
                && (*f.read | *f.dread) == 0
                && neg.shader == self.fs
                && neg.pass == (*f.pass).serial
                && neg.targets == *f.setrt
                && *f.setrt != 0
                && *f.pass_num == *f.stat_pass
                && s.keepable(f)
                && ((*rt).depth.is_null() || s.depth_hit(f, (*(*rt).depth).serial, generation))
            {
                *s.fast = FastCache {
                    pass: (*f.pass).serial,
                    targets: *f.setrt,
                    arguments: *f.agen,
                    bindings: generation,
                    ordinal: *f.pass_num,
                    gens: Generations::capture(f),
                };
                *s.mask = mask as u8;
                *s.has_depth = u8::from(!(*rt).depth.is_null());
            } else {
                (*s.fast).pass = 0;
            }
            if tiles != 0 {
                *f.tile_seq = *f.draw;
                *f.tiles += 1;
                if matches!(*f.tiles, 1 | 1000) || (*f.tiles).is_multiple_of(100000) {
                    log!(
                        "same-pass feedback sampling: draw #%llu reads its attachments from the tile, %llu snapshots so far (frame %llu, shader %s, attachments %#x)",
                        *f.tiles,
                        *f.copies,
                        f.frame(),
                        s.key,
                        feo_fb_tile_mask()
                    );
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fb_prepare(
    program: Id,
    fs: Id,
    cached: *mut FastCache,
    state: u32,
    channels: u32,
    flags: u32,
    outputs: u32,
) {
    unsafe {
        let draw = Draw {
            program,
            fs,
            discard: state & 1 != 0,
            depth: state & 2 != 0,
            stencil: state & 4 != 0,
            channels,
        };
        if !draw.fast(&feo_feedback, cached, flags, outputs) {
            draw.slow();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_fb_depth_on() -> i32 {
    unsafe {
        let on = feo_feedback.on;
        if *on < 0 {
            let v = getenv(c"DM_NVN_FB_DEPTH".as_ptr());
            *on = i32::from(v.is_null() || core::ffi::CStr::from_ptr(v) != c"0");
            if *on == 0 {
                log!(
                    "same-pass depth sampling: draws read their depth attachment in the pass (DM_NVN_FB_DEPTH=0)"
                );
            }
        }
        *on
    }
}
