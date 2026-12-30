// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN to Metal pixel formats. The table is evaluated at compile time so BC
// and ASTC lookups cost the same as uncompressed RGBA. Numeric IDs are the
// MTLPixelFormat and MTLTextureSwizzle ABI used by the pinned host.

#[derive(Clone, Copy)]
struct Mapping {
    pixel: u16,
    kind: u8, // 0 unsupported, 1 exact, 2 conversion required
    channels: [u8; 4],
}

const ONE: u8 = 1;
const R: u8 = 2;
const G: u8 = 3;
const B: u8 = 4;
const A: u8 = 5;
const UNMAPPED: Mapping = Mapping {
    pixel: 0,
    kind: 0,
    channels: [R, G, B, A],
};

const fn mapping(f: usize) -> Mapping {
    // Each channel group is in NVN order (8,16,32 bit), with float
    // preceding normalized and integer entries for each width.
    const RED: [u16; 12] = [10, 12, 13, 14, 25, 20, 22, 23, 24, 55, 53, 54];
    const RG: [u16; 12] = [30, 32, 33, 34, 65, 60, 62, 63, 64, 105, 103, 104];
    const RGBA: [u16; 12] = [70, 72, 73, 74, 115, 110, 112, 113, 114, 125, 123, 124];
    let pixel = match f {
        0x01..=0x0c => RED[f - 1],
        0x0d..=0x18 => RG[f - 0x0d],
        0x19..=0x30 => RGBA[(f - 0x19) % 12], // RGB expands on upload
        0x31..=0x36 => [253, 250, 252, 252, 260, 260][f - 0x31], // depth/stencil
        0x37 | 0x38 => 71,
        0x39..=0x3c => [42, 43, 43, 40][f - 0x39],
        0x3d..=0x40 => 90 + (f - 0x3d) as u16,
        // BC1 through BC7, including sRGB and signed variants.
        0x41..=0x50 => [
            130, 130, 132, 134, 131, 131, 133, 135, 140, 141, 142, 143, 152, 153, 150, 151,
        ][f - 0x41],
        // Integer storage read as floating point by the shader.
        0x51..=0x5c => [13, 14, 23, 24, 53, 54, 33, 34, 63, 64, 103, 104][f - 0x51],
        0x63..=0x68 => [73, 74, 113, 114, 123, 124][f - 0x63],
        0x6b => 91,
        0x6d..=0x78 => RGBA[f - 0x6d], // RGBX
        0x79..=0x94 => {
            let base = if f < 0x87 { 204 } else { 186 }; // ASTC LDR or sRGB
            let shape = (f - 0x79) % 14;
            base + shape as u16 + (shape >= 5) as u16 // Metal skips 7x after 6x6.
        }
        0x95..=0x98 => [40, 43, 43, 41][f - 0x95],
        0x99..=0x9c => [80, 80, 81, 81][f - 0x99],
        0xa2 => 103, // R64UI routed through RG32Uint for Metal atomics
        _ => return UNMAPPED,
    };
    let kind = match f {
        0x19..=0x24 | 0x33 | 0x35 | 0x39..=0x3c | 0x51..=0x6c | 0x95..=0x98 | 0xa2 => 2,
        _ => 1,
    };
    let channels = match f {
        0x19..=0x24 | 0x37 | 0x41 | 0x45 | 0x6d..=0x78 | 0x96 | 0x99 | 0x9b => [R, G, B, ONE],
        0x39 => [A, B, G, R],
        0x3a => [B, G, R, ONE],
        0x3b | 0x3c => [B, G, R, A],
        _ => [R, G, B, A],
    };
    Mapping {
        pixel,
        kind,
        channels,
    }
}
static PIXELS: [Mapping; 0xa3] = {
    let mut table = [UNMAPPED; 0xa3];
    let mut f = 1;
    while f < table.len() {
        table[f] = mapping(f);
        f += 1;
    }
    table
};

// Both output pointers are optional. If supplied, each must point to
// four writable bytes. No alignment or lifetime beyond this call is needed.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn nvn_fmt_to_mtl(f: i32, pixel: *mut u32, channels: *mut u8) -> i32 {
    let m = PIXELS.get(f as usize).copied().unwrap_or(UNMAPPED);
    if !pixel.is_null() {
        unsafe { pixel.write_unaligned(u32::from(m.pixel)) }
    }
    if !channels.is_null() {
        unsafe { channels.cast::<[u8; 4]>().write(m.channels) }
    }
    i32::from(m.kind)
}

// Packed channels and RGB uploads are part of the same format contract.
// Packed order is swapped at host/guest boundaries in either direction.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn rb_packed_shift(f: i32) -> i32 {
    match f {
        0x39 => 4,
        0x3a | 0x3b => 10,
        0x3c => 11,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn rgb3_comp_bytes(f: i32) -> i32 {
    match f {
        0x19..=0x1c => 1,
        0x1d..=0x21 => 2,
        0x22..=0x24 => 4,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn rgb3_alpha_bits(f: i32) -> u32 {
    match f {
        0x19 => 0xff,
        0x1a => 0x7f,
        0x1d => 0x3c00,
        0x1e => 0xffff,
        0x1f => 0x7fff,
        0x22 => 1f32.to_bits(),
        _ => 1,
    }
}

// Verify the address arithmetic before touching buffers. As with Metal's
// copy commands the caller guarantees the storage spans the indicated region.
fn valid(bytes: usize, rows: usize, slices: usize, row: usize, image: usize) -> bool {
    if bytes == 0 || rows == 0 || slices == 0 || (rows > 1 && row < bytes) {
        return false;
    }
    let Some(span) = (rows - 1)
        .checked_mul(row)
        .and_then(|n| n.checked_add(bytes))
    else {
        return false;
    };
    (slices == 1 || image >= span)
        && (slices - 1)
            .checked_mul(image)
            .and_then(|n| n.checked_add(span))
            .is_some_and(|n| n <= isize::MAX as usize)
}

#[inline]
unsafe fn swap<const SHIFT: u32>(p: *mut u8, count: usize) {
    for i in 0..count {
        let q = unsafe { p.cast::<u16>().add(i) };
        let v = unsafe { q.read_unaligned() };
        let result = if SHIFT == 4 {
            ((v & 0x0f0f) << 4 | (v & 0xf0f0) >> 4).swap_bytes()
        } else {
            let diff = (v ^ (v >> SHIFT)) & 31;
            v ^ diff ^ (diff << SHIFT)
        };
        unsafe { q.write_unaligned(result) }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn rb_swap_rows(
    p: *mut u8,
    bytes: usize,
    rows: usize,
    slices: usize,
    row: usize,
    image: usize,
    shift: i32,
) {
    if p.is_null() || !valid(bytes, rows, slices, row, image) {
        return;
    }
    for z in 0..slices {
        for y in 0..rows {
            let q = unsafe { p.add(z * image + y * row) };
            unsafe {
                match shift {
                    4 => swap::<4>(q, bytes / 2),
                    10 => swap::<10>(q, bytes / 2),
                    11 => swap::<11>(q, bytes / 2),
                    _ => return,
                }
            }
        }
    }
}

use core::arch::aarch64::*;

// NEON structure loads deinterleave three or four components. Expand from
// right to left, reading each whole block before overwriting its source.
// Narrowing proceeds left to right. Scalar tails never access row padding.
macro_rules! rgb_kernels {
    ($expand:ident,$pack:ident,$t:ty,$ld3:ident,$ld4:ident,$st3:ident,$st4:ident,$dup:ident,$v3:ident,$v4:ident) => {
        #[inline]
        unsafe fn $expand(p: *mut u8, mut n: usize, alpha: u32) {
            const LANES: usize = 16 / size_of::<$t>();
            let ptr = p.cast::<$t>();
            unsafe {
                while n >= LANES {
                    n -= LANES;
                    let rgb = $ld3(ptr.add(3 * n));
                    let rgba = $v4(rgb.0, rgb.1, rgb.2, $dup(alpha as $t));
                    $st4(ptr.add(4 * n), rgba);
                }
                for i in (0..n).rev() {
                    let [r, g, b] = ptr.add(3 * i).cast::<[$t; 3]>().read_unaligned();
                    ptr.add(4 * i)
                        .cast::<[$t; 4]>()
                        .write_unaligned([r, g, b, alpha as $t]);
                }
            }
        }
        #[inline]
        unsafe fn $pack(dst: *mut u8, src: *const u8, n: usize) {
            const LANES: usize = 16 / size_of::<$t>();
            let dst = dst.cast::<$t>();
            let src = src.cast::<$t>();
            unsafe {
                let mut i = 0;
                while i + LANES <= n {
                    let rgba = $ld4(src.add(4 * i));
                    $st3(dst.add(3 * i), $v3(rgba.0, rgba.1, rgba.2));
                    i += LANES;
                }
                for j in i..n {
                    let rgb = src.add(4 * j).cast::<[$t; 3]>().read_unaligned();
                    dst.add(3 * j).cast::<[$t; 3]>().write_unaligned(rgb);
                }
            }
        }
    };
}
rgb_kernels!(
    expand8,
    pack8,
    u8,
    vld3q_u8,
    vld4q_u8,
    vst3q_u8,
    vst4q_u8,
    vdupq_n_u8,
    uint8x16x3_t,
    uint8x16x4_t
);
rgb_kernels!(
    expand16,
    pack16,
    u16,
    vld3q_u16,
    vld4q_u16,
    vst3q_u16,
    vst4q_u16,
    vdupq_n_u16,
    uint16x8x3_t,
    uint16x8x4_t
);
rgb_kernels!(
    expand32,
    pack32,
    u32,
    vld3q_u32,
    vld4q_u32,
    vst3q_u32,
    vst4q_u32,
    vdupq_n_u32,
    uint32x4x3_t,
    uint32x4x4_t
);

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn rgb3_expand_rows(
    p: *mut u8,
    width: usize,
    rows: usize,
    slices: usize,
    row: usize,
    image: usize,
    comp: i32,
    alpha: u32,
) {
    if p.is_null() || !matches!(comp, 1 | 2 | 4) {
        return;
    }
    let Some(bytes) = width.checked_mul(4 * comp as usize) else {
        return;
    };
    if !valid(bytes, rows, slices, row, image) {
        return;
    }
    for z in 0..slices {
        for y in 0..rows {
            let q = unsafe { p.add(z * image + y * row) };
            unsafe {
                match comp {
                    1 => expand8(q, width, alpha),
                    2 => expand16(q, width, alpha),
                    _ => expand32(q, width, alpha),
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn rgb3_pack_rows(
    dst: *mut u8,
    drow: usize,
    dimg: usize,
    src: *const u8,
    srow: usize,
    simg: usize,
    width: usize,
    rows: usize,
    slices: usize,
    comp: i32,
) {
    if dst.is_null() || src.is_null() || !matches!(comp, 1 | 2 | 4) {
        return;
    }
    let Some(bytes) = width.checked_mul(4 * comp as usize) else {
        return;
    };
    if !valid(bytes, rows, slices, srow, simg) || !valid(bytes / 4 * 3, rows, slices, drow, dimg) {
        return;
    }
    for z in 0..slices {
        for y in 0..rows {
            let d = unsafe { dst.add(z * dimg + y * drow) };
            let s = unsafe { src.add(z * simg + y * srow) };
            unsafe {
                match comp {
                    1 => pack8(d, s, width),
                    2 => pack16(d, s, width),
                    _ => pack32(d, s, width),
                }
            }
        }
    }
}
