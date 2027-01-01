// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! OpenGL image copies and readback. The caller snapshots Metal object
//! metadata, then records a blit or compute pass using the returned layout.
//! Host row conversion runs only after the staging buffer has completed.
use std::{arch::aarch64::*, ffi::c_void, mem::offset_of, ptr};

const INVALID_ENUM: u32 = 0x500;
const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const OUT_OF_MEMORY: u32 = 0x505;
const VOLUME: u32 = 0x806f;
const CUBE: u32 = 0x8513;
const CUBE_FACE: u32 = 0x8515;
const ARRAY: u32 = 0x8c1a;
const RGBA: u32 = 0x1908;
const COLOR: u8 = 0;
const BLOCK: u8 = 3;

#[repr(C)]
struct Image {
    name: u32,
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
}

#[repr(C)]
struct Request {
    src: Image,
    dst: Image,
    width: i32,
    height: i32,
    depth: i32,
}

#[repr(C)]
struct Format {
    bw: u8,
    bh: u8,
    bytes: u8,
    kind: u8,
}

impl Format {
    fn blocks(&self, width: usize, height: usize) -> Option<(usize, usize)> {
        (self.bw != 0 && self.bh != 0 && self.bytes != 0).then(|| {
            (
                width.div_ceil(self.bw.into()),
                height.div_ceil(self.bh.into()),
            )
        })
    }
}

#[repr(C)]
struct Surface {
    layers: usize,
    samples: usize,
    pixel_format: usize,
    width: u32,
    height: u32,
    depth: u32,
    format: Format,
}

fn mip(size: u32, level: i32) -> u32 {
    size.checked_shr(level as u32).unwrap_or_default().max(1)
}

// Compressed copies may include the final partial block of a mip, but
// neither the origin nor an interior edge can cut through a block.
fn dimension(size: u32, origin: i32, requested: usize, block: u8) -> Option<usize> {
    let block = usize::from(block);
    let start = usize::try_from(origin).ok()?;
    let available = (size as usize).checked_sub(start)?;
    if block == 0 || !start.is_multiple_of(block) || requested > available.next_multiple_of(block) {
        return None;
    }
    let length = requested.min(available);
    (length != 0 && (length == available || length.is_multiple_of(block))).then_some(length)
}

#[repr(C)]
struct Size {
    width: usize,
    height: usize,
    depth: usize,
}

impl Surface {
    fn extent(&self, image: &Image, w: usize, h: usize, d: usize) -> Option<Size> {
        let level = image.level;
        if !(0..32).contains(&level) {
            return None;
        }
        let depth = match image.target {
            VOLUME => mip(self.depth, level) as usize,
            CUBE => 6,
            _ => self.layers,
        };
        if usize::try_from(image.z).ok()?.checked_add(d)? > depth {
            return None;
        }
        Some(Size {
            width: dimension(mip(self.width, level), image.x, w, self.format.bw)?,
            height: dimension(mip(self.height, level), image.y, h, self.format.bh)?,
            depth: 1,
        })
    }
}

#[repr(C)]
struct CopyPlan {
    source: Size,
    destination: Size,
    pitch: usize,
    image_bytes: usize,
    layers: i32,
    src_volume: i32,
    dst_volume: i32,
    staged: i32,
}

fn copy_plan(r: &Request, src: &Surface, dst: &Surface) -> Result<CopyPlan, u32> {
    if r.width <= 0 || r.height <= 0 || r.depth <= 0 {
        return Err(INVALID_VALUE);
    }
    let staged = src.pixel_format != dst.pixel_format;
    let block_copy = matches!(
        (src.format.kind, dst.format.kind),
        (BLOCK, COLOR) | (COLOR, BLOCK)
    );
    if (staged && (!block_copy || src.format.bytes != dst.format.bytes))
        || src.samples != dst.samples
    {
        return Err(INVALID_OPERATION);
    }
    let (w, h, d) = (r.width as usize, r.height as usize, r.depth as usize);
    let (bw, bh) = src.format.blocks(w, h).ok_or(INVALID_VALUE)?;
    let (dw, dh) = if block_copy {
        (
            bw * usize::from(dst.format.bw),
            bh * usize::from(dst.format.bh),
        )
    } else {
        (w, h)
    };
    let mut source = src.extent(&r.src, w, h, d).ok_or(INVALID_VALUE)?;
    let destination = dst.extent(&r.dst, dw, dh, d).ok_or(INVALID_VALUE)?;
    if !staged && (source.width != destination.width || source.height != destination.height) {
        return Err(INVALID_VALUE);
    }
    let pitch = bw * usize::from(src.format.bytes);
    let image_bytes = pitch.checked_mul(bh).ok_or(OUT_OF_MEMORY)?;
    // arena_alloc rounds to 256 bytes and accepts a 32-bit Metal length.
    if staged && image_bytes > (u32::MAX - 255) as usize {
        return Err(OUT_OF_MEMORY);
    }
    let src_volume = r.src.target == VOLUME;
    let dst_volume = r.dst.target == VOLUME;
    let layers = if src_volume && dst_volume && !staged {
        source.depth = d;
        1
    } else {
        r.depth
    };
    Ok(CopyPlan {
        source,
        destination,
        pitch,
        image_bytes,
        layers,
        src_volume: src_volume.into(),
        dst_volume: dst_volume.into(),
        staged: staged.into(),
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_transfer_copy(
    r: &Request,
    src: &Surface,
    dst: &Surface,
    plan: *mut CopyPlan,
) -> u32 {
    match copy_plan(r, src, dst) {
        Ok(result) => {
            // SAFETY: the bridge passes a fresh, correctly sized output record.
            unsafe { plan.write(result) };
            0
        }
        Err(error) => error,
    }
}

#[repr(C)]
struct Slice {
    target: u32,
    level: i32,
    dest_x: i32,
    dest_y: i32,
    dest_z: i32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn clip(src: &mut i32, dst: &mut i32, len: &mut i32, from: u32, to: u32) {
    // Use wider arithmetic so an origin near INT_MIN cannot wrap around
    // and move a copy to the opposite edge of the destination.
    let cut = (-i64::from(*src)).max(0);
    let start = i64::from(*dst) + cut;
    *src = (*src).max(0);
    *len = (i64::from(*len) - cut)
        .min(i64::from(from) - i64::from(*src))
        .min(i64::from(to) - start)
        .max(0) as i32;
    if *len != 0 {
        *dst = start as i32;
    }
}

// The renderer validates arguments before making the texture. After acquiring
// it, intersect the read rectangle with the selected source and target mips.
#[unsafe(no_mangle)]
extern "C" fn feo_gl_transfer_clip(
    a: &mut Slice,
    sw: u32,
    sh: u32,
    sl: i32,
    tw: u32,
    th: u32,
    td: u32,
) -> i32 {
    let depth = match a.target {
        VOLUME => mip(td, a.level),
        ARRAY => td,
        _ => 1,
    };
    if a.dest_z as u32 >= depth {
        return -1;
    }
    clip(
        &mut a.x,
        &mut a.dest_x,
        &mut a.width,
        mip(sw, sl),
        mip(tw, a.level),
    );
    clip(
        &mut a.y,
        &mut a.dest_y,
        &mut a.height,
        mip(sh, sl),
        mip(th, a.level),
    );
    i32::from(a.width > 0 && a.height > 0)
}

#[repr(C)]
struct Texture {
    width: u32,
    height: u32,
    depth: u32,
    levels: i32,
    storage: i32,
    defined: u32,
    internal: i32,
    format: Format,
}

impl Texture {
    fn dimensions(&self, target: u32, level: i32) -> (u32, u32, u32) {
        let d = match target {
            VOLUME => mip(self.depth, level),
            ARRAY => self.depth,
            _ => 1,
        };
        (mip(self.width, level), mip(self.height, level), d)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_transfer_level(
    t: &Texture,
    target: u32,
    level: i32,
    param: u32,
    value: *mut i32,
) -> u32 {
    if !(0..16).contains(&level) {
        return INVALID_VALUE;
    }
    let defined = t.format.bytes != 0
        && (level < t.levels || level < t.storage || t.defined & (1 << level) != 0);
    let (w, h, d) = if defined {
        t.dimensions(target, level)
    } else {
        (0, 0, 0)
    };
    let compressed = defined && t.format.kind == BLOCK;
    let result = match param {
        0x1000 => w as i32,
        0x1001 => h as i32,
        0x8071 => d as i32,
        0x1003 => {
            if defined {
                t.internal
            } else {
                RGBA as i32
            }
        }
        0x86a1 => i32::from(compressed),
        0x86a0 => {
            if !compressed {
                return INVALID_OPERATION;
            }
            let Some((bw, bh)) = t.format.blocks(w as usize, h as usize) else {
                return INVALID_OPERATION;
            };
            (bw as u32)
                .wrapping_mul(bh as u32)
                .wrapping_mul(t.format.bytes.into())
                .wrapping_mul(d) as i32
        }
        _ => return INVALID_ENUM,
    };
    // SAFETY: successful queries write one guest GLint, with no alignment promise.
    unsafe { value.write_unaligned(result) };
    0
}

#[repr(C)]
struct Compressed {
    width: u32,
    height: u32,
    face: usize,
    layers: usize,
    pitch: usize,
    image: usize,
    length: usize,
    offset: usize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_transfer_compressed(
    t: &Texture,
    target: u32,
    level: i32,
    offset: usize,
    capacity: usize,
    out: *mut Compressed,
) -> u32 {
    let (width, height, _) = t.dimensions(target, level);
    let Some((bw, bh)) = t.format.blocks(width as usize, height as usize) else {
        return INVALID_OPERATION;
    };
    let pitch = bw * usize::from(t.format.bytes);
    let Some(image) = pitch.checked_mul(bh) else {
        return OUT_OF_MEMORY;
    };
    let layers = if target == ARRAY { t.depth as usize } else { 1 };
    let Some(length) = image
        .checked_mul(layers)
        .filter(|&n| n <= isize::MAX as usize)
    else {
        return OUT_OF_MEMORY;
    };
    if offset > capacity || length > capacity - offset {
        return INVALID_OPERATION;
    }
    let face = if (CUBE_FACE..CUBE_FACE + 6).contains(&target) {
        (target - CUBE_FACE) as usize
    } else {
        0
    };
    // SAFETY: the caller supplies a dedicated stack result.
    unsafe {
        out.write(Compressed {
            width,
            height,
            face,
            layers,
            pitch,
            image,
            length,
            offset,
        })
    };
    0
}

#[repr(C)]
struct Read {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    format: u32,
    ty: u32,
    data: *mut c_void,
    target: u32,
    level: i32,
}

const LINEAR: u32 = 0;
const BGRA: u32 = 1;
const DECOMPRESS: u32 = 2;
const DIRECT: u32 = 3;

#[repr(C)]
struct ReadLayout {
    pitch: usize,
    stride: usize,
    length: usize,
    offset: usize,
    mode: u32,
    rows: u32,
}

fn read_layout(
    r: &Read,
    pixel_format: usize,
    image_2d: i32,
    align: i32,
    pbo: i32,
    capacity: usize,
) -> Result<ReadLayout, u32> {
    // MTLPixelFormat values are asserted against the SDK by the adapter.
    let (bytes, mut mode) = match (r.format, r.ty, pixel_format) {
        (RGBA, 0x1401, 70 | 71) => (4, LINEAR),
        (RGBA, 0x1401, 80) => (4, BGRA),
        (RGBA, 0x1401, 130 | 132 | 134 | 140) if image_2d != 0 => (4, DECOMPRESS),
        (RGBA, 0x140b, 115) => (8, LINEAR),
        (RGBA, 0x1406, 125) => (16, LINEAR),
        (0x8d94, 0x1403, 23) => (2, LINEAR),
        (0x8228, 0x1405, 103) => (8, LINEAR),
        (0x8d99, 0x1405, 123) => (16, LINEAR),
        _ => return Err(INVALID_ENUM),
    };
    if !matches!(align, 1 | 2 | 4 | 8) || r.width <= 0 || r.height <= 0 {
        return Err(INVALID_VALUE);
    }
    let rows = r.height as usize;
    let pitch = r.width as usize * bytes;
    let stride = pitch.next_multiple_of(align as usize);
    let invalid_length = if pbo == 0 {
        OUT_OF_MEMORY
    } else {
        INVALID_OPERATION
    };
    let span = (rows - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(pitch))
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or(invalid_length)?;
    let mut offset = 0;
    if pbo != 0 {
        offset = r.data as usize;
        if pbo < 0 || offset > capacity || span > capacity - offset {
            return Err(INVALID_OPERATION);
        }
        if mode == LINEAR && stride == pitch {
            mode = DIRECT;
        }
    }
    Ok(ReadLayout {
        pitch,
        stride,
        length: pitch * rows,
        offset,
        mode,
        rows: rows as u32,
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_transfer_read(
    r: &Read,
    pixel_format: usize,
    image_2d: i32,
    align: i32,
    pbo: i32,
    capacity: usize,
    out: *mut ReadLayout,
) -> u32 {
    match read_layout(r, pixel_format, image_2d, align, pbo, capacity) {
        Ok(layout) => {
            // SAFETY: the caller supplies storage for one layout.
            unsafe { out.write(layout) };
            0
        }
        Err(error) => error,
    }
}

// SAFETY: each row contains whole 4-byte pixels. Reads and writes may be
// unaligned. NEON is available on every supported Apple silicon CPU.
unsafe fn swizzle(src: *const u8, dst: *mut u8, bytes: usize) {
    const CHANNELS: [u8; 16] = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
    unsafe {
        let channels = vld1q_u8(CHANNELS.as_ptr());
        let vector_end = bytes & !15;
        for x in (0..vector_end).step_by(16) {
            let pixels = vld1q_u8(src.add(x));
            vst1q_u8(dst.add(x), vqtbl1q_u8(pixels, channels));
        }
        for x in (vector_end..bytes).step_by(4) {
            let [b, g, r, a] = src.add(x).cast::<[u8; 4]>().read();
            dst.add(x).cast::<[u8; 4]>().write([r, g, b, a]);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gl_transfer_pixels(p: &ReadLayout, src: *const u8, dst: *mut u8) -> u32 {
    if src.is_null() || dst.is_null() {
        return INVALID_OPERATION;
    }
    // SAFETY: p was produced by read_layout. Metal supplied p.length bytes in
    // a fresh staging allocation. The guest GL destination or checked pixel
    // buffer spans the last active row. Padding is left untouched.
    unsafe {
        let dst = dst.add(p.offset);
        if p.mode != BGRA && p.stride == p.pitch {
            ptr::copy_nonoverlapping(src, dst, p.length);
        } else {
            for row in 0..p.rows as usize {
                let d = dst.add(row * p.stride);
                let s = src.add(row * p.pitch);
                if p.mode == BGRA {
                    swizzle(s, d, p.pitch)
                } else {
                    ptr::copy_nonoverlapping(s, d, p.pitch)
                }
            }
        }
    }
    0
}

const _: () = {
    assert!(size_of::<Request>() == 60 && offset_of!(Request, width) == 48);
    assert!(size_of::<Surface>() == 40 && offset_of!(Surface, format) == 36);
    assert!(size_of::<CopyPlan>() == 80 && offset_of!(CopyPlan, pitch) == 48);
    assert!(size_of::<Slice>() == 36 && size_of::<Texture>() == 32);
    assert!(size_of::<Compressed>() == 56);
    assert!(size_of::<Read>() == 40 && offset_of!(Read, data) == 24);
    assert!(size_of::<ReadLayout>() == 40 && offset_of!(ReadLayout, rows) == 36);
};
