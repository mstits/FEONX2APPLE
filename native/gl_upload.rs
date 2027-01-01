// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! GL texture storage, compressed transfers and pending mip levels.
//! Byte allocations are handed back to the renderer and freed with free(3).
use std::{mem::offset_of, ptr};

unsafe extern "C" {
    fn calloc(count: usize, len: usize) -> *mut u8;
}

const INVALID_ENUM: u32 = 0x500;
const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const OUT_OF_MEMORY: u32 = 0x505;
const TEX2D: u32 = 0xde1;
const VOLUME: u32 = 0x806f;
const ARRAY: u32 = 0x8c1a;
const CUBE: u32 = 0x8513;
const FACE: u32 = 0x8515;
const BLOCK: u8 = 3;

#[repr(C)]
pub(crate) struct Texture {
    pub(crate) target: u32,
    pub(crate) format: i32,
    pub(crate) made: i32,
    pub(crate) levels: i32,
    pub(crate) storage: i32,
    pub(crate) defined: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Level {
    pub(crate) data: *mut u8,
    pub(crate) pitch: usize,
    pub(crate) size: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Region {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) z: i32,
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) d: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Block {
    pub(crate) bytes: u8,
    pub(crate) bw: u8,
    pub(crate) bh: u8,
    pub(crate) kind: u8,
}

#[repr(C)]
pub(crate) struct Compressed {
    pub(crate) target: u32,
    pub(crate) format: u32,
    pub(crate) level: i32,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) z: i32,
    pub(crate) border: i32,
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) d: i32,
    pub(crate) size: i32,
    pub(crate) data: *const u8,
    pub(crate) sub: i32,
    pub(crate) dims: i32,
    pub(crate) dsa: i32,
    pub(crate) name: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) target: u32,
    pub(crate) face: i32,
    pub(crate) pitch: usize,
    pub(crate) layer: usize,
    pub(crate) copy: *mut u8,
}

fn mip(v: u32, level: i32) -> u32 {
    v.checked_shr(level as u32).unwrap_or_default().max(1)
}

#[unsafe(no_mangle)]
extern "C" fn feo_gl_upload_storage(
    target: u32,
    storage: i32,
    levels: i32,
    format: u32,
    w: i32,
    h: i32,
) -> u32 {
    if !matches!(target, TEX2D | CUBE) {
        return INVALID_OPERATION;
    }
    if levels < 1 || w < 1 || h < 1 || (target == CUBE && w != h) {
        return INVALID_VALUE;
    }
    let maximum = w.max(h).ilog2() + 1;
    if storage != 0 || levels as u32 > maximum {
        return INVALID_OPERATION;
    }
    match format {
        1..=4
        | 0x1903
        | 0x8227
        | 0x1907
        | 0x1908
        | 0x80e1
        | 0x1909
        | 0x1906
        | 0x190a
        | 0x1902
        | 0x84f9 => INVALID_ENUM,
        _ => 0,
    }
}

// Resolve the texture target and validate dimensions before format lookup.
// A return of one is the original unsupported 3D-target diagnostic, not a GL error.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_gl_upload_begin(
    a: &Compressed,
    object_target: u32,
    plan: &mut Plan,
) -> u32 {
    let target = if a.dsa != 0 {
        if object_target != TEX2D {
            return INVALID_OPERATION;
        }
        object_target
    } else {
        a.target
    };
    let cube = (FACE..FACE + 6).contains(&target);
    if a.dims == 3 && target != ARRAY {
        return 1;
    }
    if a.dims == 2 && target != TEX2D && !cube {
        return INVALID_ENUM;
    }
    if !(0..16).contains(&a.level)
        || a.border != 0
        || a.size < 0
        || a.w as u32 > 16384 >> a.level
        || a.h as u32 > 16384 >> a.level
        || a.d as u32 > 2048
    {
        return INVALID_VALUE;
    }
    plan.target = target;
    plan.face = if cube { (target - FACE) as i32 } else { 0 };
    0
}

// Every array layer rounds independently, including a mip smaller than a block.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_gl_upload_layout(
    a: &Compressed,
    block: Block,
    pbo: i32,
    plan: &mut Plan,
) -> u32 {
    if block.kind != BLOCK || block.bw == 0 || block.bh == 0 || block.bytes == 0 {
        return INVALID_ENUM;
    }
    // begin validated all dimensions. Bound the largest image independently
    // of native pointer width before resolving a pixel unpack buffer.
    let pitch = (a.w as usize).div_ceil(block.bw.into()) * usize::from(block.bytes);
    let rows = (a.h as usize).div_ceil(block.bh.into());
    let Some(layer) = pitch.checked_mul(rows) else {
        return INVALID_VALUE;
    };
    let Some(bytes) = layer.checked_mul(a.d as usize) else {
        return INVALID_VALUE;
    };
    if (pbo != 0 || !a.data.is_null()) && bytes != a.size as usize {
        return INVALID_VALUE;
    }
    plan.pitch = pitch;
    plan.layer = layer;
    0
}

impl Region {
    fn fits(self, w: u32, h: u32, d: u32) -> bool {
        let inside = |start: i32, len: i32, max: u32| {
            start >= 0 && len >= 0 && (start as u64 + len as u64 <= u64::from(max))
        };
        inside(self.x, self.w, w) && inside(self.y, self.h, h) && inside(self.z, self.d, d)
    }
}

// Copy the rectangular block rows into an existing level without materializing
// the texture. Defining another mip afterwards must still extend the chain.
unsafe fn patch(l: &mut Level, r: Region, block: Block, src: *const u8, pitch: usize) -> u32 {
    let (bw, bh, b) = (
        usize::from(block.bw),
        usize::from(block.bh),
        usize::from(block.bytes),
    );
    if bw == 0
        || bh == 0
        || b == 0
        || src.is_null()
        || r.d <= 0
        || r.h <= 0
        || r.w <= 0
        || !r.fits(l.width, l.height, l.depth)
    {
        return INVALID_VALUE;
    }
    let rows = (r.h as usize).div_ceil(bh);
    let bytes = (r.w as usize).div_ceil(bw) * b;
    let x = r.x as usize / bw * b;
    let y = r.y as usize / bh;
    let height = (l.height as usize).div_ceil(bh);
    let Some(layer) = l.pitch.checked_mul(height) else {
        return INVALID_VALUE;
    };
    if bytes > pitch
        || x + bytes > l.pitch
        || y + rows > height
        || layer
            .checked_mul(l.depth as usize)
            .is_none_or(|n| n > l.size || n > isize::MAX as usize)
        || pitch
            .checked_mul(rows)
            .and_then(|v| v.checked_mul(r.d as usize))
            .is_none_or(|n| n > isize::MAX as usize)
    {
        return INVALID_VALUE;
    }
    if l.data.is_null() {
        // SAFETY: this allocation remains owned by level_t after the call.
        l.data = unsafe { calloc(1, l.size) };
        if l.data.is_null() {
            return OUT_OF_MEMORY;
        }
    }
    let start = r.z as usize * layer + y * l.pitch + x;
    for z in 0..r.d as usize {
        for row in 0..rows {
            // SAFETY: the producer resolved the source span or allocated the
            // converted rows. The destination span was bounded by l.size.
            unsafe {
                let from = src.add((z * rows + row) * pitch);
                let to = l.data.add(start + z * layer + row * l.pitch);
                ptr::copy(from, to, bytes);
            }
        }
    }
    0
}

// A 2D subimage patches only an existing pending allocation. A volume/array
// may lazily allocate one if its dimensions match the current mip.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_gl_upload_pending(
    t: &Texture,
    l: &mut Level,
    level: i32,
    r: Region,
    block: Block,
    src: *const u8,
    pitch: usize,
    volume: i32,
) -> u32 {
    if block.kind == BLOCK {
        return 1;
    }
    if volume != 0 {
        let depth = if t.target == VOLUME {
            mip(t.depth, level)
        } else {
            t.depth
        };
        if l.width != mip(t.width, level) || l.height != mip(t.height, level) || l.depth != depth {
            return 1;
        }
    } else if l.data.is_null() {
        return 1;
    }
    if !r.fits(l.width, l.height, l.depth) {
        return 1;
    }
    unsafe { patch(l, r, block, src, pitch) }
}

// Results 0, 1 and 2 respectively mean complete, define a level, or upload to
// the Metal object. Higher values are GL errors. The bridge owns all objects.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_gl_upload_finish(
    a: &Compressed,
    t: &Texture,
    level: &mut Level,
    f: i32,
    block: Block,
    data: *const u8,
    plan: &mut Plan,
) -> u32 {
    let w = mip(t.width, a.level);
    let h = mip(t.height, a.level);
    if a.sub == 0 {
        if t.storage != 0
            || (a.level != 0
                && (t.made != 0 || t.defined != 0)
                && (t.depth != a.d as u32 || t.format != f || w != a.w as u32 || h != a.h as u32))
        {
            return INVALID_OPERATION;
        }
        if !data.is_null() && a.size > 0 {
            // SAFETY: layout validated the exact byte count and the bridge
            // resolved any pixel unpack buffer. tex_image takes ownership.
            unsafe {
                plan.copy = calloc(1, a.size as usize);
                if plan.copy.is_null() {
                    return OUT_OF_MEMORY;
                }
                ptr::copy_nonoverlapping(data, plan.copy, a.size as usize);
            }
        }
        return 1;
    }
    let have = if t.storage != 0 {
        a.level < t.storage
    } else {
        (t.defined >> a.level) & 1 != 0 || level.width != 0 || (t.made != 0 && a.level < t.levels)
    };
    if t.format != f || !have {
        return INVALID_OPERATION;
    }
    let r = Region {
        x: a.x,
        y: a.y,
        z: a.z,
        w: a.w,
        h: a.h,
        d: a.d,
    };
    let layers = if plan.target == ARRAY { t.depth } else { 1 };
    if !r.fits(w, h, layers) {
        return INVALID_VALUE;
    }
    let aligned = |start: i32, n: i32, total: u32, unit: u8| {
        let u = i32::from(unit);
        start % u == 0 && (n % u == 0 || start as u32 + n as u32 == total)
    };
    if !aligned(r.x, r.w, w, block.bw) || !aligned(r.y, r.h, h, block.bh) {
        return INVALID_OPERATION;
    }
    if r.w == 0 || r.h == 0 || r.d == 0 {
        return 0;
    }
    if data.is_null() {
        return INVALID_VALUE;
    }
    if t.made == 0 && t.storage == 0 && level.width == w && level.height == h {
        return unsafe { patch(level, r, block, data, plan.pitch) };
    }
    2
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Clear {
    pub(crate) data: *mut u8,
    pub(crate) pitch: usize,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) slices: u32,
    pub(crate) layers: u32,
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_gl_upload_clear(
    t: &Texture,
    level: i32,
    bytes: u32,
    one: *const u8,
    out: *mut Clear,
) -> u32 {
    let w = mip(t.width, level);
    let h = if t.target == CUBE {
        w
    } else {
        mip(t.height, level)
    };
    let slices = if t.target == VOLUME {
        mip(t.depth, level)
    } else {
        1
    };
    let layers = match t.target {
        ARRAY => t.depth,
        CUBE => 6,
        _ => 1,
    };
    if !(1..=16).contains(&bytes) {
        return INVALID_OPERATION;
    }
    let pitch = w as usize * bytes as usize;
    let Some(len) = pitch
        .checked_mul(h as usize)
        .filter(|&n| n <= isize::MAX as usize)
    else {
        return OUT_OF_MEMORY;
    };
    // SAFETY: the bridge supplies one converted texel. Each doubling copies
    // initialized bytes into the remaining non-overlapping allocation.
    unsafe {
        let data = calloc(1, len);
        if data.is_null() {
            return OUT_OF_MEMORY;
        }
        let mut ready = bytes as usize;
        ptr::copy_nonoverlapping(one, data, ready);
        while ready < len {
            let n = ready.min(len - ready);
            ptr::copy_nonoverlapping(data, data.add(ready), n);
            ready += n;
        }
        out.write(Clear {
            data,
            pitch,
            w,
            h,
            slices,
            layers,
        });
    }
    0
}

const _: () = {
    assert!(size_of::<Texture>() == 36 && size_of::<Level>() == 40);
    assert!(offset_of!(Level, width) == 24 && size_of::<Region>() == 24);
    assert!(size_of::<Compressed>() == 72 && offset_of!(Compressed, data) == 48);
    assert!(size_of::<Plan>() == 32 && size_of::<Clear>() == 32);
};
