// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN state objects are opaque guest bytes, copied into command records and
// decoded by Metal using the little-endian bit fields in nvn_obj.h. Access
// only the live prefix, without assuming natural alignment or Rust ownership.
// The installer retains the original NVNT_* checks and registers these C ABI
// functions directly. Boolean inputs carry undefined bits above bit seven.
use core::ffi::c_char;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
}

#[inline]
fn enabled(value: u32) -> u8 {
    u8::from(value as u8 != 0)
}

#[inline]
fn inverted(value: u32) -> u8 {
    u8::from(value as u8 == 0)
}

#[inline]
unsafe fn output<T>(dst: *mut T, value: T) {
    if !dst.is_null() {
        unsafe { dst.write_unaligned(value) };
    }
}

macro_rules! defaults {
    ($name:ident, $ty:ty, $value:expr) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(state: *mut $ty) {
            unsafe { state.write_unaligned($value) };
        }
    };
}

// Keep the shift and width together for both sides of each property. Optional
// conversions handle NVN booleans and the inverted advanced blend flags.
macro_rules! field {
    ($word:ty, $shift:expr, $width:expr,
     $set:ident: $input:ty $(=> $encode:ident)?,
     $get:ident: $result:ty $(=> $decode:ident)? $(,)?) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(state: *mut $word, value: $input) {
            $(let value = $encode(value);)?
            const MASK: $word = ((1 << $width) - 1) << $shift;
            let word = unsafe { state.read_unaligned() };
            let bits = ((value as $word) << $shift) & MASK;
            unsafe { state.write_unaligned((word & !MASK) | bits) };
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(state: *const $word) -> $result {
            let word = unsafe { state.read_unaligned() };
            let value = ((word >> $shift) & ((1 << $width) - 1)) as u32;
            $(let value = $decode(value);)?
            value as $result
        }
    };
}

// Blend ONE, ZERO for both RGB and alpha, with ADD equations.
defaults!(
    h_nvnBlendStateSetDefaults,
    u64,
    (2 << 3) | (1 << 10) | (2 << 17) | (1 << 24) | (1 << 31) | (1 << 34)
);
field!(u64, 0, 3,
    h_nvnBlendStateSetBlendTarget: i32,
    h_nvnBlendStateGetBlendTarget: i32);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBlendStateSetBlendFunc(
    state: *mut u64,
    sr: u32,
    dr: u32,
    sa: u32,
    da: u32,
) {
    let factors = (sr & 127) | (dr & 127) << 7 | (sa & 127) << 14 | (da & 127) << 21;
    let word = unsafe { state.read_unaligned() };
    unsafe { state.write_unaligned((word & !(0xfff_ffff << 3)) | u64::from(factors) << 3) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBlendStateGetBlendFunc(
    state: *const u64,
    sr: *mut u32,
    dr: *mut u32,
    sa: *mut u32,
    da: *mut u32,
) {
    let word = unsafe { state.read_unaligned() } as u32;
    unsafe {
        output(sr, (word >> 3) & 127);
        output(dr, (word >> 10) & 127);
        output(sa, (word >> 17) & 127);
        output(da, (word >> 24) & 127);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBlendStateSetBlendEquation(state: *mut u64, rgb: u32, alpha: u32) {
    let equations = (rgb & 7) | (alpha & 7) << 3;
    let word = unsafe { state.read_unaligned() };
    unsafe { state.write_unaligned((word & !(63 << 31)) | u64::from(equations) << 31) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnBlendStateGetBlendEquation(
    state: *const u64,
    rgb: *mut u32,
    alpha: *mut u32,
) {
    let word = unsafe { state.read_unaligned() };
    unsafe {
        output(rgb, ((word >> 31) & 7) as u32);
        output(alpha, ((word >> 34) & 7) as u32);
    }
}

fn blend_mode(mode: u32) -> u32 {
    const HSL_LUMINOSITY: u32 = 0x32;
    if mode <= HSL_LUMINOSITY { mode } else { 0 }
}

field!(u64, 37, 6,
    h_nvnBlendStateSetAdvancedMode: u32 => blend_mode,
    h_nvnBlendStateGetAdvancedMode: u32);
field!(u64, 43, 1,
    h_nvnBlendStateSetAdvancedPremultipliedSrc: u32 => inverted,
    h_nvnBlendStateGetAdvancedPremultipliedSrc: u8 => inverted);
field!(u64, 44, 2,
    h_nvnBlendStateSetAdvancedOverlap: u32,
    h_nvnBlendStateGetAdvancedOverlap: u32);
field!(u64, 46, 1,
    h_nvnBlendStateSetAdvancedNormalizedDst: u32 => inverted,
    h_nvnBlendStateGetAdvancedNormalizedDst: u8 => inverted);

// Color defaults to COPY, alpha ALWAYS. The low byte holds one blend
// enable per render target, separate from the four channel bits per target.
defaults!(h_nvnColorStateSetDefaults, u32, (3 << 8) | (8 << 12));
field!(u16, 8, 4,
    h_nvnColorStateSetLogicOp: u32,
    h_nvnColorStateGetLogicOp: u32);
field!(u16, 12, 4,
    h_nvnColorStateSetAlphaTest: u32,
    h_nvnColorStateGetAlphaTest: u32);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnColorStateSetBlendEnable(state: *mut u8, index: i32, value: u32) {
    if (0..8).contains(&index) {
        let mask = 1 << index;
        let word = unsafe { state.read() };
        unsafe { state.write((word & !mask) | (enabled(value) << index)) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnColorStateGetBlendEnable(state: *const u8, index: i32) -> u8 {
    if (0..8).contains(&index) {
        (unsafe { state.read() } >> index) & 1
    } else {
        0
    }
}

defaults!(h_nvnChannelMaskStateSetDefaults, u32, u32::MAX);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnChannelMaskStateSetChannelMask(
    state: *mut u32,
    index: i32,
    r: u32,
    g: u32,
    b: u32,
    a: u32,
) {
    if (0..8).contains(&index) {
        let rgba = enabled(r) | enabled(g) << 1 | enabled(b) << 2 | enabled(a) << 3;
        let shift = index * 4;
        let word = unsafe { state.read_unaligned() };
        unsafe { state.write_unaligned((word & !(15 << shift)) | u32::from(rgba) << shift) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnChannelMaskStateGetChannelMask(
    state: *const u32,
    index: i32,
    r: *mut u8,
    g: *mut u8,
    b: *mut u8,
    a: *mut u8,
) {
    let bits = if (0..8).contains(&index) {
        (unsafe { state.read_unaligned() } >> (index * 4)) as u8
    } else {
        0
    };
    unsafe {
        output(r, bits & 1);
        output(g, (bits >> 1) & 1);
        output(b, (bits >> 2) & 1);
        output(a, (bits >> 3) & 1);
    }
}

// Polygon defaults to no culling, counterclockwise front and solid fill.
defaults!(h_nvnPolygonStateSetDefaults, u32, (1 << 2) | (2 << 3));
field!(u8, 0, 2,
    h_nvnPolygonStateSetCullFace: u32,
    h_nvnPolygonStateGetCullFace: u32);
field!(u8, 2, 1,
    h_nvnPolygonStateSetFrontFace: u32,
    h_nvnPolygonStateGetFrontFace: u32);
field!(u8, 3, 2,
    h_nvnPolygonStateSetPolygonMode: u32,
    h_nvnPolygonStateGetPolygonMode: u32);
field!(u8, 5, 3,
    h_nvnPolygonStateSetPolygonOffsetEnables: i32,
    h_nvnPolygonStateGetPolygonOffsetEnables: u32);

// Depth writes enabled, depth LESS, stencil ALWAYS and all operations KEEP.
defaults!(
    h_nvnDepthStencilStateSetDefaults,
    u64,
    (1 << 1) | (2 << 2) | (8 << 7) | (8 << 11) | (0x11_1111 << 15)
);
field!(u64, 0, 1,
    h_nvnDepthStencilStateSetDepthTestEnable: u32 => enabled,
    h_nvnDepthStencilStateGetDepthTestEnable: u8);
field!(u64, 1, 1,
    h_nvnDepthStencilStateSetDepthWriteEnable: u32 => enabled,
    h_nvnDepthStencilStateGetDepthWriteEnable: u8);
field!(u64, 2, 4,
    h_nvnDepthStencilStateSetDepthFunc: u32,
    h_nvnDepthStencilStateGetDepthFunc: u32);
field!(u64, 6, 1,
    h_nvnDepthStencilStateSetStencilTestEnable: u32 => enabled,
    h_nvnDepthStencilStateGetStencilTestEnable: u8);

const FRONT: u32 = 1;
const BACK: u32 = 2;

// Setters take a face mask. Getters select back only for BACK itself.
#[inline]
unsafe fn faces(state: *mut u64, face: u32, shift: u32, width: u32, value: u32) {
    if face & (FRONT | BACK) == 0 {
        return;
    }
    let selected = u64::from(face & FRONT) | (u64::from((face & BACK) >> 1) << width);
    let mask = (1 << width) - 1;
    let word = unsafe { state.read_unaligned() };
    let keep = word & !((selected * u64::from(mask)) << shift);
    unsafe { state.write_unaligned(keep | ((selected * u64::from(value & mask)) << shift)) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDepthStencilStateSetStencilFunc(
    state: *mut u64,
    face: u32,
    function: u32,
) {
    unsafe { faces(state, face, 7, 4, function) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDepthStencilStateGetStencilFunc(state: *const u64, face: u32) -> u32 {
    let shift = if face == BACK { 11 } else { 7 };
    ((unsafe { state.read_unaligned() } >> shift) & 15) as u32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDepthStencilStateSetStencilOp(
    state: *mut u64,
    face: u32,
    fail: u32,
    zfail: u32,
    zpass: u32,
) {
    let ops = (fail & 15) | (zfail & 15) << 4 | (zpass & 15) << 8;
    unsafe { faces(state, face, 15, 12, ops) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDepthStencilStateGetStencilOp(
    state: *const u64,
    face: u32,
    fail: *mut u32,
    zfail: *mut u32,
    zpass: *mut u32,
) {
    let shift = if face == BACK { 27 } else { 15 };
    let ops = (unsafe { state.read_unaligned() } >> shift) as u32;
    unsafe {
        output(fail, ops & 15);
        output(zfail, (ops >> 4) & 15);
        output(zpass, (ops >> 8) & 15);
    }
}

defaults!(h_nvnVertexAttribStateSetDefaults, u32, 0);
field!(u32, 27, 5,
    h_nvnVertexAttribStateSetStreamIndex: i32,
    h_nvnVertexAttribStateGetStreamIndex: i32);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnVertexAttribStateSetFormat(state: *mut u32, format: u32, offset: isize) {
    if !(0..(1 << 19)).contains(&offset) {
        unsafe {
            dm_log(
                c"[dm] [RED] vertex attribute offset %td exceeds the packed range".as_ptr(),
                offset,
            );
        }
    }
    let stream = unsafe { state.read_unaligned() } & (31 << 27);
    let location = (offset as u32 & 0x7_ffff) << 8;
    unsafe { state.write_unaligned(stream | location | (format & 255)) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnVertexAttribStateGetFormat(
    state: *const u32,
    format: *mut u32,
    offset: *mut isize,
) {
    let word = unsafe { state.read_unaligned() };
    unsafe {
        output(format, word & 255);
        output(offset, ((word >> 8) & 0x7_ffff) as isize);
    }
}

// Whole-byte or whole-word properties. Avoid a load for stores and touch
// exactly the selected member even when the guest omits a defaults call.
macro_rules! member {
    ($word:ty, $index:expr,
     $set:ident: $input:ty $(=> $encode:ident)?,
     $get:ident: $result:ty $(,)?) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(state: *mut $word, value: $input) {
            $(let value = $encode(value);)?
            unsafe { state.add($index).write_unaligned(value as $word) };
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(state: *const $word) -> $result {
            unsafe { state.add($index).read_unaligned() as $result }
        }
    };
}

defaults!(h_nvnVertexStreamStateSetDefaults, [u32; 2], [0; 2]);
member!(u32, 0,
    h_nvnVertexStreamStateSetStride: isize,
    h_nvnVertexStreamStateGetStride: isize);
member!(u32, 1,
    h_nvnVertexStreamStateSetDivisor: i32,
    h_nvnVertexStreamStateGetDivisor: i32);

// Multisample and alpha-to-coverage dithering start enabled.
defaults!(
    h_nvnMultisampleStateSetDefaults,
    [u8; 10],
    [1, 0, 0, 1, 0, 0, 0, 0, 0, 0]
);
member!(u8, 0,
    h_nvnMultisampleStateSetMultisampleEnable: u32 => enabled,
    h_nvnMultisampleStateGetMultisampleEnable: u8);
member!(u8, 1,
    h_nvnMultisampleStateSetSamples: i32,
    h_nvnMultisampleStateGetSamples: i32);
member!(u8, 2,
    h_nvnMultisampleStateSetAlphaToCoverageEnable: u32 => enabled,
    h_nvnMultisampleStateGetAlphaToCoverageEnable: u8);
member!(u8, 3,
    h_nvnMultisampleStateSetAlphaToCoverageDither: u32 => enabled,
    h_nvnMultisampleStateGetAlphaToCoverageDither: u8);
member!(u8, 4,
    h_nvnMultisampleStateSetRasterSamples: i32,
    h_nvnMultisampleStateGetRasterSamples: i32);
member!(u8, 5,
    h_nvnMultisampleStateSetCoverageModulationMode: u32,
    h_nvnMultisampleStateGetCoverageModulationMode: u32);
member!(u8, 6,
    h_nvnMultisampleStateSetCoverageToColorEnable: u32 => enabled,
    h_nvnMultisampleStateGetCoverageToColorEnable: u8);
member!(u8, 7,
    h_nvnMultisampleStateSetCoverageToColorOutput: i32,
    h_nvnMultisampleStateGetCoverageToColorOutput: i32);
member!(u8, 8,
    h_nvnMultisampleStateSetSampleLocationsEnable: u32 => enabled,
    h_nvnMultisampleStateGetSampleLocationsEnable: u8);
member!(u8, 9,
    h_nvnMultisampleStateSetSampleLocationsGridEnable: u32 => enabled,
    h_nvnMultisampleStateGetSampleLocationsGridEnable: u8);
