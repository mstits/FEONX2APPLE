// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! CPU writes to NVN texture storage. Small updates touch only the affected
//! GOBs. Guest source strides are byte offsets and may point backwards.
use super::{LAYERS, LEVELS, Texture, View, dm_log};
use crate::{
    layout::{TexDesc, TexLayout, g_nvn_fmt_lut, level_info},
    texture::{Grid, edge},
};
use core::{
    ffi::{CStr, c_void},
    ptr,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};
type Arg = *const c_void;

#[derive(Clone, Copy)]
#[repr(C)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}

unsafe extern "C" {
    fn dm_guest_write_prepare(address: *mut c_void, len: usize);
    fn mtl_tex_cpu_written(t: Arg);
    fn mtl_tex_linear_cpu_written(t: Arg);
    fn mtl_tex_storage_cpu_written(t: Arg);
    fn mtl_tex_movie_active(t: Arg) -> i32;
    fn mtl_tex_movie_drop(t: Arg);
    fn mtl_read_texels(
        t: Arg,
        level: u32,
        layer: u32,
        region: Arg,
        dest: *mut u8,
        row: usize,
        img: usize,
    );
    fn mtl_tex_write_subregion(
        t: Arg,
        level: u32,
        layer: u32,
        region: Arg,
        src: *const u8,
        row: usize,
        img: usize,
        bw: i32,
        bh: i32,
        bpb: i32,
    ) -> i32;
    fn nvn_tex_level_range(t: Arg, level: u32, layer: u32, lo: *mut u64, hi: *mut u64) -> i32;
    fn nvn_deswizzle(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        src: *const u8,
        dst: *mut u8,
        pitch: usize,
    ) -> i32;
    fn nvn_swizzle(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        src: *const u8,
        pitch: usize,
        dst: *mut u8,
    ) -> i32;
}

macro_rules! once {
    ($format:expr $(, $value:expr)* $(,)?) => {{
        static SEEN: AtomicBool = AtomicBool::new(false);
        if !SEEN.swap(true, Relaxed) {
            unsafe { dm_log($format.as_ptr() $(, $value)*) };
        }
    }};
}

// The staging buffer is initialized by readback, deswizzle or a whole-level
// copy before use. Keep its length zero so no uninitialized bytes are exposed.
fn staging(bytes: Option<usize>, error: &CStr) -> Vec<u8> {
    let mut tmp = Vec::new();
    if bytes.is_none_or(|n| tmp.try_reserve_exact(n).is_err()) {
        unsafe { dm_log(error.as_ptr()) };
        std::process::abort();
    }
    tmp
}

struct Write {
    texture: Arg,
    d: TexDesc,
    storage: TexLayout,
    mem: *mut u8,
    r: Region,
    level: u32,
    layer: u32,
    width: usize,
    height: usize,
    slices: usize,
    bw: usize,
    bh: usize,
    bpb: usize,
    src: *const u8,
    row: usize,
    image: usize,
}

impl Write {
    fn x(&self) -> usize {
        self.r.x as usize / self.bw * self.bpb
    }
    fn y(&self) -> usize {
        self.r.y as usize / self.bh
    }
    fn bytes(&self) -> usize {
        (self.r.width as usize).div_ceil(self.bw) * self.bpb
    }
    fn rows(&self) -> usize {
        (self.r.height as usize).div_ceil(self.bh)
    }

    fn destination(&self, z: i32) -> (u32, usize) {
        let index = self.r.z as u32 + z as u32;
        if self.d.target == 2 {
            (0, index as usize)
        } else {
            (self.layer + index, 0)
        }
    }

    fn source(&self, z: i32, y: usize) -> *const u8 {
        self.src
            .wrapping_add((z as usize).wrapping_mul(self.image))
            .wrapping_add(y.wrapping_mul(self.row))
    }

    unsafe fn prepare(&self, offset: usize, size: usize) {
        unsafe { dm_guest_write_prepare(self.mem.add(offset).cast(), size) };
    }

    unsafe fn read_frame(&self, dst: *mut u8, pitch: usize) {
        let full = Region {
            x: 0,
            y: 0,
            z: 0,
            width: self.d.width as i32,
            height: self.d.height as i32,
            depth: 1,
        };
        unsafe {
            mtl_read_texels(
                self.texture,
                0,
                0,
                (&raw const full).cast(),
                dst,
                pitch,
                pitch * self.d.height as usize,
            )
        };
    }

    unsafe fn linear(&self) {
        let pitch = self.storage.layer_size as usize / self.d.height.max(1) as usize;
        let r = self.r;
        if self.d.target != 1
            || self.level != 0
            || self.layer != 0
            || r.z != 0
            || r.depth != 1
            || self.bw != 1
            || self.bh != 1
            || self.x() + self.bytes() > pitch
            || (self.y() + self.rows())
                .checked_mul(pitch)
                .is_none_or(|end| end > self.storage.size as usize)
        {
            once!(c"[dm] [RED] WriteTexels into a linear texture outside its one level of rows (%ux%u format %#x target %d, stride %zu, region %d,%d,%d %dx%dx%d): not written",
                  self.d.width, self.d.height, self.d.format, self.d.target, pitch, r.x,r.y,r.z,r.width,r.height,r.depth);
            return;
        }
        let start = self.y() * pitch + self.x();
        let whole = r.width as u32 == self.d.width && r.height as u32 == self.d.height;
        unsafe {
            if !whole && mtl_tex_movie_active(self.texture) != 0 {
                self.prepare(0, self.storage.size as usize);
                self.read_frame(self.mem, pitch);
            } else {
                self.prepare(start, (self.rows() - 1) * pitch + self.bytes());
            }
            mtl_tex_movie_drop(self.texture);
            for y in 0..self.rows() {
                ptr::copy_nonoverlapping(
                    self.source(0, y),
                    self.mem.add(start + y * pitch),
                    self.bytes(),
                );
            }
            mtl_tex_storage_cpu_written(self.texture);
            mtl_tex_linear_cpu_written(self.texture);
        }
    }

    // The layer offset and padded column count account for packaged width
    // alignment and sparse tiles. A 3D level interleaves slices in one layer.
    unsafe fn tiled(&self) -> Option<()> {
        if matches!(self.d.target, 5 | 6 | 10) || self.d.samples > 1 {
            return None;
        }
        let (layout, columns, th, td, offset) = level_info(&self.d, self.level)?;
        let rows = self.height.div_ceil(self.bh);
        let row_bytes = self.width.div_ceil(self.bw) * self.bpb;
        let grid = Grid::new(
            (columns as usize).max(row_bytes.div_ceil(64)),
            rows,
            th,
            td,
            self.d.gob_order != 0,
        )?;
        let (x0, y0) = (self.x(), self.y());
        let (x1, y1) = (x0 + self.bytes() - 1, y0 + self.rows() - 1);
        if x1 >= row_bytes || y1 >= rows {
            return None;
        }
        for z in 0..self.r.depth {
            let (layer, slice) = self.destination(z);
            if layer >= layout.layers || slice >= self.slices {
                return None;
            }
            let base = layer as usize * layout.layer_size as usize + offset as usize;
            let start = base + grid.slice(slice);
            // Write preparation covers complete 512-byte GOBs. Within a GOB
            // both hardware orders use contiguous runs of up to 16 bytes.
            let lo = start + ((grid.row(y0) + grid.col(x0)) & !511);
            let last = grid.row(y1) + grid.col(x1);
            if start + last >= self.storage.size as usize {
                return None;
            }
            let hi = (start + (last & !511) + 512).min(self.storage.size as usize);
            unsafe { self.prepare(lo, hi - lo) };
            for y in y0..=y1 {
                let row = start + grid.row(y);
                let src = self.source(z, y - y0);
                unsafe { edge::<false>(grid, self.mem.add(row), src.cast_mut(), x0, self.bytes()) };
            }
        }
        Some(())
    }

    unsafe fn whole_level(&self) -> bool {
        let pitch = self.width.div_ceil(self.bw) * self.bpb;
        let rows = self.height.div_ceil(self.bh);
        let mut tmp = staging(
            pitch
                .checked_mul(rows)
                .and_then(|n| n.checked_mul(self.slices)),
            c"[dm] FATAL WriteTexels allocation failed",
        );
        let buf = tmp.as_mut_ptr();
        let (mut lo, mut hi) = (u64::MAX, 0u64);
        for z in 0..self.r.depth {
            let (layer, _) = self.destination(z);
            let (mut a, mut b) = (0, 0);
            if unsafe { nvn_tex_level_range(self.texture, self.level, layer, &mut a, &mut b) } != 0
            {
                lo = 0;
                hi = self.storage.size;
                break;
            }
            lo = lo.min(a);
            hi = hi.max(b);
        }
        if hi > lo && hi <= self.storage.size {
            unsafe { self.prepare(lo as usize, (hi - lo) as usize) };
        } else {
            unsafe { self.prepare(0, self.storage.size as usize) };
        }
        let volume = self.d.target == 2;
        let whole =
            !volume && self.r.width as usize == self.width && self.r.height as usize == self.height;
        for z in 0..self.r.depth {
            let (layer, slice) = self.destination(z);
            if !whole
                && (!volume || z == 0)
                && unsafe { nvn_deswizzle(&self.d, self.level, layer, self.mem, buf, pitch) } != 0
            {
                once!(
                    c"[dm] [nvn] [RED] WriteTexels deswizzle failed (format %#x target %d)",
                    self.d.format,
                    self.d.target
                );
                return false;
            }
            for y in 0..self.rows() {
                let at = ((slice * rows + self.y() + y) * pitch) + self.x();
                unsafe { ptr::copy_nonoverlapping(self.source(z, y), buf.add(at), self.bytes()) };
            }
            if (!volume || z == self.r.depth - 1)
                && unsafe { nvn_swizzle(&self.d, self.level, layer, buf, pitch, self.mem) } != 0
            {
                once!(c"[dm] [RED] WriteTexels swizzle failed (format %#x target %d flags %#x): not written", self.d.format, self.d.target, self.d.flags);
                return false;
            }
        }
        true
    }

    unsafe fn upload(&self, region: *const Region) {
        if self.d.flags & 0x50 != 0 {
            unsafe { self.linear() };
            return;
        }
        let whole = self.level == 0
            && self.layer == 0
            && self.r.z == 0
            && self.r.width as u32 == self.d.width
            && self.r.height as u32 == self.d.height;
        if !whole && unsafe { mtl_tex_movie_active(self.texture) } != 0 {
            let pitch = self.d.width as usize * self.bpb;
            let mut tmp = staging(
                pitch.checked_mul(self.d.height as usize),
                c"[dm] FATAL WriteTexels movie readback allocation failed",
            );
            unsafe {
                self.read_frame(tmp.as_mut_ptr(), pitch);
                self.prepare(0, self.storage.size as usize);
            }
            if unsafe { nvn_swizzle(&self.d, 0, 0, tmp.as_ptr(), pitch, self.mem) } != 0 {
                once!(c"[dm] [nvn] [RED] WriteTexels movie materialize swizzle failed (format %#x target %d)", self.d.format, self.d.target);
            }
        }
        unsafe {
            mtl_tex_movie_drop(self.texture);
            if mtl_tex_write_subregion(
                self.texture,
                self.level,
                self.layer,
                region.cast(),
                self.src,
                self.row,
                self.image,
                self.bw as i32,
                self.bh as i32,
                self.bpb as i32,
            ) != 0
            {
                mtl_tex_storage_cpu_written(self.texture);
                return;
            }
            if self.tiled().is_some() || self.whole_level() {
                mtl_tex_storage_cpu_written(self.texture);
                mtl_tex_cpu_written(self.texture);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_write_texels(
    t: *const Texture,
    v: *const View,
    region: *const Region,
    src: *const u8,
    row: usize,
    image: usize,
) {
    let mem = load!((*t).mem);
    if mem.is_null() {
        unsafe { dm_log(c"[dm] [RED] WriteTexels: texture has no storage".as_ptr()) };
        return;
    }
    let d = load!((*t).d);
    let Some(fmt) = g_nvn_fmt_lut.get(d.format as usize).filter(|f| f.bpb != 0) else {
        once!(
            c"[dm] [nvn] [RED] WriteTexels: unknown format %#x",
            d.format
        );
        return;
    };
    let flags = if v.is_null() { 0 } else { load!((*v).flags) };
    let level = if flags & LEVELS != 0 {
        u32::from(load!((*v).base))
    } else {
        0
    };
    let layer = if flags & LAYERS != 0 {
        u32::from(load!((*v).layer))
    } else {
        0
    };
    let mut r = load!(*region);
    if r.depth == 0 {
        r.depth = 1;
    }
    if level >= d.levels.max(1)
        || level >= 32
        || [r.x, r.y, r.z, r.width, r.height, r.depth]
            .iter()
            .any(|&n| n < 0)
    {
        once!(c"[dm] [nvn] [RED] WriteTexels: invalid mip or region");
        return;
    }
    let storage = load!((*t).storage);
    let mip = |n: u32| (n >> level).max(1) as usize;
    let width = mip(d.width);
    let height = if matches!(d.target, 0 | 3) {
        1
    } else {
        mip(d.height)
    };
    let (slices, limit) = if d.target == 2 {
        (mip(d.depth), mip(d.depth))
    } else {
        (1, (storage.layers as usize).saturating_sub(layer as usize))
    };
    if r.x as usize + r.width as usize > width
        || r.y as usize + r.height as usize > height
        || r.z as usize + r.depth as usize > limit
    {
        once!(c"[dm] [nvn] [RED] WriteTexels: region exceeds the mip dimensions or layers");
        return;
    }
    if r.width == 0 || r.height == 0 {
        return;
    }
    let mut write = Write {
        texture: t.cast(),
        d,
        storage,
        mem,
        r,
        level,
        layer,
        width,
        height,
        slices,
        bw: fmt.bw as usize,
        bh: fmt.bh as usize,
        bpb: fmt.bpb as usize,
        src,
        row,
        image,
    };
    if write.row == 0 {
        write.row = write.bytes();
    }
    if write.image == 0 {
        write.image = write.row.wrapping_mul(write.rows());
    }
    unsafe { write.upload(region) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureWriteTexels(
    t: *const Texture,
    v: *const View,
    r: *const Region,
    src: *const u8,
) {
    unsafe { feo_nvn_write_texels(t, v, r, src, 0, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureWriteTexelsStrided(
    t: *const Texture,
    v: *const View,
    r: *const Region,
    src: *const u8,
    row: isize,
    image: isize,
) {
    unsafe { feo_nvn_write_texels(t, v, r, src, row as usize, image as usize) };
}
