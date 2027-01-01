// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! OpenGL texture state and image uploads. The GL context serializes these
//! operations. ARC references are opaque here and only modified by the host.
//! Pending planes use the same malloc/free ownership as the pixel converters.
use super::gl_upload::{
    self, Block, Clear, Compressed, Level, Plan, Region, Texture as UploadInfo,
};
use std::{ffi::c_void, mem::offset_of, ptr, sync::Mutex};

const MAX_LEVELS: usize = 16;
const TWO_D: u32 = 0xde1;
const VOLUME: u32 = 0x806f;
const CUBE: u32 = 0x8513;
const FACE: u32 = 0x8515;
const ARRAY: u32 = 0x8c1a;
const INVALID_ENUM: u32 = 0x500;
const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const COLOR: u8 = 0;
const DEPTH: u8 = 1;
const DEPTH_STENCIL: u8 = 2;
const BLOCK: u8 = 3;
const CV_COPY: i32 = 0;
const CV_INDEX: i32 = 5;
const CV_NONE: i32 = 7;

unsafe extern "C" {
    fn free(p: *mut c_void);
}

#[repr(C)]
struct Texture {
    target: u32,
    made: i32,
    format: i32,
    levels: i32,
    storage: i32,
    w: u32,
    h: u32,
    d: u32,
    last_use: u64,
    generation: u64,
    pending: [[Level; MAX_LEVELS]; 6],
    defined: u32,
    metal: *mut c_void,
    linear: *mut c_void,
    sampler: *mut c_void,
    params: [u32; 20],
    dirty: i32,
    generate: i32,
    internal: i32,
    buffer: *mut c_void,
    refs: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Channels([u8; 4]);

impl Block {
    fn rows(self, h: u32) -> usize {
        (h.wrapping_add(u32::from(self.bh) - 1) / u32::from(self.bh)) as usize
    }
    fn pitch(self, w: u32) -> usize {
        (w.wrapping_add(u32::from(self.bw) - 1) / u32::from(self.bw)) as usize * self.bytes as usize
    }
}
#[repr(C)]
struct Format {
    metal: usize,
    block: Block,
    swizzle: Channels,
    name: *const std::ffi::c_char,
}
type Formats = [Format; 52];

const _: () = {
    assert!(size_of::<Level>() == 40 && offset_of!(Level, width) == 24);
    assert!(size_of::<Texture>() == 4032 && offset_of!(Texture, pending) == 48);
    assert!(offset_of!(Texture, defined) == 3888 && offset_of!(Texture, metal) == 3896);
    assert!(offset_of!(Texture, dirty) == 4000 && offset_of!(Texture, internal) == 4008);
    assert!(size_of::<Format>() == 24 && offset_of!(Format, block) == 8);
};

type Write =
    unsafe extern "C" fn(*mut Texture, i32, i32, u32, u32, u32, u32, u32, *const u8, usize);
type Flush = unsafe extern "C" fn(*const Texture);
type DropTexture = unsafe extern "C" fn(*mut Texture);
type Make = unsafe extern "C" fn(*mut Texture, i32) -> i32;

fn face(target: u32) -> usize {
    if (FACE..FACE + 6).contains(&target) {
        (target - FACE) as usize
    } else {
        0
    }
}
fn mip(value: u32, level: usize) -> u32 {
    (value >> level).max(1)
}

impl Texture {
    fn info(&self) -> UploadInfo {
        UploadInfo {
            target: self.target,
            format: self.format,
            made: self.made,
            levels: self.levels,
            storage: self.storage,
            defined: self.defined,
            width: self.w,
            height: self.h,
            depth: self.d,
        }
    }

    fn faces(&self) -> usize {
        if self.target == CUBE { 6 } else { 1 }
    }
    fn largest(&self) -> u32 {
        self.w
            .max(self.h)
            .max(if self.target == VOLUME { self.d } else { 1 })
    }
    fn slices(&self, level: usize) -> u32 {
        match self.target {
            ARRAY => self.d,
            VOLUME => mip(self.d, level),
            _ => 1,
        }
    }
    fn level_count(&self) -> usize {
        let full = ((self.largest().ilog2() + 1) as usize).min(MAX_LEVELS);
        if self.storage != 0 {
            return full.min(self.storage as usize);
        }
        // A mutable texture only exposes the correctly-sized, contiguous
        // prefix. Cube faces are square, array layer counts never shrink.
        let h = if self.target == CUBE { self.w } else { self.h };
        let contiguous = (0..full)
            .take_while(|&l| {
                let p = &self.pending[0][l];
                self.defined & (1 << l) != 0
                    && p.width == mip(self.w, l)
                    && p.height == mip(h, l)
                    && (p.depth == 0 || p.depth == self.slices(l))
            })
            .count();
        contiguous.max(1)
    }
    fn valid(&self) -> bool {
        self.format >= 0
            && self.w != 0
            && self.h != 0
            && (!matches!(self.target, VOLUME | ARRAY) || self.d != 0)
    }
    unsafe fn clear_pending(&mut self) {
        for level in self.pending.as_flattened() {
            if !level.data.is_null() {
                unsafe { free(level.data.cast()) };
            }
        }
        // Includes higher levels and incomplete cube faces, even when they
        // were outside the range selected by level_count.
        unsafe { ptr::write_bytes(&mut self.pending, 0, 1) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_drop(t: &mut Texture) {
    unsafe { t.clear_pending() };
    t.made = 0;
    t.defined = 0;
    t.levels = 0;
    t.generation = t.generation.wrapping_add(1);
}

#[repr(C)]
struct Descriptor {
    ty: u32,
    height: u32,
    depth: u32,
    layers: u32,
    levels: i32,
    usage: u32,
    private: i32,
    swizzled: i32,
    channels: Channels,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_make(
    raw: *mut Texture,
    rt: i32,
    formats: &Formats,
    swizzle: unsafe extern "C" fn(*const Texture) -> Channels,
    create: unsafe extern "C" fn(*mut Texture, *const Descriptor, i32) -> i32,
    write: Write,
) -> i32 {
    // Never hold a Rust reference across a callback that can modify tex_t.
    let t = unsafe { &*raw };
    if t.made != 0 {
        return i32::from(!t.metal.is_null());
    }
    if !t.valid() {
        return 0;
    }
    let faces = t.faces();
    let levels = t.level_count();
    let format = formats[t.format as usize].block;
    let channels = unsafe { swizzle(raw) };
    let swizzled = channels.0 != [2, 3, 4, 5];
    let has_data = t.pending[..faces]
        .iter()
        .any(|face| face[..levels].iter().any(|p| !p.data.is_null()));
    let desc = Descriptor {
        ty: match t.target {
            CUBE => 5,
            VOLUME => 7,
            ARRAY => 3,
            _ => 2,
        },
        height: if t.target == CUBE { t.w } else { t.h },
        depth: if t.target == VOLUME { t.d } else { 1 },
        layers: if t.target == ARRAY { t.d } else { 1 },
        levels: levels as i32,
        usage: if format.kind == BLOCK || swizzled {
            1
        } else {
            5
        },
        private: i32::from(matches!(format.kind, DEPTH | DEPTH_STENCIL) || (rt != 0 && !has_data)),
        swizzled: swizzled.into(),
        channels,
    };
    let target = t.target;
    if unsafe { create(raw, &desc, rt) } == 0 {
        unsafe { (*raw).made = 1 };
        return 0;
    }
    unsafe { (*raw).last_use = 0 };
    for f in 0..faces {
        for l in 0..levels {
            let level = unsafe { (*raw).pending[f][l] };
            if level.data.is_null() {
                continue;
            }
            let stride = level.pitch.wrapping_mul(format.rows(level.height));
            let mut slices = unsafe { (*raw).slices(l) };
            if level.depth != 0 {
                slices = slices.min(level.depth);
            }
            for k in 0..slices {
                let slice = if target == ARRAY { k as i32 } else { f as i32 };
                let z = if target == VOLUME { k } else { 0 };
                unsafe {
                    write(
                        raw,
                        slice,
                        l as i32,
                        0,
                        0,
                        z,
                        level.width,
                        level.height,
                        level.data.wrapping_add((k as usize).wrapping_mul(stride)),
                        level.pitch,
                    )
                };
            }
        }
    }
    let t = unsafe { &mut *raw };
    unsafe { t.clear_pending() };
    t.levels = levels as i32;
    t.made = 1;
    t.dirty = 1;
    1
}

// Temporary conversions are either consumed synchronously or transferred
// to one pending level. All early exits release temporary storage.
struct Pixels(*mut u8);
impl Pixels {
    fn take(&mut self) -> *mut u8 {
        std::mem::take(&mut self.0)
    }
}
impl Drop for Pixels {
    fn drop(&mut self) {
        unsafe { free(self.0.cast()) };
    }
}

#[repr(C)]
struct Image {
    target: u32,
    level: i32,
    internal: i32,
    format: i32,
    w: u32,
    h: u32,
    d: u32,
    data: *mut u8,
    pitch: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_image(
    raw: *mut Texture,
    a: &Image,
    formats: &Formats,
    flush: Flush,
    drop_texture: DropTexture,
    write: Write,
) -> i32 {
    let mut pixels = Pixels(a.data);
    let level = a.level as usize;
    if raw.is_null() || level >= MAX_LEVELS {
        return 1;
    }
    unsafe { flush(raw) };
    let old = unsafe { &*raw };
    if level == 0
        && (old.made != 0 || old.defined != 0)
        && (old.format, old.w, old.h, old.d) != (a.format, a.w, a.h, a.d)
    {
        unsafe { drop_texture(raw) };
    }
    let t = unsafe { &mut *raw };
    if t.made == 0 && t.defined == 0 {
        let base = |v: u32| if level == 0 { v } else { (v << level).max(1) };
        t.format = a.format;
        t.w = base(a.w);
        t.h = base(a.h);
        t.d = if a.target == VOLUME { base(a.d) } else { a.d };
    }
    if t.format != a.format {
        return 2;
    }
    if level == 0 {
        t.internal = a.internal;
    }
    let face = face(a.target);
    let stride = a
        .pitch
        .wrapping_mul(formats[a.format as usize].block.rows(a.h));
    if t.made != 0 {
        if a.level >= t.levels || t.metal.is_null() {
            return 3;
        }
        if !pixels.0.is_null() {
            for k in 0..a.d {
                let slice = if a.target == ARRAY {
                    k as i32
                } else {
                    face as i32
                };
                let z = if a.target == VOLUME { k } else { 0 };
                unsafe {
                    write(
                        raw,
                        slice,
                        a.level,
                        0,
                        0,
                        z,
                        a.w,
                        a.h,
                        pixels.0.wrapping_add((k as usize).wrapping_mul(stride)),
                        a.pitch,
                    )
                };
            }
        }
        return 0;
    }
    let slot = &mut t.pending[face][level];
    unsafe { free(slot.data.cast()) };
    *slot = Level {
        data: pixels.take(),
        pitch: a.pitch,
        size: stride.wrapping_mul(a.d as usize),
        width: a.w,
        height: a.h,
        depth: a.d,
    };
    if t.target != CUBE
        || (level == 0 && a.data.is_null())
        || t.pending.iter().all(|f| f[level].width != 0)
    {
        t.defined |= 1 << level;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_storage_set(
    raw: *mut Texture,
    levels: i32,
    internal: u32,
    format: i32,
    w: i32,
    h: i32,
    d: i32,
    drop_texture: DropTexture,
) {
    if unsafe { (*raw).made != 0 || (*raw).defined != 0 } {
        unsafe { drop_texture(raw) };
    }
    let t = unsafe { &mut *raw };
    t.format = format;
    t.internal = internal as i32;
    (t.w, t.h, t.d) = (w as u32, h as u32, d as u32);
    t.storage = levels;
    t.dirty = 1;
}

// Zero skips generation. One selects a new command buffer, two the active
// one. A nonzero slice count requests expansion of a mutable one-level image.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_mipmap(
    raw: *mut Texture,
    formats: &Formats,
    serial: *const u64,
    flush: Flush,
    make: Make,
    slices: *mut u32,
) -> i32 {
    if raw.is_null() {
        return 0;
    }
    unsafe { flush(raw) };
    if unsafe { (*raw).made == 0 && make(raw, 0) == 0 } {
        return 0;
    }
    let t = unsafe { &*raw };
    if t.metal.is_null() {
        return 0;
    }
    if formats[t.format as usize].block.kind != COLOR {
        return -1;
    }
    if t.levels == 1 && (t.storage != 0 || t.largest() <= 1) {
        return 0;
    }
    let count = if t.levels != 1 {
        0
    } else if t.target == ARRAY {
        t.d
    } else {
        t.faces() as u32
    };
    unsafe { *slices = count };
    1 + i32::from(t.last_use >= unsafe { *serial })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_expand(raw: *mut Texture, private: i32, make: Make) -> i32 {
    let t = unsafe { &mut *raw };
    t.made = 0;
    t.defined = 0;
    t.storage = MAX_LEVELS as i32;
    unsafe { make(raw, private) };
    let t = unsafe { &mut *raw };
    t.storage = 0;
    if t.metal.is_null() {
        return 0;
    }
    t.defined = (1 << t.levels) - 1;
    1
}

// Image uploads share the converters, format geometry and pending-region
// patcher used by the renderer. The callbacks perform synchronous I/O on the
// current GL context. No texture references survive a flush, wait or make.
#[repr(C)]
struct Image2 {
    target: u32,
    level: i32,
    internal: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    pixels: *const u8,
    size: i32,
    sub: i32,
    compressed: i32,
    direct: i32,
    name: u32,
}
#[repr(C)]
struct Image3 {
    target: u32,
    level: i32,
    internal: i32,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u32,
    ty: u32,
    pixels: *const u8,
    sub: i32,
}

#[repr(C)]
struct UploadOps {
    formats: *const Formats,
    named: unsafe extern "C" fn(u32) -> *mut Texture,
    bound: unsafe extern "C" fn(u32) -> *mut Texture,
    image_bound: unsafe extern "C" fn(u32) -> *mut Texture,
    format: unsafe extern "C" fn(i32, u32, u32, *mut i32) -> i32,
    sub_format: unsafe extern "C" fn(i32, u32, u32) -> i32,
    layout: unsafe extern "C" fn(u32, u32, u32, u32, i32, i32) -> usize,
    resolve: unsafe extern "C" fn(*const u8, usize, *mut *const u8) -> i32,
    convert: unsafe extern "C" fn(*const u8, u32, u32, u32, u32, i32, i32, *mut usize) -> *mut u8,

    flush: Flush,
    make: Make,
    write: Write,
    image: unsafe extern "C" fn(*mut Texture, u32, i32, i32, i32, u32, u32, u32, *mut u8, usize),
    mips: unsafe extern "C" fn(*mut Texture),
    warn: unsafe extern "C" fn(i32, i32, u32, u32, i32, i32, i32, i32, usize),
}

const _: () = {
    assert!(size_of::<Image2>() == 72 && offset_of!(Image2, pixels) == 40);
    assert!(size_of::<Image3>() == 64 && offset_of!(Image3, pixels) == 48);
    assert!(size_of::<UploadOps>() == 120 && size_of::<UploadInfo>() == 36);
};

struct Request {
    target: u32,
    level: i32,
    internal: i32,
    region: Region,
    format: u32,
    ty: u32,
    pixels: *const u8,
    size: i32,
    compressed: bool,
    direct: bool,
    name: u32,
    volume: bool,
}
impl Request {
    fn warn(&self, ops: &UploadOps, code: i32, f: i32, need: usize) {
        unsafe {
            (ops.warn)(
                code,
                self.internal,
                self.format,
                self.ty,
                f,
                self.region.w,
                self.region.h,
                self.size,
                need,
            )
        };
    }
    fn sub_format(&self, t: Option<&Texture>, formats: &Formats) -> Result<Option<i32>, u32> {
        let r = self.region;
        let lv = self.level as usize;
        if self.direct {
            let t = t.filter(|t| t.target == TWO_D).ok_or(INVALID_OPERATION)?;
            if lv >= MAX_LEVELS || r.x < 0 || r.y < 0 || r.w < 0 || r.h < 0 {
                return Err(INVALID_VALUE);
            }
            let have = if t.storage != 0 {
                self.level < t.storage
            } else {
                t.defined & (1 << lv) != 0
                    || t.pending[0][lv].width != 0
                    || (t.made != 0 && self.level < t.levels)
            };
            if t.format < 0 || !have || formats[t.format as usize].block.kind == BLOCK {
                return Err(INVALID_OPERATION);
            }
            if r.x as u32 + r.w as u32 > mip(t.w, lv) || r.y as u32 + r.h as u32 > mip(t.h, lv) {
                return Err(INVALID_VALUE);
            }
        }
        if self.level < 0
            || r.w <= 0
            || r.h <= 0
            || (self.volume && (lv >= MAX_LEVELS || r.x < 0 || r.y < 0 || r.z < 0 || r.d <= 0))
        {
            return Ok(None);
        }
        Ok(t.map(|t| t.format).filter(|&f| f >= 0))
    }

    unsafe fn sub(&self, ops: &UploadOps) -> u32 {
        let raw = unsafe {
            if self.direct {
                (ops.named)(self.name)
            } else {
                (ops.bound)(self.target)
            }
        };
        let formats = unsafe { &*ops.formats };
        let f = match self.sub_format(unsafe { raw.as_ref() }, formats) {
            Err(error) => return error,
            Ok(None) => return 0,
            Ok(Some(f)) => f,
        };
        let block = formats[f as usize].block;
        let face = if self.direct || self.volume {
            0
        } else {
            face(self.target)
        };
        let r = self.region;
        let h = (r.h as u32).wrapping_mul(r.d as u32);
        let cv = unsafe { (ops.sub_format)(f, self.format, self.ty) };
        let mut src = self.pixels;
        let need = unsafe { (ops.layout)(r.w as u32, h, self.format, self.ty, f, cv) };
        if unsafe { (ops.resolve)(src, need, &mut src) } == 0 || (self.volume && src.is_null()) {
            return 0;
        }
        let mut pitch = 0;
        let pixels = Pixels(unsafe {
            (ops.convert)(src, r.w as u32, h, self.format, self.ty, f, cv, &mut pitch)
        });
        unsafe { (ops.flush)(raw) };
        let t = unsafe { &mut *raw };
        let mut materialize = t.made == 0;
        if materialize && (!self.volume || t.storage == 0) {
            let info = t.info();
            let level = if self.level < MAX_LEVELS as i32 {
                self.level as usize
            } else {
                0
            };
            let rc = unsafe {
                gl_upload::feo_gl_upload_pending(
                    &info,
                    &mut t.pending[face][level],
                    self.level,
                    r,
                    block,
                    pixels.0,
                    pitch,
                    self.volume.into(),
                )
            };
            if rc > 1 || (rc == 0 && self.volume) {
                return rc;
            }
            materialize = rc == 1;
        }
        if materialize {
            unsafe { (ops.make)(raw, 0) };
        }
        let t = unsafe { &*raw };
        if (self.volume || t.made != 0) && !t.metal.is_null() && self.level < t.levels {
            let volume = self.volume && t.target == VOLUME;
            let stride = pitch.wrapping_mul(block.rows(r.h as u32));
            for k in 0..r.d {
                let index = r.z.wrapping_add(k);
                let slice = if self.volume && !volume {
                    index
                } else {
                    face as i32
                };
                let z = if volume { index as u32 } else { 0 };
                unsafe {
                    (ops.write)(
                        raw,
                        slice,
                        self.level,
                        r.x as u32,
                        r.y as u32,
                        z,
                        r.w as u32,
                        r.h as u32,
                        pixels.0.wrapping_add((k as usize).wrapping_mul(stride)),
                        pitch,
                    )
                };
            }
        }
        drop(pixels);
        if !self.volume && self.level == 0 && block.kind == COLOR && unsafe { (*raw).generate != 0 }
        {
            unsafe { (ops.mips)(raw) };
        }
        0
    }

    unsafe fn define(&self, ops: &UploadOps, unpack: bool, palette: bool) -> u32 {
        let mut raw = ptr::null_mut();
        if self.volume {
            if !matches!(self.target, VOLUME | ARRAY) {
                return INVALID_ENUM;
            }
            raw = unsafe { (ops.bound)(self.target) };
            if raw.is_null() || unsafe { (*raw).storage != 0 } {
                return INVALID_OPERATION;
            }
        }
        let mut cv = 0;
        let f = unsafe { (ops.format)(self.internal, self.format, self.ty, &mut cv) };
        if f < 0 {
            if self.volume {
                self.warn(ops, 1, f, 0);
            } else {
                // The first 16 distinct unsupported internal formats get diagnostics.
                static SEEN: Mutex<Vec<i32>> = Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                if seen.len() < 16 && !seen.contains(&self.internal) {
                    seen.push(self.internal);
                    drop(seen);
                    self.warn(ops, 0, f, 0);
                }
            }
            return 0;
        }
        let block = unsafe { (&*ops.formats)[f as usize].block };
        if self.volume && block.kind == BLOCK {
            return INVALID_OPERATION;
        }
        let r = self.region;
        let (w, h, d) = (r.w as u32, r.h as u32, r.d as u32);
        let rows = h.wrapping_mul(d);
        let mut pitch = block.pitch(w);
        let mut src = self.pixels;
        let need = if self.compressed {
            let n = pitch.wrapping_mul(block.rows(h));
            if block.kind != BLOCK || (self.size as usize) < n {
                self.warn(ops, 2, f, n);
                return 0;
            }
            Some(n)
        } else if cv != CV_NONE && (!self.volume || !src.is_null() || unpack) {
            Some(unsafe { (ops.layout)(w, rows, self.format, self.ty, f, cv) })
        } else {
            None
        };
        if let Some(n) = need
            && unsafe { (ops.resolve)(src, n, &mut src) } == 0
        {
            return 0;
        }
        if cv == CV_NONE && (!src.is_null() || unpack) {
            self.warn(ops, if self.volume { 4 } else { 3 }, f, 0);
        }
        if !self.volume && cv == CV_INDEX && !palette {
            self.warn(ops, 5, f, 0);
        }
        let mut pixels = Pixels(ptr::null_mut());
        if !self.volume || (!src.is_null() && r.w > 0 && r.h > 0 && r.d > 0) {
            let (data, format, ty, conversion) = if self.compressed {
                (src, 0, 0, CV_COPY)
            } else {
                (
                    if cv == CV_NONE { ptr::null() } else { src },
                    self.format,
                    self.ty,
                    cv,
                )
            };
            pixels.0 =
                unsafe { (ops.convert)(data, w, rows, format, ty, f, conversion, &mut pitch) };
        }
        if !self.volume {
            raw = unsafe {
                if self.direct {
                    (ops.named)(self.name)
                } else {
                    (ops.image_bound)(self.target)
                }
            };
        }
        let provided = !src.is_null() || self.compressed;
        let transfer = if provided {
            pixels.take()
        } else {
            ptr::null_mut()
        };
        drop(pixels);
        unsafe {
            (ops.image)(
                raw,
                self.target,
                self.level,
                self.internal,
                f,
                w,
                h,
                d,
                transfer,
                pitch,
            )
        };
        if !self.volume
            && !raw.is_null()
            && self.level == 0
            && provided
            && block.kind == COLOR
            && unsafe { (*raw).generate != 0 }
        {
            unsafe { (ops.mips)(raw) };
        }
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_upload2(
    ops: &UploadOps,
    a: &Image2,
    unpack: i32,
    palette: i32,
) -> u32 {
    let request = Request {
        target: a.target,
        level: a.level,
        internal: a.internal,
        region: Region {
            x: a.x,
            y: a.y,
            z: 0,
            w: a.w,
            h: a.h,
            d: 1,
        },
        format: a.format,
        ty: a.ty,
        pixels: a.pixels,
        size: a.size,
        compressed: a.compressed != 0,
        direct: a.direct != 0,
        name: a.name,
        volume: false,
    };
    if a.sub != 0 {
        unsafe { request.sub(ops) }
    } else {
        unsafe { request.define(ops, unpack != 0, palette != 0) }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_upload3(ops: &UploadOps, a: &Image3, unpack: i32) -> u32 {
    let request = Request {
        target: a.target,
        level: a.level,
        internal: a.internal,
        region: Region {
            x: a.x,
            y: a.y,
            z: a.z,
            w: a.w,
            h: a.h,
            d: a.d,
        },
        format: a.format,
        ty: a.ty,
        pixels: a.pixels,
        size: 0,
        compressed: false,
        direct: false,
        name: 0,
        volume: true,
    };
    if a.sub != 0 {
        unsafe { request.sub(ops) }
    } else {
        unsafe { request.define(ops, unpack != 0, false) }
    }
}

// The upload kernels share their records directly with the texture owner.
// Keep checks in GL order: dimensions before PBO resolution, then destination
// validation. A successful definition transfers the copy to tex_image.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_compressed(
    ops: &UploadOps,
    a: &Compressed,
    unpack: i32,
) -> u32 {
    let mut raw = if a.dsa != 0 {
        unsafe { (ops.named)(a.name) }
    } else {
        ptr::null_mut()
    };
    let mut plan = Plan::default();
    let target = unsafe { raw.as_ref() }.map_or(0, |t| t.target);
    let result = gl_upload::feo_gl_upload_begin(a, target, &mut plan);
    if result != 0 {
        return result;
    }
    let mut cv = 0;
    let format = unsafe { (ops.format)(a.format as i32, 0, 0, &mut cv) };
    if format < 0 {
        return 2;
    }
    let block = unsafe { (&*ops.formats)[format as usize].block };
    let result = gl_upload::feo_gl_upload_layout(a, block, unpack, &mut plan);
    if result != 0 {
        return result;
    }
    let mut data = a.data;
    if unpack != 0 && unsafe { (ops.resolve)(data, a.size as usize, &mut data) } == 0 {
        return 0;
    }
    if a.dsa == 0 {
        raw = unsafe { (ops.bound)(plan.target) };
    }
    let Some(t) = (unsafe { raw.as_mut() }) else {
        return INVALID_OPERATION;
    };
    let info = t.info();
    let l = &mut t.pending[plan.face as usize][a.level as usize];
    let result =
        unsafe { gl_upload::feo_gl_upload_finish(a, &info, l, format, block, data, &mut plan) };
    match result {
        1 => {
            unsafe {
                (ops.image)(
                    raw,
                    plan.target,
                    a.level,
                    a.format as i32,
                    format,
                    a.w as u32,
                    a.h as u32,
                    a.d as u32,
                    plan.copy,
                    plan.pitch,
                )
            };
            return 0;
        }
        2 => {}
        _ => return result,
    }
    if t.made == 0 && unsafe { (ops.make)(raw, 0) } == 0 {
        return 0;
    }
    let t = unsafe { &*raw };
    if t.metal.is_null() || a.level >= t.levels {
        return INVALID_OPERATION;
    }
    for k in 0..a.d {
        let slice = if plan.target == ARRAY {
            a.z + k
        } else {
            plan.face
        };
        unsafe {
            (ops.write)(
                raw,
                slice,
                a.level,
                a.x as u32,
                a.y as u32,
                0,
                a.w as u32,
                a.h as u32,
                data.add(k as usize * plan.layer),
                plan.pitch,
            )
        };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_texture_clear(
    ops: &UploadOps,
    name: u32,
    level: i32,
    format: u32,
    ty: u32,
    data: *const u8,
    pending: i32,
    convert: unsafe extern "C" fn(i32, u32, u32, *const u8, *mut u8) -> u32,
    flush: unsafe extern "C" fn(),
) -> u32 {
    let raw = unsafe { (ops.named)(name) };
    let Some(t) = (unsafe { raw.as_ref() }) else {
        return INVALID_OPERATION;
    };
    if level as usize >= MAX_LEVELS || t.format < 0 {
        return INVALID_OPERATION;
    }
    let block = unsafe { (&*ops.formats)[t.format as usize].block };
    if block.kind == BLOCK {
        return INVALID_OPERATION;
    }
    let mut one = [0u8; 16];
    let error = unsafe { convert(t.format, format, ty, data, one.as_mut_ptr()) };
    if error != 0 {
        return error;
    }
    if pending != 0 {
        unsafe { flush() };
    }
    if unsafe { (*raw).made == 0 } {
        unsafe { (ops.make)(raw, 0) };
    }
    let t = unsafe { &*raw };
    if t.metal.is_null() || level >= t.levels {
        return INVALID_OPERATION;
    }
    let mut out = Clear::default();
    let error = unsafe {
        gl_upload::feo_gl_upload_clear(&t.info(), level, block.bytes.into(), one.as_ptr(), &mut out)
    };
    if error != 0 {
        return error;
    }
    let pixels = Pixels(out.data);
    for layer in 0..out.layers {
        for z in 0..out.slices {
            unsafe {
                (ops.write)(
                    raw,
                    layer as i32,
                    level,
                    0,
                    0,
                    z,
                    out.w,
                    out.h,
                    pixels.0,
                    out.pitch,
                )
            };
        }
    }
    0
}
