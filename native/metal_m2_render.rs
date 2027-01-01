// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal 4 render-pass construction on the submission thread. Objective-C
//! still owns encoder teardown, resource upgrades and the retained shadow
//! textures. This code borrows those objects only during the caller's pool.
//! A descriptor retains its textures. An attachment must not be accessed
//! after it has been removed from the descriptor by a face split.

use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
};
use std::sync::OnceLock;

type Id = *mut c_void;
const NIL: Id = null_mut();
const D: usize = 8;
const S: usize = 9;
const DEPTH: u32 = 1 << 16;
const STENCIL: u32 = 1 << 17;
const TEX_3D: usize = 7;
const D16: usize = 250;
const D32: usize = 252;
const S8: usize = 253;
const D32_S8: usize = 260;
const X32_S8: usize = 261;
const LOAD: usize = 1;
const CLEAR: usize = 2;
const STORE: usize = 1;
const UNKNOWN: usize = 4;
const PIXEL_VIEW: usize = 16;
const RENDER_TARGET: usize = 4;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Color {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}

impl Color {
    fn bits(self) -> [u64; 4] {
        [self.red, self.green, self.blue, self.alpha].map(f64::to_bits)
    }
    fn zero(self) -> bool {
        self.red == 0. && self.green == 0. && self.blue == 0. && self.alpha == 0.
    }
}

#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: i32,
    rest: [MaybeUninit<u8>; 108],
    serial: u64,
}

type Tex = *const Texture;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct View {
    flags: u8,
    target: u8,
    base: u8,
    levels: u8,
    format: u16,
    layer: u16,
    layers: u16,
    swizzle: [u8; 4],
    reserved: u16,
}

impl View {
    fn level(self) -> usize {
        if self.flags & 1 != 0 {
            self.base as usize
        } else {
            0
        }
    }
    fn slice(self) -> usize {
        if self.flags & 2 != 0 {
            self.layer as usize
        } else {
            0
        }
    }
    fn pixel_format(self) -> usize {
        let mut pf = 0;
        if self.flags & 4 != 0
            && unsafe { nvn_fmt_to_mtl(self.format.into(), &mut pf, null_mut()) } != 0
        {
            pf as usize
        } else {
            0
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Targets {
    n: i32,
    color: [Tex; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: Tex,
    depth_view: View,
    depth_active: u8,
}
impl Targets {
    fn len(&self) -> usize {
        self.n.clamp(0, 8) as usize
    }
    fn view(&self, i: usize) -> View {
        match i {
            0..8 if self.active[i] != 0 => self.views[i],
            8.. if self.depth_active != 0 => self.depth_view,
            _ => View::default(),
        }
    }
    fn texture(&self, i: usize) -> Tex {
        if i < D { self.color[i] } else { self.depth }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[repr(C)]
struct Replay {
    targets: Targets,
    has_rt: i32,
    clear: [u8; 8],
    color: [Color; 8],
    barrier: [u64; 8],
    clear_depth: u8,
    clear_stencil: u8,
    depth: f64,
    stencil: u32,
    scissor: Rect,
    has_scissor: i32,
    prefer: u8,
}

impl Replay {
    fn reset(&mut self) {
        self.clear.fill(0);
        self.barrier.fill(0);
        self.clear_depth = 0;
        self.clear_stencil = 0;
    }
    fn cleared(&self, i: usize) -> bool {
        match i {
            D => self.clear_depth != 0,
            S => self.clear_stencil != 0,
            _ => self.clear[i] != 0,
        }
    }
}

#[repr(C)]
struct Render {
    mode: i32,
    relaxed: i32,
    mesh: i32,
    no_color: i32,
    dual: i32,
    merged: i32,
    subset: i32,
    ever: i32,
    full: Targets,
    merge: i32,
    lo: i32,
    hi: i32,
    current: i32,
    applied: i32,
    split: i32,
    count: i32,
    physical: i32,
    layers: [u8; 8],
    vis: i32,
    has_vis: i32,
    ad_relaxed: i32,
    ad_flushed: i32,
    ad_mask: u32,
    copy: u64,
    vertex_barrier: i32,
    order: i32,
    late: i32,
    draws: i32,
    wrote: u16,
    unused: u16,
    dirty: [u32; 4],
    depth: f64,
    stencil: u32,
    ds_clear: u8,
    whole: u8,
    colors: [Color; 8],
    color_clear: u8,
}

#[repr(C)]
#[derive(Default)]
struct PassInfo {
    colors: [u32; 8],
    depth: u32,
    stencil: u32,
    guest_depth: i32,
    samples: u32,
    has_depth: i32,
    has_stencil: i32,
    has_color: u8,
    width: usize,
    height: usize,
    serial: u64,
    layered: i32,
    root: Id,
    heap: Id,
    level: i32,
    slice: i32,
    depth_width: usize,
    depth_height: usize,
    bytes: u64,
    omitted: u8,
}

#[repr(C)]
#[derive(Default)]
struct Store {
    serial: u64,
    bytes: u64,
    level: u32,
    layer: u32,
    index: i32,
    plane: u8,
    state: u8,
    real_index: u8,
    drawn: u8,
    reason: u8,
    load: u8,
    wrote: u8,
    write_reason: u8,
    image: u8,
    raster: u8,
    sanitized: u8,
    key: *const c_char,
    slot: i32,
    texture: Id,
}

#[repr(C)]
struct DepthCache {
    tex: Id,
    depth: f64,
    stencil: u32,
    d_ok: u8,
    s_ok: u8,
    depth_dirty: [u32; 2],
    stencil_dirty: [u32; 2],
}
#[repr(C)]
struct ColorCache {
    tex: Id,
    clear: Color,
    valid: u8,
}

#[repr(C)]
struct Context {
    replay: *mut Replay,
    render: *mut Render,
    pass: *mut PassInfo,
    stores: *mut Store,
    store_count: *mut i32,
    store_pending: *mut u32,
    duplicate: *mut u8,
    area_width: *mut usize,
    area_height: *mut usize,
    mirrors: *const i32,
    zero_count: *const u32,
    bandwidth_load: *mut u64,
    bandwidth_store: *mut u64,
    full_rw: *mut u64,
    barrier: *const u64,
    number: u64,
    layered: i32,
    whole: i32,
    merge: i32,
    low: i32,
    high: i32,
    split: i32,
    faces: i32,
    format: u32,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<Replay>() == 624 && offset_of!(Replay, color) == 256);
    assert!(
        size_of::<Render>() == 664
            && offset_of!(Render, wrote) == 360
            && offset_of!(Render, color_clear) == 656
    );
    assert!(
        size_of::<PassInfo>() == 152
            && offset_of!(PassInfo, root) == 96
            && offset_of!(PassInfo, bytes) == 136
    );
    assert!(size_of::<Store>() == 64 && offset_of!(Store, texture) == 56);
    assert!(size_of::<DepthCache>() == 40 && size_of::<ColorCache>() == 48);
    assert!(size_of::<Context>() == 160 && offset_of!(Context, number) == 120);
};

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_release(object: Id);
    fn objc_retain(object: Id) -> Id;
}

// Selectors never change or expire. Register each literal once rather than
// reacquiring the runtime's selector lock for every attachment property.
macro_rules! message {
    ($target:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        static SELECTOR: OnceLock<usize> = OnceLock::new();
        unsafe {
            let selector = *SELECTOR.get_or_init(||sel_registerName($selector.as_ptr()) as usize);
            let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $result =
                core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            invoke($target,selector as Id $(, $arg)*)
        }
    }};
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
struct Object(Id);

macro_rules! properties {
    ($($name:ident : $ty:ty = $selector:literal),+ $(,)?) => {
        $(#[inline] fn $name(self) -> $ty { message!(self.0,$selector; $ty) })+
    };
}

impl Object {
    fn present(self) -> bool {
        !self.0.is_null()
    }
    properties! {
        width:usize=c"width", height:usize=c"height", depth:usize=c"depth",
        length:usize=c"length", kind:usize=c"textureType", samples:usize=c"sampleCount",
        format:usize=c"pixelFormat", usage:usize=c"usage", parent:Object=c"parentTexture",
        arrays:usize=c"arrayLength", buffer:Object=c"buffer", sparse:bool=c"isSparse",
        storage:usize=c"storageMode", mips:usize=c"mipmapLevelCount",
        texture:Object=c"texture", level:usize=c"level", slice:usize=c"slice",
        z:usize=c"depthPlane", load:usize=c"loadAction", color:Color=c"clearColor",
        clear_depth:f64=c"clearDepth", clear_stencil:u32=c"clearStencil",
        colors:Object=c"colorAttachments", depth_slot:Object=c"depthAttachment",
        stencil_slot:Object=c"stencilAttachment", target_width:usize=c"renderTargetWidth",
        target_height:usize=c"renderTargetHeight",
    }
    fn set_texture(self, t: Object) {
        message!(self.0,c"setTexture:",Object=>t;())
    }
    fn set_level(self, v: usize) {
        message!(self.0,c"setLevel:",usize=>v;())
    }
    fn set_slice(self, v: usize) {
        message!(self.0,c"setSlice:",usize=>v;())
    }
    fn set_z(self, v: usize) {
        message!(self.0,c"setDepthPlane:",usize=>v;())
    }
    fn set_load(self, v: usize) {
        message!(self.0,c"setLoadAction:",usize=>v;())
    }
    fn set_store(self, v: usize) {
        message!(self.0,c"setStoreAction:",usize=>v;())
    }
    fn set_color(self, v: Color) {
        message!(self.0,c"setClearColor:",Color=>v;())
    }
    fn set_depth(self, v: f64) {
        message!(self.0,c"setClearDepth:",f64=>v;())
    }
    fn set_stencil(self, v: u32) {
        message!(self.0,c"setClearStencil:",u32=>v;())
    }
    fn set_layers(self, v: usize) {
        message!(self.0,c"setRenderTargetArrayLength:",usize=>v;())
    }
    fn set_dimensions(self, w: usize, h: usize) {
        message!(self.0,c"setRenderTargetWidth:",usize=>w;());
        message!(self.0,c"setRenderTargetHeight:",usize=>h;());
    }
    fn slot(self, i: usize) -> Self {
        match i {
            D => self.depth_slot(),
            S => self.stencil_slot(),
            _ => message!(self.colors().0,c"objectAtIndexedSubscript:",usize=>i;Self),
        }
    }
    fn base(self) -> Self {
        let p = self.parent();
        if p.present() { p } else { self }
    }
    fn root(mut self) -> Self {
        loop {
            let parent = self.parent();
            if !parent.present() {
                return self;
            }
            self = parent;
        }
    }
    fn shadow(self) -> bool {
        unsafe { feo_m2_rp_shadow(self) != 0 }
    }
    fn size(self, level: usize) -> [usize; 2] {
        [
            mip_extent(self.width(), level),
            mip_extent(self.height(), level),
        ]
    }
    fn bytes(self, level: usize, area: [usize; 2]) -> u64 {
        if !self.present() {
            return 0;
        }
        let [mut w, mut h] = self.size(level);
        if area[0] != 0 {
            w = w.min(area[0])
        }
        if area[1] != 0 {
            h = h.min(area[1])
        }
        let bpp = match self.format() {
            D32_S8 => 5,
            115 | 105 => 8,
            125 => 16,
            10 | S8 => 1,
            30 | 25 => 2,
            _ => 4,
        };
        w.wrapping_mul(h)
            .wrapping_mul(bpp)
            .wrapping_mul(self.samples()) as u64
    }
    fn private(self) -> bool {
        self.present()
            && self.storage() == 2
            && !self.parent().present()
            && !self.buffer().present()
            && !self.sparse()
            && self.kind() == 2
            && self.samples() == 1
            && self.mips() == 1
            && unsafe { feo_m2_rp_no_alias(self) != 0 }
    }
    fn private_color(self) -> bool {
        self.private() && !depth_format(self.format())
    }
    fn layer(self, t: Object) -> usize {
        if t.kind() == TEX_3D {
            self.z()
        } else {
            self.slice()
        }
    }
    fn layers(self, t: Object, view: View) -> usize {
        let all = match t.kind() {
            TEX_3D => mip_extent(t.depth(), self.level()),
            5 | 6 => t.arrays().wrapping_mul(6),
            _ => t.arrays(),
        };
        let mut n = all.saturating_sub(self.layer(t)).max(1);
        if view.flags & 2 != 0 && view.layers != 0 {
            n = n.min(view.layers as usize);
        }
        n
    }
}

struct Owned(Object);
impl Owned {
    fn pass() -> Self {
        static CLASS: OnceLock<usize> = OnceLock::new();
        let class = *CLASS.get_or_init(|| unsafe {
            objc_getClass(c"MTL4RenderPassDescriptor".as_ptr()) as usize
        });
        Self(message!(class as Id,c"new";Object))
    }
    fn retain(t: Object) -> Self {
        Self(Object(unsafe { objc_retain(t.0) }))
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0.0) }
    }
}

type Scan = unsafe extern "C" fn(usize, usize, *mut usize, *mut usize) -> i32;

unsafe extern "C" {
    fn tex_lsize(t: *const c_void, level: u32, w: *mut u32, h: *mut u32, d: *mut u32);
    fn tex_need_pfv(base: usize, view: usize) -> i32;
    fn mtl_pf_bytes(format: usize) -> usize;
    fn nvn_fmt_to_mtl(format: i32, pixel: *mut u32, swizzle: *mut u8) -> i32;
    fn nvn_depth16_clear_value(value: f64) -> f64;
    fn pso_color_valid(format: u32) -> i32;
    fn feo_m2_rp_duplicates(prefer: u8) -> u8;
    fn feo_m2_rp_reset_encoder(pd: Object);
    fn feo_cc_extent(
        cache: *const DepthCache,
        mask: u32,
        depth: f64,
        stencil: u32,
        w: usize,
        h: usize,
        scan: Option<Scan>,
        out: *mut usize,
    ) -> i32;

    fn feo_m2_rp_no_alias(texture: Object) -> i32;
    fn feo_m2_rp_depth_cache(texture: Object, create: i32) -> *mut DepthCache;
    fn feo_m2_rp_color_cache(texture: Object, create: i32) -> *mut ColorCache;
    fn feo_m2_rp_shadow(texture: Object) -> i32;
    fn feo_m2_rp_valid(texture: Object) -> i32;
    fn feo_m2_rp_close_blit();
    fn feo_m2_rp_target(t: Tex) -> Object;
    fn feo_m2_rp_upgrade(t: Tex, base: Object, view: usize) -> Object;
    fn feo_m2_rp_begin_target(t: Tex, base: Object, level: u32);
    fn feo_m2_rp_attach_shadow(a: Object, base: Object, v: *const View, active: i32) -> i32;
    fn feo_m2_rp_unref(view: Object);
    fn feo_m2_rp_target_error(code: i32, base: Object, view: *const View);
    fn feo_m2_rp_preattach(out: *mut Targets) -> i32;
    fn feo_m2_rp_prepare();
    fn feo_m2_rp_zero(texture: Object) -> i32;
    fn feo_m2_rp_zero_note(game: i32, i: i32, texture: Object);
    fn feo_m2_rp_close_zero();
    fn feo_m2_rp_mirror(t: Tex, texture: Object, level: usize, layer: usize, index: i32);
    fn feo_m2_rp_mirror_shadow(t: Tex, texture: Object, i: i32);
    fn feo_m2_rp_alias(t: Tex, texture: Object, clear: i32, zero: i32, bar: u64);
    fn feo_m2_rp_split(n: i32, lo: usize, hi: usize);
    fn feo_m2_rp_merged();
    fn feo_m2_rp_bare(pd: Object);
    fn feo_m2_rp_clear(pd: Object, t: Object, index: i32, layers: usize);
    fn feo_m2_rp_scan(w: usize, h: usize, pw: *mut usize, ph: *mut usize) -> i32;
    fn feo_m2_rp_unused(mask: u32) -> u32;
    fn feo_m2_rp_cover(pd: Object, mask: u32) -> u32;
    fn feo_m2_rp_cancel(empty: i32);
    fn feo_m2_rp_commit(
        pd: Object,
        mask: u32,
        ds: u32,
        original: *const Targets,
        extra: *const Targets,
    ) -> Id;
    fn feo_m2_rp_dump() -> i32;
    fn feo_m2_rp_trace(text: *const c_char);
    fn snprintf(buf: *mut c_char, n: usize, format: *const c_char, ...) -> i32;
}

macro_rules! trace {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        if unsafe {feo_m2_rp_dump()!=0} {
            let mut buf=[0;512];
            unsafe {
                snprintf(buf.as_mut_ptr(),buf.len(),$fmt.as_ptr() $(,$arg)*);
                feo_m2_rp_trace(buf.as_ptr());
            }
        }
    }
}

fn depth_format(f: usize) -> bool {
    matches!(f, D16 | D32 | D32_S8 | S8 | X32_S8)
}
fn block_format(f: usize) -> bool {
    matches!(f,130..=153|160..=239)
}

#[unsafe(no_mangle)]
extern "C" fn mtl_fmt_depth(f: usize) -> i32 {
    depth_format(f).into()
}
#[unsafe(no_mangle)]
extern "C" fn mtl_fmt_block(f: usize) -> i32 {
    block_format(f).into()
}
#[unsafe(no_mangle)]
extern "C" fn nvn_fmt_bc(f: u32) -> i32 {
    (0x41..=0x50).contains(&f).into()
}
#[unsafe(no_mangle)]
extern "C" fn bc_block_bytes(f: usize) -> i32 {
    match f {
        130 | 131 | 140 | 141 => 8,
        130..=153 => 16,
        _ => 0,
    }
}
fn block(f: usize) -> (usize, usize) {
    match f {
        D16 => (2, 1),
        D32 => (4, 1),
        _ => match bc_block_bytes(f) {
            0 => (0, 1),
            n => (n as usize, 4),
        },
    }
}
#[unsafe(no_mangle)]
extern "C" fn mip_extent(size: usize, level: usize) -> usize {
    if level >= usize::BITS as usize {
        1
    } else {
        (size >> level).max(1)
    }
}
#[unsafe(no_mangle)]
extern "C" fn att_bytes(t: Object, level: usize) -> u64 {
    t.bytes(level, [0, 0])
}
#[unsafe(no_mangle)]
extern "C" fn ds_cc_elig(t: Object) -> i32 {
    t.private().into()
}
#[unsafe(no_mangle)]
extern "C" fn col_cc_elig(t: Object) -> i32 {
    t.private_color().into()
}

fn shadow_format(format: usize, view: View) -> usize {
    let (bytes, _) = block(format);
    if bytes == 0 || view.flags & 4 == 0 {
        return 0;
    }
    let Some(info) = crate::layout::g_nvn_fmt_lut.get(view.format as usize) else {
        return 0;
    };
    if info.bpb as usize != bytes || info.bw != 1 || info.bh != 1 {
        return 0;
    }
    let pf = view.pixel_format();
    if block_format(pf) || depth_format(pf) {
        0
    } else {
        pf
    }
}

#[repr(C)]
struct Shadow {
    level: usize,
    slice: usize,
    z: usize,
    width: usize,
    height: usize,
    columns: usize,
    rows: usize,
    bytes: usize,
    format: usize,
    side: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_rp_shadow_plan(
    slot: Object,
    base: Object,
    view: *const View,
    out: *mut Shadow,
) -> i32 {
    let f = base.format();
    let format = shadow_format(f, unsafe { *view });
    if format == 0 {
        return 0;
    }
    let (bytes, side) = block(f);
    let level = slot.level();
    let [width, height] = base.size(level);
    let (slice, z) = if base.kind() == TEX_3D {
        (0, slot.z())
    } else {
        (slot.slice(), 0)
    };
    unsafe {
        out.write(Shadow {
            level,
            slice,
            z,
            width,
            height,
            columns: width.div_ceil(side),
            rows: height.div_ceil(side),
            bytes,
            format,
            side,
        })
    }
    1
}

// Render-target views are predicted and attached on the same replay thread.
// Keep impossible format pairs for the session and only the last 32 serials
// that could not be upgraded, since new textures can be recycled.
#[derive(Default)]
struct Rejections {
    pairs: [(u32, u32); 32],
    used: usize,
    serials: [u64; 32],
    next: u32,
}

impl Rejections {
    fn pair(&self, base: usize, view: usize) -> bool {
        self.pairs[..self.used].contains(&(base as u32, view as u32))
    }
    fn serial(&self, serial: u64) -> bool {
        self.serials[..self.serials.len().min(self.next as usize)].contains(&serial)
    }
    fn reject(&mut self, base: usize, view: usize) {
        if self.used < self.pairs.len() && !self.pair(base, view) {
            self.pairs[self.used] = (base as u32, view as u32);
            self.used += 1;
        }
    }
    fn remember(&mut self, serial: u64) {
        self.serials[self.next as usize % 32] = serial;
        self.next = self.next.wrapping_add(1);
    }
}

static mut REJECTIONS: Rejections = Rejections {
    pairs: [(0, 0); 32],
    used: 0,
    serials: [0; 32],
    next: 0,
};

fn format_upgrade(t: Tex, base: Object, view: View) -> Option<usize> {
    if !base.present() || view.flags & 4 == 0 {
        return None;
    }
    let pf = view.pixel_format();
    let f = base.format();
    if pf == 0 || unsafe { tex_need_pfv(f, pf) } == 0 || base.usage() & PIXEL_VIEW != 0 {
        return None;
    }
    let bytes = unsafe { mtl_pf_bytes(f) };
    if bytes == 0 || bytes != unsafe { mtl_pf_bytes(pf) } || base.samples() != 1 {
        return None;
    }
    let bad = unsafe { &*ptr::addr_of!(REJECTIONS) };
    if bad.pair(f, pf) || bad.serial(unsafe { (*t).serial }) {
        None
    } else {
        Some(pf)
    }
}

fn upgraded(t: Tex, base: Object, view: View) -> Object {
    let Some(want) = format_upgrade(t, base, view) else {
        return base;
    };
    let changed = unsafe { feo_m2_rp_upgrade(t, base, want) };
    if changed.base().usage() & PIXEL_VIEW == 0 {
        unsafe { (*ptr::addr_of_mut!(REJECTIONS)).remember((*t).serial) }
    }
    changed
}

fn view_format(base: Object, view: View) -> usize {
    let f = base.format();
    let shadow = shadow_format(f, view);
    if shadow != 0 {
        return shadow;
    }
    if block_format(f) {
        unsafe { feo_m2_rp_target_error(78, base, &view) }
        return 0;
    }
    if !base.present() || view.flags & 4 == 0 {
        return f;
    }
    let pf = view.pixel_format();
    if pf == 0 || pf == f || (unsafe { tex_need_pfv(f, pf) } != 0 && base.usage() & PIXEL_VIEW == 0)
    {
        f
    } else {
        pf
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rt_view_fmt_predict(
    t: Tex,
    base: Object,
    v: *const View,
    active: i32,
) -> usize {
    let view = if active != 0 {
        unsafe { *v }
    } else {
        View::default()
    };
    let f = format_upgrade(t, base, view).unwrap_or_else(|| view_format(base, view));
    if unsafe { pso_color_valid(f as u32) } != 0 {
        f
    } else {
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_rp_attach(a: Object, t: Tex, v: *const View, active: i32, color: i32) {
    let view = if active != 0 {
        unsafe { *v }
    } else {
        View::default()
    };
    let mut base = unsafe { feo_m2_rp_target(t) };
    unsafe { feo_m2_rp_begin_target(t, base, view.level() as u32) };
    if base.present()
        && base.usage() & RENDER_TARGET == 0
        && !block_format(base.format())
        && base.samples() == 1
    {
        base = unsafe { feo_m2_rp_upgrade(t, base, 0) };
    }
    a.set_texture(base);
    if view.flags & 1 != 0 {
        a.set_level(view.level())
    }
    if view.flags & 2 != 0 {
        if unsafe { (*t).target } == 2 {
            a.set_z(view.slice())
        } else {
            a.set_slice(view.slice())
        }
    }
    let f = base.format();
    if block_format(f) || (depth_format(f) && color != 0) {
        if unsafe { feo_m2_rp_attach_shadow(a, base, v, active) } == 0 {
            if block_format(f) {
                view_format(base, view);
            } else {
                unsafe { feo_m2_rp_target_error(182, base, &view) }
            }
            a.set_texture(Object(NIL));
        }
        return;
    }
    if base.present() && view.flags & 4 != 0 {
        base = upgraded(t, base, view);
        a.set_texture(base);
        let pf = view_format(base, view);
        let current = base.format();
        if pf != current && (color == 0 || unsafe { pso_color_valid(pf as u32) } != 0) {
            let new = Owned(message!(base.0,c"newTextureViewWithPixelFormat:",usize=>pf;Object));
            if new.0.present() {
                a.set_texture(new.0);
                unsafe { feo_m2_rp_unref(new.0) }
            } else {
                unsafe {
                    feo_m2_rp_target_error(67, base, &view);
                    (*ptr::addr_of_mut!(REJECTIONS)).reject(current, pf);
                }
            }
        } else {
            let want = view.pixel_format();
            if want != 0 && want != current {
                unsafe { feo_m2_rp_target_error(68, base, &view) }
            }
        }
    }
    if color != 0
        && a.texture().present()
        && unsafe { pso_color_valid(a.texture().format() as u32) } == 0
    {
        a.set_texture(Object(NIL));
    }
}

fn bit(index: usize) -> u32 {
    match index {
        D => DEPTH,
        S => STENCIL,
        _ => 1 << index,
    }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    a: Object,
    texture: Object,
    level: usize,
    size: [usize; 2],
    shadow: bool,
    sanitized: bool,
}

impl Slot {
    fn new(a: Object, i: usize) -> Self {
        let texture = a.texture();
        let level = a.level();
        Self {
            a,
            texture,
            level,
            size: texture.size(level),
            shadow: i < D && texture.shadow(),
            sanitized: false,
        }
    }
    fn valid(self) -> bool {
        self.texture.present()
    }
    fn clear(self) -> bool {
        self.valid() && self.a.load() == CLEAR
    }
    fn loaded(self) -> bool {
        self.valid() && self.a.load() == LOAD
    }
    fn layers(self, view: View) -> usize {
        self.a.layers(self.texture, view)
    }
    fn copy_clear(self, to: Object, i: usize) {
        to.set_texture(self.texture);
        to.set_level(self.level);
        to.set_slice(self.a.slice());
        match i {
            D => to.set_depth(self.a.clear_depth()),
            S => to.set_stencil(self.a.clear_stencil()),
            _ => {
                to.set_z(self.a.z());
                to.set_color(self.a.color());
            }
        }
        to.set_load(CLEAR);
        to.set_store(STORE);
        self.a.set_load(LOAD);
    }
    fn action(self) -> *const c_char {
        match self.a.load() {
            CLEAR => c"clear",
            0 => c"dontcare",
            _ => c"load",
        }
        .as_ptr()
    }
}

struct Pass<'a> {
    ctx: &'a Context,
    descriptor: Object,
    slots: [Slot; 10],
    mask: u32,
    omitted: u8,
    extra: Option<Targets>,
    original: Targets,
    bare: bool,
    width: usize,
    height: usize,
    area: [usize; 2],
    cache: *mut DepthCache,
    eligible: bool,
}

// State can be observed by encoder callbacks. All references to the globals
// are short-lived and end before any callback that can enter replay.
impl Pass<'_> {
    fn replay(&self) -> &Replay {
        unsafe { &*self.ctx.replay }
    }
    fn render(&self) -> &Render {
        unsafe { &*self.ctx.render }
    }
    fn mirrored(&self) -> bool {
        unsafe { *self.ctx.mirrors != 0 }
    }
    fn zero_pending(&self) -> bool {
        unsafe { *self.ctx.zero_count != 0 }
    }
    fn targets(&self) -> &Targets {
        &self.replay().targets
    }
    fn mode(&self) -> i32 {
        self.render().mode
    }
    fn color_enabled(&self, i: usize) -> bool {
        !self.targets().color[i].is_null()
            && ((self.mode() != 1 && self.render().no_color == 0) || self.replay().clear[i] != 0)
            && (self.render().dual == 0 || i == 0)
            && self.omitted >> i & 1 == 0
    }
    fn prepare(&mut self) {
        let n = self.targets().len();
        let prefer = if self.mode() == 1 {
            (0..n).fold(0, |bits, i| {
                bits | (u8::from(self.replay().clear[i] != 0) << i)
            })
        } else if self.render().dual != 0 {
            1
        } else {
            self.replay().prefer
        };
        self.omitted = unsafe { feo_m2_rp_duplicates(prefer) };
        if self.mode() == 0
            && self.render().no_color == 0
            && self.render().dual == 0
            && self.ctx.merge == 0
            && self.ctx.split == 0
            && self.ctx.layered == 0
            && self.omitted == 0
            && self.original.depth.is_null()
            && n > 0
        {
            let mut extra = Targets::default();
            if unsafe { feo_m2_rp_preattach(&mut extra) } != 0 {
                let replay = unsafe { &mut *self.ctx.replay };
                replay.targets.depth = extra.depth;
                replay.targets.depth_active = extra.depth_active;
                replay.targets.depth_view = extra.depth_view;
                replay.clear_depth = 0;
                replay.clear_stencil = 0;
                self.extra = Some(extra);
            }
        }
        unsafe { feo_m2_rp_prepare() }
        // Upgrade every selected base before creating any views. Slots can
        // share one allocation, and upgrading it invalidates previous views.
        for i in 0..n {
            let view = self.targets().view(i);
            if self.color_enabled(i) && view.flags & 4 != 0 {
                let t = self.targets().color[i];
                upgraded(t, unsafe { feo_m2_rp_target(t) }, view);
            }
        }
        unsafe { feo_m2_rp_close_blit() }
    }
    fn set_slot(&mut self, i: usize, a: Object) {
        self.slots[i] = Slot::new(a, i);
        self.mask |= bit(i);
    }
    fn color(&mut self, i: usize) {
        let a = self.descriptor.slot(i);
        let t = self.targets().color[i];
        unsafe {
            feo_m2_rp_attach(
                a,
                t,
                &self.targets().views[i],
                self.targets().active[i].into(),
                1,
            )
        }
        let tex = a.texture();
        if !tex.present() {
            return;
        }
        self.set_slot(i, a);
        let slot = self.slots[i];
        if self.zero_pending() && !slot.shadow && unsafe { feo_m2_rp_zero(tex) } != 0 {
            let game = self.replay().clear[i] != 0;
            if !game {
                let r = unsafe { &mut *self.ctx.replay };
                r.clear[i] = 1;
                r.color[i] = Color::default();
                r.barrier[i] = 0;
            }
            unsafe { feo_m2_rp_zero_note(game.into(), i as i32, tex) }
        }
        let clear = self.replay().clear[i] != 0;
        let color = self.replay().color[i];
        a.set_load(if clear { CLEAR } else { LOAD });
        a.set_color(color);
        if clear {
            trace!(
                c"C %llu c%d cleared to %g,%g,%g,%g",
                self.ctx.number, i as i32, color.red, color.green, color.blue, color.alpha
            );
        }
        a.set_store(STORE);
        if slot.shadow {
            unsafe { feo_m2_rp_mirror_shadow(t, tex, i as i32) }
            return;
        }
        unsafe { feo_m2_rp_mirror(t, tex, slot.level, a.layer(tex), i as i32) }
        if slot.level == 0 {
            let stamp = self.replay().barrier[i];
            let barrier = if clear && stamp != 0 {
                stamp - 1
            } else {
                unsafe { *self.ctx.barrier }
            };
            unsafe {
                feo_m2_rp_alias(
                    t,
                    tex,
                    clear.into(),
                    (clear && color.zero()).into(),
                    barrier,
                )
            }
        }
    }

    fn split(&mut self) {
        if self.ctx.split == 0
            || self.mode() != 0
            || self.render().no_color != 0
            || self.render().dual != 0
            || !self.targets().depth.is_null()
        {
            return;
        }
        let n = self.ctx.faces as usize;
        let first = self.slots[0];
        let t = first.texture;
        if !(1..=8).contains(&n)
            || !t.present()
            || t.format() != self.ctx.format as usize
            || t.kind() == TEX_3D
            || first.shadow
            || self.mask >> n != 0
        {
            return;
        }
        let mut slices = [0usize; 8];
        for (i, slot) in self.slots[..n].iter().enumerate() {
            if slot.texture != t || slot.level != first.level || !slot.loaded() {
                return;
            }
            slices[i] = slot.a.slice();
        }
        let Some((lo, hi)) = face_span(&slices[..n], self.mirrored()) else {
            return;
        };
        {
            let rp = unsafe { &mut *self.ctx.render };
            for (layer, slice) in rp.layers.iter_mut().zip(&slices[..n]) {
                *layer = (slice - lo) as u8
            }
            rp.split = 1;
            rp.count = n as i32;
        }
        let colors = self.descriptor.colors();
        for (i, slot) in self.slots.iter_mut().enumerate().take(n).skip(1) {
            *slot = Slot::default();
            message!(colors.0,c"setObject:atIndexedSubscript:",Id=>NIL,usize=>i;());
        }
        self.mask = 1;
        first.a.set_slice(lo);
        self.descriptor.set_layers(hi - lo + 1);
        message!(self.descriptor.0,c"setSupportColorAttachmentMapping:",bool=>true;());
        unsafe { feo_m2_rp_split(n as i32, lo, hi) }
    }

    fn merge(&mut self) {
        if self.ctx.merge == 0
            || self.mode() != 0
            || self.render().dual != 0
            || self.mask & 1 == 0
            || !self.targets().depth.is_null()
        {
            return;
        }
        if (0..self.targets().len())
            .any(|i| !self.targets().color[i].is_null() && self.mask >> i & 1 == 0)
        {
            return;
        }
        let first = self.slots[0];
        let current = first.a.layer(first.texture);
        let lo = self.ctx.low;
        let hi = self.ctx.high;
        for slot in &self.slots[..8] {
            if !slot.valid() {
                break;
            }
            if slot.texture.kind() == TEX_3D {
                slot.a.set_z(lo as usize)
            } else {
                slot.a.set_slice(lo as usize)
            }
            if slot.a.load() == 0 {
                slot.a.set_load(LOAD)
            }
        }
        self.descriptor.set_layers((hi - lo + 1) as usize);
        let rp = unsafe { &mut *self.ctx.render };
        rp.current = current as i32;
        rp.merge = 1;
        rp.lo = lo;
        rp.hi = hi;
        rp.applied = -1;
        unsafe { feo_m2_rp_merged() }
    }

    fn depth_stencil(&mut self) {
        let t = self.targets().depth;
        if t.is_null()
            || (self.mode() == 1
                && self.replay().clear_depth == 0
                && self.replay().clear_stencil == 0)
        {
            return;
        }
        let a = self.descriptor.depth_slot();
        unsafe {
            feo_m2_rp_attach(
                a,
                t,
                &self.targets().depth_view,
                self.targets().depth_active.into(),
                0,
            )
        }
        // Keep a stencil-only view alive while moving it between two strong
        // attachment properties.
        let held = Owned::retain(a.texture());
        let tex = held.0;
        let f = tex.format();
        let depth = matches!(f, D16 | D32 | D32_S8);
        let stencil = matches!(f, S8 | X32_S8 | D32_S8);
        if self.zero_pending() && (depth || stencil) {
            let b = tex.base().format();
            if (depth || !matches!(b, D16 | D32 | D32_S8))
                && (stencil || !matches!(b, S8 | D32_S8))
                && unsafe { feo_m2_rp_zero(tex) } != 0
            {
                let r = unsafe { &mut *self.ctx.replay };
                let mut game = true;
                if depth && r.clear_depth == 0 {
                    r.clear_depth = 1;
                    r.depth = 0.;
                    game = false
                }
                if stencil && r.clear_stencil == 0 {
                    r.clear_stencil = 1;
                    r.stencil = 0;
                    game = false
                }
                unsafe { feo_m2_rp_zero_note(game.into(), -1, tex) }
            }
        }
        if depth {
            a.set_load(if self.replay().clear_depth != 0 {
                CLEAR
            } else {
                LOAD
            });
            let z = self.replay().depth;
            a.set_depth(if f == D16 {
                unsafe { nvn_depth16_clear_value(z) }
            } else {
                z
            });
            a.set_store(STORE);
            self.set_slot(D, a);
        } else {
            a.set_texture(Object(NIL))
        }
        if stencil {
            let s = self.descriptor.stencil_slot();
            s.set_texture(tex);
            s.set_level(a.level());
            s.set_slice(a.slice());
            s.set_z(a.z());
            s.set_load(if self.replay().clear_stencil != 0 {
                CLEAR
            } else {
                LOAD
            });
            s.set_stencil(self.replay().stencil);
            s.set_store(STORE);
            self.set_slot(S, s);
        }
    }

    fn group_dimensions(&mut self) {
        if self.bare {
            self.width = self.descriptor.target_width().max(1);
            self.height = self.descriptor.target_height().max(1);
            return;
        }
        let mut size = [usize::MAX; 2];
        for slot in &self.slots {
            if slot.valid() {
                size[0] = size[0].min(slot.size[0]);
                size[1] = size[1].min(slot.size[1]);
            }
        }
        [self.width, self.height] = size;
    }

    fn sanitize(&mut self) {
        // Cross-size texture families can reuse the same backing storage.
        // A forced zero load remains a load for the dead-store decision.
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.shadow || !slot.loaded() || unsafe { feo_m2_rp_valid(slot.texture) } != 0 {
                continue;
            }
            slot.a.set_load(CLEAR);
            match i {
                D => slot.a.set_depth(0.),
                S => slot.a.set_stencil(0),
                _ => slot.a.set_color(Color::default()),
            }
            slot.sanitized = true;
        }
    }

    fn ds_slot(&self) -> Slot {
        if self.slots[D].valid() {
            self.slots[D]
        } else {
            self.slots[S]
        }
    }
    fn whole_size(&self, texture: Object) -> bool {
        texture.size(0) == [self.width, self.height]
    }
    fn ds_clean(&self) -> bool {
        !self.slots[D].sanitized && !self.slots[S].sanitized
    }
    fn single(&self) -> bool {
        !self.bare && self.ctx.layered == 0 && !self.mirrored()
    }

    fn elide_clears(&mut self) {
        if !self.single() {
            return;
        }
        let ds = self.ds_slot().texture;
        self.eligible = self.ds_clean() && ds.private() && self.whole_size(ds);
        if self.eligible {
            self.cache = unsafe { feo_m2_rp_depth_cache(ds, 0) };
            if let Some(cache) = unsafe { self.cache.as_ref() } {
                let d = self.slots[D];
                let s = self.slots[S];
                let r = unsafe { &mut *self.ctx.replay };
                if r.clear_depth != 0
                    && d.clear()
                    && cache.d_ok != 0
                    && cache.depth == d.a.clear_depth()
                    && cache.depth_dirty == [0, 0]
                {
                    r.clear_depth = 0;
                    d.a.set_load(LOAD);
                }
                if r.clear_stencil != 0
                    && s.clear()
                    && cache.s_ok != 0
                    && cache.stencil == s.a.clear_stencil()
                    && cache.stencil_dirty == [0, 0]
                {
                    r.clear_stencil = 0;
                    s.a.set_load(LOAD);
                }
            }
        }
        if self.mode() != 1 {
            return;
        }
        for i in 0..self.targets().len() {
            let slot = self.slots[i];
            if !self.replay().cleared(i)
                || slot.sanitized
                || !slot.clear()
                || slot.shadow
                || !slot.texture.private_color()
                || !self.whole_size(slot.texture)
            {
                continue;
            }
            let cache = unsafe { feo_m2_rp_color_cache(slot.texture, 0).as_ref() };
            // Color clears compare all bits, including signed zeros and NaNs.
            if cache.is_some_and(|e| e.valid != 0 && e.clear.bits() == slot.a.color().bits()) {
                unsafe { (*self.ctx.replay).clear[i] = 0 }
                slot.a.set_texture(Object(NIL));
                slot.a.set_load(0);
                self.slots[i] = Slot::default();
                self.mask &= !bit(i);
            }
        }
    }

    fn clear_oversize(&mut self) {
        // A load action covers only the intersection of the attachments. A
        // bigger surface or a multi-layer view needs an earlier whole clear.
        for i in (0..self.targets().len()).chain([D]) {
            let ds = i == D;
            let slot = if ds { self.ds_slot() } else { self.slots[i] };
            if !slot.valid() || !(slot.clear() || (ds && self.slots[S].clear())) {
                continue;
            }
            let layers = if self.ctx.layered != 0 {
                1
            } else {
                slot.layers(self.targets().view(i))
            };
            if layers == 1 && slot.size[0] <= self.width && slot.size[1] <= self.height {
                continue;
            }
            let pass = Owned::pass();
            if layers > 1 {
                pass.0.set_layers(layers)
            }
            if ds {
                for k in [D, S] {
                    if self.slots[k].clear() {
                        self.slots[k].copy_clear(pass.0.slot(k), k);
                        self.slots[k].sanitized = false;
                    }
                }
            } else {
                slot.copy_clear(pass.0.slot(0), i);
                self.slots[i].sanitized = false;
            }
            trace!(c"C %llu %s%lu cleared in a pass of its own (%lux%lu, %lu layers; the pass covers %lux%lu)",
                self.ctx.number,if ds {c"d".as_ptr()} else {c"c".as_ptr()},if ds {self.targets().len()} else {i},
                slot.size[0],slot.size[1],layers,self.width,self.height);
            unsafe { feo_m2_rp_clear(pass.0, slot.texture, if ds { -1 } else { i as i32 }, layers) }
        }
    }

    fn extent(&mut self) {
        if self.width.wrapping_mul(self.height) < 1 << 22 {
            return;
        }
        let scan: Option<Scan> = if self.mode() == 1 {
            if self.cache.is_null() || self.mask & 255 != 0 {
                return;
            }
            None
        } else {
            if self.mode() != 0
                || !self.single()
                || self.ctx.whole != 0
                || self.render().merge != 0
                || self.render().split != 0
                || !self.ds_clean()
                || (0..8).any(|i| self.replay().cleared(i) || self.slots[i].sanitized)
            {
                return;
            }
            Some(feo_m2_rp_scan)
        };
        let d = self.slots[D];
        let s = self.slots[S];
        let mask = u32::from(d.clear()) | (u32::from(s.clear()) << 1);
        let z = if d.clear() { d.a.clear_depth() } else { 0. };
        let stencil = if s.clear() { s.a.clear_stencil() } else { 0 };
        let mut area = [0; 2];
        if unsafe {
            feo_cc_extent(
                self.cache,
                mask,
                z,
                stencil,
                self.width,
                self.height,
                scan,
                area.as_mut_ptr(),
            )
        } != 0
        {
            self.area = area;
            self.descriptor.set_dimensions(area[0], area[1]);
            unsafe {
                *self.ctx.area_width = area[0];
                *self.ctx.area_height = area[1];
            }
        }
    }

    fn record_clears(&mut self) {
        // These become valid only after sd_finish decides to store the plane.
        let d = self.slots[D];
        let s = self.slots[S];
        let mut colors = 0u8;
        if self.single()
            && self.render().merge == 0
            && self.render().split == 0
            && self.area == [0, 0]
        {
            for (i, slot) in self.slots[..8].iter().enumerate() {
                if slot.clear()
                    && !slot.sanitized
                    && !slot.shadow
                    && slot.texture.private_color()
                    && self.whole_size(slot.texture)
                {
                    colors |= 1 << i;
                    unsafe { (*self.ctx.render).colors[i] = slot.a.color() }
                }
            }
        }
        let rp = unsafe { &mut *self.ctx.render };
        rp.color_clear = colors;
        rp.ds_clear = u8::from(self.eligible) << 2;
        if d.clear() {
            rp.ds_clear |= 1;
            rp.depth = d.a.clear_depth()
        }
        if s.clear() {
            rp.ds_clear |= 2;
            rp.stencil = s.a.clear_stencil()
        }
        if self.ctx.whole != 0 {
            rp.whole = 1
        }
    }

    fn discard_loads(&mut self) -> u32 {
        let rp = self.render();
        if self.mode() != 0
            || self.bare
            || self.ctx.whole != 0
            || rp.no_color != 0
            || rp.dual != 0
            || rp.merge != 0
            || rp.split != 0
            || self.ctx.layered != 0
            || self.extra.is_some()
        {
            return 0;
        }
        let mut load = 0;
        for (i, slot) in self.slots.iter().enumerate() {
            if !slot.shadow && !slot.sanitized && slot.loaded() {
                load |= 1 << i
            }
        }
        if load == 0 {
            return 0;
        }
        let unused = unsafe { feo_m2_rp_unused(load) };
        unsafe { (*self.ctx.render).unused = unused as u16 }
        for (i, slot) in self.slots.iter().enumerate() {
            if unused >> i & 1 != 0 {
                slot.a.set_load(0)
            }
        }
        let covered = unsafe { feo_m2_rp_cover(self.descriptor, (load & !unused) & 0x1ff) };
        for (i, slot) in self.slots[..=D].iter().enumerate() {
            if covered >> i & 1 != 0 {
                slot.a.set_load(0)
            }
        }
        unused
    }

    fn trace_color(&self, i: usize, slot: Slot) {
        if unsafe { feo_m2_rp_dump() } == 0 {
            return;
        }
        let t = unsafe { &*self.targets().color[i] };
        let tex = slot.texture;
        let view = self.targets().view(i);
        if view.flags & 4 != 0 {
            trace!(
                c"V %llu c%d view format %#x (base texture NVN format %#x)",
                self.ctx.number, i as i32, view.format as u32, t.format
            );
        }
        trace!(
            c"P %llu c%d ser=%llu fmt=%lu %lux%lu ms%lu lv%lu sl%lu %s mtl=%p",
            self.ctx.number,
            i as i32,
            t.serial,
            tex.format(),
            tex.width(),
            tex.height(),
            tex.samples(),
            slot.level,
            slot.a.slice(),
            slot.action(),
            tex.base().0
        );
    }

    fn depth_info(&self, info: &mut PassInfo) {
        let d = self.slots[D];
        let s = self.slots[S];
        info.has_depth = d.valid().into();
        info.has_stencil = s.valid().into();
        info.depth = d.texture.format() as u32;
        info.stencil = s.texture.format() as u32;
        let view = self.targets().view(D);
        let view_format = if view.flags & 4 != 0 {
            view.format as i32
        } else {
            0
        };
        let mut base_format = 0;
        if let Some(t) = unsafe { self.targets().depth.as_ref() } {
            base_format = t.format;
            info.guest_depth = if view.flags & 4 != 0 {
                view_format
            } else {
                base_format
            };
            let slot = self.ds_slot();
            if slot.valid() {
                let mut level = slot.level;
                let mut slice = slot.a.slice();
                let mut root = slot.texture;
                info.samples = root.samples() as u32;
                if d.valid() {
                    trace!(
                        c"P %llu d ser=%llu fmt=%lu %lux%lu %s",
                        self.ctx.number,
                        t.serial,
                        root.format(),
                        root.width(),
                        root.height(),
                        slot.action()
                    );
                } else {
                    trace!(
                        c"P %llu s ser=%llu fmt=%lu %lux%lu %s (stencil only)",
                        self.ctx.number,
                        t.serial,
                        root.format(),
                        root.width(),
                        root.height(),
                        slot.action()
                    );
                }
                loop {
                    let parent = root.parent();
                    if !parent.present() {
                        break;
                    }
                    level += message!(root.0,c"parentRelativeLevel";usize);
                    slice += message!(root.0,c"parentRelativeSlice";usize);
                    root = parent;
                }
                info.root = root.0;
                info.heap = message!(root.0,c"heap";Id);
                info.level = level as i32;
                info.slice = slice as i32;
                [info.depth_width, info.depth_height] = root.size(level);
            }
        }
        trace!(
            c"J pass=%llu depth-stencil NVN=%#x view=%#x Metal=%u/%u use=%d/%d mode=%d",
            self.ctx.number,
            base_format,
            view_format,
            info.depth,
            info.stencil,
            info.has_depth,
            info.has_stencil,
            self.mode()
        );
    }

    fn account(&mut self, unused: u32) -> u32 {
        let serial = unsafe { (*self.ctx.pass).serial }.wrapping_add(1);
        let mut info = PassInfo {
            serial,
            width: self.width,
            height: self.height,
            omitted: self.omitted,
            ..PassInfo::default()
        };
        let mut ledger = Ledger::default();
        let mut pending = 0;
        let mut count = 0;
        let mut cleared = 0;
        let mut bytes = [0; 10];
        for (i, slot) in self.slots.iter().copied().enumerate() {
            if !slot.valid() {
                continue;
            }
            bytes[i] = slot.texture.bytes(slot.level, self.area);
            if slot.clear() && !slot.sanitized {
                cleared |= 1
                    << match i {
                        D => 0,
                        S => 1,
                        _ => i + 2,
                    };
            }
            if i < D {
                ledger.add(bytes[i], slot.loaded(), true);
                info.colors[i] = slot.texture.format() as u32;
                info.samples = slot.texture.samples() as u32;
                info.has_color = 1;
                self.trace_color(i, slot);
            }
        }
        let depth = self.slots[D];
        let stencil = self.slots[S];
        if depth.valid() || stencil.valid() {
            let shared = depth.texture == stencil.texture;
            let both = self.ds_slot().texture.format() == D32_S8;
            let whole = if depth.valid() { bytes[D] } else { bytes[S] };
            let (db, sb) = ledger_planes(whole, both, depth.valid(), stencil.valid(), shared);
            if depth.valid() {
                ledger.add(db, depth.loaded(), true)
            }
            if stencil.valid() {
                ledger.add(sb, stencil.loaded(), !depth.valid());
                if stencil.texture.format() == D32_S8 {
                    bytes[S] /= 5
                }
                if shared {
                    bytes[D] = bytes[D].wrapping_sub(bytes[S])
                }
            }
        }
        self.depth_info(&mut info);
        for (i, slot) in self.slots.iter().copied().enumerate() {
            if !slot.valid() || slot.shadow {
                continue;
            }
            let wrote = self.replay().cleared(i);
            let raster = i < D && slot.clear() && !slot.sanitized;
            let store = Store {
                serial: unsafe { (*self.targets().texture(i)).serial },
                bytes: bytes[i],
                level: slot.level as u32,
                layer: if i < D {
                    slot.a.layer(slot.texture)
                } else {
                    slot.a.slice()
                } as u32,
                index: if i < D { i as i32 } else { -1 },
                plane: i.saturating_sub(D - 1) as u8,
                load: (slot.loaded() || slot.sanitized || unused >> i & 1 != 0).into(),
                wrote: wrote.into(),
                raster: raster.into(),
                sanitized: slot.sanitized.into(),
                texture: slot.texture.0,
                ..Store::default()
            };
            if !wrote || (i < D && !raster) {
                pending |= 1 << i
            }
            pending |= 1 << 10;
            unsafe { self.ctx.stores.add(count).write(store) }
            count += 1;
            slot.a.set_store(UNKNOWN);
        }
        let ds = u32::from(self.replay().clear_depth != 0 && depth.valid())
            | (u32::from(self.replay().clear_stencil != 0 && stencil.valid()) << 1);
        info.bytes = ledger.store;
        unsafe {
            *self.ctx.bandwidth_load = (*self.ctx.bandwidth_load).wrapping_add(ledger.load);
            *self.ctx.bandwidth_store = (*self.ctx.bandwidth_store).wrapping_add(ledger.store);
            if ledger.attached != 0 && ledger.loaded == ledger.attached {
                *self.ctx.full_rw = (*self.ctx.full_rw).wrapping_add(1);
            }
            *self.ctx.store_count = count as i32;
            *self.ctx.store_pending = pending;
            *self.ctx.duplicate = self.omitted;
            (*self.ctx.render).wrote = cleared;
            (*self.ctx.replay).reset();
            self.ctx.pass.write(info);
        }
        ds
    }

    fn layered(&self) {
        if self.ctx.layered == 0 {
            return;
        }
        let mut layers = usize::MAX;
        for (i, slot) in self.slots[..=D].iter().enumerate() {
            let t = slot.texture;
            if !t.present() {
                continue;
            }
            let n = match t.kind() {
                TEX_3D if i < D => mip_extent(t.depth(), slot.level).wrapping_sub(slot.a.z()),
                5 | 6 => t.arrays().wrapping_mul(6).wrapping_sub(slot.a.slice()),
                _ => t.arrays().wrapping_sub(slot.a.slice()),
            };
            layers = layers.min(n);
        }
        if layers != usize::MAX && layers > 1 {
            self.descriptor.set_layers(layers);
            trace!(c"L %llu layered pass: %lu layers", self.ctx.number, layers);
        }
    }

    fn cancel(&mut self, empty: bool) -> Id {
        unsafe {
            if self.extra.is_some() {
                (*self.ctx.replay).targets = self.original
            }
            if !empty {
                (*self.ctx.replay).reset()
            }
            feo_m2_rp_cancel(empty.into());
        }
        NIL
    }

    fn run(&mut self) -> Id {
        self.prepare();
        let owned = Owned::pass();
        self.descriptor = owned.0;
        for i in 0..self.targets().len() {
            if self.color_enabled(i) {
                self.color(i)
            }
        }
        self.split();
        self.merge();
        self.depth_stencil();
        unsafe { feo_m2_rp_close_zero() }
        if self.mask == 0 {
            self.bare = self.mode() != 1
                && self.targets().depth.is_null()
                && self.targets().color[..self.targets().len()]
                    .iter()
                    .all(|t| t.is_null());
            if !self.bare {
                return self.cancel(true);
            }
            unsafe { feo_m2_rp_bare(self.descriptor) }
        }
        self.sanitize();
        unsafe {
            *self.ctx.area_width = 0;
            *self.ctx.area_height = 0;
        }
        self.group_dimensions();
        self.elide_clears();
        self.clear_oversize();
        if self.mode() == 1 && !self.slots.iter().any(|s| s.clear()) {
            return self.cancel(false);
        }
        self.extent();
        self.record_clears();
        let unused = self.discard_loads();
        let ds = self.account(unused);
        unsafe { feo_m2_rp_reset_encoder(self.descriptor) }
        self.layered();
        let extra = self.extra.as_ref().map_or(ptr::null(), ptr::from_ref);
        unsafe { feo_m2_rp_commit(self.descriptor, self.mask, ds, &self.original, extra) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_rp_open(ctx: &Context) -> Id {
    let mut pass = Pass {
        ctx,
        descriptor: Object(NIL),
        slots: [Slot::default(); 10],
        mask: 0,
        omitted: 0,
        extra: None,
        original: unsafe { (*ctx.replay).targets },
        bare: false,
        width: 0,
        height: 0,
        area: [0, 0],
        cache: null_mut(),
        eligible: false,
    };
    pass.run()
}

fn face_span(slices: &[usize], mirrored: bool) -> Option<(usize, usize)> {
    let mut lo = usize::MAX;
    let mut hi = 0;
    for (i, &s) in slices.iter().enumerate() {
        if slices[..i].contains(&s) {
            return None;
        }
        lo = lo.min(s);
        hi = hi.max(s);
    }
    (!slices.is_empty() && hi - lo < 8 && (!mirrored || slices.len() == hi - lo + 1))
        .then_some((lo, hi))
}

#[derive(Default)]
struct Ledger {
    load: u64,
    store: u64,
    loaded: u32,
    attached: u32,
}
impl Ledger {
    fn add(&mut self, bytes: u64, load: bool, count: bool) {
        self.store = self.store.wrapping_add(bytes);
        self.attached += u32::from(count);
        if load {
            self.load = self.load.wrapping_add(bytes);
            self.loaded += u32::from(count);
        }
    }
}

fn ledger_planes(whole: u64, combined: bool, depth: bool, stencil: bool, same: bool) -> (u64, u64) {
    let d = if !depth {
        0
    } else if combined {
        whole / 5 * 4
    } else {
        whole
    };
    let s = if !stencil {
        0
    } else if same {
        whole - d
    } else if combined {
        whole / 5
    } else {
        whole
    };
    (d, s)
}

fn guest_size(t: Tex, view: View) -> [u32; 2] {
    let (mut w, mut h) = (0, 0);
    if !t.is_null() {
        unsafe {
            tex_lsize(
                t.cast(),
                view.level().min(32) as u32,
                &mut w,
                &mut h,
                null_mut(),
            )
        }
    }
    [w, h]
}

// Use NVN metadata for the scissor precheck. Resolving an MTLTexture here
// would create a fresh target before first-use zeroing is active.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_rp_dims(rt: &Targets, w: *mut usize, h: *mut usize) {
    let index = (0..rt.len()).find(|&i| !rt.color[i].is_null()).unwrap_or(D);
    let size = guest_size(rt.texture(index), rt.view(index))
        .map(|n| if n == 0 { 16384 } else { n as usize });
    unsafe {
        w.write(size[0]);
        h.write(size[1])
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_rp_scissor(r: &Replay, t: Tex, v: *const View, active: i32) -> i32 {
    let sc = r.scissor;
    if r.has_scissor == 0 {
        return 1;
    }
    let [w, h] = guest_size(
        t,
        if active != 0 {
            unsafe { *v }
        } else {
            View::default()
        },
    );
    (sc.x <= 0
        && sc.y <= 0
        && i64::from(sc.x) + i64::from(sc.w) >= i64::from(w)
        && i64::from(sc.y) + i64::from(sc.h) >= i64::from(h))
    .into()
}

#[repr(C)]
struct CopyRect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    level: usize,
    slice: usize,
    row: usize,
    whole: i32,
}

impl CopyRect {
    fn plan(rect: Rect, size: [usize; 2], view: View, bytes: usize) -> Option<Self> {
        let x = rect.x.max(0) as usize;
        let y = rect.y.max(0) as usize;
        let right = (i64::from(rect.x) + i64::from(rect.w)).max(0) as usize;
        let bottom = (i64::from(rect.y) + i64::from(rect.h)).max(0) as usize;
        let width = right.min(size[0]).saturating_sub(x);
        let height = bottom.min(size[1]).saturating_sub(y);
        if width == 0 || height == 0 {
            return None;
        }
        let level = view.level();
        let whole = (level == 0 && x == 0 && y == 0 && [width, height] == size).into();
        Some(Self {
            x,
            y,
            width,
            height,
            level,
            slice: view.slice(),
            row: width * bytes,
            whole,
        })
    }
}

unsafe extern "C" {
    fn feo_m2_rp_zero_buffer(row: usize) -> Object;
    fn feo_m2_rp_rect_begin(
        t: Tex,
        texture: Object,
        pair: *mut MaybeUninit<Texture>,
        rect: *const CopyRect,
    ) -> i32;
    fn feo_m2_rp_rect_copy(
        buffer: Object,
        texture: Object,
        rect: *const CopyRect,
        y: usize,
        rows: usize,
    );
    fn feo_m2_rp_rect_end(t: Tex, texture: Object, root: Object, pair: Tex, rect: *const CopyRect);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m2_rp_rect(r: *const Replay, index: i32) -> i32 {
    let i = index as usize;
    let (t, v, sc) = unsafe { ((*r).targets.color[i], (*r).targets.view(i), (*r).scissor) };
    let mt = Owned::retain(unsafe { feo_m2_rp_target(t) });
    let tex = mt.0;
    if !tex.present() || matches!(tex.kind(), 4 | 7 | 8 | 9) {
        return 0;
    }
    let bpp = unsafe { mtl_pf_bytes(tex.format()) };
    if bpp == 0 {
        return 0;
    }
    let Some(rect) = CopyRect::plan(sc, tex.size(v.level()), v, bpp) else {
        return 1;
    };
    let buffer = Owned::retain(unsafe { feo_m2_rp_zero_buffer(rect.row) });
    if !buffer.0.present() {
        return 0;
    }
    let mut pair = MaybeUninit::uninit();
    let paired = unsafe { feo_m2_rp_rect_begin(t, tex, &mut pair, &rect) };
    if paired < 0 {
        return 0;
    }
    let rows = (buffer.0.length() / rect.row).clamp(1, rect.height);
    for offset in (0..rect.height).step_by(rows) {
        unsafe {
            feo_m2_rp_rect_copy(
                buffer.0,
                tex,
                &rect,
                rect.y + offset,
                rows.min(rect.height - offset),
            )
        }
    }
    let other = if paired != 0 {
        pair.as_ptr()
    } else {
        ptr::null()
    };
    unsafe { feo_m2_rp_rect_end(t, tex, tex.root(), other, &rect) }
    1
}

#[path = "metal_m2_storage.rs"]
mod storage;
