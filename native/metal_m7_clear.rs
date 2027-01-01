// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay of texture clears, mip chains, temporal scaling and pass splitting.
//! Replay owns command records and the scaler cache. Metal objects that outlive
//! a call are retained in the driver's ARC slots or deferred to the GPU fence.

use crate::{
    formats::nvn_fmt_to_mtl,
    layout::TexDesc,
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName},
    pipeline::{nvn_depth16_clear_value, pso_color_int_kind},
};
use core::{
    ffi::c_char,
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    sync::atomic::{AtomicUsize, Ordering},
};

// Cache each selector at its call site. Replay reads these properties many
// times per draw, including on the encode thread. Atomic loads keep the fast
// path independent of the Objective-C runtime's selector registration locks.
// Apple arm64 requires objc_msgSend to have the exact method signature.
macro_rules! send {
    ($target:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        static SELECTOR: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
            core::sync::atomic::AtomicPtr::new(null_mut());
        let mut selector = SELECTOR.load(Ordering::Acquire);
        if selector.is_null() {
            selector = sel_registerName($selector.as_ptr());
            SELECTOR.store(selector, Ordering::Release);
        }
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($target, selector $(, $arg)*)
    }};
}

unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, value: Id);
    fn dm_log(format: *const c_char, ...);
    fn tex_need_pfv(base: usize, view: usize) -> i32;
    fn mtl_pf_bytes(pf: usize) -> usize;
}

#[repr(C)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    layout: MaybeUninit<[u8; 44]>,
    mem: *const u8,
    pool: *const u32,
    extra: MaybeUninit<[u8; 16]>,
    serial: u64,
}
type Tex = *const Texture;
const MAGIC_TEXTURE: u32 = u32::from_le_bytes(*b"TEX\0");
const MAGIC_POOL: u32 = u32::from_le_bytes(*b"POOL");

#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    count: u8,
    format: u16,
    layer: u16,
    extra: MaybeUninit<[u8; 8]>,
}
impl View {
    fn level(&self) -> u32 {
        if self.flags & 1 != 0 {
            self.level.into()
        } else {
            0
        }
    }
    fn layer(&self) -> u32 {
        if self.flags & 2 != 0 {
            self.layer.into()
        } else {
            0
        }
    }
    fn changes_format(&self, format: i32) -> bool {
        self.flags & 16 != 0 || (self.flags & 4 != 0 && i32::from(self.format) != format)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CopyTexture {
    src: Tex,
    dst: Tex,
    sv: MaybeUninit<View>,
    dv: MaybeUninit<View>,
    has_sv: u8,
    has_dv: u8,
    sr: Region,
    dr: Region,
    flags: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Clear {
    tex: Tex,
    view: MaybeUninit<View>,
    has_view: u8,
    uint: u8,
    r: Region,
    mask: u32,
    values: [u32; 4],
}

impl Clear {
    fn view(&self) -> View {
        if self.has_view != 0 {
            unsafe { self.view.assume_init() }
        } else {
            View::default()
        }
    }
    fn zero(&self) -> bool {
        let mask = if self.uint != 0 {
            u32::MAX
        } else {
            0x7fff_ffff
        };
        self.values.iter().all(|v| v & mask == 0)
    }
    fn color(&self) -> Color {
        Color(self.values.map(|v| {
            if self.uint != 0 {
                f64::from(v)
            } else {
                f64::from(f32::from_bits(v))
            }
        }))
    }
}

#[repr(C)]
struct Color([f64; 4]);
#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    first: usize,
    count: usize,
}
#[repr(C)]
#[derive(Default, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    slot: i32,
    kind: i32,
    mask: u32,
    colors: [u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
}

const _: () = {
    assert!(
        size_of::<Texture>() == 128
            && offset_of!(Texture, mem) == 88
            && offset_of!(Texture, serial) == 120
    );
    assert!(size_of::<View>() == 16 && offset_of!(View, layer) == 6);
    assert!(size_of::<CopyTexture>() == 104 && offset_of!(CopyTexture, sr) == 52);
    assert!(size_of::<Clear>() == 72 && offset_of!(Clear, values) == 56);
    assert!(size_of::<Key>() == 56);
};

#[unsafe(no_mangle)]
extern "C" fn feo_m7_clear_chmask(pf: usize) -> u32 {
    match pf as u32 {
        1 => 8,
        10..=14 | 20 | 22..=25 | 53..=55 => 1,
        30..=34 | 60 | 62..=65 | 103..=105 => 3,
        40 | 92 | 93 => 7,
        _ => 15,
    }
}
fn block(pf: usize) -> bool {
    matches!(pf,130..=153|160..=239)
}
fn depth(pf: usize) -> bool {
    matches!(pf, 250 | 252 | 253 | 260 | 261)
}
fn color_format(format: i32) -> bool {
    !matches!(format,0x31..=0x36|0x41..=0x50)
}
fn filterable(pf: usize, float_filter: impl FnOnce() -> bool) -> bool {
    match pf {
        10
        | 12
        | 30
        | 32
        | 70..=72
        | 80
        | 81
        | 20
        | 22
        | 25
        | 60
        | 62
        | 65
        | 110
        | 112
        | 115
        | 90
        | 94
        | 92 => true,
        55 | 105 | 125 => float_filter(),
        _ => false,
    }
}

fn clip(x: i32, y: i32, w: i32, h: i32, width: usize, height: usize) -> Option<Rect> {
    let left = i64::from(x.max(0));
    let top = i64::from(y.max(0));
    let right = (i64::from(x) + i64::from(w)).min(width as i64);
    let bottom = (i64::from(y) + i64::from(h)).min(height as i64);
    (right > left && bottom > top).then_some(Rect {
        x: left as usize,
        y: top as usize,
        w: (right - left) as usize,
        h: (bottom - top) as usize,
    })
}

// At the last representable float below 2^32 or 2^31, use the exact
// integer maximum like load-action clears. NaN converts to zero.
fn triangle_color(words: [u32; 4], uint: bool, kind: i32) -> [u32; 4] {
    if uint && kind != 0 {
        return words;
    }
    words.map(|bits| {
        let f = if uint {
            bits as f32
        } else {
            f32::from_bits(bits)
        };
        match kind {
            1 if f >= 4_294_967_040. => u32::MAX,
            1 => f as u32,
            2 if f >= 2_147_483_520. => i32::MAX as u32,
            2 => (f as i32) as u32,
            _ => f.to_bits(),
        }
    })
}

const D2: usize = 2;
const D3: usize = 7;
const PRIVATE: usize = 2;
const SHADER_READ: usize = 1;
const RENDER_TARGET: usize = 4;
const FORMAT_VIEW: usize = 16;
const LOAD: usize = 1;
const CLEAR: usize = 2;
const STORE: usize = 1;

unsafe fn render_pass() -> Owned {
    unsafe { Owned(send!(objc_getClass(c"MTL4RenderPassDescriptor".as_ptr()), c"new"; Id)) }
}
unsafe fn color_attachment(pass: Id, index: usize) -> Id {
    unsafe {
        let list = send!(pass,c"colorAttachments"; Id);
        send!(list,c"objectAtIndexedSubscript:",usize=>index;Id)
    }
}

unsafe fn attachment(a: Id, t: Id, level: usize, slice: usize, volume: bool, load: usize) {
    unsafe {
        send!(a,c"setTexture:",Id=>t;());
        send!(a,c"setLevel:",usize=>level;());
        send!(a,c"setLoadAction:",usize=>load;());
        send!(a,c"setStoreAction:",usize=>STORE;());
        if volume {
            send!(a,c"setDepthPlane:",usize=>slice;());
        } else {
            send!(a,c"setSlice:",usize=>slice;());
        }
    }
}

#[repr(C)]
struct ClearApi {
    clear_begin: unsafe extern "C" fn(&Clear, *mut Texture, *mut i32) -> Id,
    clear_error: unsafe extern "C" fn(&Clear, i32, usize, usize, i32),
    upgrade: unsafe extern "C" fn(Tex, Id, usize, usize) -> Id,
    defer: unsafe extern "C" fn(Id),
    valid: unsafe extern "C" fn(Id) -> i32,
    zero: unsafe extern "C" fn(usize) -> Id,
    end: unsafe extern "C" fn(),
    before: unsafe extern "C" fn(Tex, Id),
    copy_zero: unsafe extern "C" fn(Id, Id, usize, usize, usize, Rect),
    close: unsafe extern "C" fn(),
    begin: unsafe extern "C" fn(Id) -> Id,
    finish: unsafe extern "C" fn(Id),
    mark: unsafe extern "C" fn(Id),
    prepare: unsafe extern "C" fn(Id, i32),
    library: unsafe extern "C" fn(*const c_char, *mut Id) -> Id,
    pipeline: unsafe extern "C" fn(Id, *mut Id) -> Id,
    triangle: unsafe extern "C" fn(Id, Id, Id, Rect, *const u32, f32, u32, usize, usize),
    store: unsafe extern "C" fn(Tex, Id, u32, u32, u32, &Region),
    after: unsafe extern "C" fn(Tex, Tex, u32, u32, &Region),
    write: unsafe extern "C" fn(Tex, Id, i32, i32),
    get: unsafe extern "C" fn(Tex) -> Id,
    flush: unsafe extern "C" fn(),
    wrote: unsafe extern "C" fn(Tex, Id, i32),
    batch_log: unsafe extern "C" fn(i32),
    mip_ok: unsafe extern "C" fn(Tex) -> i32,
    mip_begin: unsafe extern "C" fn(Tex) -> Id,
    float_filter: unsafe extern "C" fn() -> i32,
    generate: unsafe extern "C" fn(Tex, Id, Id, u32, u32, u32),
}
unsafe extern "C" {
    static feo_m7_clear_api: ClearApi;
}

struct Target<'a> {
    cmd: &'a Clear,
    texture: Id,
    whole: Id,
    level: u32,
    layer: u32,
    count: i32,
    width: usize,
    height: usize,
    format: usize,
    ty: usize,
}
impl Target<'_> {
    fn rect(&self) -> Option<Rect> {
        let r = &self.cmd.r;
        clip(r.x, r.y, r.width, r.height, self.width, self.height)
    }
    fn first(&self) -> u32 {
        self.layer.wrapping_add(self.cmd.r.z as u32)
    }
    fn plane(&self, z: i32) -> usize {
        let layer = if self.ty == D3 { 0 } else { self.layer };
        (layer as usize)
            .wrapping_add(self.cmd.r.z as usize)
            .wrapping_add(z as usize)
    }
    // A row-aligned blit avoids a full-target render pass for partial zero clears.
    unsafe fn zero_region(&self, api: &ClearApi) -> bool {
        let c = self.cmd;
        let mask = feo_m7_clear_chmask(self.format);
        if matches!(self.ty, 4 | 8 | D3 | 9) || c.mask & mask != mask || !c.zero() {
            return false;
        }
        unsafe {
            let bpp = mtl_pf_bytes(self.format);
            if bpp == 0
                || (self.texture != self.whole
                    && mtl_pf_bytes(send!(self.whole,c"pixelFormat";usize)) != bpp)
                || (api.valid)(self.whole) == 0
            {
                return false;
            }
            let Some(area) = self.rect() else { return true };
            let row = area.w * bpp;
            let buffer = Owned(objc_retain((api.zero)(row)));
            if buffer.0.is_null() {
                return false;
            }
            (api.end)();
            if self.level == 0 {
                (api.before)(c.tex, self.whole);
            }
            let rows = (send!(buffer.0,c"length";usize) / row).clamp(1, area.h);
            for z in 0..self.count {
                let mut y = area.y;
                let bottom = y + area.h;
                while y < bottom {
                    let h = rows.min(bottom - y);
                    (api.copy_zero)(
                        buffer.0,
                        self.texture,
                        self.level as usize,
                        self.plane(z),
                        row,
                        Rect { y, h, ..area },
                    );
                    y += h;
                }
            }
        }
        true
    }

    unsafe fn triangle(&self, api: &ClearApi) {
        let c = self.cmd;
        let mask = c.mask & feo_m7_clear_chmask(self.format);
        if mask == 0 {
            return;
        }
        let Some(sc) = self.rect() else { return };
        unsafe {
            let kind = pso_color_int_kind(self.format as u32);
            let mut key = Key {
                kind,
                mask,
                samples: send!(self.texture,c"sampleCount";usize) as u32,
                ..Default::default()
            };
            key.colors[0] = self.format as u32;
            let Some((ps, ds)) = pipelines(key, 0, 0) else {
                return;
            };
            let values = triangle_color(c.values, c.uint != 0, kind);
            (api.end)();
            (api.close)();
            for z in 0..self.count {
                let rp = render_pass();
                let slice = if self.ty == D3 {
                    self.plane(z)
                } else {
                    self.first().wrapping_add(z as u32) as usize
                };
                attachment(
                    color_attachment(rp.0, 0),
                    self.texture,
                    self.level as usize,
                    slice,
                    self.ty == D3,
                    LOAD,
                );
                let en = Owned(objc_retain((api.begin)(rp.0)));
                (api.triangle)(
                    en.0,
                    ps,
                    ds,
                    sc,
                    values.as_ptr(),
                    0.,
                    0,
                    self.width,
                    self.height,
                );
                (api.finish)(en.0);
            }
        }
    }
    unsafe fn full(&self, api: &ClearApi, depth: bool, stencil: bool) {
        let c = self.cmd;
        let volume = self.ty == D3;
        let lv = self.level as usize;
        let t = self.texture;
        unsafe {
            (api.end)();
            (api.close)();
            let slices = if volume {
                send!(t,c"depth";usize)
                    .checked_shr(self.level)
                    .unwrap_or(0)
                    .max(1)
            } else {
                send!(t,c"arrayLength";usize) * if matches!(self.ty, 5 | 6) { 6 } else { 1 }
            };
            let layered = self.count > 1
                && c.r.z >= 0
                && matches!(self.ty, 3 | 5..=8)
                && self.plane(0) + self.count as usize <= slices;
            let step = if layered { self.count as usize } else { 1 };
            for z in (0..self.count).step_by(step) {
                let rp = render_pass();
                let a = if depth {
                    send!(rp.0,c"depthAttachment";Id)
                } else if stencil {
                    send!(rp.0,c"stencilAttachment";Id)
                } else {
                    color_attachment(rp.0, 0)
                };
                attachment(a, t, lv, self.plane(z), volume, CLEAR);
                if layered {
                    send!(rp.0,c"setRenderTargetArrayLength:",usize=>step;());
                }
                if depth {
                    let d = f64::from(f32::from_bits(c.values[0]));
                    let value = if self.format == 250 {
                        nvn_depth16_clear_value(d)
                    } else {
                        d
                    };
                    send!(a,c"setClearDepth:",f64=>value;());
                    if stencil {
                        let st = send!(rp.0,c"stencilAttachment";Id);
                        attachment(st, t, lv, send!(a,c"slice";usize), false, CLEAR);
                        send!(st,c"setClearStencil:",u32=>c.values[1];());
                    }
                } else if stencil {
                    send!(a,c"setClearStencil:",u32=>c.values[0];());
                } else {
                    send!(a,c"setClearColor:",Color=>c.color();());
                }
                (api.finish)((api.begin)(rp.0));
            }
            (api.mark)(self.whole);
        }
    }
    unsafe fn execute(&self, api: &ClearApi, pair: Tex) {
        let depth = matches!(self.format, 250 | 252 | 260);
        let stencil = matches!(self.format, 253 | 260);
        let c = self.cmd;
        let mask = feo_m7_clear_chmask(self.format);
        unsafe {
            let rt = send!(self.texture,c"usage";usize) & RENDER_TARGET != 0;
            let full = rt
                && c.r.x == 0
                && c.r.y == 0
                && c.r.width as usize == self.width
                && c.r.height as usize == self.height
                && c.mask & mask == mask;
            if full {
                self.full(api, depth, stencil);
                if depth || stencil {
                    return;
                }
            } else if depth || stencil || !self.zero_region(api) {
                if depth || stencil || !rt {
                    (api.clear_error)(c, 44, self.width, self.height, rt.into());
                    return;
                }
                if self.level == 0 {
                    (api.before)(c.tex, self.whole)
                }
                (api.prepare)(self.whole, 0);
                self.triangle(api);
            }
            let slice = if self.ty == D3 {
                c.r.z as u32
            } else {
                self.first()
            };
            (api.store)(
                c.tex,
                self.whole,
                self.level,
                slice,
                self.count as u32,
                &c.r,
            );
            if !pair.is_null() {
                (api.after)(c.tex, pair, self.level, self.first(), &c.r)
            }
            if self.level == 0 {
                (api.write)(c.tex, self.whole, full.into(), (full && c.zero()).into())
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_texture(c: &Clear) {
    unsafe {
        let api = &feo_m7_clear_api;
        let mut pair = MaybeUninit::<Texture>::uninit();
        let mut paired = 0;
        let mut mt = Owned(objc_retain((api.clear_begin)(
            c,
            pair.as_mut_ptr(),
            &mut paired,
        )));
        if mt.0.is_null() {
            return;
        }
        let view = c.view();
        let level = view.level();
        let width = send!(mt.0,c"width";usize).wrapping_shr(level).max(1);
        let height = send!(mt.0,c"height";usize).wrapping_shr(level).max(1);
        let mut pf = send!(mt.0,c"pixelFormat";usize);
        if send!(mt.0,c"usage";usize) & RENDER_TARGET == 0
            && !block(pf)
            && send!(mt.0,c"sampleCount";usize) == 1
        {
            mt = Owned(objc_retain((api.upgrade)(c.tex, mt.0, RENDER_TARGET, pf)));
            pf = send!(mt.0,c"pixelFormat";usize);
        }
        if view.flags & 4 != 0 {
            let mut vpf = 0;
            let mut swz = [0; 4];
            if nvn_fmt_to_mtl(view.format.into(), &mut vpf, swz.as_mut_ptr()) == 0 || vpf == 0 {
                (api.clear_error)(c, 42, 0, 0, 0);
                return;
            }
            if tex_need_pfv(pf, vpf as usize) != 0 && send!(mt.0,c"usage";usize) & FORMAT_VIEW == 0
            {
                mt = Owned(objc_retain((api.upgrade)(
                    c.tex,
                    mt.0,
                    FORMAT_VIEW,
                    vpf as usize,
                )));
                pf = send!(mt.0,c"pixelFormat";usize);
            }
            if tex_need_pfv(pf, vpf as usize) != 0 {
                let v = Owned(send!(mt.0,c"newTextureViewWithPixelFormat:",usize=>vpf as usize;Id));
                if v.0.is_null() {
                    (api.clear_error)(c, 43, pf, vpf as usize, 0);
                    return;
                }
                (api.defer)(v.0);
                mt = v;
            }
        }
        let parent = send!(mt.0,c"parentTexture";Id);
        let whole = Owned(objc_retain(if parent.is_null() { mt.0 } else { parent }));
        let target = Target {
            cmd: c,
            texture: mt.0,
            whole: whole.0,
            level,
            layer: view.layer(),
            count: if c.r.depth == 0 { 1 } else { c.r.depth },
            width,
            height,
            format: send!(mt.0,c"pixelFormat";usize),
            ty: send!(mt.0,c"textureType";usize),
        };
        target.execute(
            api,
            if paired != 0 {
                pair.as_ptr()
            } else {
                ptr::null()
            },
        );
    }
}

// Stop before the first unrelated record. Batches may not span calls,
// jumps or handles, even when those resolve to compatible commands.
unsafe fn record<T: Copy>(p: *const u8, opcode: u32) -> Option<(T, *const u8)> {
    unsafe {
        let [op, size] = p.cast::<[u32; 2]>().read_unaligned();
        if op != opcode || (size as usize) < 8 + size_of::<T>() {
            return None;
        }
        Some((p.add(8).cast::<T>().read_unaligned(), p.add(size as usize)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Chain {
    texture: Tex,
    serial: u64,
    level: u32,
    slice: u32,
}

impl Chain {
    unsafe fn from_copy(c: CopyTexture) -> Option<Self> {
        let (s, d) = unsafe { (c.src.as_ref()?, c.dst.as_ref()?) };
        if s.serial == 0
            || s.serial != d.serial
            || s.magic != MAGIC_TEXTURE
            || d.magic != MAGIC_TEXTURE
            || !matches!(c.flags, 1 | 3)
            || !matches!(s.desc.target, 1 | 4 | 8 | 9)
            || s.desc.samples > 1
            || !color_format(s.desc.format)
        {
            return None;
        }
        let sv = if c.has_sv != 0 {
            unsafe { c.sv.assume_init() }
        } else {
            View::default()
        };
        let dv = if c.has_dv != 0 {
            unsafe { c.dv.assume_init() }
        } else {
            View::default()
        };
        let level = sv.level();
        let slice = sv.layer().wrapping_add(c.sr.z as u32);
        if sv.changes_format(s.desc.format)
            || dv.changes_format(d.desc.format)
            || dv.level() != level + 1
            || dv.layer().wrapping_add(c.dr.z as u32) != slice
        {
            return None;
        }
        let extent = |desc: &TexDesc, level: u32, r: &Region| {
            let w = desc.width.wrapping_shr(level).max(1);
            let h = desc.height.wrapping_shr(level).max(1);
            matches!(r.depth, 0 | 1)
                && r.x == 0
                && r.y == 0
                && r.width as u32 == w
                && r.height as u32 == h
        };
        if !extent(&s.desc, level, &c.sr)
            || !extent(&d.desc, level + 1, &c.dr)
            || (c.sr.width, c.sr.height) == (c.dr.width, c.dr.height)
        {
            return None;
        }
        Some(Self {
            texture: c.src,
            serial: s.serial,
            level,
            slice,
        })
    }

    unsafe fn scan(p: *const u8, eligible: impl Fn(Tex) -> bool) -> Option<(Self, u32, *const u8)> {
        let mut chain: Option<Self> = None;
        let mut next = p;
        let mut count = 0;
        while count < 16 {
            let Some((copy, end)) = (unsafe { record::<CopyTexture>(next, 36) }) else {
                break;
            };
            let Some(step) = (unsafe { Self::from_copy(copy) }) else {
                break;
            };
            if let Some(first) = chain {
                if first.serial != step.serial
                    || first.slice != step.slice
                    || first.level + count != step.level
                {
                    break;
                }
            } else {
                if !eligible(step.texture) {
                    break;
                }
                chain = Some(step);
            }
            count += 1;
            next = end;
        }
        if count < 2 {
            return None;
        }
        Some((chain?, count, next))
    }

    unsafe fn generate(self, api: &ClearApi, count: u32) -> bool {
        unsafe {
            let t = &*self.texture;
            let mt = Owned(objc_retain((api.mip_begin)(t)));
            let m = mt.0;
            if m.is_null()
                || send!(m,c"isSparse";bool)
                || send!(m,c"sampleCount";usize) != 1
                || send!(m,c"width";usize) != t.desc.width as usize
                || send!(m,c"height";usize) != t.desc.height as usize
            {
                return false;
            }
            let pf = send!(m,c"pixelFormat";usize);
            if !filterable(pf, || (api.float_filter)() != 0) || (api.valid)(m) == 0 {
                return false;
            }
            let levels = send!(m,c"mipmapLevelCount";usize);
            if (self.level + count) as usize >= levels || send!(m,c"swizzle";[u8;4]) != [2, 3, 4, 5]
            {
                return false;
            }
            let ty = send!(m,c"textureType";usize);
            let layers = send!(m,c"arrayLength";usize);
            if self.slice as usize >= layers * if matches!(ty, 5 | 6) { 6 } else { 1 } {
                return false;
            }
            let temporary;
            let view = if self.level != 0 || count as usize + 1 != levels || ty != D2 || layers != 1
            {
                let l = Range {
                    first: self.level as usize,
                    count: count as usize + 1,
                };
                let s = Range {
                    first: self.slice as usize,
                    count: 1,
                };
                temporary = Owned(
                    send!(m,c"newTextureViewWithPixelFormat:textureType:levels:slices:", usize=>pf,usize=>D2,Range=>l,Range=>s;Id),
                );
                if temporary.0.is_null() {
                    return false;
                }
                (api.defer)(temporary.0);
                temporary.0
            } else {
                m
            };
            if self.level == 0 {
                (api.before)(t, m)
            }
            (api.generate)(t, m, view, self.level, self.slice, count);
            true
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_mip_batch(p: *const u8) -> *const u8 {
    unsafe {
        let api = &feo_m7_clear_api;
        if let Some((chain, n, end)) = Chain::scan(p, |t| (api.mip_ok)(t) != 0)
            && chain.generate(api, n)
        {
            return end;
        }
    }
    p
}

struct BatchItem {
    clear: Clear,
    texture: Owned,
    heap: Id,
    mem: *const u8,
}

impl Clear {
    unsafe fn batch_candidate(&self) -> bool {
        let Some(t) = (unsafe { self.tex.as_ref() }) else {
            return false;
        };
        let view = self.view();
        t.magic == MAGIC_TEXTURE
            && (t.pool.is_null() || unsafe { *t.pool } == MAGIC_POOL)
            && t.desc.target == 1
            && t.desc.samples <= 1
            && color_format(t.desc.format)
            && view.flags & 4 == 0
            && view.level() == 0
            && view.layer() == 0
            && self.r.x == 0
            && self.r.y == 0
            && self.r.z == 0
            && self.r.depth == 1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_batch(p: *const u8) -> *const u8 {
    unsafe {
        let api = &feo_m7_clear_api;
        let mut items: [Option<BatchItem>; 8] = Default::default();
        let mut pixel_bytes = 0;
        let mut next = p;
        let mut count = 0;
        while count < items.len() {
            let Some((clear, end)) = record::<Clear>(next, 38) else {
                break;
            };
            if !clear.batch_candidate() {
                break;
            }
            let texture = Owned(objc_retain((api.get)(clear.tex)));
            let m = texture.0;
            if m.is_null()
                || send!(m,c"storageMode";usize) != PRIVATE
                || !send!(m,c"parentTexture";Id).is_null()
                || !send!(m,c"buffer";Id).is_null()
                || send!(m,c"isSparse";bool)
            {
                break;
            }
            let pf = send!(m,c"pixelFormat";usize);
            if depth(pf)
                || block(pf)
                || send!(m,c"usage";usize) & RENDER_TARGET == 0
                || send!(m,c"textureType";usize) != D2
                || send!(m,c"sampleCount";usize) != 1
                || send!(m,c"width";usize) != clear.r.width as usize
                || send!(m,c"height";usize) != clear.r.height as usize
            {
                break;
            }
            if let Some(first) = &items[0]
                && (first.clear.r.width != clear.r.width || first.clear.r.height != clear.r.height)
            {
                break;
            }
            let mask = feo_m7_clear_chmask(pf);
            let bpp = mtl_pf_bytes(pf);
            if clear.mask & mask != mask || bpp == 0 || pixel_bytes + bpp > 32 {
                break;
            }
            let heap = send!(m,c"heap";Id);
            let mem = (*clear.tex).mem;
            if items[..count].iter().flatten().any(|prev| {
                prev.texture.0 == m
                    || (!heap.is_null() && prev.heap == heap)
                    || (!mem.is_null() && prev.mem == mem)
            }) {
                break;
            }
            items[count] = Some(BatchItem {
                clear,
                texture,
                heap,
                mem,
            });
            count += 1;
            pixel_bytes += bpp;
            next = end;
        }
        if count < 2 {
            return p;
        }
        (api.flush)();
        (api.close)();
        let pass = render_pass();
        let batch = &items[..count];
        for (index, item) in batch.iter().flatten().enumerate() {
            let color = color_attachment(pass.0, index);
            attachment(color, item.texture.0, 0, 0, false, CLEAR);
            send!(color,c"setClearColor:",Color=>item.clear.color();());
        }
        (api.finish)((api.begin)(pass.0));
        for item in batch.iter().flatten() {
            (api.wrote)(item.clear.tex, item.texture.0, item.clear.zero().into());
        }
        (api.batch_log)(count as i32);
        next
    }
}

impl Default for View {
    fn default() -> Self {
        Self {
            flags: 0,
            target: 0,
            level: 0,
            count: 0,
            format: 0,
            layer: 0,
            extra: MaybeUninit::uninit(),
        }
    }
}

// NVN2 identifies a network by its serial. The same object address can be
// reused immediately after finalization, while its Metal work is in flight.
const COLOR: usize = 0;
const DEPTH: usize = 1;
const MOTION: usize = 2;
const OUTPUT: usize = 3;
const BIAS: usize = 4;
const EXPOSURE: usize = 5;
const INPUTS: [usize; 4] = [COLOR, DEPTH, MOTION, BIAS];
const KEEP: usize = 12;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Dlss {
    tex: [Tex; 6],
    net: u64,
    iw: i32,
    ih: i32,
    ow: i32,
    oh: i32,
    base: [[i32; 2]; 6],
    mv: [f32; 2],
    jitter: [f32; 2],
    exposure: f32,
    flags: u32,
    reset: u32,
}

// The driver and teardown code own these strong ARC slots. Always use
// objc_storeStrong to write them. A Metal 4 command buffer does not retain
// its resources, so eviction schedules the old references behind the fence.
#[repr(C)]
#[derive(Default)]
struct Scaler {
    net: u64,
    used: u64,
    sc: Id,
    inputs: [Id; 6],
    motion: Id,
    output: Id,
    key: [usize; 11],
    lo: f32,
    hi: f32,
    fresh: i32,
    mask: i32,
    current: i32,
    staged: i32,
    out_mv: i32,
}
#[repr(C)]
struct Retire {
    lock: Id,
    data: *mut *mut u64,
    count: *mut usize,
    capacity: *mut usize,
    pending: *const AtomicUsize,
}
#[repr(C)]
struct ScaleApi {
    cache: *mut [Scaler; KEEP],
    clock: *mut u64,
    compiler: *mut Id,
    no_out_mv: *const i32,
    no_subout: *const i32,
    retirement: Retire,
    device: unsafe extern "C" fn() -> Id,
    available: unsafe extern "C" fn() -> i32,
    release: unsafe extern "C" fn(Id),
    resident: unsafe extern "C" fn(Id),
    commit: unsafe extern "C" fn(),
    copy: unsafe extern "C" fn(Id, Id, Rect),
    draw: unsafe extern "C" fn(Id, Id, u32, u32, u32, u32, &Region, &Region, i32, i32) -> i32,
    replay: unsafe extern "C" fn(Tex) -> Id,
    bilinear: unsafe extern "C" fn() -> i32,
    alpha: unsafe extern "C" fn(usize) -> Id,
    land: unsafe extern "C" fn(),
    invalidate: unsafe extern "C" fn(Id),
    encode: unsafe extern "C" fn(&Evaluation),
    arena: unsafe extern "C" fn(usize, *mut Id) -> usize,
    visibility: unsafe extern "C" fn() -> usize,
    finish: unsafe extern "C" fn(Id),
    alpha_table: *const Id,
    alpha_sampler: *const Id,
}
unsafe extern "C" {
    static feo_m7_clear_scale_api: ScaleApi;
    fn pthread_mutex_lock(lock: Id) -> i32;
    fn pthread_mutex_unlock(lock: Id) -> i32;
    fn realloc(p: Id, bytes: usize) -> Id;
}
const _: () = {
    assert!(
        size_of::<Dlss>() == 152 && offset_of!(Dlss, base) == 72 && offset_of!(Dlss, flags) == 140
    );
    assert!(
        size_of::<Scaler>() == 208
            && offset_of!(Scaler, key) == 88
            && offset_of!(Scaler, out_mv) == 200
    );
    assert!(size_of::<ScaleApi>() == 28 * 8);
};

impl Retire {
    unsafe fn enqueue(&self, serial: u64) {
        if serial == 0 {
            return;
        }
        unsafe {
            pthread_mutex_lock(self.lock);
            let n = *self.count;
            if n == *self.capacity {
                let next = n.saturating_mul(2).max(16);
                let p = realloc((*self.data).cast(), next.saturating_mul(8)).cast::<u64>();
                if p.is_null() {
                    pthread_mutex_unlock(self.lock);
                    return;
                }
                *self.data = p;
                *self.capacity = next;
            }
            (*self.data).add(n).write(serial);
            *self.count = n + 1;
            (*self.pending).store(n + 1, Ordering::Release);
            pthread_mutex_unlock(self.lock);
        }
    }
    unsafe fn take(&self, batch: &mut [u64; 16]) -> usize {
        unsafe {
            pthread_mutex_lock(self.lock);
            let n = (*self.count).min(batch.len());
            if n != 0 {
                let p = *self.data;
                ptr::copy_nonoverlapping(p, batch.as_mut_ptr(), n);
                *self.count -= n;
                ptr::copy(p.add(n), p, *self.count);
            }
            (*self.pending).store(*self.count, Ordering::Release);
            pthread_mutex_unlock(self.lock);
            n
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_dlss_forget(serial: u64) {
    unsafe { feo_m7_clear_scale_api.retirement.enqueue(serial) }
}

impl Scaler {
    unsafe fn release(&mut self, api: &ScaleApi) {
        let clear = |slot: &mut Id| unsafe {
            if !slot.is_null() {
                (api.release)(*slot);
                objc_storeStrong(slot, null_mut());
            }
        };
        clear(&mut self.sc);
        for slot in &mut self.inputs {
            clear(slot)
        }
        clear(&mut self.motion);
        clear(&mut self.output);
        self.staged = 0;
        self.out_mv = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dlss_retire_drain() {
    unsafe {
        let api = &feo_m7_clear_scale_api;
        let queue = &api.retirement;
        if (*queue.pending).load(Ordering::Acquire) == 0 {
            return;
        }
        let mut batch = [0; 16];
        loop {
            let n = queue.take(&mut batch);
            if n == 0 {
                return;
            }
            for serial in &batch[..n] {
                for entry in &mut *api.cache {
                    if entry.net == *serial {
                        entry.release(api);
                        *entry = Scaler::default();
                    }
                }
            }
        }
    }
}

macro_rules! log_once {
    ($fmt:literal $(, $value:expr)* $(,)?) => {{
        static ONCE:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
        if !ONCE.swap(true,Ordering::Relaxed){dm_log($fmt.as_ptr() $(,$value)*);}
    }};
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
struct Extent {
    w: usize,
    h: usize,
}
impl Extent {
    unsafe fn texture(t: Id) -> Self {
        unsafe {
            Self {
                w: send!(t,c"width";usize),
                h: send!(t,c"height";usize),
            }
        }
    }
    fn fits(self, [x, y]: [i32; 2], size: Self) -> bool {
        x >= 0
            && y >= 0
            && (x as usize).wrapping_add(size.w) <= self.w
            && (y as usize).wrapping_add(size.h) <= self.h
    }
    fn region(self, [x, y]: [i32; 2]) -> Region {
        Region {
            x,
            y,
            z: 0,
            width: self.w as i32,
            height: self.h as i32,
            depth: 1,
        }
    }
    fn ratio(self, input: Self) -> (f32, f32) {
        let x = self.w as f32 / input.w as f32;
        let y = self.h as f32 / input.h as f32;
        (x.min(y), x.max(y))
    }
}

impl Dlss {
    fn output(&self, texture: Extent) -> (Extent, bool) {
        if self.ow <= 0 || self.oh <= 0 {
            return (texture, false);
        }
        let requested = Extent {
            w: self.ow as usize,
            h: self.oh as usize,
        };
        if texture.fits(self.base[OUTPUT], requested) {
            (requested, false)
        } else {
            (texture, true)
        }
    }
    unsafe fn output_size(&self, t: Id) -> Extent {
        unsafe {
            let size = Extent::texture(t);
            let (out, invalid) = self.output(size);
            if invalid {
                log_once!(c"[dm] [nvn-mtl] [RED] DLSS: output %dx%d at %d,%d exceeds %lux%lu output texture; using texture size",
                    self.ow,self.oh,self.base[OUTPUT][0],self.base[OUTPUT][1],size.w,size.h);
            }
            out
        }
    }
    fn output_motion(&self, motion: Extent, input: Extent, output: Extent) -> bool {
        self.flags & 2 == 0
            && (output.w > input.w || output.h > input.h)
            && motion.fits(self.base[MOTION], output)
    }
    unsafe fn can_stage(
        &self,
        textures: [Id; 5],
        input: Extent,
        output: Extent,
        out_mv: bool,
    ) -> bool {
        input.w <= output.w
            && input.h <= output.h
            && INPUTS.into_iter().all(|k| {
                let t = textures[k];
                t.is_null()
                    || (k == MOTION && out_mv)
                    || unsafe { can_blit(t) && Extent::texture(t).fits(self.base[k], input) }
            })
    }
}

unsafe fn can_blit(t: Id) -> bool {
    unsafe {
        send!(t,c"textureType";usize) == D2
            && send!(t,c"sampleCount";usize) == 1
            && !block(send!(t,c"pixelFormat";usize))
    }
}

#[derive(Default, Clone, Copy)]
struct Request {
    net: u64,
    key: [usize; 11],
    input: Extent,
    low: f32,
    high: f32,
    min_scale: f32,
    max_scale: f32,
    native_subout: bool,
}
impl Request {
    fn output(&self) -> Extent {
        Extent {
            w: self.key[7],
            h: self.key[8],
        }
    }
    fn backing(&self) -> Extent {
        Extent {
            w: self.key[5],
            h: self.key[6],
        }
    }
    fn unsupported(&self) -> bool {
        (self.min_scale > 0. && self.low < self.min_scale)
            || (self.max_scale > 0. && self.high > self.max_scale)
    }
    fn needs_staging(&self, prev: Option<&Scaler>) -> bool {
        let key = &self.key;
        (!self.native_subout && (key[5] > key[7] || key[6] > key[8]))
            || prev.is_some_and(|p| {
                p.key[..5] == key[..5]
                    && p.key[7..] == key[7..]
                    && (p.staged != 0 || p.key[5..7] != key[5..7])
            })
    }

    // Resolve the final descriptor before the lookup. A backing change
    // can reuse both the history and pipeline in an output-sized scaler.
    fn select(&self, cache: &[Scaler; KEEP]) -> (usize, bool) {
        let mut spare = 0;
        for (i, e) in cache.iter().enumerate() {
            if e.net != 0 && e.net == self.net && e.key == self.key {
                return (i, true);
            }
            if cache[spare].net != 0 && (e.net == 0 || e.used < cache[spare].used) {
                spare = i
            }
        }
        (spare, false)
    }
    fn limits(&self) -> (f32, f32) {
        let (base, _) = self.output().ratio(self.backing());
        (
            self.low.min(base.max(self.min_scale)),
            if self.max_scale > 0. {
                self.max_scale
            } else {
                self.high
            },
        )
    }
}

unsafe fn scale_limit(device: Id, class: Id, min: bool) -> f32 {
    use core::sync::atomic::AtomicU32;
    static LO: AtomicU32 = AtomicU32::new(0);
    static HI: AtomicU32 = AtomicU32::new(0);
    let slot = if min { &LO } else { &HI };
    let mut v = f32::from_bits(slot.load(Ordering::Relaxed));
    if v <= 0. {
        v = unsafe {
            if min {
                send!(class,c"supportedInputContentMinScaleForDevice:",Id=>device;f32)
            } else {
                send!(class,c"supportedInputContentMaxScaleForDevice:",Id=>device;f32)
            }
        };
        slot.store(v.to_bits(), Ordering::Relaxed);
    }
    v
}

impl Scaler {
    unsafe fn compile(
        &mut self,
        api: &ScaleApi,
        r: &Request,
        bias: bool,
        class: Id,
        device: Id,
        output: Extent,
    ) {
        unsafe {
            if (*api.compiler).is_null() {
                let d = Owned(send!(objc_getClass(c"MTL4CompilerDescriptor".as_ptr()),c"new";Id));
                let mut error = null_mut();
                let compiler = Owned(
                    send!(device,c"newCompilerWithDescriptor:error:",Id=>d.0,*mut Id=>&mut error;Id),
                );
                objc_storeStrong(api.compiler, compiler.0);
            }
            let k = &r.key;
            let desc = Owned(send!(class,c"new";Id));
            let d = desc.0;
            send!(d,c"setColorTextureFormat:",usize=>k[COLOR];());
            send!(d,c"setDepthTextureFormat:",usize=>k[DEPTH];());
            send!(d,c"setMotionTextureFormat:",usize=>k[MOTION];());
            send!(d,c"setOutputTextureFormat:",usize=>k[OUTPUT];());
            send!(d,c"setInputWidth:",usize=>k[5];());
            send!(d,c"setInputHeight:",usize=>k[6];());
            send!(d,c"setOutputWidth:",usize=>k[7];());
            send!(d,c"setOutputHeight:",usize=>k[8];());
            send!(d,c"setAutoExposureEnabled:",bool=>k[9]&64!=0;());
            if self.out_mv != 0 {
                send!(d,c"setOutputResolutionMotionVectorsEnabled:",bool=>true;());
            }
            // No asynchronous replacement of the interim scaler. Switching
            // graphs mid-stream can abort ANE inference on Apple silicon.
            send!(d,c"setRequiresSynchronousInitialization:",bool=>true;());
            send!(d,c"setInputContentPropertiesEnabled:",bool=>true;());
            send!(d,c"setInputContentMinScale:",f32=>self.lo;());
            send!(d,c"setInputContentMaxScale:",f32=>self.hi;());
            let compiler = *api.compiler;
            let fx = !compiler.is_null() && send!(class,c"supportsMetal4FX:",Id=>device;bool);
            self.mask = bias.into();
            if bias {
                send!(d,c"setReactiveMaskTextureEnabled:",bool=>true;());
                send!(d,c"setReactiveMaskTextureFormat:",usize=>k[BIAS];());
            }
            if fx {
                let build = || {
                    Owned(
                        send!(d,c"newTemporalScalerWithDevice:compiler:",Id=>device,Id=>compiler;Id),
                    )
                };
                let mut sc = build();
                if sc.0.is_null() && bias {
                    dm_log(c"[dm] [nvn-mtl] [RED] DLSS: MetalFX makes no temporal scaler with a reactive mask of format %lu; the game's bias mask is dropped".as_ptr(),k[BIAS]);
                    send!(d,c"setReactiveMaskTextureEnabled:",bool=>false;());
                    self.mask = 0;
                    sc = build();
                }
                if sc.0.is_null() && self.out_mv != 0 {
                    dm_log(c"[dm] [nvn-mtl] DLSS: MetalFX made no temporal scaler with output-size motion vectors; drawing them down to the input's size".as_ptr());
                    send!(d,c"setOutputResolutionMotionVectorsEnabled:",bool=>false;());
                    self.out_mv = 0;
                    sc = build();
                }
                objc_storeStrong(&mut self.sc, sc.0);
            }
            let sub = if output == r.output() {
                String::from("\0")
            } else {
                format!(" (in {}x{})\0", output.w, output.h)
            };
            if self.sc.is_null() {
                dm_log(c"[dm] [nvn-mtl] [RED] DLSS: MetalFX makes no temporal scaler for colour format %lu, depth %lu, motion %lu, output %lu, %lux%lu (scale %.2f-%.2f) → %lux%lu%s; scaling bilinearly".as_ptr(),
                    k[0],k[1],k[2],k[3],k[5],k[6],f64::from(self.lo),f64::from(self.hi),k[7],k[8],sub.as_ptr());
            } else {
                let suffix = if self.out_mv != 0 {
                    c" (output-size)"
                } else {
                    c""
                };
                dm_log(c"[dm] [nvn-mtl] DLSS: MetalFX temporal scaler %lux%lu (scale %.2f-%.2f, first content %lux%lu) → %lux%lu%s, colour format %lu, depth %lu, motion %lu%s, output %lu, reactive mask %lu".as_ptr(),
                    k[5],k[6],f64::from(self.lo),f64::from(self.hi),r.input.w,r.input.h,k[7],k[8],sub.as_ptr(),k[0],k[1],k[2],suffix.as_ptr(),k[3],if self.mask!=0{k[4]}else{0usize});
            }
        }
    }
}

unsafe fn scaler_for(c: &Dlss, textures: [Id; 5], input: Extent) -> *mut Scaler {
    unsafe {
        dlss_retire_drain();
        let api = &feo_m7_clear_scale_api;
        let cache = &mut *api.cache;
        let out = c.output_size(textures[OUTPUT]);
        let out_mv = c.output_motion(Extent::texture(textures[MOTION]), input, out);
        let available = (api.available)() != 0;
        let native_motion = out_mv && *api.no_out_mv == 0 && available;
        let native_subout = *api.no_subout == 0 && available;
        let mut key = [0usize; 11];
        let mut w = usize::MAX;
        let mut h = usize::MAX;
        for (i, t) in textures.into_iter().enumerate() {
            if t.is_null() {
                continue;
            }
            key[i] = send!(t,c"pixelFormat";usize);
            if i != OUTPUT && !(i == MOTION && out_mv) {
                let size = Extent::texture(t);
                w = w.min(size.w);
                h = h.min(size.h);
            }
        }
        key[5..].copy_from_slice(&[w, h, out.w, out.h, c.flags as usize, native_motion as usize]);
        let mut prev = cache
            .iter()
            .position(|e| e.net == c.net && e.net != 0 && e.current != 0);
        let (low, high) = out.ratio(input);
        let device = (api.device)();
        let class = objc_getClass(c"MTLFXTemporalScalerDescriptor".as_ptr());
        let min_scale = scale_limit(device, class, true);
        let max_scale = scale_limit(device, class, false);
        let mut req = Request {
            net: c.net,
            key,
            input,
            low,
            high,
            min_scale,
            max_scale,
            native_subout,
        };
        if req.unsupported() {
            if let Some(i) = prev {
                cache[i].fresh = 1
            }
            log_once!(c"[dm] [nvn-mtl] [RED] DLSS: input %lux%lu → %lux%lu needs %.2f-%.2fx, outside MetalFX's %.2f-%.2fx range; scaling that frame bilinearly",
                input.w,input.h,out.w,out.h,f64::from(low),f64::from(high),f64::from(min_scale),f64::from(max_scale));
            return null_mut();
        }
        let staged =
            req.needs_staging(prev.map(|i| &cache[i])) && c.can_stage(textures, input, out, out_mv);
        if staged {
            req.key[5] = out.w;
            req.key[6] = out.h
        }
        let (index, hit) = req.select(cache);
        if !hit {
            if Some(index) == prev {
                prev = None
            }
            let e = &mut cache[index];
            e.net = c.net;
            e.release(api);
            e.key.fill(0);
            e.current = 0;
        }
        if Some(index) != prev {
            if let Some(i) = prev {
                cache[i].current = 0
            }
            cache[index].current = 1;
            cache[index].fresh = 1;
        }
        let e = &mut cache[index];
        *api.clock = (*api.clock).wrapping_add(1);
        e.used = *api.clock;
        if e.key == req.key && (e.sc.is_null() || (low >= e.lo && high <= e.hi)) {
            e.staged = staged.into();
        } else {
            e.key = req.key;
            e.release(api);
            e.fresh = 1;
            e.staged = staged.into();
            e.out_mv = native_motion.into();
            (e.lo, e.hi) = req.limits();
            e.compile(
                api,
                &req,
                !textures[BIAS].is_null(),
                class,
                device,
                Extent::texture(textures[OUTPUT]),
            );
        }
        if e.sc.is_null() { null_mut() } else { e }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_scaler(
    c: &Dlss,
    col: Id,
    dep: Id,
    mot: Id,
    out: Id,
    bias: Id,
    iw: usize,
    ih: usize,
) -> *mut Scaler {
    unsafe { scaler_for(c, [col, dep, mot, out, bias], Extent { w: iw, h: ih }) }
}

type Textures = [Owned; 6];

unsafe fn usage(o: Id) -> usize {
    unsafe { send!(o,c"usage";usize) }
}
unsafe fn format(o: Id) -> usize {
    unsafe { send!(o,c"pixelFormat";usize) }
}
unsafe fn mask_usage(sc: Id, recent: bool) -> usize {
    unsafe {
        if recent {
            send!(sc,c"reactiveMaskTextureUsage";usize)
        } else {
            send!(sc,c"reactiveTextureUsage";usize)
        }
    }
}
unsafe fn scaler_size(sc: Id, output: bool) -> Extent {
    unsafe {
        if output {
            Extent {
                w: send!(sc,c"outputWidth";usize),
                h: send!(sc,c"outputHeight";usize),
            }
        } else {
            Extent {
                w: send!(sc,c"inputWidth";usize),
                h: send!(sc,c"inputHeight";usize),
            }
        }
    }
}

impl ScaleApi {
    unsafe fn replace(
        &self,
        slot: &mut Id,
        pf: usize,
        size: Extent,
        flags: usize,
        label: Option<&core::ffi::CStr>,
    ) -> bool {
        unsafe {
            if !slot.is_null() {
                (self.release)(*slot)
            }
            let class = objc_getClass(c"MTLTextureDescriptor".as_ptr());
            let desc = Owned(objc_retain(
                send!(class,c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",usize=>pf,usize=>size.w,usize=>size.h,bool=>false;Id),
            ));
            send!(desc.0,c"setStorageMode:",usize=>PRIVATE;());
            send!(desc.0,c"setUsage:",usize=>flags;());
            let t = Owned(send!((self.device)(),c"newTextureWithDescriptor:",Id=>desc.0;Id));
            objc_storeStrong(slot, t.0);
            if t.0.is_null() {
                return false;
            }
            if let Some(name) = label {
                send!(t.0,c"setLabel:",Id=>crate::metal_library::string(name);());
            }
            (self.resident)(t.0);
            true
        }
    }
}

impl Scaler {
    unsafe fn stage_out(&mut self, api: &ScaleApi, c: &Dlss, t: Id, recent: bool) -> Option<bool> {
        unsafe {
            let size = scaler_size(self.sc, true);
            let whole = Extent::texture(t);
            let base = c.base[OUTPUT];
            if (recent && *api.no_subout == 0) || (base == [0; 2] && size == whole) {
                return Some(false);
            }
            if !whole.fits(base, size) || !can_blit(t) {
                log_once!(c"[dm] [nvn-mtl] [RED] DLSS: staged output %lux%lu at %d,%d does not fit %lux%lu output texture; scaling bilinearly",size.w,size.h,base[0],base[1],whole.w,whole.h);
                return None;
            }
            if self.output.is_null()
                || format(self.output) != format(t)
                || Extent::texture(self.output) != size
            {
                let flags = send!(self.sc,c"outputTextureUsage";usize);
                if !api.replace(
                    &mut self.output,
                    format(t),
                    size,
                    flags,
                    Some(c"DLSS staged output"),
                ) {
                    log_once!(c"[dm] [nvn-mtl] [RED] DLSS: could not allocate %lux%lu staged output texture; scaling bilinearly",size.w,size.h);
                    return None;
                }
                (api.commit)();
            }
            Some(true)
        }
    }
    // Older MetalFX versions require input-size motion. Use nearest samples
    // across edges and scale the vectors to the new pixel coordinates.
    unsafe fn reduce_motion(
        &mut self,
        api: &ScaleApi,
        c: &mut Dlss,
        t: &mut Owned,
        input: Extent,
    ) -> bool {
        unsafe {
            let out = scaler_size(self.sc, true);
            if !c.output_motion(Extent::texture(t.0), input, out) {
                return true;
            }
            if usage(t.0) & SHADER_READ == 0 {
                let upgraded = (feo_m7_clear_api.upgrade)(
                    c.tex[MOTION],
                    t.0,
                    usage(t.0) | SHADER_READ,
                    format(t.0),
                );
                if upgraded.is_null() || usage(upgraded) & SHADER_READ == 0 {
                    return false;
                }
                *t = Owned(objc_retain(upgraded));
            }
            if self.motion.is_null() || format(self.motion) != format(t.0) {
                let flags =
                    send!(self.sc,c"motionTextureUsage";usize) | SHADER_READ | RENDER_TARGET;
                let size = scaler_size(self.sc, false);
                if !api.replace(
                    &mut self.motion,
                    format(t.0),
                    size,
                    flags,
                    Some(c"DLSS motion vectors at the input's size"),
                ) {
                    return false;
                }
                let map = Extent::texture(t.0);
                log_once!(c"[dm] [nvn-mtl] DLSS: the game's motion vectors are at the output's size (%lux%lu, no MVLowRes flag): drawn down to the input's %lux%lu for MetalFX",map.w,map.h,input.w,input.h);
            }
            if (api.draw)(
                t.0,
                self.motion,
                0,
                0,
                0,
                0,
                &out.region(c.base[MOTION]),
                &input.region([0; 2]),
                0,
                0,
            ) == 0
            {
                return false;
            }
            *t = Owned(objc_retain(self.motion));
            c.base[MOTION] = [0; 2];
            c.mv[0] *= input.w as f32 / out.w as f32;
            c.mv[1] *= input.h as f32 / out.h as f32;
            true
        }
    }
    unsafe fn stage_inputs(
        &mut self,
        api: &ScaleApi,
        c: &mut Dlss,
        src: &mut Textures,
        input: Extent,
        recent: bool,
    ) -> bool {
        unsafe {
            let sc = self.sc;
            let size = scaler_size(sc, false);
            let flags = [
                send!(sc,c"colorTextureUsage";usize) | SHADER_READ,
                send!(sc,c"depthTextureUsage";usize),
                send!(sc,c"motionTextureUsage";usize),
                0,
                if self.mask != 0 {
                    mask_usage(sc, recent)
                } else {
                    0
                },
            ];
            // Allocate everything first. A failed allocation must leave every
            // source and origin unchanged for the bilinear fallback.
            let mut copy = [false; 5];
            for i in INPUTS {
                let t = src[i].0;
                if t.is_null()
                    || (i == BIAS && self.mask == 0)
                    || (i == MOTION && self.out_mv != 0)
                    || Extent::texture(t) == size
                {
                    continue;
                }
                copy[i] = true;
                if self.inputs[i].is_null()
                    && !api.replace(&mut self.inputs[i], format(t), size, flags[i], None)
                {
                    return false;
                }
            }
            for i in INPUTS {
                if !copy[i] {
                    continue;
                }
                let [x, y] = c.base[i];
                (api.copy)(
                    src[i].0,
                    self.inputs[i],
                    Rect {
                        x: x as usize,
                        y: y as usize,
                        w: input.w,
                        h: input.h,
                    },
                );
                src[i] = Owned(objc_retain(self.inputs[i]));
                c.base[i] = [0; 2];
            }
            true
        }
    }
    unsafe fn stage(
        &mut self,
        api: &ScaleApi,
        c: &mut Dlss,
        src: &mut Textures,
        input: Extent,
        recent: bool,
    ) -> Option<Id> {
        unsafe {
            let stage = self.stage_out(api, c, src[OUTPUT].0, recent)?;
            if self.out_mv == 0 && !self.reduce_motion(api, c, &mut src[MOTION], input) {
                log_once!(c"[dm] [nvn-mtl] [RED] DLSS: could not scale the output-size motion vectors down to the input; scaling bilinearly");
                return None;
            }
            if self.staged != 0 && !self.stage_inputs(api, c, src, input, recent) {
                log_once!(c"[dm] [nvn-mtl] [RED] DLSS: could not allocate fixed-size temporal scaler inputs; scaling bilinearly");
                return None;
            }
            Some(if stage { self.output } else { null_mut() })
        }
    }
}

unsafe fn upgrade(c: &Dlss, src: &mut Textures, i: usize, flags: usize) {
    unsafe {
        let t = src[i].0;
        if usage(t) & flags != flags {
            src[i] = Owned(objc_retain((feo_m7_clear_api.upgrade)(
                c.tex[i],
                t,
                flags,
                format(t),
            )));
        }
    }
}
unsafe fn fallback(c: &Dlss, src: &mut Textures, input: Extent) {
    unsafe {
        let mut out = src[OUTPUT].0;
        let size = c.output_size(out);
        let api = &feo_m7_clear_api;
        if c.base[OUTPUT] != [0; 2] || size != Extent::texture(out) {
            (api.before)(c.tex[OUTPUT], out)
        }
        let pf = format(out);
        if usage(out) & RENDER_TARGET == 0
            && !block(pf)
            && !depth(pf)
            && pso_color_int_kind(pf as u32) == 0
        {
            upgrade(c, src, OUTPUT, RENDER_TARGET);
            out = src[OUTPUT].0;
        }
        let source = input.region(c.base[COLOR]);
        let destination = size.region(c.base[OUTPUT]);
        if (feo_m7_clear_scale_api.draw)(
            src[COLOR].0,
            out,
            0,
            0,
            0,
            0,
            &source,
            &destination,
            1,
            1 << 28,
        ) == 0
        {
            log_once!(c"[dm] [nvn-mtl] [RED] DLSS: the bilinear stand-in could not draw format %lu into format %lu",format(src[COLOR].0),format(out));
        } else {
            (api.write)(c.tex[OUTPUT], out, 0, 0)
        }
    }
}

fn alpha_params(
    c: &Dlss,
    color: Extent,
    target: Extent,
    input: Extent,
    out: Extent,
) -> Option<[f32; 12]> {
    if !color.fits(c.base[COLOR], input) || !target.fits(c.base[OUTPUT], out) {
        return None;
    }
    let [sx, sy] = c.base[COLOR].map(|n| n as usize);
    let [dx, dy] = c.base[OUTPUT];
    Some([
        sx as f32,
        sy as f32,
        input.w as f32 / out.w as f32,
        input.h as f32 / out.h as f32,
        dx as f32,
        dy as f32,
        color.w as f32,
        color.h as f32,
        sx as f32 + 0.5,
        sy as f32 + 0.5,
        (sx + input.w) as f32 - 0.5,
        (sy + input.h) as f32 - 0.5,
    ])
}

// ARC copies the strong slots into a block when enqueueing. The block can
// execute after a later evaluation has already used the same cache entry.
#[repr(C)]
struct Evaluation {
    cmd: Dlss,
    tex: [Id; 6],
    scaler: Id,
    staged: Id,
    alpha: Id,
    params: Id,
    offset: usize,
    iw: usize,
    ih: usize,
    ow: usize,
    oh: usize,
    reset: i32,
    recent: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_evaluate(c: &Dlss) {
    unsafe {
        let api = &feo_m7_clear_scale_api;
        let hooks = &feo_m7_clear_api;
        (hooks.flush)();
        let mut src: Textures = std::array::from_fn(|i| {
            let t = c.tex[i];
            Owned(if i == EXPOSURE || t.is_null() {
                null_mut()
            } else {
                objc_retain((api.replay)(t))
            })
        });
        if src[COLOR].0.is_null() || src[OUTPUT].0.is_null() {
            let missing = if src[COLOR].0.is_null() {
                c"an input colour"
            } else {
                c"an output"
            };
            log_once!(
                c"[dm] [nvn-mtl] [RED] DLSS evaluated without %s",
                missing.as_ptr()
            );
            return;
        }
        for i in INPUTS {
            if !src[i].0.is_null() {
                (hooks.before)(c.tex[i], src[i].0)
            }
        }
        let col = Extent::texture(src[COLOR].0);
        let input = Extent {
            w: if c.iw > 0 { c.iw as usize } else { col.w },
            h: if c.ih > 0 { c.ih as usize } else { col.h },
        };
        if !src[BIAS].0.is_null() {
            let size = Extent::texture(src[BIAS].0);
            if !size.fits(c.base[BIAS], input) {
                log_once!(c"[dm] [nvn-mtl] [RED] DLSS: the bias mask's %lux%lu texture does not hold the %lux%lu input at %d,%d; the mask is not used",size.w,size.h,input.w,input.h,c.base[BIAS][0],c.base[BIAS][1]);
                src[BIAS] = Owned(null_mut());
            }
        }
        (hooks.end)();
        (hooks.close)();
        let diagnostic = (api.bilinear)() != 0;
        let mut scaler = if !src[DEPTH].0.is_null() && !src[MOTION].0.is_null() && !diagnostic {
            scaler_for(c, std::array::from_fn(|i| src[i].0), input).as_mut()
        } else {
            None
        };
        let pf = format(src[OUTPUT].0);
        let keep_alpha = feo_m7_clear_chmask(pf) & 8 != 0;
        let mut alpha = Owned(null_mut());
        if scaler.is_some() && keep_alpha {
            alpha = Owned(objc_retain((api.alpha)(pf)));
            if alpha.0.is_null() {
                scaler = None
            }
        }
        let recent = (api.available)() != 0;
        let mut a = *c;
        let Some((entry, staged)) = scaler.and_then(|s| {
            s.stage(api, &mut a, &mut src, input, recent)
                .map(|t| (s, t))
        }) else {
            fallback(c, &mut src, input);
            return;
        };
        let sc = entry.sc;
        let mut col_use = send!(sc,c"colorTextureUsage";usize);
        let mut out_use = if staged.is_null() {
            send!(sc,c"outputTextureUsage";usize)
        } else {
            0
        };
        if keep_alpha {
            col_use |= SHADER_READ;
            out_use |= RENDER_TARGET;
        }
        upgrade(c, &mut src, COLOR, col_use);
        upgrade(c, &mut src, DEPTH, send!(sc,c"depthTextureUsage";usize));
        upgrade(c, &mut src, MOTION, send!(sc,c"motionTextureUsage";usize));
        upgrade(c, &mut src, OUTPUT, out_use);
        if entry.mask == 0 {
            src[BIAS] = Owned(null_mut())
        }
        if !src[BIAS].0.is_null() {
            upgrade(c, &mut src, BIAS, mask_usage(sc, recent))
        }
        if !c.tex[EXPOSURE].is_null() {
            src[EXPOSURE] = Owned(objc_retain((api.replay)(c.tex[EXPOSURE])));
            if !src[EXPOSURE].0.is_null() {
                (hooks.before)(c.tex[EXPOSURE], src[EXPOSURE].0)
            }
        }
        (hooks.close)();
        (api.land)();
        if !recent
            && (a.base[..3].iter().any(|p| *p != [0; 2])
                || (staged.is_null() && a.base[OUTPUT] != [0; 2])
                || (!src[BIAS].0.is_null() && a.base[BIAS] != [0; 2]))
        {
            log_once!(c"[dm] [nvn-mtl] [RED] DLSS: rectangles away from the origin need macOS / iOS 27's MetalFX; taken from the origin");
        }
        let reset = c.reset != 0 || entry.fresh != 0;
        entry.fresh = 0;
        let out = src[OUTPUT].0;
        let size = scaler_size(sc, true);
        let whole = Extent::texture(out);
        let mut params = Owned(null_mut());
        let mut offset = 0;
        if keep_alpha {
            if let Some(values) =
                alpha_params(&a, Extent::texture(src[COLOR].0), whole, input, size)
            {
                offset = (api.arena)(48, &mut params.0);
                let data = send!(params.0,c"contents";*mut u8);
                data.add(offset).cast::<[f32; 12]>().write_unaligned(values);
            } else {
                log_once!(c"[dm] [nvn-mtl] [RED] DLSS: alpha-preserving rectangles are out of bounds; alpha is left as MetalFX wrote it");
                alpha = Owned(null_mut());
            }
        }
        let full = a.base[OUTPUT] == [0; 2] && size == whole;
        if !full {
            (hooks.before)(c.tex[OUTPUT], out)
        }
        (hooks.prepare)(out, full.into());
        (api.invalidate)(out);
        if !staged.is_null() && staged != out {
            (api.invalidate)(staged)
        }
        (hooks.close)();
        let evaluation = Evaluation {
            cmd: a,
            tex: src.each_ref().map(|t| t.0),
            scaler: sc,
            staged,
            alpha: alpha.0,
            params: params.0,
            offset,
            iw: input.w,
            ih: input.h,
            ow: size.w,
            oh: size.h,
            reset: reset.into(),
            recent: recent.into(),
        };
        (api.encode)(&evaluation);
        (hooks.write)(c.tex[OUTPUT], out, 0, 0);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Triple(usize, usize, usize);
#[repr(C)]
struct Viewport(f64, f64, f64, f64, f64, f64);
#[repr(C)]
struct ResourceId(u64);
const ALL: usize = isize::MAX as usize;
const BLIT: usize = 1 << 28;
const ORIGIN: Triple = Triple(0, 0, 0);

unsafe fn barrier(encoder: Id, stage: usize) {
    unsafe {
        let flags = (feo_m7_clear_scale_api.visibility)();
        send!(encoder,c"barrierAfterQueueStages:beforeStages:visibilityOptions:",usize=>ALL,usize=>stage,usize=>flags;());
    }
}
unsafe fn copy_region(
    encoder: Id,
    source: Id,
    start: Triple,
    size: Triple,
    destination: Id,
    at: Triple,
) {
    unsafe {
        send!(encoder,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
            Id=>source,usize=>0,usize=>0,Triple=>start,Triple=>size,Id=>destination,usize=>0,usize=>0,Triple=>at;());
    }
}
unsafe fn finish_blit(encoder: Id) {
    unsafe {
        let flags = (feo_m7_clear_scale_api.visibility)();
        send!(encoder,c"barrierAfterStages:beforeQueueStages:visibilityOptions:",usize=>BLIT,usize=>ALL,usize=>flags;());
        send!(encoder,c"endEncoding";());
    }
}

impl Evaluation {
    unsafe fn restore_alpha(&self, cb: Id) {
        unsafe {
            let rp = render_pass();
            let out = self.tex[OUTPUT];
            attachment(color_attachment(rp.0, 0), out, 0, 0, false, LOAD);
            let en = Owned(objc_retain(
                send!(cb,c"renderCommandEncoderWithDescriptor:",Id=>rp.0;Id),
            ));
            barrier(en.0, ALL);
            let api = &feo_m7_clear_scale_api;
            let table = *api.alpha_table;
            send!(en.0,c"setArgumentTable:atStages:",Id=>table,usize=>2;());
            let color = send!(self.tex[COLOR],c"gpuResourceID";ResourceId);
            let sampler = send!(*api.alpha_sampler,c"gpuResourceID";ResourceId);
            let address = send!(self.params,c"gpuAddress";u64).wrapping_add(self.offset as u64);
            send!(table,c"setTexture:atIndex:",ResourceId=>color,usize=>0;());
            send!(table,c"setSamplerState:atIndex:",ResourceId=>sampler,usize=>0;());
            send!(table,c"setAddress:atIndex:",u64=>address,usize=>0;());
            let [x, y] = self.cmd.base[OUTPUT];
            let viewport = Viewport(x as f64, y as f64, self.ow as f64, self.oh as f64, 0., 1.);
            let rect = Rect {
                x: x as usize,
                y: y as usize,
                w: self.ow,
                h: self.oh,
            };
            send!(en.0,c"setViewport:",Viewport=>viewport;());
            send!(en.0,c"setScissorRect:",Rect=>rect;());
            send!(en.0,c"setRenderPipelineState:",Id=>self.alpha;());
            send!(en.0,c"drawPrimitives:vertexStart:vertexCount:",usize=>3,usize=>0,usize=>3;());
            (api.finish)(en.0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_encode(e: &Evaluation, cb: Id) {
    unsafe {
        let a = &e.cmd;
        let sc = e.scaler;
        let output = if e.staged.is_null() {
            e.tex[OUTPUT]
        } else {
            e.staged
        };
        send!(sc,c"setColorTexture:",Id=>e.tex[COLOR];());
        send!(sc,c"setDepthTexture:",Id=>e.tex[DEPTH];());
        send!(sc,c"setMotionTexture:",Id=>e.tex[MOTION];());
        send!(sc,c"setOutputTexture:",Id=>output;());
        send!(sc,c"setExposureTexture:",Id=>e.tex[EXPOSURE];());
        send!(sc,c"setReactiveMaskTexture:",Id=>e.tex[BIAS];());
        send!(sc,c"setInputContentWidth:",usize=>e.iw;());
        send!(sc,c"setInputContentHeight:",usize=>e.ih;());
        let [dx, dy] = a.base[OUTPUT].map(|x| x as usize);
        if e.recent != 0 {
            send!(sc,c"setColorContentOffsetX:",usize=>a.base[COLOR][0] as usize;());
            send!(sc,c"setColorContentOffsetY:",usize=>a.base[COLOR][1] as usize;());
            send!(sc,c"setDepthContentOffsetX:",usize=>a.base[DEPTH][0] as usize;());
            send!(sc,c"setDepthContentOffsetY:",usize=>a.base[DEPTH][1] as usize;());
            send!(sc,c"setMotionContentOffsetX:",usize=>a.base[MOTION][0] as usize;());
            send!(sc,c"setMotionContentOffsetY:",usize=>a.base[MOTION][1] as usize;());
            if !e.tex[BIAS].is_null() {
                send!(sc,c"setReactiveMaskContentOffsetX:",usize=>a.base[BIAS][0] as usize;());
                send!(sc,c"setReactiveMaskContentOffsetY:",usize=>a.base[BIAS][1] as usize;());
            }
            send!(sc,c"setOutputOffsetX:",usize=>if e.staged.is_null(){dx}else{0};());
            send!(sc,c"setOutputOffsetY:",usize=>if e.staged.is_null(){dy}else{0};());
        }
        send!(sc,c"setMotionVectorScaleX:",f32=>a.mv[0];());
        send!(sc,c"setMotionVectorScaleY:",f32=>a.mv[1];());
        send!(sc,c"setJitterOffsetX:",f32=>a.jitter[0];());
        send!(sc,c"setJitterOffsetY:",f32=>a.jitter[1];());
        send!(sc,c"setPreExposure:",f32=>a.exposure;());
        send!(sc,c"setDepthReversed:",bool=>a.flags&8!=0;());
        send!(sc,c"setReset:",bool=>e.reset!=0;());
        send!(sc,c"encodeToCommandBuffer:",Id=>cb;());
        if !e.staged.is_null() {
            let ce = Owned(objc_retain(send!(cb,c"computeCommandEncoder";Id)));
            barrier(ce.0, BLIT);
            copy_region(
                ce.0,
                output,
                ORIGIN,
                Triple(e.ow, e.oh, 1),
                e.tex[OUTPUT],
                Triple(dx, dy, 0),
            );
            finish_blit(ce.0);
        }
        if !e.alpha.is_null() {
            e.restore_alpha(cb)
        }
    }
}

// Render-pass splitting uses the common flattened command cursor, including
// its call stack, next handles, and stop on an indirect multi-draw.
#[repr(C)]
#[derive(Default)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    handle: i32,
    bad: i32,
    pass_multi: i32,
}
#[repr(C)]
struct Command {
    address: *const u8,
    header: Header,
}
#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}
#[repr(C)]
struct Targets {
    n: i32,
    color: [Tex; 8],
    views: MaybeUninit<[u8; 136]>,
    depth: Tex,
    tail: MaybeUninit<[u8; 17]>,
}
#[repr(C)]
struct SplitApi {
    pass: *mut u64,
    skip: *mut u64,
    count: *mut i32,
    ready: unsafe extern "C" fn(i32) -> i32,
    max: unsafe extern "C" fn() -> i32,
    matches: unsafe extern "C" fn(*const Targets) -> i32,
    next: *const *const u8,
    returns: *const *const u8,
    depth: *const i32,
    rest: *const *const u64,
    remaining: *const i32,
}
unsafe extern "C" {
    static feo_m7_clear_split_api: SplitApi;
    fn feo_op_next(cursor: *mut Cursor, handles: *const u64, count: i32) -> Command;
}
const _: () = {
    assert!(size_of::<Cursor>() == 88 && size_of::<Command>() == 16);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<Evaluation>() == 280 && offset_of!(Evaluation, offset) == 232);
    assert!(size_of::<ClearApi>() == 28 * 8);
};
fn split_threshold(draws: i32, bytes: u64) -> i32 {
    const UNIT: u64 = 24 << 20;
    let multiplier = if bytes <= UNIT {
        1
    } else {
        bytes.wrapping_add(UNIT - 1) / UNIT
    };
    draws.wrapping_mul(multiplier.min(4) as i32)
}

impl SplitApi {
    unsafe fn enough_left(&self, min: i32) -> bool {
        unsafe {
            if (*self.next).is_null() || *self.depth > 8 {
                return true;
            }
            let mut cursor = Cursor {
                next: *self.next,
                depth: (*self.depth).max(0),
                ..Default::default()
            };
            if cursor.depth > 0 {
                ptr::copy_nonoverlapping(
                    self.returns,
                    cursor.returns.as_mut_ptr(),
                    cursor.depth as usize,
                )
            }
            let mut draws = 0;
            for _ in 0..2048 {
                let cmd = feo_op_next(&mut cursor, *self.rest, *self.remaining);
                if cmd.address.is_null() {
                    break;
                }
                match cmd.header.op {
                    25 | 26 | 55 => {
                        draws += 1;
                        if draws >= min {
                            return true;
                        }
                    }
                    8 => {
                        let rt = cmd.address.add(8).cast::<Targets>();
                        if (*rt).depth.is_null()
                            && (0..(*rt).n.min(8)).all(|i| (*rt).color[i as usize].is_null())
                        {
                            continue;
                        }
                        if (self.matches)(rt) == 0 {
                            return false;
                        }
                    }
                    // Dispatch, texture copies, clears, image draws, temporal
                    // scaling and acceleration structures all end the run.
                    27 | 36 | 31 | 34 | 38 | 9 | 10 | 51 | 54 | 63 | 60 | 61 => return false,
                    _ => {}
                }
            }
            draws >= min
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_split(
    step: i32,
    bytes: u64,
    draws: u64,
    pass: u64,
    small: i32,
    limit: i32,
) -> i32 {
    let threshold = split_threshold(step, bytes);
    if draws < threshold as u64 {
        return 0;
    }
    unsafe {
        let api = &feo_m7_clear_split_api;
        if (api.ready)(limit) == 0 || small != 0 || *api.skip == pass {
            return 0;
        }
        if *api.pass != pass {
            *api.pass = pass;
            *api.count = 0;
        }
        let cap = (api.max)();
        if cap > 0 && *api.count >= cap {
            return 0;
        }
        if !api.enough_left((threshold / 4).max(16)) {
            *api.skip = pass;
            return 0;
        }
        *api.count = (*api.count).wrapping_add(1);
    }
    threshold
}

// Clears that a load action cannot express draw a full-pass triangle through
// the current scissor. Adapted from MacNativeGames clear_quad / clear_ds_quad
// (github.com/ly05010419/MacNativeGames, MIT).
#[derive(Default)]
struct PipelineCache {
    library: Option<Owned>,
    states: std::collections::HashMap<Key, Owned>,
    depth: std::collections::HashMap<(i32, u32), Owned>,
    errors: u32,
}
// SAFETY: Metal libraries and immutable pipeline states are thread-safe. This
// cache owns a +1 reference to each state until process exit. No entry is
// ever removed when replay temporarily returns to another thread.
unsafe impl Send for PipelineCache {}

unsafe extern "C" {
    fn mtl_color_write_mask(format: usize, mask: u32) -> usize;
}

unsafe fn error_string(error: Id) -> *const c_char {
    unsafe {
        let description = send!(error,c"localizedDescription";Id);
        send!(description,c"UTF8String";*const c_char)
    }
}
unsafe fn new_object(name: &core::ffi::CStr) -> Owned {
    unsafe { Owned(crate::metal_library::send!(objc_getClass(name.as_ptr()),c"new";Id)) }
}
unsafe fn shader(lib: Id, name: &core::ffi::CStr) -> Owned {
    unsafe { Owned(send!(lib,c"newFunctionWithName:",Id=>crate::metal_library::string(name);Id)) }
}
impl PipelineCache {
    unsafe fn pipeline(&mut self, key: Key) -> Id {
        if let Some(state) = self.states.get(&key) {
            return state.0;
        }
        unsafe {
            let api = &feo_m7_clear_api;
            let mut error = null_mut();
            let library = self
                .library
                .get_or_insert_with(|| {
                    let lib = Owned(objc_retain((api.library)(c"clear".as_ptr(), &mut error)));
                    if lib.0.is_null() {
                        dm_log(
                            c"[dm] [nvn-mtl] [RED] clear-triangle shaders: no library: %s".as_ptr(),
                            error_string(error),
                        )
                    }
                    lib
                })
                .0;
            if library.is_null() {
                return null_mut();
            }
            let desc = new_object(c"MTLRenderPipelineDescriptor");
            let vertex = shader(library, c"clr_vs");
            send!(desc.0,c"setVertexFunction:",Id=>vertex.0;());
            let mut format = 0;
            if key.slot >= 0 {
                let ty = match key.kind {
                    1 => "uint",
                    2 => "int",
                    _ => "float",
                };
                let name = format!("clr_fs_{}_{ty}\0", key.slot);
                let fragment = shader(
                    library,
                    core::ffi::CStr::from_bytes_with_nul(name.as_bytes()).expect("shader name"),
                );
                send!(desc.0,c"setFragmentFunction:",Id=>fragment.0;());
                format = key.colors[key.slot as usize];
            }
            for (i, pf) in key.colors.into_iter().enumerate() {
                if pf == 0 {
                    continue;
                }
                let color = color_attachment(desc.0, i);
                send!(color,c"setPixelFormat:",usize=>pf as usize;());
                let mask = if key.slot == i as i32 {
                    mtl_color_write_mask(pf as usize, key.mask)
                } else {
                    0
                };
                send!(color,c"setWriteMask:",usize=>mask;());
            }
            send!(desc.0,c"setDepthAttachmentPixelFormat:",usize=>key.depth as usize;());
            send!(desc.0,c"setStencilAttachmentPixelFormat:",usize=>key.stencil as usize;());
            send!(desc.0,c"setRasterSampleCount:",usize=>key.samples.max(1) as usize;());
            error = null_mut();
            let state = (api.pipeline)(desc.0, &mut error);
            if state.is_null() {
                if self.errors < 4 {
                    self.errors += 1;
                    dm_log(c"[dm] [nvn-mtl] [RED] cannot create the clear-triangle pipeline (slot %d color format %u depth %u stencil %u samples %u): %s; this clear is skipped".as_ptr(),
                        key.slot,format,key.depth,key.stencil,key.samples,error_string(error));
                }
            } else {
                self.states.insert(key, Owned(objc_retain(state)));
            }
            state
        }
    }

    unsafe fn depth(&mut self, dw: i32, mask: u32) -> Id {
        if let Some(state) = self.depth.get(&(dw, mask)) {
            return state.0;
        }
        unsafe {
            let desc = new_object(c"MTLDepthStencilDescriptor");
            send!(desc.0,c"setDepthCompareFunction:",usize=>7;());
            send!(desc.0,c"setDepthWriteEnabled:",bool=>dw!=0;());
            if mask != 0 {
                let st = new_object(c"MTLStencilDescriptor");
                send!(st.0,c"setStencilCompareFunction:",usize=>7;());
                send!(st.0,c"setStencilFailureOperation:",usize=>0;());
                send!(st.0,c"setDepthFailureOperation:",usize=>0;());
                send!(st.0,c"setDepthStencilPassOperation:",usize=>2;());
                send!(st.0,c"setReadMask:",u32=>255;());
                send!(st.0,c"setWriteMask:",u32=>mask;());
                send!(desc.0,c"setFrontFaceStencil:",Id=>st.0;());
                send!(desc.0,c"setBackFaceStencil:",Id=>st.0;());
            }
            let device = (feo_m7_clear_scale_api.device)();
            let state = send!(device,c"newDepthStencilStateWithDescriptor:",Id=>desc.0;Id);
            if !state.is_null() {
                self.depth.insert((dw, mask), Owned(state));
            }
            state
        }
    }
}
unsafe fn pipelines(key: Key, dw: i32, mask: u32) -> Option<(Id, Id)> {
    use std::sync::{LazyLock, Mutex};
    static CACHE: LazyLock<Mutex<PipelineCache>> = LazyLock::new(Mutex::default);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let ps = unsafe { cache.pipeline(key) };
    let ds = unsafe { cache.depth(dw, mask) };
    (!ps.is_null() && !ds.is_null()).then_some((ps, ds))
}

#[repr(C)]
struct Pass {
    formats: [u32; 8],
    depth: u32,
    stencil: u32,
    nvn: u32,
    samples: u32,
    has_depth: i32,
    has_stencil: i32,
    color: u8,
    width: usize,
    height: usize,
    extra: MaybeUninit<[u8; 64]>,
    duplicates: u8,
}
#[repr(C)]
struct ClearColor {
    slot: i32,
    mask: u32,
    value: [f32; 4],
}
#[repr(C)]
struct ClearDepth {
    value: f32,
    depth: i32,
    stencil: i32,
    mask: u32,
}
#[repr(C)]
struct PassApi {
    pass: *const Pass,
    targets: *const Targets,
    mode: *const i32,
    dual: *const i32,
    enabled: *const i32,
    scissor: *const [i32; 4],
    encoder: *const Id,
    begin: unsafe extern "C" fn() -> Id,
    same: unsafe extern "C" fn(*const Targets, i32, i32) -> i32,
    sync: unsafe extern "C" fn(),
    before: unsafe extern "C" fn(u32),
    note: unsafe extern "C" fn(i32, i32, i32),
    bounds: unsafe extern "C" fn(isize, isize, isize, isize),
    invalidate: unsafe extern "C" fn(u64),
    written: unsafe extern "C" fn(u32),
    barrier: *const u64,
    alias: *mut u64,
    mask: *mut u32,
    color_log: unsafe extern "C" fn(&ClearColor, i32, Rect),
    depth_log: unsafe extern "C" fn(&ClearDepth, f32, i32, u32, Rect),
}
unsafe extern "C" {
    static feo_m7_clear_pass_api: PassApi;
}
const _: () = {
    assert!(
        size_of::<Pass>() == 152
            && offset_of!(Pass, width) == 64
            && offset_of!(Pass, duplicates) == 144
    );
    assert!(size_of::<PassApi>() == 20 * 8);
};

impl PassApi {
    unsafe fn region(&self) -> Option<Rect> {
        unsafe {
            let w = (*self.pass).width;
            let h = (*self.pass).height;
            if *self.enabled == 0 {
                return (w != 0 && h != 0).then_some(Rect { x: 0, y: 0, w, h });
            }
            let [x, y, width, height] = *self.scissor;
            clip(x, y, width, height, w, h)
        }
    }
    unsafe fn key(&self) -> Key {
        unsafe {
            let p = &*self.pass;
            Key {
                slot: -1,
                colors: p.formats,
                depth: p.depth,
                stencil: p.stencil,
                samples: p.samples,
                ..Default::default()
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_color_triangle(c: &ClearColor) {
    unsafe {
        let api = &feo_m7_clear_pass_api;
        let targets = api.targets;
        let mask = c.mask & 15;
        let slot = c.slot as usize;
        if mask == 0 || slot >= 8 || c.slot >= (*targets).n || (*targets).color[slot].is_null() {
            return;
        }
        let mut en = Owned(objc_retain((api.begin)()));
        if !en.0.is_null() && (*api.pass).formats[slot] == 0 && (*api.mode != 0 || *api.dual != 0) {
            (feo_m7_clear_api.end)();
            en = Owned(objc_retain((api.begin)()));
        }
        if en.0.is_null() {
            return;
        }
        let p = &*api.pass;
        let mut at = slot;
        if p.formats[slot] == 0 && p.duplicates & (1 << slot) != 0 {
            for j in 0..(*targets).n.min(8) {
                if p.formats[j as usize] != 0 && (api.same)(targets, j, c.slot) != 0 {
                    at = j as usize;
                    break;
                }
            }
        }
        if p.formats[at] == 0 {
            (api.color_log)(c, -1, Rect::default());
            return;
        }
        let Some(sc) = api.region() else {
            (api.color_log)(c, -2, Rect::default());
            return;
        };
        let kind = pso_color_int_kind(p.formats[at]);
        let key = Key {
            slot: at as i32,
            kind,
            mask,
            ..api.key()
        };
        let Some((ps, ds)) = pipelines(key, 0, 0) else {
            return;
        };
        let v = triangle_color(c.value.map(f32::to_bits), false, kind);
        (feo_m7_clear_api.triangle)(en.0, ps, ds, sc, v.as_ptr(), 0., 0, p.width, p.height);
        (api.note)(at as i32, 0, 0);
        *api.alias = *api.barrier;
        (api.sync)();
        *api.mask |= 1 << at;
        (api.invalidate)((*(*targets).color[at]).serial);
        (api.color_log)(c, at as i32, sc);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_clear_depth_triangle(c: &ClearDepth) {
    let stencil = c.mask & 255;
    if c.depth == 0 && stencil == 0 {
        return;
    }
    unsafe {
        let api = &feo_m7_clear_pass_api;
        let pass = api.pass;
        if !(*api.encoder).is_null() {
            (api.sync)();
            let d = c.depth != 0 && (*pass).has_depth != 0;
            let s = stencil != 0 && (*pass).has_stencil != 0;
            (api.before)(u32::from(d) | (u32::from(s) << 1));
        }
        let mut en = Owned(objc_retain((api.begin)()));
        if !en.0.is_null()
            && *api.mode != 0
            && ((c.depth != 0 && (*pass).has_depth == 0)
                || (stencil != 0 && (*pass).has_stencil == 0))
        {
            (feo_m7_clear_api.end)();
            en = Owned(objc_retain((api.begin)()));
        }
        if en.0.is_null() {
            return;
        }
        let p = &*pass;
        let dw = i32::from(c.depth != 0 && p.has_depth != 0);
        let sm = if p.has_stencil != 0 { stencil } else { 0 };
        if dw == 0 && sm == 0 {
            return;
        }
        let Some(sc) = api.region() else {
            (api.depth_log)(c, 0., -1, 0, Rect::default());
            return;
        };
        let Some((ps, ds)) = pipelines(api.key(), dw, sm) else {
            return;
        };
        let z = if c.value > 0. { c.value.min(1.) } else { 0. };
        (feo_m7_clear_api.triangle)(
            en.0,
            ps,
            ds,
            sc,
            [0u32; 4].as_ptr(),
            z,
            c.stencil as u32 & 255,
            p.width,
            p.height,
        );
        (api.note)(-1, dw, i32::from(sm != 0));
        (api.bounds)(
            sc.x as isize,
            sc.y as isize,
            (sc.x + sc.w) as isize,
            (sc.y + sc.h) as isize,
        );
        if let Some(t) = (*api.targets).depth.as_ref() {
            (api.invalidate)(t.serial)
        }
        (api.written)(dw as u32 | (u32::from(sm != 0) << 1));
        (api.depth_log)(c, z, dw, sm, sc);
    }
}
