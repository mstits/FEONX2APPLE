// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL pixel transfers. Each EGL context owns its store and palette. The
//! renderer supplies the destination's block geometry from its Metal table
//! and owns all upload buffers. No per-texel callbacks cross the FFI boundary.
use std::{arch::asm, slice};

const INVALID_ENUM: u32 = 0x500;
const INVALID_OPERATION: u32 = 0x502;
const BYTE: u32 = 0x1400;
const UBYTE: u32 = 0x1401;
const SHORT: u32 = 0x1402;
const USHORT: u32 = 0x1403;
const INT: u32 = 0x1404;
const UINT: u32 = 0x1405;
const FLOAT: u32 = 0x1406;
const HALF: u32 = 0x140b;
const INDEX: u32 = 0x1900;
const STENCIL: u32 = 0x1901;
const DEPTH: u32 = 0x1902;
const RED: u32 = 0x1903;
const GREEN: u32 = 0x1904;
const BLUE: u32 = 0x1905;
const ALPHA: u32 = 0x1906;
const RGB: u32 = 0x1907;
const RGBA: u32 = 0x1908;
const LUMINANCE: u32 = 0x1909;
const LUMINANCE_ALPHA: u32 = 0x190a;
const BGR: u32 = 0x80e0;
const BGRA: u32 = 0x80e1;
const RG: u32 = 0x8227;
const RED_INTEGER: u32 = 0x8d94;
const RG_INTEGER: u32 = 0x8228;
const RGBA_INTEGER: u32 = 0x8d99;
const DEPTH_STENCIL: u32 = 0x84f9;
const UINT_24_8: u32 = 0x84fa;
const FLOAT_32_UINT_24_8_REV: u32 = 0x8dad;
const UINT_10F_11F_11F_REV: u32 = 0x8c3b;
const UINT_5_9_9_9_REV: u32 = 0x8c3e;
const UINT_2_10_10_10_REV: u32 = 0x8368;
const USHORT_565: u32 = 0x8363;
const USHORT_4444: u32 = 0x8033;
const USHORT_5551: u32 = 0x8034;

// Indices in the pinned GL renderer's g_fmt, independent of MTLPixelFormat.
const F_RGBA8: i32 = 0;
const F_BGRA8: i32 = 1;
const F_SRGBA8: i32 = 2;
const F_R8: i32 = 3;
const F_RG8: i32 = 4;
const F_L8: i32 = 5;
const F_A8: i32 = 6;
const F_LA8: i32 = 7;
const F_RGBA16F: i32 = 8;
const F_RGBA32F: i32 = 9;
const F_R16F: i32 = 10;
const F_RG16F: i32 = 11;
const F_R32F: i32 = 12;
const F_RG32F: i32 = 13;
const F_RG11B10F: i32 = 14;
const F_RGB10A2: i32 = 15;
const F_RGBA16: i32 = 16;
const F_D16: i32 = 17;
const F_D32F: i32 = 18;
const F_D32FS8: i32 = 19;
const F_S8: i32 = 20;
const F_RG16: i32 = 51;

const COPY: i32 = 0;
const RGB8: i32 = 1;
const RGB565: i32 = 2;
const RGBA4444: i32 = 3;
const RGBA5551: i32 = 4;
const PALETTE: i32 = 5;
const SWAP_RB: i32 = 6;
const NONE: i32 = 7;
const CONVERT: i32 = 8;

fn packed16(ty: u32) -> Option<i32> {
    match ty {
        USHORT_565 => Some(RGB565),
        USHORT_4444 => Some(RGBA4444),
        USHORT_5551 => Some(RGBA5551),
        _ => None,
    }
}

fn pick(internal: u32, fmt: u32, ty: u32) -> (i32, i32) {
    let copy = |ok| if ok { COPY } else { NONE };
    let rg = matches!(fmt, RED | RG);
    if internal == 0x822c {
        return (F_RG16, COPY);
    }
    if fmt == INDEX {
        return (F_RGBA8, if ty == UBYTE { PALETTE } else { NONE });
    }
    if let Some(cv) = packed16(ty) {
        return (F_RGBA8, cv);
    }
    let f = match internal {
        0x8051 | 0x8058 if rg => F_RGBA8,
        RGBA | 0x8058 | 4 => match ty {
            FLOAT => F_RGBA32F,
            HALF => F_RGBA16F,
            _ if fmt == BGRA => F_BGRA8,
            _ if fmt == RGB => return (F_RGBA8, RGB8),
            _ => F_RGBA8,
        },
        RGB | 0x8051 | 3 if matches!(ty, FLOAT | HALF) => return (F_RGBA16F, copy(rg)),
        RGB | 0x8051 | 3 => return (F_RGBA8, if fmt == RGBA || rg { COPY } else { RGB8 }),
        BGRA => F_BGRA8,
        0x8056 | 0x8057 | 0x8d62 => F_RGBA8,
        0x8c43 => {
            return (
                F_SRGBA8,
                if fmt == BGRA && ty == UBYTE {
                    SWAP_RB
                } else {
                    COPY
                },
            );
        }
        RED | 0x8229 => match ty {
            FLOAT => F_R32F,
            HALF => F_R16F,
            _ => F_R8,
        },
        RG | 0x822b => match ty {
            FLOAT => F_RG32F,
            HALF => F_RG16F,
            _ => F_RG8,
        },
        LUMINANCE | 1 => F_L8,
        ALPHA => F_A8,
        LUMINANCE_ALPHA | 2 => F_LA8,
        0x881a => return (F_RGBA16F, copy(ty != FLOAT || rg)),
        0x881b => return (F_RGBA16F, copy(matches!(fmt, 0 | RGBA) && ty != FLOAT)),
        0x8814 => F_RGBA32F,
        0x8815 => return (F_RGBA32F, copy(matches!(fmt, 0 | RGBA))),
        0x822d => F_R16F,
        0x822e => F_R32F,
        0x822f => F_RG16F,
        0x8230 => F_RG32F,
        0x8234 => return (48, copy(fmt == RED_INTEGER && ty == USHORT)),
        0x823c => return (49, copy(fmt == RG_INTEGER && ty == UINT)),
        0x8d70 => return (50, copy(fmt == RGBA_INTEGER && ty == UINT)),
        0x8c3a => return (F_RG11B10F, copy(ty == UINT_10F_11F_11F_REV)),
        0x8059 => F_RGB10A2,
        0x805b => F_RGBA16,
        0x81a5 => F_D16,
        DEPTH | 0x81a6 | 0x81a7 | 0x8cac => return (F_D32F, copy(ty == FLOAT)),
        DEPTH_STENCIL | 0x88f0 | 0x8cad => return (F_D32FS8, NONE),
        0x8d48 => return (F_S8, NONE),
        0x83f0..=0x83f3 => 21 + (internal - 0x83f0) as i32, // DXT
        0x8c4c | 0x8c4d => 25,
        0x8c4e => 26,
        0x8c4f => 27,
        0x8dbb..=0x8dbe => 28 + (internal - 0x8dbb) as i32, // RGTC
        0x8e8c..=0x8e8f => 32 + (internal - 0x8e8c) as i32, // BPTC
        0x9274..=0x9279 => 36 + (internal - 0x9274) as i32, // ETC2
        0x9270..=0x9273 => 42 + (internal - 0x9270) as i32, // EAC
        0x93b0 => 46,                                       // ASTC 4x4
        0x93d0 => 47,
        _ => -1,
    };
    (f, COPY)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_format(internal: i32, fmt: u32, ty: u32, cv: *mut i32) -> i32 {
    let (f, mode) = pick(internal as u32, fmt, ty);
    unsafe {
        cv.write(mode);
    }
    f
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_sub_format(f: i32, fmt: u32, ty: u32) -> i32 {
    if ty == UBYTE && matches!((f, fmt), (F_RGBA8 | F_SRGBA8, BGRA) | (F_BGRA8, RGBA)) {
        return SWAP_RB;
    }
    if f != F_RGBA8 {
        return COPY;
    }
    packed16(ty).unwrap_or(match fmt {
        RGB => RGB8,
        INDEX => PALETTE,
        _ => COPY,
    })
}

#[repr(C)]
struct Store {
    align: i32,
    row: i32,
    skip_rows: i32,
    skip_pixels: i32,
    pack_align: i32,
    swap: i32,
    palette: [u32; 256],
    count: i32,
    enabled: i32,
    shift: i32,
    offset: i32,
}
const _: () = assert!(size_of::<Store>() == 1064);

// 1 applied, 0 unimplemented (diagnostic only), -1 GL_INVALID_VALUE.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_store_param(store: *mut Store, param: u32, value: i32) -> i32 {
    let s = unsafe { &mut *store };
    match param {
        0xcf5 if matches!(value, 1 | 2 | 4 | 8) => s.align = value,
        0xd05 if matches!(value, 1 | 2 | 4 | 8) => s.pack_align = value,
        0xcf2..=0xcf4 if value < 0 => return -1,
        0xcf2 => s.row = value,
        0xcf3 => s.skip_rows = value,
        0xcf4 => s.skip_pixels = value,
        0xcf0 => s.swap = (value != 0) as i32,
        0xcf1 if value == 0 => (),
        _ => return 0,
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_transfer_param(store: *mut Store, param: u32, value: i32) -> i32 {
    let s = unsafe { &mut *store };
    match param {
        0xd12 => s.shift = value,
        0xd13 => s.offset = value,
        _ => return 0,
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_color_table(
    store: *mut Store,
    target: u32,
    width: i32,
    fmt: u32,
    ty: u32,
    data: *const u8,
) -> i32 {
    if target != 0x80d0 || ty != UBYTE || !matches!(fmt, RGB | RGBA) || width <= 0 || data.is_null()
    {
        return 0;
    }
    let s = unsafe { &mut *store };
    s.count = width.min(256);
    let stride = if fmt == RGBA { 4 } else { 3 };
    let src = unsafe { slice::from_raw_parts(data, stride * s.count as usize) };
    for (color, p) in s.palette.iter_mut().zip(src.chunks_exact(stride)) {
        *color = u32::from_le_bytes([p[0], p[1], p[2], p.get(3).copied().unwrap_or(255)]);
    }
    1
}

// Apple silicon has direct binary16 <-> binary64 conversions. Avoid a
// binary32 intermediate that would double-round normalized integers.
#[inline]
fn from_half(bits: u16) -> f64 {
    let value: f64;
    unsafe {
        asm!("fcvt {out:d}, {bits:h}",out=lateout(vreg) value,bits=in(vreg) bits,options(pure,nomem,nostack));
    }
    value
}
#[inline]
fn to_half(value: f64) -> u16 {
    let bits: u16;
    unsafe {
        asm!("fcvt {out:h}, {v:d}",out=lateout(vreg) bits,v=in(vreg) value,options(pure,nomem,nostack));
    }
    bits
}

#[derive(Clone, Copy)]
struct Packed {
    bits: [u8; 4],
    bytes: usize,
    reverse: bool,
}
fn packed(ty: u32) -> Option<Packed> {
    let (bits, bytes, reverse) = match ty {
        0x8032 | 0x8362 => ([3, 3, 2, 0], 1, ty == 0x8362),
        USHORT_565 | 0x8364 => ([5, 6, 5, 0], 2, ty == 0x8364),
        USHORT_4444 | 0x8365 => ([4; 4], 2, ty == 0x8365),
        USHORT_5551 | 0x8366 => ([5, 5, 5, 1], 2, ty == 0x8366),
        0x8035 | 0x8367 => ([8; 4], 4, ty == 0x8367),
        0x8036 | UINT_2_10_10_10_REV => ([10, 10, 10, 2], 4, ty == UINT_2_10_10_10_REV),
        _ => return None,
    };
    Some(Packed {
        bits,
        bytes,
        reverse,
    })
}

fn scalar_size(ty: u32) -> Option<usize> {
    match ty {
        BYTE | UBYTE => Some(1),
        SHORT | USHORT | HALF => Some(2),
        INT | UINT | FLOAT => Some(4),
        _ => None,
    }
}

fn scalar(p: &[u8], ty: u32, normalized: bool) -> f64 {
    let u16val = || u16::from_le_bytes([p[0], p[1]]);
    let u32val = || u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
    let (v, max) = match ty {
        BYTE => (p[0] as i8 as f64, 127.),
        UBYTE => (p[0] as f64, 255.),
        SHORT => (u16val() as i16 as f64, 32767.),
        USHORT => (u16val() as f64, 65535.),
        INT => (u32val() as i32 as f64, 2147483647.),
        UINT => (u32val() as f64, 4294967295.),
        HALF => return from_half(u16val()),
        FLOAT => return f32::from_bits(u32val()) as f64,
        _ => return 0.,
    };
    if normalized { (v / max).max(-1.) } else { v }
}

fn unit(v: f64) -> f64 {
    // Match fmax(0,fmin(1,x)), including the NaN and negative-zero cases.
    if v.is_nan() {
        1.
    } else if v <= 0. {
        0.
    } else {
        v.min(1.)
    }
}
fn unorm(v: f64, max: u32) -> u32 {
    (unit(v) * max as f64).round() as u32
}

// Five exponent bits with six (R,G) or five (B) fraction bits. Rounding
// across a binade increments the exponent, including overflow to infinity.
fn ufloat(v: f64, bits: u32) -> u32 {
    let inf = 31 << bits;
    if v.is_nan() {
        return inf | 1;
    }
    if v <= 0. {
        return 0;
    }
    let exponent = (v.to_bits() >> 52) as i32 - 1023 + 15;
    if exponent >= 31 {
        return inf;
    }
    if exponent <= 0 {
        return (v * ((1u32 << (bits + 14)) as f64)).round_ties_even() as u32;
    }
    let significand = f64::from_bits((v.to_bits() & ((1u64 << 52) - 1)) | 1f64.to_bits());
    (((exponent - 1) as u32) << bits)
        + (significand * (1u32 << bits) as f64).round_ties_even() as u32
}

// Validation is shared by glClearTexImage and the generic upload path.
// Validate once per image. Packed types always read exactly one word.
struct Pixel {
    f: i32,
    fmt: u32,
    ty: u32,
    packed: Option<Packed>,
    size: usize,
}

impl Pixel {
    fn new(f: i32, fmt: u32, ty: u32) -> Result<Self, u32> {
        let components = match fmt {
            RED | GREEN | BLUE | ALPHA | DEPTH | STENCIL => 1,
            RG | DEPTH_STENCIL => 2,
            RGB | BGR => 3,
            RGBA | BGRA => 4,
            _ => return Err(INVALID_ENUM),
        };
        if matches!(f, F_D16 | F_D32F) != (fmt == DEPTH)
            || (f == F_D32FS8) != (fmt == DEPTH_STENCIL)
            || (f == F_S8) != (fmt == STENCIL)
        {
            return Err(INVALID_OPERATION);
        }
        let packed = packed(ty);
        let size = if let Some(p) = packed {
            let n = if p.bits[3] == 0 { 3 } else { 4 };
            if components != n {
                return Err(INVALID_OPERATION);
            }
            p.bytes
        } else if let Some(bytes) = scalar_size(ty) {
            if fmt == DEPTH_STENCIL {
                return Err(INVALID_OPERATION);
            }
            components * bytes
        } else {
            match ty {
                UINT_24_8 | FLOAT_32_UINT_24_8_REV if fmt == DEPTH_STENCIL => {
                    if ty == UINT_24_8 {
                        4
                    } else {
                        8
                    }
                }
                UINT_10F_11F_11F_REV | UINT_5_9_9_9_REV if components == 3 => 4,
                UINT_24_8 | FLOAT_32_UINT_24_8_REV | UINT_10F_11F_11F_REV | UINT_5_9_9_9_REV => {
                    return Err(INVALID_OPERATION);
                }
                _ => return Err(INVALID_ENUM),
            }
        };
        Ok(Self {
            f,
            fmt,
            ty,
            packed,
            size,
        })
    }

    fn convert(&self, data: &[u8], out: &mut [u8]) -> u32 {
        let mut c = [0., 0., 0., 1.];
        let mut stencil = 0u32;
        let word = || u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        if self.fmt == DEPTH_STENCIL {
            let v = word();
            if self.ty == UINT_24_8 {
                c[0] = (v >> 8) as f64 / 16777215.;
                stencil = v & 255;
            } else {
                c[0] = f32::from_bits(v) as f64;
                stencil = data[4] as u32;
            }
        } else if let Some(p) = self.packed {
            let mut raw = [0; 4];
            raw[..p.bytes].copy_from_slice(&data[..p.bytes]);
            let v = u32::from_le_bytes(raw);
            let mut offset = if p.reverse { 0 } else { (8 * p.bytes) as u8 };
            for (x, b) in c.iter_mut().zip(p.bits) {
                if b == 0 {
                    break;
                }
                if !p.reverse {
                    offset -= b;
                }
                let mask = (1u32 << b) - 1;
                *x = ((v >> offset) & mask) as f64 / mask as f64;
                if p.reverse {
                    offset += b;
                }
            }
        } else if self.ty == UINT_5_9_9_9_REV {
            let v = word();
            let scale = f64::from_bits((u64::from(v >> 27) + 1023 - 24) << 52);
            for (i, x) in c[..3].iter_mut().enumerate() {
                *x = ((v >> (i * 9)) & 511) as f64 * scale;
            }
        } else if self.ty == UINT_10F_11F_11F_REV {
            let v = word();
            c[0] = from_half(((v & 2047) << 4) as u16);
            c[1] = from_half((((v >> 11) & 2047) << 4) as u16);
            c[2] = from_half(((v >> 22) << 5) as u16);
        } else {
            let bytes = scalar_size(self.ty).unwrap_or(1);
            for (x, src) in c.iter_mut().zip(data[..self.size].chunks_exact(bytes)) {
                *x = scalar(src, self.ty, self.fmt != STENCIL);
            }
        }
        match self.fmt {
            STENCIL => stencil = c[0] as i64 as u32 & 255,
            GREEN => {
                c[1] = c[0];
                c[0] = 0.;
            }
            BLUE => {
                c[2] = c[0];
                c[0] = 0.;
            }
            ALPHA => {
                c[3] = c[0];
                c[0] = 0.;
            }
            BGR | BGRA => c.swap(0, 2),
            _ => (),
        }
        if self.f == F_BGRA8 {
            c.swap(0, 2);
        }
        match self.f {
            F_RGBA8 | F_BGRA8 | F_SRGBA8 | F_R8 | F_L8 | F_A8 | F_RG8 | F_LA8 => {
                if self.f == F_A8 {
                    c[0] = c[3];
                }
                if self.f == F_LA8 {
                    c[1] = c[3];
                }
                for (d, v) in out.iter_mut().zip(c) {
                    *d = unorm(v, 255) as u8;
                }
            }
            F_RGBA16F | F_R16F | F_RG16F | F_RG16 | F_RGBA16 | F_D16 => {
                let fp = matches!(self.f, F_RGBA16F | F_R16F | F_RG16F);
                for (d, v) in out.as_chunks_mut::<2>().0.iter_mut().zip(c) {
                    *d = if fp {
                        to_half(v)
                    } else {
                        unorm(v, 65535) as u16
                    }
                    .to_le_bytes();
                }
            }
            F_RGBA32F | F_R32F | F_RG32F => {
                for (d, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(c) {
                    *d = (v as f32).to_le_bytes();
                }
            }
            F_RGB10A2 => {
                let v = unorm(c[0], 1023)
                    | unorm(c[1], 1023) << 10
                    | unorm(c[2], 1023) << 20
                    | unorm(c[3], 3) << 30;
                out.copy_from_slice(&v.to_le_bytes());
            }
            F_RG11B10F => {
                let v = ufloat(c[0], 6) | ufloat(c[1], 6) << 11 | ufloat(c[2], 5) << 22;
                out.copy_from_slice(&v.to_le_bytes());
            }
            F_D32F | F_D32FS8 => {
                out[..4].copy_from_slice(&(unit(c[0]) as f32).to_le_bytes());
                if self.f == F_D32FS8 {
                    out[4..].copy_from_slice(&stencil.to_le_bytes());
                }
            }
            F_S8 => out[0] = stencil as u8,
            _ => return INVALID_OPERATION,
        }
        0
    }
}

// The renderer supplies the actual g_fmt[f].bytes and storage for one pixel.
// A null clear value zeroes the entire texel, including alpha.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_pixel(
    f: i32,
    fmt: u32,
    ty: u32,
    data: *const u8,
    out: *mut u8,
    len: usize,
) -> u32 {
    let p = match Pixel::new(f, fmt, ty) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let out = unsafe { slice::from_raw_parts_mut(out, len) };
    out.fill(0);
    if data.is_null() {
        return 0;
    }
    p.convert(unsafe { slice::from_raw_parts(data, p.size) }, out)
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Image {
    width: u32,
    height: u32,
    fmt: u32,
    ty: u32,
    f: i32,
    cv: i32,
    bytes: u8,
    bw: u8,
    bh: u8,
    kind: u8,
}
const _: () = assert!(size_of::<Image>() == 28);

struct Layout {
    need: usize,
    stride: usize,
    skip: usize,
    row: usize,
    element: usize,
    pixel: usize,
}

impl Image {
    fn source_geometry(self) -> (usize, usize) {
        if matches!(self.cv, RGB565 | RGBA4444 | RGBA5551) {
            return (1, 2);
        }
        if matches!(self.ty, UINT_2_10_10_10_REV | UINT_10F_11F_11F_REV) {
            return (1, 4);
        }
        if self.f == F_RG16 {
            if let Some(p) = packed(self.ty) {
                return (1, p.bytes);
            }
            if self.ty == UINT_5_9_9_9_REV {
                return (1, 4);
            }
        }
        let n = match self.fmt {
            INDEX | DEPTH | RED_INTEGER | RED | GREEN | BLUE | ALPHA | LUMINANCE => 1,
            RG | RG_INTEGER | LUMINANCE_ALPHA => 2,
            RGB => 3,
            BGR if self.f == F_RG16 => 3,
            _ => 4,
        };
        (n, scalar_size(self.ty).unwrap_or(1))
    }

    fn layout(self, s: &Store) -> Option<Layout> {
        let w = self.width as usize;
        let h = self.height as usize;
        if self.kind == 3 {
            // Block-compressed data ignores the unpack state, even skips.
            let row = w.div_ceil(self.bw as usize) * self.bytes as usize;
            let need = row.checked_mul(h.div_ceil(self.bh as usize))?;
            return Some(Layout {
                need,
                stride: row,
                skip: 0,
                row,
                element: 1,
                pixel: 1,
            });
        }
        let (components, element) = self.source_geometry();
        let pixel = components * element;
        let row = w * pixel;
        let align = s.align as usize;
        if !matches!(align, 1 | 2 | 4 | 8) {
            return None;
        }
        let stride = if s.row == 0 {
            row
        } else {
            (s.row as usize).checked_mul(pixel)?
        }
        .next_multiple_of(align);
        let skip = (s.skip_rows as usize)
            .checked_mul(stride)?
            .checked_add((s.skip_pixels as usize).checked_mul(pixel)?)?;
        let need = if w == 0 || h == 0 {
            0
        } else {
            skip.checked_add(stride.checked_mul(h - 1)?)?
                .checked_add(row)?
        };
        Some(Layout {
            need,
            stride,
            skip,
            row,
            element,
            pixel,
        })
    }

    fn mode(self) -> i32 {
        if (self.cv == COPY
            && matches!(self.fmt, RED | RG)
            && scalar_size(self.ty).is_some()
            && matches!(
                self.f,
                F_RGBA8 | F_SRGBA8 | F_RGBA16 | F_RGBA16F | F_RGBA32F
            ))
            || (self.f == F_RG16 && !(self.fmt == RG && self.ty == USHORT))
        {
            CONVERT
        } else {
            self.cv
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_layout(store: *const Store, image: Image) -> usize {
    image
        .layout(unsafe { &*store })
        .map_or(usize::MAX, |l| l.need)
}

fn expand16<const MODE: i32>(src: &[u8], dst: &mut [u8]) {
    for (&pair, d) in src
        .as_chunks::<2>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        let v = u16::from_le_bytes(pair);
        let five = |x: u16| ((x & 31) * 255 / 31) as u8;
        let four = |x: u16| ((x & 15) * 17) as u8;
        *d = match MODE {
            RGB565 => [
                five(v >> 11),
                ((v >> 5 & 63) * 255 / 63) as u8,
                five(v),
                255,
            ],
            RGBA4444 => [four(v >> 12), four(v >> 8), four(v >> 4), four(v)],
            _ => [
                five(v >> 11),
                five(v >> 6),
                five(v >> 1),
                if v & 1 == 1 { 255 } else { 0 },
            ],
        };
    }
}

impl Store {
    fn lookup(&self, index: u8) -> [u8; 4] {
        if self.count <= 0 {
            return [index, index, index, 255];
        }
        let i = (index as i32)
            .wrapping_shl(self.shift as u32)
            .wrapping_add(self.offset);
        self.palette[i.clamp(0, self.count.min(256) - 1) as usize].to_le_bytes()
    }

    // The host resolves the entire span against a PBO or provides a client
    // address. Borrow only actual rows, never skipped or uninitialized padding.
    unsafe fn upload(&self, image: Image, layout: Layout, src: *const u8, dst: &mut [u8]) -> bool {
        if layout.need > isize::MAX as usize || layout.need == 0 {
            return false;
        }
        let mode = image.mode();
        let swap = self.swap != 0 && layout.element > 1;
        let pitch = image.width as usize * image.bytes as usize;
        let tight = mode == COPY && !swap && pitch == layout.row && pitch == layout.stride;
        if image.kind == 3 || tight {
            if layout.need - layout.skip != dst.len() {
                return false;
            }
            unsafe {
                src.add(layout.skip)
                    .copy_to_nonoverlapping(dst.as_mut_ptr(), dst.len());
            }
            return true;
        }
        if pitch.checked_mul(image.height as usize) != Some(dst.len()) {
            return false;
        }
        let pixel = if mode == CONVERT {
            Pixel::new(image.f, image.fmt, image.ty).ok()
        } else {
            None
        };
        // Swap one row at a time. Unlike a full-image temporary, this stays
        // bounded even with widely spaced rows from a pixel unpack buffer.
        let mut swapped = Vec::new();
        if swap {
            if swapped.try_reserve_exact(layout.row).is_err() {
                return false;
            }
            swapped.resize(layout.row, 0);
        }
        for (y, d) in dst.chunks_exact_mut(pitch).enumerate() {
            let input = unsafe {
                slice::from_raw_parts(src.add(layout.skip + y * layout.stride), layout.row)
            };
            let row = if !swap {
                input
            } else {
                if layout.element == 2 {
                    for (&[a, b], v) in input
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(swapped.as_chunks_mut::<2>().0)
                    {
                        *v = [b, a];
                    }
                } else {
                    for (&[a, b, c, d], v) in input
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(swapped.as_chunks_mut::<4>().0)
                    {
                        *v = [d, c, b, a];
                    }
                }
                &swapped
            };
            match mode {
                COPY => {
                    let n = d.len().min(row.len());
                    d[..n].copy_from_slice(&row[..n]);
                }
                SWAP_RB => {
                    for (&[r, g, b, a], v) in
                        row.as_chunks::<4>().0.iter().zip(d.as_chunks_mut::<4>().0)
                    {
                        *v = [b, g, r, a];
                    }
                }
                RGB8 => {
                    for (&[r, g, b], v) in
                        row.as_chunks::<3>().0.iter().zip(d.as_chunks_mut::<4>().0)
                    {
                        *v = [r, g, b, 255];
                    }
                }
                RGB565 => expand16::<RGB565>(row, d),
                RGBA4444 => expand16::<RGBA4444>(row, d),
                RGBA5551 => expand16::<RGBA5551>(row, d),
                PALETTE => {
                    for (&index, v) in row.iter().zip(d.as_chunks_mut::<4>().0) {
                        *v = self.lookup(index);
                    }
                }
                CONVERT if image.ty == UBYTE && matches!(image.f, F_RGBA8 | F_SRGBA8) => {
                    if layout.pixel == 2 {
                        for (&[r, g], v) in
                            row.as_chunks::<2>().0.iter().zip(d.as_chunks_mut::<4>().0)
                        {
                            *v = [r, g, 0, 255];
                        }
                    } else {
                        for (&r, v) in row.iter().zip(d.as_chunks_mut::<4>().0) {
                            *v = [r, 0, 0, 255];
                        }
                    }
                }
                CONVERT => {
                    if let Some(p) = &pixel
                        && p.size <= layout.pixel
                    {
                        for (s, v) in row
                            .chunks_exact(layout.pixel)
                            .zip(d.chunks_exact_mut(image.bytes as usize))
                        {
                            p.convert(s, v);
                        }
                    }
                }
                _ => (),
            }
        }
        true
    }
}

// dst is a fresh zero-filled allocation. Unsupported conversions leave it
// zeroed. The Objective-C caller handles null data without touching src.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_pixels(
    store: *const Store,
    image: Image,
    src: *const u8,
    dst: *mut u8,
    len: usize,
) -> i32 {
    let s = unsafe { &*store };
    let Some(layout) = image.layout(s) else {
        return 0;
    };
    if src.is_null() || dst.is_null() || len == 0 || len > isize::MAX as usize {
        return 0;
    }
    unsafe { s.upload(image, layout, src, slice::from_raw_parts_mut(dst, len)) as i32 }
}
