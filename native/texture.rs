// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
//! NVN block-linear texture transfers for Metal staging.
//!
//! The C entry points match nvn_deswizzle.h. Callers supply a valid descriptor,
//! initialized input, writable output and nonoverlapping storage of the lengths
//! described by that header. The ABI has no allocation lengths. We check level,
//! layer, region, stride, address overflow and overlap before copying data.
//! No allocation or locking on the transfer path.

use crate::layout::{TexDesc, g_nvn_fmt_lut, level_info};
use core::{ffi::c_void, ptr};

#[path = "metal.rs"]
mod metal;

#[derive(Clone, Copy)]
pub(crate) struct Grid {
    th: u32,
    td: u32,
    block: usize,
    line: usize,
    plane: usize,
    order2: bool,
}

impl Grid {
    pub(crate) fn new(gobs: usize, height: usize, th: u32, td: u32, order2: bool) -> Option<Self> {
        // Four bits each in a packaged layout.
        if th > 15 || td > 15 {
            return None;
        }
        let block = 512usize << (th + td);
        let line = block.checked_mul(gobs)?;
        let plane = line.checked_mul(height.div_ceil(8 << th))?;
        Some(Self {
            th,
            td,
            block,
            line,
            plane,
            order2,
        })
    }

    #[inline]
    pub(crate) fn slice(self, z: usize) -> usize {
        (z >> self.td) * self.plane + ((z & ((1 << self.td) - 1)) << (9 + self.th))
    }

    #[inline]
    pub(crate) fn row(self, y: usize) -> usize {
        let inner = if self.order2 {
            (y & 3) << 4
        } else {
            ((y & 2) << 5) | ((y & 1) << 4)
        };
        (y >> (3 + self.th)) * self.line
            + (((y >> 3) & ((1 << self.th) - 1)) << 9)
            + ((y & 4) << 5)
            + inner
    }

    #[inline]
    pub(crate) fn col(self, x: usize) -> usize {
        (x >> 6) * self.block + ((x & 32) << 3) + ((x & 16) << (1 + self.order2 as u32)) + (x & 15)
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_bl_offset(
    x: u32,
    y: u32,
    z: u32,
    row_bytes: u32,
    rows: u32,
    th: u32,
    td: u32,
    order: i32,
) -> u64 {
    let Some(grid) = Grid::new(
        row_bytes.div_ceil(64) as usize,
        rows as usize,
        th,
        td,
        order != 0,
    ) else {
        return u64::MAX;
    };
    // This ABI returns an offset only. Reject nonsensical coordinates whose
    // arithmetic could overflow even if they weren't used for a transfer.
    if x >= row_bytes || y >= rows || grid.plane.checked_mul((z as usize >> td) + 1).is_none() {
        return u64::MAX;
    }
    (grid.slice(z as usize) + grid.row(y as usize) + grid.col(x as usize)) as u64
}

struct Level {
    grid: Grid,
    base: usize,
    size: [usize; 3],
    bpb: usize,
    volume: bool,
    layers: u32,
    layer_stride: usize,
    occupied: usize,
}

impl Level {
    // Some sparse texture paths pass the hypothetical base of a whole
    // texture preceding the actual allocation by a layer offset. Only the
    // resulting level pointer, never that hypothetical base, can be read.
    fn storage(&self, src: *const u8, at: usize) -> Option<*mut u8> {
        let skip = self.base.checked_sub(at)?;
        src.addr().checked_add(skip)?.checked_add(self.occupied)?;
        let start = src.wrapping_add(skip);
        (!src.is_null() && !start.is_null()).then_some(start.cast_mut())
    }

    unsafe fn get(desc: *const TexDesc, level: u32, layer: u32) -> Option<Self> {
        if desc.is_null() {
            return None;
        }
        // Snapshot the packed descriptor instead of borrowing caller memory.
        let d = &unsafe { desc.read_unaligned() };
        if matches!(d.target, 5 | 6 | 10)
            || d.flags & 0x50 != 0
            || d.samples > 1
            || d.levels > 32
            || level >= d.levels.max(1)
        {
            return None;
        }
        let fmt = g_nvn_fmt_lut.get(d.format as usize)?;
        let bpb = fmt.bpb as usize;
        if bpb == 0 {
            return None;
        }
        let mip = |side: u32| (side >> level).max(1) as usize;
        let width = mip(d.width).div_ceil(fmt.bw as usize) * bpb;
        let rows = if matches!(d.target, 0 | 3) {
            1
        } else {
            mip(d.height).div_ceil(fmt.bh as usize)
        };
        let slices = if d.target == 2 { mip(d.depth) } else { 1 };
        if width > u32::MAX as usize {
            return None;
        }
        let (layout, gobs, th, td, offset) = level_info(d, level)?;
        if layer >= layout.layers {
            return None;
        }
        let offset = offset as usize;
        let gobs = gobs as usize;
        let grid = Grid::new(gobs.max(width.div_ceil(64)), rows, th, td, d.gob_order != 0)?;
        let bytes = grid.plane.checked_mul(slices.div_ceil(1 << td))?;
        let stride = layout.layer_size as usize;
        let base = stride.checked_mul(layer as usize)?.checked_add(offset)?;
        if offset.checked_add(bytes)? > stride
            || base.checked_add(bytes)? > (layout.size as usize).min(isize::MAX as usize)
        {
            return None;
        }
        Some(Self {
            grid,
            base,
            size: [width, rows, slices],
            bpb,
            volume: d.target == 2,
            layers: layout.layers,
            layer_stride: stride,
            occupied: bytes,
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_geom(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    width: *mut u32,
    rows: *mut u32,
    slices: *mut u32,
    base: *mut u64,
    th: *mut u32,
    td: *mut u32,
    bpb: *mut u32,
) -> i32 {
    let Some(l) = (unsafe { Level::get(d, level, layer) }) else {
        return -1;
    };
    if base.is_null()
        || [width, rows, slices, th, td, bpb]
            .iter()
            .any(|p| p.is_null())
    {
        return -1;
    }
    unsafe {
        width.write_unaligned(l.size[0] as u32);
        rows.write_unaligned(l.size[1] as u32);
        slices.write_unaligned(l.size[2] as u32);
        base.write_unaligned(l.base as u64);
        th.write_unaligned(l.grid.th);
        td.write_unaligned(l.grid.td);
        bpb.write_unaligned(l.bpb as u32);
    }
    0
}

// Use unaligned 16-byte transfers. LLVM lowers each complete segment to one
// arm64 vector load and store without assuming alignment of either buffer.
#[inline(always)]
unsafe fn segment<const READ: bool>(bl: *mut u8, lin: *mut u8, n: usize) {
    unsafe {
        if READ {
            ptr::copy_nonoverlapping(bl, lin, n)
        } else {
            ptr::copy_nonoverlapping(lin, bl, n)
        }
    }
}

// A GOB is 64 bytes by eight block rows. Transfer all eight rows together so
// each 512-byte GOB is consumed before moving to the next strided column.
#[inline(always)]
unsafe fn gob<const READ: bool, const ORDER2: bool>(bl: *mut u8, lin: *mut u8, pitch: usize) {
    for y in 0..8 {
        let row = if ORDER2 {
            (y & 3) * 16 + (y >> 2) * 128
        } else {
            (y & 1) * 16 + (y >> 1) * 64
        };
        let gap = if ORDER2 { 64 } else { 32 };
        unsafe {
            let a = bl.add(row);
            let b = lin.add(y * pitch);
            segment::<READ>(a, b, 16);
            segment::<READ>(a.add(gap), b.add(16), 16);
            segment::<READ>(a.add(256), b.add(32), 16);
            segment::<READ>(a.add(256 + gap), b.add(48), 16);
        }
    }
}

// Avoid small dynamic memcpy calls on every row of an odd-width texture.
// Overlap is only between successive writes of identical bytes in the same
// destination, never between source and destination.
#[inline(always)]
unsafe fn clipped<const READ: bool>(bl: *mut u8, lin: *mut u8, n: usize) {
    unsafe {
        if n >= 8 {
            segment::<READ>(bl, lin, 8);
            segment::<READ>(bl.add(n - 8), lin.add(n - 8), 8)
        } else if n >= 4 {
            segment::<READ>(bl, lin, 4);
            segment::<READ>(bl.add(n - 4), lin.add(n - 4), 4)
        } else if n >= 2 {
            segment::<READ>(bl, lin, 2);
            segment::<READ>(bl.add(n - 2), lin.add(n - 2), 2)
        } else {
            segment::<READ>(bl, lin, 1)
        }
    }
}

// Clipped borders, arbitrary byte coordinates and incomplete GOB rows.
#[inline]
pub(crate) unsafe fn edge<const READ: bool>(
    grid: Grid,
    bl: *mut u8,
    lin: *mut u8,
    x: usize,
    bytes: usize,
) {
    let head = ((16 - (x & 15)) & 15).min(bytes);
    unsafe {
        if head != 0 {
            clipped::<READ>(bl.add(grid.col(x)), lin, head)
        }
        let end = bytes - ((bytes - head) & 15);
        let mut i = head;
        while i < end {
            segment::<READ>(bl.add(grid.col(x + i)), lin.add(i), 16);
            i += 16;
        }
        if end < bytes {
            clipped::<READ>(bl.add(grid.col(x + end)), lin.add(end), bytes - end)
        }
    }
}

// A single row or slice may have zero stride. Disallow overlapping
// outputs when there is more than one row/slice and reject aliases before
// calling copy_nonoverlapping. Actual backing lengths remain an ABI contract.
fn separate(
    bl: *const u8,
    extent: usize,
    lin: *const u8,
    [width, rows, slices]: [usize; 3],
    pitch: usize,
    image: usize,
) -> bool {
    if bl.is_null() || lin.is_null() || (rows > 1 && pitch < width) {
        return false;
    }
    let Some(span) = (rows - 1)
        .checked_mul(pitch)
        .and_then(|n| n.checked_add(width))
    else {
        return false;
    };
    if slices > 1 && image < span {
        return false;
    }
    let Some(bytes) = (slices - 1)
        .checked_mul(image)
        .and_then(|n| n.checked_add(span))
    else {
        return false;
    };
    let Some(end) = lin.addr().checked_add(bytes) else {
        return false;
    };
    let Some(limit) = bl.addr().checked_add(extent) else {
        return false;
    };
    bytes <= isize::MAX as usize && (limit <= lin.addr() || end <= bl.addr())
}

struct Transfer {
    grid: Grid,
    bl: *mut u8,
    extent: usize,
    lin: *mut u8,
    pitch: usize,
    image: usize,
}

impl Transfer {
    unsafe fn run<const READ: bool>(&self, [x, y, z]: [usize; 3], size: [usize; 3]) -> i32 {
        let [width, rows, slices] = size;
        if size.contains(&0) {
            return 0;
        }
        if !separate(self.bl, self.extent, self.lin, size, self.pitch, self.image) {
            return -1;
        }
        let g = self.grid;
        let left = ((64 - (x & 63)) & 63).min(width);
        let right = width - ((width - left) & 63);
        for k in 0..slices {
            // The validated level or tile bounds contain the complete region.
            unsafe {
                let bl = self.bl.add(g.slice(z + k));
                let lin = self.lin.add(k * self.image);
                let mut j = 0;
                while j < rows {
                    let src = bl.add(g.row(y + j));
                    let dst = lin.add(j * self.pitch);
                    if (y + j) & 7 == 0 && rows - j >= 8 && right > left {
                        let mut i = left;
                        while i < right {
                            let a = src.add(((x + i) >> 6) * g.block);
                            let b = dst.add(i);
                            if g.order2 {
                                gob::<READ, true>(a, b, self.pitch)
                            } else {
                                gob::<READ, false>(a, b, self.pitch)
                            }
                            i += 64;
                        }
                        if left != 0 || right < width {
                            for r in 0..8 {
                                let a = src.add(g.row(r));
                                let b = dst.add(r * self.pitch);
                                if left != 0 {
                                    edge::<READ>(g, a, b, x, left);
                                }
                                edge::<READ>(g, a, b.add(right), x + right, width - right);
                            }
                        }
                        j += 8;
                    } else {
                        edge::<READ>(g, src, dst, x, width);
                        j += 1;
                    }
                }
            }
        }
        0
    }
}

unsafe fn whole<const READ: bool>(
    l: Level,
    bl: *mut u8,
    at: usize,
    lin: *mut u8,
    pitch: usize,
) -> i32 {
    if pitch < l.size[0] {
        return -1;
    }
    let Some(bl) = l.storage(bl, at) else {
        return -1;
    };
    let Some(image) = pitch.checked_mul(l.size[1]) else {
        return -1;
    };
    let copy = Transfer {
        grid: l.grid,
        bl,
        extent: l.occupied,
        lin,
        pitch,
        image,
    };
    unsafe { copy.run::<READ>([0; 3], l.size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_from(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    src: *const u8,
    at: u64,
    dst: *mut u8,
    pitch: usize,
) -> i32 {
    let Some(l) = (unsafe { Level::get(d, level, layer) }) else {
        return -1;
    };
    unsafe { whole::<true>(l, src.cast_mut(), at as usize, dst, pitch) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    src: *const u8,
    dst: *mut u8,
    pitch: usize,
) -> i32 {
    unsafe { nvn_deswizzle_from(d, level, layer, src, 0, dst, pitch) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_swizzle(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    src: *const u8,
    pitch: usize,
    dst: *mut u8,
) -> i32 {
    let Some(l) = (unsafe { Level::get(d, level, layer) }) else {
        return -1;
    };
    unsafe { whole::<false>(l, dst, 0, src.cast_mut(), pitch) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_region(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    src: *const u8,
    x: u32,
    y: u32,
    z: u32,
    wb: u32,
    hb: u32,
    nz: u32,
    dst: *mut u8,
    pitch: usize,
    image: usize,
) -> i32 {
    let Some(l) = (unsafe { Level::get(d, level, layer) }) else {
        return -1;
    };
    let start = [x as usize, y as usize, z as usize];
    let size = [wb as usize, hb as usize, nz as usize];
    if src.is_null()
        || (0..3).any(|i| start[i] + size[i] > l.size[i])
        || (hb > 1 && pitch < size[0])
    {
        return -1;
    }
    let Some(bl) = l.storage(src, 0) else {
        return -1;
    };
    let copy = Transfer {
        grid: l.grid,
        bl,
        extent: l.occupied,
        lin: dst,
        pitch,
        image,
    };
    unsafe { copy.run::<true>(start, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_pick(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    src: *const u8,
    step: u32,
    dst: *mut u8,
    nx: u32,
    ny: u32,
) -> i32 {
    let Some(l) = (unsafe { Level::get(d, level, layer) }) else {
        return -1;
    };
    if step == 0 || l.size[2] != 1 || !l.bpb.is_power_of_two() || l.bpb > 16 {
        return -1;
    }
    if nx == 0 || ny == 0 {
        return 0;
    }
    let (nx, ny, step) = (nx as usize, ny as usize, step as usize);
    let pitch = nx * l.bpb;
    let Some(bl) = l.storage(src, 0) else {
        return -1;
    };
    if !separate(bl, l.occupied, dst, [pitch, ny, 1], pitch, 0) {
        return -1;
    }

    // Dense samples share 64-byte GOB rows. At half a row or more per
    // step, use narrower strips to reuse their pages across rows. Split
    // only when there are at least two full strips.
    let mut offsets = [0; 64];
    let span = if step * l.bpb >= 32 && nx >= 32 {
        16
    } else {
        offsets.len()
    };
    for x0 in (0..nx).step_by(span) {
        let n = (nx - x0).min(span);
        let xs = &mut offsets[..n];
        for (i, off) in xs.iter_mut().enumerate() {
            let x = ((x0 + i) * step + step / 2).min(l.size[0] / l.bpb - 1);
            *off = l.grid.col(x * l.bpb);
        }
        // SAFETY: separate checked the entire output. Each column and row
        // is clamped to the level and each sample fits one 16-byte segment.
        unsafe {
            let out = dst.add(x0 * l.bpb);
            match l.bpb {
                16 => pick_rows::<16>(&l, bl, out, xs, pitch, ny, step),
                8 => pick_rows::<8>(&l, bl, out, xs, pitch, ny, step),
                4 => pick_rows::<4>(&l, bl, out, xs, pitch, ny, step),
                2 => pick_rows::<2>(&l, bl, out, xs, pitch, ny, step),
                _ => pick_rows::<1>(&l, bl, out, xs, pitch, ny, step),
            }
        }
    }
    0
}

// Select the block size once for the entire strip. Group independent
// samples so arm64 can pair offset loads and issue several reads per branch.
#[inline]
unsafe fn pick_rows<const BYTES: usize>(
    l: &Level,
    bl: *const u8,
    dst: *mut u8,
    xs: &[usize],
    pitch: usize,
    ny: usize,
    step: usize,
) {
    const GROUP: usize = 8;
    let (groups, tail) = xs.as_chunks::<GROUP>();
    for j in 0..ny {
        let y = (j * step + step / 2).min(l.size[1] - 1);
        unsafe {
            let src = bl.add(l.grid.row(y));
            let out = dst.add(j * pitch);
            for (i, group) in groups.iter().enumerate() {
                for (k, &off) in group.iter().enumerate() {
                    ptr::copy_nonoverlapping(src.add(off), out.add((GROUP * i + k) * BYTES), BYTES);
                }
            }
            for (i, &off) in tail.iter().enumerate() {
                let col = GROUP * groups.len() + i;
                ptr::copy_nonoverlapping(src.add(off), out.add(col * BYTES), BYTES);
            }
        }
    }
}

unsafe fn tile(
    l: Level,
    at: [u32; 3],
    src: *const u8,
    dst: *mut u8,
    pitch: usize,
    image: Option<usize>,
) -> Option<[u32; 3]> {
    let g = l.grid;
    let volume = image.is_some();
    if g.th + g.td > 7 || (volume && !l.volume) || (!volume && (g.td != 0 || l.size[2] != 1)) {
        return None;
    }
    // Each sparse 64 KiB tile holds exactly 128 GOBs across all dimensions.
    let span = [8192 >> (g.th + g.td), 8 << g.th, 1 << g.td];
    let size = core::array::from_fn(|i| {
        l.size[i]
            .saturating_sub(at[i] as usize * span[i])
            .min(span[i])
    });
    if size.contains(&0) {
        return Some([0; 3]);
    }
    if pitch < size[0] || (volume && image? < size[1].checked_mul(pitch)?) {
        return None;
    }
    let copy = Transfer {
        grid: g,
        bl: src.cast_mut(),
        extent: 65536,
        lin: dst,
        pitch,
        image: image.unwrap_or(0),
    };
    // A tile always fits a single block row and depth group. Full-level line
    // and plane strides drop out because the tile origin is local (0,0,0).
    if unsafe { copy.run::<true>([0; 3], size) } != 0 {
        return None;
    }
    Some(size.map(|v| v as u32))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_tile(
    d: *const TexDesc,
    level: u32,
    tx: u32,
    ty: u32,
    src: *const u8,
    dst: *mut u8,
    pitch: usize,
    wb: *mut u32,
    hb: *mut u32,
) -> i32 {
    if wb.is_null() || hb.is_null() {
        return -1;
    }
    unsafe {
        wb.write_unaligned(0);
        hb.write_unaligned(0);
        let Some(l) = Level::get(d, level, 0) else {
            return -1;
        };
        let Some([w, h, _]) = tile(l, [tx, ty, 0], src, dst, pitch, None) else {
            return -1;
        };
        wb.write_unaligned(w);
        hb.write_unaligned(h);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_tile_3d(
    d: *const TexDesc,
    level: u32,
    tx: u32,
    ty: u32,
    tz: u32,
    src: *const u8,
    dst: *mut u8,
    pitch: usize,
    image: usize,
    wb: *mut u32,
    hb: *mut u32,
    nz: *mut u32,
) -> i32 {
    if wb.is_null() || hb.is_null() || nz.is_null() {
        return -1;
    }
    unsafe {
        wb.write_unaligned(0);
        hb.write_unaligned(0);
        nz.write_unaligned(0);
        let Some(l) = Level::get(d, level, 0) else {
            return -1;
        };
        let Some([w, h, z]) = tile(l, [tx, ty, tz], src, dst, pitch, Some(image)) else {
            return -1;
        };
        wb.write_unaligned(w);
        hb.write_unaligned(h);
        nz.write_unaligned(z);
    }
    0
}

type Visit = unsafe extern "C" fn(*const u8, usize, *mut c_void) -> i32;

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswizzle_visit(
    d: *const TexDesc,
    level: u32,
    layer: u32,
    src: *const u8,
    callback: Option<Visit>,
    ctx: *mut c_void,
) -> i32 {
    let Some(visit) = callback else { return -1 };
    if src.is_null() {
        return -1;
    }
    let Some(l) = (unsafe { Level::get(d, level, layer) }) else {
        return -1;
    };
    let g = l.grid;
    let Some(base) = l.storage(src, 0) else {
        return -1;
    };
    let [width, rows, slices] = l.size;
    // Match the host's contiguous span shortcut, including visitor early exit.
    if width % 64 == 0
        && width / 64 == g.line / g.block
        && rows % (8 << g.th) == 0
        && slices % (1 << g.td) == 0
    {
        return i32::from(unsafe { visit(base, width * rows * slices, ctx) } != 0);
    }
    for z in 0..slices {
        for y in 0..rows {
            let row = unsafe { base.add(g.slice(z) + g.row(y)) };
            for x in (0..width).step_by(16) {
                if unsafe { visit(row.add(g.col(x)), (width - x).min(16), ctx) } != 0 {
                    return 1;
                }
            }
        }
    }
    0
}
