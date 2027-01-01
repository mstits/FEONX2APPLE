// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal compute replay and buffer/texture transfers. The submit thread owns
//! the blit encoder and all allocations returned by the submission arena.
//! Guest bytes and Metal texels can have different strides, channel order
//! and component counts. Keep conversions on the GPU timeline.

use crate::{
    formats::{rb_packed_shift, rb_swap_rows, rgb3_alpha_bits, rgb3_comp_bytes, rgb3_pack_rows},
    layout::{Fmt, TexDesc, TexLayout, g_nvn_fmt_lut},
};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, Ordering::Relaxed},
};

type Id = *mut c_void;

#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_release(object: Id);
}

// Selectors are process-wide, immutable and unique. Register once per call
// site so copies of many layers take only a relaxed load in the inner loop.
// All argument and result types are the exact Objective-C arm64 ABI types.
macro_rules! msg {
    ($object:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        static SELECTOR: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let mut sel = SELECTOR.load(Relaxed);
        if sel.is_null() {
            sel = sel_registerName($selector.as_ptr());
            SELECTOR.store(sel, Relaxed);
        }
        let method: unsafe extern "C-unwind" fn(Id, Id $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        method($object, sel $(, $arg)*)
    }};
}

struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

#[repr(C)]
struct Texture {
    magic: MaybeUninit<u32>,
    d: TexDesc,
    has_layout: u8,
    swizzle: MaybeUninit<[u8; 3]>,
    layout: TexLayout,
    mem: *const u8,
    pool: *const c_void,
    extra: MaybeUninit<[u64; 2]>,
    serial: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Region {
    x: i32,
    y: i32,
    z: i32,
    width: i32,
    height: i32,
    depth: i32,
}

#[repr(C)]
struct CopyRecord {
    address: u64,
    tex: *const Texture,
    view: MaybeUninit<[u8; 16]>,
    has_view: u8,
    r: Region,
    flags: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Size(usize, usize, usize);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Pitch {
    row: usize,
    image: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Arena {
    offset: usize,
    cpu: *mut u8,
    gpu: u64,
    buffer: Id,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    object: Id,
    offset: usize,
    gpu: u64,
    pitch: Pitch,
}

impl Arena {
    fn buffer(self, pitch: Pitch) -> Buffer {
        Buffer {
            object: self.buffer,
            offset: self.offset,
            gpu: self.gpu,
            pitch,
        }
    }
    unsafe fn upload<T>(data: T) -> u64 {
        unsafe {
            let at = feo_transfer_arena(size_of::<T>());
            at.cpu.cast::<T>().write(data);
            at.gpu
        }
    }
}

#[repr(C)]
struct Transfer {
    record: *const CopyRecord,
    texture: Id,
    level: u32,
    layer: u32,
    upload: i32,
    depth_view: i32,
    guest: Pitch,
}

unsafe extern "C" {
    fn dm_log(fmt: *const c_char, ...);
    fn mtl_pf_bytes(format: usize) -> usize;
    fn nvn_sparse_pool(pool: *const c_void) -> i32;
    fn nvn_sparse_copy(pool: *const c_void, dst: *mut u8, start: u64, n: u64) -> u64;
    fn nvn_deswizzle_region(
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
    ) -> i32;
    fn linear_copy_row(dst: *mut u8, src: *const u8, size: usize, off: usize, bytes: usize);
}

unsafe extern "C-unwind" {
    fn feo_transfer_arena(n: usize) -> Arena;
    fn feo_transfer_pipeline(index: i32) -> Id;
    fn feo_transfer_run(ps: Id, params: u64, groups: Size, label: *const c_char);
    fn feo_transfer_blit() -> Id;
    fn feo_transfer_buffer(
        copy: *const Transfer,
        pitch: Pitch,
        bytes: usize,
        offset: *mut usize,
    ) -> Id;
    fn feo_transfer_start_write(tex: Id, full: i32);
    fn feo_transfer_note_write(encoder: Id, tex: Id);
    fn feo_transfer_store(copy: *const Transfer, source: u64, pitch: Pitch);
    fn feo_transfer_fault(code: i32, format: i32);
}

const _: () = {
    assert!(
        size_of::<Texture>() == 128
            && offset_of!(Texture, mem) == 88
            && offset_of!(Texture, serial) == 120
    );
    assert!(size_of::<CopyRecord>() == 64 && offset_of!(CopyRecord, r) == 36);
    assert!(size_of::<Transfer>() == 48 && size_of::<Arena>() == 32 && size_of::<Size>() == 24);
};

const D24S8: i32 = 0x35;
const DEPTH_STENCIL: usize = 260;

#[unsafe(no_mangle)]
extern "C" fn feo_m7_dispatch_block_bytes(pf: usize) -> usize {
    match pf {
        130 | 131 | 140 | 141 => 8,
        132..=139 | 142..=153 | 174 | 176 | 178 | 179 | 186..=236 => 16,
        170..=183 => 8,
        _ => unsafe { mtl_pf_bytes(pf) },
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m7_dispatch_integer_depth(pf: usize) -> i32 {
    i32::from(matches!(
        pf,
        13 | 14
            | 23
            | 24
            | 33
            | 34
            | 53
            | 54
            | 63
            | 64
            | 73
            | 74
            | 91
            | 103
            | 104
            | 113
            | 114
            | 123
            | 124
            | 250
            | 252
            | 253
            | 260
            | 261
    ))
}

fn alignment(pf: usize, bytes: usize) -> usize {
    match pf {
        250 => 2,
        252 => 4,
        253 => 1,
        _ => match feo_m7_dispatch_block_bytes(pf) {
            0 => bytes,
            n => n,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Blocks {
    bytes: usize,
    rows: usize,
    slices: usize,
    x: usize,
    y: usize,
    unit: usize,
}

impl Region {
    fn blocks(self, format: i32) -> Blocks {
        let Fmt { bpb, bw, bh } = g_nvn_fmt_lut.get(format as usize).copied().unwrap_or(Fmt {
            bpb: 0,
            bw: 1,
            bh: 1,
        });
        let (unit, w, h) = (bpb as usize, bw as i32, bh as i32);
        Blocks {
            bytes: ((self.width.wrapping_add(w - 1) / w) as usize).wrapping_mul(unit),
            rows: (self.height.wrapping_add(h - 1) / h) as usize,
            slices: if self.depth == 0 {
                1
            } else {
                self.depth as usize
            },
            x: ((self.x / w) as usize).wrapping_mul(unit),
            y: (self.y / h) as usize,
            unit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Whole,
    Images,
    Rows,
}

impl Blocks {
    fn pitch(self, strides: Pitch) -> Pitch {
        let row = if strides.row == 0 {
            self.bytes
        } else {
            strides.row
        };
        let image = if strides.image == 0 {
            row.wrapping_mul(self.rows)
        } else {
            strides.image
        };
        Pitch { row, image }
    }

    // NVN supports arbitrary byte offsets and strides. Metal truncates them
    // to block boundaries. Pack a misaligned copy into a resident arena slot,
    // coalescing rows or whole volumes when their strides permit it.
    fn staging(
        self,
        upload: bool,
        offset: usize,
        guest: Pitch,
        align: usize,
    ) -> Option<(Pitch, Stage)> {
        if align <= 1 || self.bytes == 0 || self.rows == 0 || self.slices == 0 {
            return None;
        }
        let bad_row = !guest.row.is_multiple_of(align);
        let bad_image = self.slices > 1 && !guest.image.is_multiple_of(align);
        if offset.is_multiple_of(align) && !bad_row && !bad_image {
            return None;
        }
        let row = if upload && !bad_row {
            guest.row
        } else {
            self.bytes.div_ceil(align) * align
        };
        let image = if upload && !bad_row && !bad_image && self.slices > 1 {
            guest.image
        } else {
            row.wrapping_mul(self.rows)
        };
        let separate_rows = if upload {
            bad_row
        } else {
            row != guest.row || row != self.bytes
        };
        let separate_images = if upload {
            bad_image
        } else {
            self.slices != 1 && guest.image != image
        };
        let stage = if separate_rows {
            Stage::Rows
        } else if separate_images {
            Stage::Images
        } else {
            Stage::Whole
        };
        Some((Pitch { row, image }, stage))
    }

    fn spans(
        self,
        guest: Pitch,
        arena: Pitch,
        stage: Stage,
        mut copy: impl FnMut(usize, usize, usize),
    ) {
        let available = guest.image.wrapping_mul(self.slices);
        let mut emit = |g: usize, a: usize, len: usize| {
            let bytes = available.saturating_sub(g).min(len);
            if bytes != 0 {
                copy(g, a, bytes);
            }
        };
        if stage == Stage::Whole {
            emit(0, 0, arena.image.wrapping_mul(self.slices));
            return;
        }
        for z in 0..self.slices {
            let (g, a) = (z.wrapping_mul(guest.image), z.wrapping_mul(arena.image));
            if stage == Stage::Images {
                emit(g, a, arena.image);
            } else {
                for y in 0..self.rows {
                    emit(
                        g.wrapping_add(y.wrapping_mul(guest.row)),
                        a.wrapping_add(y.wrapping_mul(arena.row)),
                        self.bytes,
                    );
                }
            }
        }
    }

    unsafe fn stage(self, guest: Buffer, arena: Buffer, stage: Stage, upload: bool) {
        unsafe {
            let enc = feo_transfer_blit();
            self.spans(guest.pitch, arena.pitch, stage, |g, a, n| {
                let (src, dst, so, dest) = if upload {
                    (guest, arena, g, a)
                } else {
                    (arena, guest, a, g)
                };
                msg!(enc,c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:",
                    Id=>src.object,usize=>src.offset.wrapping_add(so),Id=>dst.object,
                    usize=>dst.offset.wrapping_add(dest),usize=>n;());
            });
        }
    }
}

#[repr(C)]
struct Swap {
    src: u64,
    dst: u64,
    width: u32,
    height: u32,
    row: u32,
    image: u32,
    drow: u32,
    dimage: u32,
    shift: u32,
}
#[repr(C)]
struct Convert {
    src: u64,
    dst: u64,
    input: Pitch,
    output: Pitch,
    width: u32,
    height: u32,
    component: u32,
    one: u32,
}
#[repr(C)]
struct Depth {
    depth: u64,
    stencil: u64,
    dst: u64,
    width: u32,
    height: u32,
    depth_pitch: u32,
    stencil_pitch: u32,
    row: u32,
    image: u32,
}
const _: () = {
    assert!(size_of::<Swap>() == 48 && size_of::<Convert>() == 64 && size_of::<Depth>() == 48);
};

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_swap(
    src: u64,
    input: Pitch,
    dst: u64,
    output: Pitch,
    bytes: usize,
    rows: usize,
    slices: usize,
    shift: i32,
) -> i32 {
    unsafe {
        let ps = feo_transfer_pipeline(0);
        if ps.is_null() {
            return 0;
        }
        let w = bytes / 2;
        let gpu = Arena::upload(Swap {
            src,
            dst,
            width: w as u32,
            height: rows as u32,
            row: input.row as u32,
            image: input.image as u32,
            drow: output.row as u32,
            dimage: output.image as u32,
            shift: shift as u32,
        });
        feo_transfer_run(
            ps,
            gpu,
            Size(w.div_ceil(64), rows, slices),
            c"row swap table slot".as_ptr(),
        );
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.load(Relaxed) && !LOGGED.swap(true, Relaxed) {
            dm_log(c"[dm] [nvn-mtl] RGB565-family copy between guest memory and a host texture: red and blue exchanged on the GPU (first case %zux%zux%zu texels)".as_ptr(),w,rows,slices);
        }
        1
    }
}

unsafe fn convert(
    pack: bool,
    src: Buffer,
    dst: Buffer,
    size: Size,
    format: i32,
    component: u32,
) -> bool {
    unsafe {
        let ps = feo_transfer_pipeline(1 + i32::from(pack));
        if ps.is_null() {
            return false;
        }
        let Size(w, h, z) = size;
        let gpu = Arena::upload(Convert {
            src: src.gpu,
            dst: dst.gpu,
            input: src.pitch,
            output: dst.pitch,
            width: w as u32,
            height: h as u32,
            component,
            one: if pack { 0 } else { rgb3_alpha_bits(format) },
        });
        feo_transfer_run(
            ps,
            gpu,
            Size(w.div_ceil(64), h, z),
            c"rgb3 conv table slot".as_ptr(),
        );
        static LOGGED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
        let once = &LOGGED[pack as usize];
        if !once.load(Relaxed) && !once.swap(true, Relaxed) {
            let direction = if pack {
                c"texture→buffer pack"
            } else {
                c"buffer→texture expand"
            };
            dm_log(c"[dm] [nvn-mtl] three-component %s on the GPU (first case %ux%ux%u texels, %u B/comp)".as_ptr(),direction.as_ptr(),w as u32,h as u32,z as u32,component);
        }
        true
    }
}

#[derive(Clone, Copy)]
struct Plane {
    tex: Id,
    level: usize,
    layer: usize,
    origin: Size,
    extent: Size,
}

impl Plane {
    unsafe fn read(self, enc: Id, dst: Buffer, offset: usize, image: usize, option: usize) {
        unsafe {
            if option == 0 {
                msg!(enc,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:",
                    Id=>self.tex,usize=>self.layer,usize=>self.level,Size=>self.origin,Size=>self.extent,Id=>dst.object,
                    usize=>offset,usize=>dst.pitch.row,usize=>image;());
            } else {
                msg!(enc,c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:options:",
                    Id=>self.tex,usize=>self.layer,usize=>self.level,Size=>self.origin,Size=>self.extent,Id=>dst.object,
                    usize=>offset,usize=>dst.pitch.row,usize=>image,usize=>option;());
            }
        }
    }

    unsafe fn write(self, enc: Id, src: Buffer, offset: usize, image: usize) {
        unsafe {
            feo_transfer_note_write(enc, self.tex);
            msg!(enc,c"copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
                Id=>src.object,usize=>offset,usize=>src.pitch.row,usize=>image,Size=>self.extent,Id=>self.tex,
                usize=>self.layer,usize=>self.level,Size=>self.origin;());
        }
    }
}

fn plane(tex: Id, level: u32, layer: u32, r: Region) -> Plane {
    Plane {
        tex,
        level: level as usize,
        layer: layer.wrapping_add(r.z as u32) as usize,
        origin: Size(r.x as usize, r.y as usize, 0),
        extent: Size(r.width as usize, r.height as usize, 1),
    }
}

fn depth_plan(size: Size, layer: usize, capacity: usize, pitch: Pitch) -> Option<(Pitch, Pitch)> {
    let Size(w, h, n) = size;
    if pitch.row < w * 4
        || pitch.row > u32::MAX as usize
        || pitch.image > u32::MAX as usize
        || pitch.image < (h - 1) * pitch.row + w * 4
        || layer + n > capacity
    {
        return None;
    }
    let aligned = |bytes: usize| {
        let row = bytes.next_multiple_of(256);
        Pitch {
            row,
            image: row * h,
        }
    };
    Some((aligned(w * 4), aligned(w)))
}

// Depth32Float_Stencil8 has two blit planes. The D24S8 kernel packs both
// after the blit barrier, with one parameter record shared by all slices.
unsafe fn copy_depth(mut p: Plane, slices: usize, dst: Buffer) {
    unsafe {
        let Size(w, h, _) = p.extent;
        let capacity = msg!(p.tex,c"arrayLength";usize)
            * if matches!(msg!(p.tex,c"textureType";usize), 5 | 6) {
                6
            } else {
                1
            };
        let Some((depth, stencil)) = depth_plan(Size(w, h, slices), p.layer, capacity, dst.pitch)
        else {
            dm_log(c"[dm] [nvn-mtl] [RED] invalid D24S8 texture-to-buffer layout".as_ptr());
            return;
        };
        let ps = feo_transfer_pipeline(3);
        if ps.is_null() {
            return;
        }
        let d = feo_transfer_arena(depth.image * slices).buffer(depth);
        let s = feo_transfer_arena(stencil.image * slices).buffer(stencil);
        let gpu = Arena::upload(Depth {
            depth: d.gpu,
            stencil: s.gpu,
            dst: dst.gpu,
            width: w as u32,
            height: h as u32,
            depth_pitch: (depth.row / 4) as u32,
            stencil_pitch: stencil.row as u32,
            row: dst.pitch.row as u32,
            image: dst.pitch.image as u32,
        });
        let enc = feo_transfer_blit();
        for z in 0..slices {
            p.read(enc, d, d.offset + z * depth.image, 0, 1);
            p.read(enc, s, s.offset + z * stencil.image, 0, 2);
            p.layer += 1;
        }
        feo_transfer_run(
            ps,
            gpu,
            Size(w.div_ceil(64), h, slices),
            c"D24S8 packing args".as_ptr(),
        );
    }
}

fn mip(n: usize, level: u32) -> usize {
    n.wrapping_shr(level).max(1)
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_transfer(copy: &Transfer) -> i32 {
    unsafe {
        let c = &*copy.record;
        let t = &*c.tex;
        let r = c.r;
        let b = r.blocks(t.d.format);
        let pitch = b.pitch(copy.guest);
        let upload = copy.upload != 0;
        let volume = t.d.target == 2;
        let mut offset = 0;
        let obj = feo_transfer_buffer(copy, pitch, pitch.image.wrapping_mul(b.slices), &mut offset);
        if obj.is_null() || r.depth < 0 {
            return 0;
        }
        let guest = Buffer {
            object: obj,
            offset,
            gpu: msg!(obj,c"gpuAddress";u64).wrapping_add(offset as u64),
            pitch,
        };
        let tex = copy.texture;
        let format = msg!(tex,c"pixelFormat";usize);
        let mut p = plane(tex, copy.level, copy.layer, r);
        if !upload
            && c.flags == 0
            && !volume
            && r.width > 0
            && r.height > 0
            && r.z >= 0
            && t.d.format == D24S8
            && copy.depth_view != 0
            && format == DEPTH_STENCIL
            && msg!(tex,c"sampleCount";usize) == 1
        {
            copy_depth(p, b.slices, guest);
            return 1;
        }

        let component = rgb3_comp_bytes(t.d.format) as usize;
        let size = Size(r.width as usize, b.rows, b.slices);
        let mut staging = None;
        let mut buffer = guest;
        let mut storage = guest;
        let mut shift = 0;
        if component != 0 {
            if r.width <= 0 || b.rows == 0 {
                return 0;
            }
            let row = size.0 * component * 4;
            let image = row.wrapping_mul(b.rows);
            buffer = feo_transfer_arena(image.wrapping_mul(b.slices)).buffer(Pitch { row, image });
            if upload && !convert(false, guest, buffer, size, t.d.format, component as u32) {
                feo_transfer_fault(191, t.d.format);
                return 0;
            }
        } else {
            if let Some((aligned, stage)) =
                b.staging(upload, offset, pitch, alignment(format, b.unit))
            {
                buffer = feo_transfer_arena(aligned.image.wrapping_mul(b.slices)).buffer(aligned);
                if upload {
                    b.stage(guest, buffer, stage, true);
                } else {
                    staging = Some(stage);
                }
            }
            // A texture backed by a pool buffer already contains guest-order bits.
            if msg!(tex,c"buffer";Id).is_null() {
                shift = rb_packed_shift(t.d.format);
            }
            storage = buffer;
            if upload && shift != 0 {
                let swapped = b.pitch(Pitch::default());
                let out = feo_transfer_arena(swapped.image.wrapping_mul(b.slices)).buffer(swapped);
                if feo_m7_dispatch_swap(
                    buffer.gpu,
                    buffer.pitch,
                    out.gpu,
                    out.pitch,
                    b.bytes,
                    b.rows,
                    b.slices,
                    shift,
                ) != 0
                {
                    buffer = out;
                } else {
                    feo_transfer_fault(7, t.d.format);
                }
            }
        }
        if upload {
            let full = r.x == 0
                && r.y == 0
                && r.width as usize == mip(msg!(tex,c"width";usize), copy.level)
                && r.height as usize == mip(msg!(tex,c"height";usize), copy.level);
            feo_transfer_start_write(tex, i32::from(full));
        }
        let enc = feo_transfer_blit();
        if volume {
            p.layer = 0;
            p.origin.2 = r.z as usize;
            p.extent.2 = b.slices;
        }
        let image = if volume && b.slices > 1 {
            buffer.pitch.image
        } else {
            0
        };
        for z in 0..if volume { 1 } else { b.slices } {
            let off = buffer
                .offset
                .wrapping_add(z.wrapping_mul(buffer.pitch.image));
            if upload {
                p.write(enc, buffer, off, image);
            } else {
                p.read(enc, buffer, off, image, 0);
            }
            p.layer = p.layer.wrapping_add(1);
        }
        if upload {
            // Store from the guest-order bytes, even after GPU expansion or
            // red/blue conversion. A later CPU upload reads this storage.
            feo_transfer_store(copy, storage.gpu, storage.pitch);
        } else if component != 0 {
            if !convert(true, buffer, guest, size, t.d.format, component as u32) {
                feo_transfer_fault(192, t.d.format);
            }
        } else {
            if shift != 0
                && feo_m7_dispatch_swap(
                    buffer.gpu,
                    buffer.pitch,
                    buffer.gpu,
                    buffer.pitch,
                    b.bytes,
                    b.rows,
                    b.slices,
                    shift,
                ) == 0
            {
                feo_transfer_fault(6, t.d.format);
            }
            if let Some(stage) = staging {
                b.stage(guest, buffer, stage, false);
            }
        }
        1
    }
}

// A CPU read can be issued on a guest worker thread. Storage-backed
// textures must not be resolved there, since upload batches belong to the
// submit thread. A racing submission can still switch the texture back to
// storage during resolution, so the driver checks a second time.
unsafe extern "C" {
    fn mtl_addr(addr: u64, len: u64, buffer: *mut *mut c_void, offset: *mut u64) -> i32;
    fn tex_cpu_written(tex: *const c_void) -> i32;
    fn tex_from_storage(tex: *const c_void) -> i32;
    fn linear_storage_ok(tex: *const c_void) -> i32;
    fn linear_gpu_may_write(tex: *const c_void) -> i32;
    fn nvn_ft_tracked(serial: u64) -> i32;
    fn nvn_ft_written(tex: *const c_void) -> i32;
    fn feo_surface_resolved(serial: u64) -> i32;
    fn mtl_tex_gpu_owned(serial: u64) -> i32;
    fn malloc(n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

unsafe extern "C-unwind" {
    fn feo_transfer_package(serial: u64) -> i32;
    fn feo_transfer_read_fault(t: *const Texture, stride: usize, code: i32);
    fn feo_transfer_finish();
    fn feo_transfer_command() -> Id;
    fn feo_transfer_sparse_failed(n: u64) -> !;
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_storage_dst(t: &Texture) -> i32 {
    unsafe {
        if t.mem.is_null() || t.pool.is_null() {
            return 0;
        }
        let pool = t.pool.cast::<u32>().add(1).read_unaligned();
        if pool & 0x200 != 0 {
            return i32::from(
                nvn_sparse_pool(t.pool) != 0
                    && tex_from_storage(ptr::from_ref(t).cast()) != 0
                    && t.d.samples <= 1
                    && mtl_tex_gpu_owned(t.serial) == 0
                    && feo_transfer_package(t.serial) != 2,
            );
        }
        let flags = t.d.flags;
        let compressed = matches!(t.d.format,0x41..=0x50|0x79..=0x94);
        if pool & 1 != 0
            || t.d.samples > 1
            || t.d.target == 10
            || flags & 0x48 != 0
            || (flags & 4 != 0 && !compressed)
            || (flags & 0x10 != 0 && tex_cpu_written(ptr::from_ref(t).cast()) == 0)
        {
            return 0;
        }
        if t.has_layout != 0
            || tex_cpu_written(ptr::from_ref(t).cast()) != 0
            || (nvn_ft_tracked(t.serial) != 0 && pool & 2 == 0)
        {
            return i32::from(mtl_tex_gpu_owned(t.serial) == 0);
        }
        i32::from(feo_transfer_package(t.serial) != 0)
    }
}

#[repr(C)]
struct Read {
    tex: *const Texture,
    level: u32,
    layer: u32,
    region: *const Region,
    dst: *mut u8,
    pitch: Pitch,
}

struct SparseCopy(*mut u8);
impl Drop for SparseCopy {
    fn drop(&mut self) {
        unsafe {
            free(self.0.cast());
        }
    }
}

impl Read {
    unsafe fn storage(&self, t: &Texture, r: Region, b: Blocks) -> bool {
        if b.unit == 0
            || [r.x, r.y, r.z, r.width, r.height, r.depth]
                .into_iter()
                .any(|n| n < 0)
        {
            return false;
        }
        if r.width == 0 || r.height == 0 {
            return true;
        }
        let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
            u32::try_from(b.x),
            u32::try_from(b.y),
            u32::try_from(b.bytes),
            u32::try_from(b.rows),
        ) else {
            return false;
        };
        unsafe {
            // Unmapped pages of a virtual pool must be gathered as zeroes.
            // Reading through the guest virtual address directly can SIGBUS.
            let sparse;
            let src = if !t.pool.is_null() && nvn_sparse_pool(t.pool) != 0 {
                let n = t.layout.size;
                sparse = SparseCopy(malloc(n.max(1) as usize).cast());
                if sparse.0.is_null() {
                    feo_transfer_sparse_failed(n);
                }
                nvn_sparse_copy(t.pool, sparse.0, t.mem as u64, n);
                sparse.0.cast_const()
            } else {
                t.mem
            };
            let Pitch { row, image } = self.pitch;
            if t.d.target == 2 {
                return nvn_deswizzle_region(
                    &t.d,
                    self.level,
                    0,
                    src,
                    x,
                    y,
                    r.z as u32,
                    w,
                    h,
                    b.slices as u32,
                    self.dst,
                    row,
                    image,
                ) == 0;
            }
            (0..b.slices).all(|z| {
                let layer = self.layer.wrapping_add(r.z as u32).wrapping_add(z as u32);
                nvn_deswizzle_region(
                    &t.d,
                    self.level,
                    layer,
                    src,
                    x,
                    y,
                    0,
                    w,
                    h,
                    1,
                    self.dst.wrapping_add(z.wrapping_mul(image)),
                    row,
                    0,
                ) == 0
            })
        }
    }

    unsafe fn linear(&self, t: &Texture, r: Region, b: Blocks) {
        let stride = (t.layout.layer_size / t.d.height.max(1) as u64) as usize;
        let extent = stride.max(t.d.width as usize * b.unit);
        unsafe {
            if self.level != 0
                || self.layer.wrapping_add(r.z as u32) != 0
                || b.slices != 1
                || stride == 0
                || b.x > extent
                || b.bytes > extent - b.x
                || b.y.saturating_add(b.rows) > t.layout.size as usize / stride
            {
                feo_transfer_read_fault(t, stride, 155);
                ptr::write_bytes(self.dst, 0, self.pitch.image.wrapping_mul(b.slices));
                return;
            }
            feo_transfer_finish();
            for y in 0..b.rows {
                linear_copy_row(
                    self.dst.wrapping_add(y.wrapping_mul(self.pitch.row)),
                    t.mem,
                    t.layout.size as usize,
                    (b.y + y) * stride + b.x,
                    b.bytes,
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_read_cpu(read: &Read, force_storage: i32) -> i32 {
    unsafe {
        let t = &*read.tex;
        let r = *read.region;
        let b = r.blocks(t.d.format);
        if force_storage == 0 {
            let available = if linear_gpu_may_write(ptr::from_ref(t).cast()) != 0 {
                tex_cpu_written(ptr::from_ref(t).cast()) != 0
                    || (feo_surface_resolved(t.serial) == 0
                        && linear_storage_ok(ptr::from_ref(t).cast()) != 0)
            } else {
                linear_storage_ok(ptr::from_ref(t).cast()) != 0
            };
            let single = g_nvn_fmt_lut
                .get(t.d.format as usize)
                .is_none_or(|f| f.bw == 1 && f.bh == 1);
            if available
                && !t.pool.is_null()
                && nvn_sparse_pool(t.pool) == 0
                && t.d.target == 1
                && t.d.levels <= 1
                && t.d.samples <= 1
                && single
            {
                read.linear(t, r, b);
                return 1;
            }
            if tex_from_storage(ptr::from_ref(t).cast()) == 0
                && (t.mem.is_null() || nvn_ft_written(read.tex.cast()) == 0)
            {
                return 0;
            }
        }
        if !read.storage(t, r, b) {
            feo_transfer_read_fault(t, 0, 195);
        }
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_read_gpu(read: &Read, device: Id, tex: Id) {
    unsafe {
        let t = &*read.tex;
        let r = *read.region;
        let b = r.blocks(t.d.format);
        let comp = rgb3_comp_bytes(t.d.format);
        let row = if comp == 0 {
            b.bytes
        } else {
            (r.width as usize).wrapping_mul(comp as usize * 4)
        };
        let image = row.wrapping_mul(b.rows);
        let bytes = image.wrapping_mul(b.slices);
        let owned = Owned(msg!(device,c"newBufferWithLength:options:",usize=>bytes,usize=>0;Id));
        let dst = Buffer {
            object: owned.0,
            offset: 0,
            gpu: 0,
            pitch: Pitch { row, image },
        };
        let cb = feo_transfer_command();
        let enc = msg!(cb,c"blitCommandEncoder";Id);
        let mut p = plane(tex, read.level, read.layer, r);
        let volume = t.d.target == 2;
        if volume {
            p.layer = 0;
            p.origin.2 = r.z as usize;
        }
        for z in 0..b.slices {
            p.read(enc, dst, z.wrapping_mul(image), image, 0);
            if volume {
                p.origin.2 = p.origin.2.wrapping_add(1);
            } else {
                p.layer += 1;
            }
        }
        msg!(enc,c"endEncoding";());
        msg!(cb,c"commit";());
        msg!(cb,c"waitUntilCompleted";());
        let src = msg!(owned.0,c"contents";*const u8);
        let out = read.pitch;
        if comp != 0 {
            rgb3_pack_rows(
                read.dst,
                out.row,
                out.image,
                src,
                row,
                image,
                r.width as usize,
                b.rows,
                b.slices,
                comp,
            );
        } else if b.bytes != 0 && b.rows != 0 {
            // Copy a contiguous volume in one operation when possible.
            let stage = if out.row != row {
                Stage::Rows
            } else if out.image != image {
                Stage::Images
            } else {
                Stage::Whole
            };
            let emit = |from: usize, to: usize, n: usize| {
                ptr::copy_nonoverlapping(src.wrapping_add(from), read.dst.wrapping_add(to), n);
            };
            match stage {
                Stage::Whole => emit(0, 0, bytes),
                Stage::Images => {
                    for z in 0..b.slices {
                        emit(z * image, z * out.image, image);
                    }
                }
                Stage::Rows => {
                    for z in 0..b.slices {
                        for y in 0..b.rows {
                            emit(z * image + y * row, z * out.image + y * out.row, b.bytes);
                        }
                    }
                }
            }
        }
        let shift = rb_packed_shift(t.d.format);
        if shift != 0 && msg!(tex,c"buffer";Id).is_null() {
            rb_swap_rows(
                read.dst, b.bytes, b.rows, b.slices, out.row, out.image, shift,
            );
        }
    }
}

#[repr(C)]
struct Snapshot {
    address: u64,
    length: u64,
    offset: u64,
    buffer: Id,
    record: u32,
}
#[repr(C)]
struct Snapshots {
    links: MaybeUninit<[usize; 2]>,
    done: u64,
    entries: *const Snapshot,
    slabs: MaybeUninit<usize>,
    capacity: u32,
    count: u32,
    generation: u32,
    cursor: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_dispatch_snapshot(
    table: *mut Snapshots,
    base: *const u8,
    c: *const CopyRecord,
    bytes: usize,
) -> *const Snapshot {
    unsafe {
        let Some(t) = table.as_mut() else {
            return ptr::null();
        };
        if t.count == 0 || base.is_null() || bytes == 0 {
            return ptr::null();
        }
        let Ok(offset) = u32::try_from((c as usize).wrapping_sub(base as usize).wrapping_sub(8))
        else {
            return ptr::null();
        };
        while t.cursor < t.count {
            let entry = &*t.entries.add(t.cursor as usize);
            if entry.record > offset {
                break;
            }
            t.cursor += 1;
            if entry.record == offset {
                if entry.address == (*c).address && entry.length == bytes as u64 {
                    return entry;
                }
                break;
            }
        }
        ptr::null()
    }
}

// Keep the Metal archive working set between one and two generations.
// Rotation is replay-thread only, except for the base map shared with the
// compiler. A base pipeline may retire arbitrary resources, so transfer the
// retained references to a local vector and retire them after unlocking.
use crate::metal_helpers::Map;
use core::sync::atomic::AtomicU32;

#[repr(C)]
struct Generation {
    hot: *mut Map,
    evict: *mut Map,
    warm: *mut Map,
}

#[repr(C)]
struct Cache {
    pipelines: [Generation; 4],
    base: Generation,
    trimmed: *mut Map,
    lock: *mut u32,
    archived: *const AtomicU32,
    last: *mut u64,
    rotations: *mut u64,
    retired: *mut u64,
}

unsafe extern "C" {
    fn os_unfair_lock_lock(p: *mut u32);
    fn os_unfair_lock_unlock(p: *mut u32);
    fn feo_pipeline_rotate(
        hot: *mut Map,
        evict: *mut Map,
        warm: *mut Map,
        trimmed: *mut Map,
        retire: unsafe extern "C" fn(Id, *const c_void),
        context: *const c_void,
    ) -> u32;
    fn strtoul(s: *const c_char, end: *mut *mut c_char, base: i32) -> u64;
    fn __error() -> *mut i32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn feo_m7_dispatch_retire(value: Id);
    fn feo_m7_dispatch_cache_dirty();
    static feo_m7_dispatch_cache: Cache;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pso_cache_cap_for(working_set: u64, env: *const c_char) -> u32 {
    unsafe {
        if !env.is_null() && *env != 0 {
            *__error() = 0;
            let mut end = ptr::null_mut();
            let value = strtoul(env, &mut end, 10);
            if *__error() == 0 && !ptr::eq(end, env) && *end == 0 {
                return value.min(u32::MAX as u64) as u32;
            }
        }
    }
    if working_set > 0 && working_set < (6u64 << 30) {
        1000
    } else {
        2000
    }
}

unsafe extern "C" fn retire(value: Id, context: *const c_void) {
    unsafe {
        if context.is_null() {
            feo_m7_dispatch_retire(value);
        } else {
            (*context.cast_mut().cast::<Vec<Id>>()).push(value);
        }
    }
}

impl Generation {
    unsafe fn rotate(&self, drain: bool, trimmed: *mut Map, sink: *const c_void) -> u32 {
        let (hot, evict) = if drain {
            (ptr::null_mut(), ptr::null_mut())
        } else {
            (self.hot, self.evict)
        };
        unsafe { feo_pipeline_rotate(hot, evict, self.warm, trimmed, retire, sink) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_dispatch_rotate(why: *const c_char, warm_only: i32) -> u32 {
    unsafe {
        let cache = &feo_m7_dispatch_cache;
        let drain = warm_only != 0;
        let mut counts = [0; 4];
        for (g, c) in cache.pipelines.iter().zip(&mut counts) {
            *c = g.rotate(drain, ptr::null_mut(), ptr::null());
        }
        os_unfair_lock_lock(cache.lock);
        let mut drop = Vec::<Id>::with_capacity((*cache.base.warm).n as usize);
        let bases = cache
            .base
            .rotate(drain, cache.trimmed, (&raw mut drop).cast());
        if !drain {
            (*cache.archived).store((*cache.base.evict).n, Relaxed);
        }
        os_unfair_lock_unlock(cache.lock);
        if !drain {
            feo_m7_dispatch_cache_dirty();
        }
        for object in drop {
            feo_m7_dispatch_retire(object);
        }
        let retired = counts.iter().copied().fold(bases, u32::wrapping_add);
        if !drain {
            *cache.rotations = (*cache.rotations).wrapping_add(1);
        }
        *cache.retired = (*cache.retired).wrapping_add(retired as u64);
        if !drain || retired != 0 {
            let action = if drain { c"warm drain" } else { c"rotation" };
            let warm = cache
                .pipelines
                .iter()
                .fold(0u32, |n, g| n.wrapping_add((*g.warm).n));
            let hot = cache
                .pipelines
                .iter()
                .fold(0u32, |n, g| n.wrapping_add((*g.hot).n));
            dm_log(c"[dm] [nvn-mtl] pipeline cache %s (%s): retired %u (render %u, hybrid %u, mesh %u, compute %u, bases %u); warm %u, pinned/hot %u".as_ptr(),
                action.as_ptr(),why,retired,counts[0],counts[1],counts[2],counts[3],bases,warm,hot);
        }
        retired
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rotation {
    Idle,
    Drain,
    Rotate,
}

fn rotation(
    cap: u32,
    critical: bool,
    warm: u32,
    hot: [u32; 5],
    last: &mut u64,
    now: impl FnOnce() -> u64,
) -> Rotation {
    if cap == 0 {
        return Rotation::Idle;
    }
    if critical && warm != 0 {
        return Rotation::Drain;
    }
    let [render, hybrid, mesh, compute, bases] = hot.map(u64::from);
    let gpu = bases + mesh + compute;
    let all = render + hybrid + mesh + compute;
    if critical {
        if (gpu as u32) < (cap / 2).max(1) && (all as u32) < cap {
            return Rotation::Idle;
        }
    } else if gpu < u64::from(cap) && all < 2 * u64::from(cap) {
        return Rotation::Idle;
    }
    let time = now();
    let hard = gpu >= 2 * u64::from(cap) || all >= 4 * u64::from(cap);
    if !critical && !hard && *last != 0 && time >= *last && time - *last < 5_000_000_000 {
        return Rotation::Idle;
    }
    *last = time;
    Rotation::Rotate
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m7_dispatch_rotation(cap: u32, critical: i32) -> i32 {
    if cap == 0 {
        return 0;
    }
    unsafe {
        let cache = &feo_m7_dispatch_cache;
        let mut warm = 0;
        if critical != 0 {
            warm = cache
                .pipelines
                .iter()
                .fold(0u32, |n, g| n.wrapping_add((*g.warm).n));
            os_unfair_lock_lock(cache.lock);
            warm = warm.wrapping_add((*cache.base.warm).n);
            os_unfair_lock_unlock(cache.lock);
        }
        let [a, b, c, d] = cache.pipelines.each_ref().map(|g| (*g.evict).n);
        let hot = [a, b, c, d, (*cache.archived).load(Relaxed)];
        match rotation(cap, critical != 0, warm, hot, &mut *cache.last, || {
            clock_gettime_nsec_np(8)
        }) {
            Rotation::Idle => 0,
            Rotation::Drain => 1,
            Rotation::Rotate => 2,
        }
    }
}

// Dispatch-to-dispatch ordering is explicit in NVN. Copies, however, must
// see all earlier conflicting dispatch accesses, and vice versa. Keep the
// two range sets separate and merge duplicate bindings before testing them.
#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    unused: MaybeUninit<u16>,
    reg: u16,
    tail: MaybeUninit<[u8; 22]>,
}
#[repr(C)]
struct Bound {
    slot: MaybeUninit<u64>,
    address: u64,
    size: u64,
}
#[repr(C)]
struct StageBindings {
    list: *const Binding,
    ubo: *const Bound,
    ssbo: *const Bound,
    count: i32,
    slot: i32,
    stage: i32,
    read_only: u32,
    unknown: i32,
    dynamic: i32,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Span {
    lo: u64,
    hi: u64,
    write: bool,
}

#[repr(C)]
struct RangeSet {
    lo: *mut u64,
    hi: *mut u64,
    count: *mut i32,
}

impl RangeSet {
    unsafe fn hit(&self, r: Span) -> bool {
        unsafe {
            let n = *self.count as usize;
            (0..n).any(|i| r.lo < *self.hi.add(i) && *self.lo.add(i) < r.hi)
        }
    }

    unsafe fn note(&self, r: Span) {
        unsafe {
            let n = *self.count as usize;
            if (0..n).any(|i| r.lo == *self.lo.add(i) && r.hi == *self.hi.add(i)) {
                return;
            }
            *self.lo.add(n) = r.lo;
            *self.hi.add(n) = r.hi;
            *self.count += 1;
        }
    }

    unsafe fn everything(&self) {
        unsafe {
            *self.lo = 0;
            *self.hi = u64::MAX;
            *self.count = 1;
        }
    }
}

#[repr(C)]
struct Order {
    copy_write: RangeSet,
    copy_read: RangeSet,
    dispatch_write: RangeSet,
    dispatch_read: RangeSet,
    game_barrier: *mut i32,
    operations: *mut i32,
    stats: [*mut u64; 5],
}

unsafe extern "C" {
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    static feo_m7_dispatch_order: Order;
}

unsafe extern "C-unwind" {
    fn feo_m7_dispatch_open_blit() -> Id;
    fn feo_m7_dispatch_barrier();
    fn feo_m7_dispatch_allow_unknown() -> i32;
}

struct Access {
    entries: [MaybeUninit<Span>; 64],
    n: usize,
}

impl Access {
    fn new() -> Self {
        Self {
            entries: [MaybeUninit::uninit(); 64],
            n: 0,
        }
    }

    fn spans(&self) -> &[Span] {
        // All entries below n are initialized by add().
        unsafe { core::slice::from_raw_parts(self.entries.as_ptr().cast(), self.n) }
    }

    fn add(&mut self, lo: u64, len: u64, write: bool) -> Option<()> {
        if lo == 0 {
            return Some(());
        }
        let hi = lo.checked_add(len)?;
        if len == 0 || unsafe { nvn_sparse_alias(lo, hi) } != 0 {
            return None;
        }
        for item in &mut self.entries[..self.n] {
            let r = unsafe { item.assume_init_mut() };
            if r.lo == lo && r.hi == hi {
                r.write |= write;
                return Some(());
            }
        }
        self.entries.get_mut(self.n)?.write(Span { lo, hi, write });
        self.n += 1;
        Some(())
    }

    unsafe fn collect(
        &mut self,
        s: &StageBindings,
        extent: *const u32,
        indirect: u64,
    ) -> Option<()> {
        unsafe {
            self.add(indirect, 12, false)?;
            for i in 0..s.count {
                let b = &*s.list.add(i as usize);
                match b.kind {
                    1 | 6 | 12 => {
                        let reg = b.reg as usize;
                        if reg >= 16 {
                            return None;
                        }
                        let u = &*(if b.kind == 6 { s.ssbo } else { s.ubo }).add(reg);
                        let mut size = u.size;
                        if b.kind == 1 && !extent.is_null() {
                            let bound = *extent.add(reg) as u64;
                            if bound != 0 {
                                size = size.min(bound);
                            }
                        }
                        let write = b.kind == 6 && b.write != 0 && (s.read_only >> reg) & 1 == 0;
                        self.add(u.address, size, write)?;
                    }
                    // Sampler and driver data have no guest ranges.
                    2 | 7..=11 | 26 | 32 | 34 | 35 => (),
                    _ => return None,
                }
            }
        }
        Some(())
    }
}

impl Order {
    unsafe fn count(&self, index: usize) {
        unsafe {
            let p = self.stats[index];
            *p = (*p).wrapping_add(1);
        }
    }

    unsafe fn conflicts(&self, spans: &[Span]) -> bool {
        unsafe {
            *self.dispatch_write.count as usize + spans.len() > 256
                || *self.dispatch_read.count as usize + spans.len() > 256
                || spans
                    .iter()
                    .any(|&r| self.copy_write.hit(r) || (r.write && self.copy_read.hit(r)))
        }
    }

    unsafe fn record(&self, spans: Option<&[Span]>, barrier: impl FnOnce()) {
        unsafe {
            let pending = *self.operations != 0;
            let game = *self.game_barrier != 0;
            if let Some(spans) = spans {
                if pending && (game || self.conflicts(spans)) {
                    self.count(usize::from(!game));
                    barrier();
                } else {
                    self.count(3);
                }
                *self.game_barrier = 0;
                for &r in spans {
                    if r.write {
                        self.dispatch_write.note(r);
                    } else {
                        self.dispatch_read.note(r);
                    }
                }
            } else {
                if pending && (game || *self.copy_write.count != 0 || *self.copy_read.count != 0) {
                    self.count(2);
                    barrier();
                } else {
                    self.count(4);
                }
                *self.game_barrier = 0;
                self.dispatch_write.everything();
                self.dispatch_read.everything();
            }
            *self.operations = (*self.operations).wrapping_add(1);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_dispatch_order(
    bindings: StageBindings,
    extent: *const u32,
    indirect: u64,
) -> Id {
    unsafe {
        let state = &feo_m7_dispatch_order;
        let mut access = Access::new();
        let spans = access
            .collect(&bindings, extent, indirect)
            .map(|_| access.spans());
        if spans.is_none() && feo_m7_dispatch_allow_unknown() == 0 {
            state.count(2);
            *state.game_barrier = 0;
            return ptr::null_mut();
        }
        // Opening an encoder resets the sets. Read them only afterwards.
        let enc = feo_m7_dispatch_open_blit();
        state.record(spans, || feo_m7_dispatch_barrier());
        enc
    }
}

#[repr(C)]
#[derive(Default)]
struct LoopAbort {
    fence: u64,
    gpu: u64,
}

unsafe extern "C-unwind" {
    fn feo_m7_dispatch_post_loop(shader: Id, slot: *mut u32);
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_loop_state(
    shared: &mut LoopAbort,
    fence: u64,
    shader: Id,
    sites: u32,
    key: *const c_char,
    sub: *mut u64,
    gpu: *mut u64,
) -> u64 {
    if sites == 0 {
        return 0;
    }
    unsafe {
        if shared.fence != fence {
            shared.gpu = Arena::upload(0u32);
            shared.fence = fence;
        }
        if *sub != fence {
            let at = feo_transfer_arena(16);
            at.cpu.cast::<u64>().write(shared.gpu);
            let hit = at.cpu.add(8).cast::<u32>();
            hit.write(u32::MAX);
            if *sub == 0 {
                dm_log(c"[dm] [nvn-mtl] compute loop containment: kernel %s, %u loop sites (including helpers)".as_ptr(),key,sites);
            }
            *sub = fence;
            *gpu = at.gpu;
            feo_m7_dispatch_post_loop(shader, hit);
        }
        *gpu
    }
}

// Format conversion and scaled texture copies use a triangle in a fresh
// render pass per slice. A source can already be a view: compose its level
// and slice with the chain of parent views, retaining its original swizzle.
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource(u64);
#[repr(C)]
#[derive(Clone, Copy)]
struct Swizzle([u8; 4]);
#[repr(C)]
#[derive(Clone, Copy)]
struct Slice(usize, usize);
#[repr(C)]
struct Viewport(f64, f64, f64, f64, f64, f64);
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Scissor(usize, usize, usize, usize);
#[repr(C)]
struct ClearColor(f64, f64, f64, f64);

#[repr(C)]
struct Render {
    pipeline: Id,
    table: Id,
    sampler: Id,
    depth: Id,
}

unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
}

unsafe extern "C-unwind" {
    fn feo_m7_dispatch_copy_init() -> i32;
    fn feo_m7_dispatch_copy_pipeline(
        pf: usize,
        depth: i32,
        stencil: i32,
        scopy: i32,
        square: i32,
        linear: i32,
    ) -> Render;
    fn feo_m7_dispatch_pass_start(desc: Id) -> Id;
    fn feo_m7_dispatch_pass_end(encoder: Id);
    fn feo_m7_dispatch_pass_args(table: Id, gpu: u64, where_: *const c_char);
    fn feo_m7_dispatch_pass_close(draw: i32);
    fn feo_m7_dispatch_pass_done();
    fn feo_m7_dispatch_defer_view(view: Id);
    fn feo_m7_dispatch_pass_read(t: *const Texture, texture: Id);
    fn feo_m7_dispatch_pass_valid(texture: Id) -> i32;
}

impl Render {
    unsafe fn encode(
        &self,
        rp: Id,
        src: Id,
        stencil: Id,
        args: u64,
        rect: Scissor,
        target: Option<(usize, usize)>,
    ) {
        unsafe {
            let Scissor(x, y, width, height) = rect;
            let (viewport, label) = if let Some((w, h)) = target {
                feo_m7_dispatch_pass_close(1);
                (
                    Viewport(0., 0., w as f64, h as f64, 0., 1.),
                    c"draw texture table slot",
                )
            } else {
                (
                    Viewport(
                        x as isize as f64,
                        y as isize as f64,
                        width as f64,
                        height as f64,
                        0.,
                        1.,
                    ),
                    c"texture copy draw table slot",
                )
            };
            let encoder = feo_m7_dispatch_pass_start(rp);
            if !self.depth.is_null() {
                msg!(encoder,c"setDepthStencilState:",Id=>self.depth;());
            }
            msg!(encoder,c"setArgumentTable:atStages:",Id=>self.table,usize=>2;());
            let set = |tex: Id, i: usize| {
                let rid = msg!(tex,c"gpuResourceID";Resource);
                msg!(self.table,c"setTexture:atIndex:",Resource=>rid,usize=>i;());
            };
            set(src, 0);
            if !stencil.is_null() {
                set(stencil, 1);
            }
            let rid = msg!(self.sampler,c"gpuResourceID";Resource);
            msg!(self.table,c"setSamplerState:atIndex:",Resource=>rid,usize=>0;());
            feo_m7_dispatch_pass_args(self.table, args, label.as_ptr());
            msg!(encoder,c"setViewport:",Viewport=>viewport;());
            msg!(encoder,c"setScissorRect:",Scissor=>rect;());
            msg!(encoder,c"setRenderPipelineState:",Id=>self.pipeline;());
            msg!(encoder,c"drawPrimitives:vertexStart:vertexCount:",usize=>3,usize=>0,usize=>3;());
            feo_m7_dispatch_pass_end(encoder);
        }
    }
}

unsafe fn pass_descriptor() -> Owned {
    unsafe { Owned(msg!(objc_getClass(c"MTL4RenderPassDescriptor".as_ptr()),c"new";Id)) }
}

unsafe fn color_attachment(rp: Id) -> Id {
    unsafe {
        let attachments = msg!(rp,c"colorAttachments";Id);
        msg!(attachments,c"objectAtIndexedSubscript:",usize=>0;Id)
    }
}

unsafe fn attach(attachment: Id, dst: Id, level: usize, slice: usize, load: usize) {
    unsafe {
        msg!(attachment,c"setTexture:",Id=>dst;());
        msg!(attachment,c"setLevel:",usize=>level;());
        msg!(attachment,c"setSlice:",usize=>slice;());
        msg!(attachment,c"setLoadAction:",usize=>load;());
        msg!(attachment,c"setStoreAction:",usize=>1;());
    }
}

const SQUARE: i32 = 1 << 30;
const EDGE: i32 = 1 << 29;
const CLAMP: i32 = 1 << 28;
const MIRROR_X: i32 = 4;
const MIRROR_Y: i32 = 8;

#[repr(C)]
struct CopyDraw {
    src: Id,
    dst: Id,
    sl: u32,
    ss: u32,
    dl: u32,
    ds: u32,
    source: *const Region,
    destination: *const Region,
    linear: i32,
    flags: i32,
}

fn parameters(s: Region, d: Region, flags: i32, sw: u32, sh: u32) -> [f32; 12] {
    let edge = flags & EDGE != 0;
    let bounded = flags & (EDGE | CLAMP) != 0;
    let axis = |base: i32, n: i32, out: i32, mirror: i32| {
        let x = base as f32;
        let scale = if edge { 1. } else { n as f32 / out as f32 };
        let (first, step) = if flags & mirror != 0 {
            (x + n as f32, -scale)
        } else {
            (x, scale)
        };
        let (min, max) = if bounded {
            (x + 0.5, base.wrapping_add(n) as f32 - 0.5)
        } else {
            (-f32::MAX, f32::MAX)
        };
        (first, step, min, max)
    };
    let (x, sx, x0, x1) = axis(s.x, s.width, d.width, MIRROR_X);
    let (y, sy, y0, y1) = axis(s.y, s.height, d.height, MIRROR_Y);
    [
        x, y, sx, sy, d.x as f32, d.y as f32, sw as f32, sh as f32, x0, y0, x1, y1,
    ]
}

fn allowed_copy(s: Region, d: Region, flags: i32, src: usize, dst: usize) -> Option<bool> {
    if s.width <= 0 || s.height <= 0 || d.width <= 0 || d.height <= 0 {
        return None;
    }
    let depth = matches!(src, 250 | 252 | 260) && src == dst;
    if flags & EDGE != 0
        && (depth
            || d.x != 0
            || d.y != 0
            || d.width < s.width
            || d.height < s.height
            || flags & (MIRROR_X | MIRROR_Y) != 0)
    {
        return None;
    }
    if !depth
        && (feo_m7_dispatch_integer_depth(src) != 0 || feo_m7_dispatch_integer_depth(dst) != 0)
    {
        return None;
    }
    if matches!(dst,130..=153|160..=239) {
        return None;
    }
    Some(depth)
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_copy_draw(job: &CopyDraw) -> i32 {
    unsafe {
        let (s, d) = (*job.source, *job.destination);
        let (src, dst) = (job.src, job.dst);
        let sf = msg!(src,c"pixelFormat";usize);
        let df = msg!(dst,c"pixelFormat";usize);
        let Some(depth) = allowed_copy(s, d, job.flags, sf, df) else {
            return 0;
        };
        if msg!(dst,c"usage";usize) & 4 == 0
            || msg!(src,c"sampleCount";usize) > 1
            || msg!(dst,c"sampleCount";usize) > 1
            || feo_m7_dispatch_copy_init() == 0
        {
            return 0;
        }

        let mut root = src;
        let (mut level, mut slice) = (job.sl as usize, job.ss as usize);
        loop {
            let parent = msg!(root,c"parentTexture";Id);
            if parent.is_null() {
                break;
            }
            level += msg!(root,c"parentRelativeLevel";usize);
            slice += msg!(root,c"parentRelativeSlice";usize);
            root = parent;
        }
        let layers = |z: i32| Slice(slice.wrapping_add(s.z as usize).wrapping_add(z as usize), 1);
        let stencil_view = |z: i32| {
            Owned(
                msg!(root,c"newTextureViewWithPixelFormat:textureType:levels:slices:",
            usize=>261,usize=>2,Slice=>Slice(level,1),Slice=>layers(z);Id),
            )
        };
        let stencil = depth && df == DEPTH_STENCIL;
        let first = if stencil {
            stencil_view(0)
        } else {
            Owned(ptr::null_mut())
        };
        let scopy = !first.0.is_null();
        let square = job.flags & SQUARE != 0 && !depth;
        let linear = job.linear != 0 && !depth;
        let render = feo_m7_dispatch_copy_pipeline(
            df,
            depth.into(),
            stencil.into(),
            scopy.into(),
            square.into(),
            linear.into(),
        );
        if render.pipeline.is_null() {
            return 0;
        }
        let sw = mip(msg!(src,c"width";usize), job.sl) as u32;
        let sh = mip(msg!(src,c"height";usize), job.sl) as u32;
        let dw = mip(msg!(dst,c"width";usize), job.dl) as u32;
        let dh = mip(msg!(dst,c"height";usize), job.dl) as u32;
        if d.x.wrapping_add(d.width) as u32 > dw || d.y.wrapping_add(d.height) as u32 > dh {
            return 0;
        }
        let edge = job.flags & EDGE != 0;
        let full = edge || (d.x == 0 && d.y == 0 && d.width as u32 == dw && d.height as u32 == dh);
        let load = usize::from(!full);
        let values = parameters(s, d, job.flags, sw, sh);
        let rect = Scissor(
            d.x as usize,
            d.y as usize,
            d.width as usize,
            d.height as usize,
        );
        let swizzle = msg!(src,c"swizzle";Swizzle);
        feo_m7_dispatch_pass_close(0);
        for z in 0..if s.depth == 0 { 1 } else { s.depth } {
            let view = Owned(
                msg!(root,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
                usize=>sf,usize=>2,Slice=>Slice(level,1),Slice=>layers(z),Swizzle=>swizzle;Id),
            );
            let args = feo_transfer_arena(48);
            if view.0.is_null() || args.buffer.is_null() {
                feo_transfer_fault(84, 0);
                return i32::from(z > 0);
            }
            args.cpu.cast::<[f32; 12]>().write(values);
            let pass = pass_descriptor();
            let rp = pass.0;
            let a = if depth {
                msg!(rp,c"depthAttachment";Id)
            } else {
                color_attachment(rp)
            };
            if edge {
                msg!(rp,c"setRenderTargetWidth:",usize=>rect.2;());
                msg!(rp,c"setRenderTargetHeight:",usize=>rect.3;());
            }
            let layer = job.ds.wrapping_add(d.z as u32).wrapping_add(z as u32) as usize;
            attach(a, dst, job.dl as usize, layer, load);
            let later;
            let other = if scopy && z != 0 {
                later = stencil_view(z);
                later.0
            } else {
                first.0
            };
            if stencil {
                let st = msg!(rp,c"stencilAttachment";Id);
                attach(
                    st,
                    dst,
                    job.dl as usize,
                    layer,
                    if scopy { load } else { 2 },
                );
                msg!(st,c"setClearStencil:",u32=>0;());
            }
            render.encode(rp, view.0, other, args.gpu, rect, None);
            feo_m7_dispatch_defer_view(view.0);
            if !other.is_null() {
                feo_m7_dispatch_defer_view(other);
            }
        }
        feo_m7_dispatch_pass_done();
        static LOGGED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
        let once = &LOGGED[depth as usize];
        if !once.load(Relaxed) && !once.swap(true, Relaxed) {
            let mode = if linear { c" (bilinear)" } else { c"" };
            let note = if scopy {
                c" (depth + stencil)"
            } else if stencil {
                c" (no stencil view possible, cleared to 0)"
            } else {
                c""
            };
            dm_log(c"[dm] [nvn-mtl] format-converting / scaling texture copy: first case %dx%d format %lu → %dx%d format %lu%s%s".as_ptr(),
                s.width,s.height,sf,d.width,d.height,df,mode.as_ptr(),note.as_ptr());
        }
        1
    }
}

#[repr(C)]
struct DrawTexture {
    handle: u64,
    dst: [f32; 4],
    src: [f32; 4],
}

#[repr(C)]
struct DrawLayer {
    command: *const DrawTexture,
    source: Id,
    target: Id,
    rt: *const Texture,
    render: Render,
    clip: *const [i32; 4],
    level: u32,
    slice: u32,
    mask: u32,
    channels: u32,
}

fn draw_scissor(dst: [f32; 4], clip: Option<&[i32; 4]>, w: usize, h: usize) -> Option<Scissor> {
    let [x0, y0, x1, y1] = dst;
    let axis = |a: f32, b: f32, axis: usize, limit: usize| {
        let (mut lo, mut hi) = (a.min(b) as f64, a.max(b) as f64);
        if let Some(c) = clip {
            lo = lo.max(c[axis] as f64);
            hi = hi.min(c[axis] as f64 + c[axis + 2] as f64);
        }
        // Pixels are covered when their centres are in the rectangle.
        let start = (lo.max(0.) - 0.5).ceil() as usize;
        let end = (hi.min(limit as f64) - 0.5).ceil() as usize;
        (start, end.saturating_sub(start))
    };
    let (x, width) = axis(x0, x1, 0, w);
    let (y, height) = axis(y0, y1, 1, h);
    (width != 0 && height != 0).then_some(Scissor(x, y, width, height))
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_draw_layer(layer: &DrawLayer, out: &mut Region) -> i32 {
    unsafe {
        let c = &*layer.command;
        let dst = layer.target;
        let w = mip(msg!(dst,c"width";usize), layer.level);
        let h = mip(msg!(dst,c"height";usize), layer.level);
        let Some(rect) = draw_scissor(c.dst, layer.clip.as_ref(), w, h) else {
            return 0;
        };
        let Scissor(x, y, width, height) = rect;
        if layer.level == 0
            && (x != 0
                || y != 0
                || width != w
                || height != h
                || layer.mask & layer.channels != layer.channels)
        {
            feo_m7_dispatch_pass_read(layer.rt, dst);
        }
        let slot = feo_transfer_arena(32);
        if slot.buffer.is_null() {
            feo_transfer_fault(127, 0);
            return -1;
        }
        let [x0, y0, x1, y1] = c.dst;
        let [u0, v0, u1, v1] = c.src;
        slot.cpu.cast::<[f32; 8]>().write([
            x0,
            y0,
            (u1 - u0) / (x1 - x0),
            (v1 - v0) / (y1 - y0),
            u0,
            v0,
            msg!(layer.source,c"width";usize) as f32,
            msg!(layer.source,c"height";usize) as f32,
        ]);
        let pass = pass_descriptor();
        let a = color_attachment(pass.0);
        attach(
            a,
            dst,
            layer.level as usize,
            layer.slice as usize,
            if feo_m7_dispatch_pass_valid(dst) != 0 {
                1
            } else {
                2
            },
        );
        msg!(a,c"setClearColor:",ClearColor=>ClearColor(0.,0.,0.,0.);());
        layer.render.encode(
            pass.0,
            layer.source,
            ptr::null_mut(),
            slot.gpu,
            rect,
            Some((w, h)),
        );
        *out = Region {
            x: x as i32,
            y: y as i32,
            z: 0,
            width: width as i32,
            height: height as i32,
            depth: 1,
        };
        1
    }
}

// Compute jobs. A nonempty indirect dispatch always goes to the GPU, even
// if the CPU currently sees a zero count. Only the spill path needs to wait
// for those counts, since it has to size a per-threadgroup device buffer.
#[repr(C)]
struct Dispatch {
    grid: [i32; 3],
    caller: u64,
    indirect: u64,
}
#[repr(C)]
struct Indirect {
    buffer: Id,
    offset: u64,
    gpu: u64,
}
#[repr(C)]
struct Store {
    reg: u8,
    word: u16,
    value: u32,
}
#[repr(C)]
struct Kernel {
    program: Id,
    shader: Id,
    key: *const c_char,
    builtin: *const c_char,
    first: *const Store,
    groups: *const [u16; 3],
    spill: u32,
    stores: u32,
    ndve: i32,
    loops: u32,
    has_as: i32,
}
#[repr(C)]
struct Commands {
    uniform: *const Bound,
    storage: *const Bound,
    red: *const core::sync::atomic::AtomicI32,
    first: unsafe extern "C-unwind" fn(*const Bound, u64, u32),
    pipeline: unsafe extern "C-unwind" fn(Id) -> Id,
    engine: unsafe extern "C-unwind" fn(Id, i32) -> i32,
    upscale: unsafe extern "C-unwind" fn(Id) -> i32,
    wait: unsafe extern "C-unwind" fn(),
    encoder: unsafe extern "C-unwind" fn(Id, u64) -> Id,
    bind: unsafe extern "C-unwind" fn(Id, Id),
    args: unsafe extern "C-unwind" fn(Id, u64, usize),
    loop_state: unsafe extern "C-unwind" fn(Id) -> u64,
    direct: unsafe extern "C-unwind" fn(Id, Size, Size),
    indirect: unsafe extern "C-unwind" fn(Id, u64, Size),
    snapshot: unsafe extern "C-unwind" fn(Id, Id),
    end: unsafe extern "C-unwind" fn(Id),
}

unsafe extern "C" {
    fn nvn_host_readable(a: u64, n: u64) -> i32;
    fn dm_sdk_ounce() -> i32;
    static feo_m7_dispatch_commands: Commands;
}

unsafe extern "C-unwind" {
    fn mtl_gpu_addr(addr: u64, len: u64, buffer: *mut Id, offset: *mut u64, gpu: *mut u64) -> i32;
    fn feo_m7_dispatch_resolve(dp: *const Dispatch, ind: *const Indirect, out: *mut Kernel) -> i32;
    fn feo_m7_dispatch_builtin(shader: Id, dp: *const Dispatch, uniform: u64) -> Id;
    fn feo_m7_dispatch_prepare(kernel: *const Kernel, ind: u64);
    fn feo_m7_dispatch_use_upscale(shader: Id) -> i32;
    fn feo_m7_dispatch_max_buffer() -> u64;
    fn feo_m7_dispatch_encode(kernel: *const Kernel, dp: *const Dispatch) -> i32;
    fn feo_m7_dispatch_as_barrier();
    fn feo_m7_dispatch_dimensions(offset: *mut usize) -> Id;
    fn feo_m7_dispatch_visibility() -> usize;
}

fn once(flag: &AtomicBool) -> bool {
    !flag.load(Relaxed) && !flag.swap(true, Relaxed)
}

unsafe fn red(index: usize) -> bool {
    unsafe { (*feo_m7_dispatch_commands.red.add(index)).fetch_add(1, Relaxed) == 0 }
}

fn spill_groups(grid: [u32; 3]) -> u64 {
    let [x, y, z] = grid.map(u64::from);
    x.wrapping_mul(y).wrapping_mul(z).max(1)
}

impl Kernel {
    unsafe fn spill_groups(&self, dp: &Dispatch) -> Option<u64> {
        if self.spill == 0 {
            return Some(0);
        }
        unsafe {
            let mut grid = dp.grid.map(|n| n as u32);
            if dp.indirect != 0 {
                (feo_m7_dispatch_commands.wait)();
                if nvn_host_readable(dp.indirect, 12) == 0 {
                    if red(161) {
                        dm_log(c"[dm] [nvn-mtl] [RED] indirect dispatch of %s with threadgroup memory in a device buffer: its counts at %#llx are in an unmapped page of a sparse pool; skipped".as_ptr(),self.key,dp.indirect);
                    }
                    return None;
                }
                grid = (dp.indirect as *const [u32; 3]).read_unaligned();
                static FIRST: AtomicBool = AtomicBool::new(false);
                if once(&FIRST) {
                    dm_log(c"[dm] [nvn-mtl] compute shader %s: indirect dispatch with threadgroup memory in a device buffer; the replay waits for the GPU to read its %ux%ux%u workgroups".as_ptr(),
                        self.key,grid[0],grid[1],grid[2]);
                }
            }
            let n = spill_groups(grid);
            if n > feo_m7_dispatch_max_buffer().wrapping_sub(4 << 20) / self.spill as u64 {
                if red(162) {
                    dm_log(c"[dm] [nvn-mtl] [RED] dispatch of %s: %llu workgroups of %u bytes of threadgroup memory exceed Metal's largest buffer; skipped".as_ptr(),self.key,n,self.spill);
                }
                return None;
            }
            Some(n)
        }
    }

    unsafe fn embedded(&self, dp: &Dispatch, ind: &Indirect, ps: Id) {
        unsafe {
            let api = &feo_m7_dispatch_commands;
            let mut addresses = [0; 3];
            let uniform = (*api.uniform).address;
            for (i, (addr, len)) in [
                (uniform, 4),
                ((*api.storage).address, 8),
                ((*api.storage.add(1)).address, 8),
            ]
            .into_iter()
            .enumerate()
            {
                let (mut buffer, mut offset) = (ptr::null_mut(), 0);
                if mtl_addr(addr, len, &mut buffer, &mut offset) == 0 {
                    if red(30) {
                        dm_log(c"[dm] [nvn-mtl] [RED] embedded compute kernel %s does not have all its buffers bound".as_ptr(),self.builtin);
                    }
                    return;
                }
                addresses[i] = msg!(buffer,c"gpuAddress";u64).wrapping_add(offset);
            }
            let enc = feo_m7_dispatch_builtin(self.shader, dp, uniform);
            (api.bind)(enc, ps);
            for (i, a) in addresses.into_iter().enumerate() {
                (api.args)(enc, a, i);
            }
            dp.issue(enc, ind, Size(32, 1, 1));
            (api.end)(enc);
        }
    }

    unsafe fn run(&self, dp: &Dispatch, ind: &Indirect) {
        unsafe {
            let api = &feo_m7_dispatch_commands;
            let cs = self.shader;
            let mut ps = ptr::null_mut();
            if self.ndve < 0 {
                ps = (api.pipeline)(cs);
                if ps.is_null() {
                    return;
                }
            }
            if !self.builtin.is_null() {
                self.embedded(dp, ind, ps);
                return;
            }
            let [x, y, z] = *self.groups;
            if x == 0 {
                if red(29) {
                    dm_log(
                        c"[dm] [nvn-mtl] [RED] compute shader lacks threadgroup size reflection"
                            .as_ptr(),
                    );
                }
                return;
            }
            for i in 0..self.stores {
                let store = &*self.first.add(i as usize);
                (api.first)(
                    api.storage.add(store.reg as usize),
                    store.word as u64,
                    store.value,
                );
            }
            feo_m7_dispatch_prepare(self, dp.indirect);
            if self.ndve >= 0 && (api.engine)(cs, self.ndve) != 0 {
                return;
            }
            if ps.is_null() {
                ps = (api.pipeline)(cs);
                if ps.is_null() {
                    return;
                }
            }
            if feo_m7_dispatch_use_upscale(cs) != 0 && dp.indirect == 0 && (api.upscale)(cs) != 0 {
                return;
            }
            let Some(groups) = self.spill_groups(dp) else {
                return;
            };
            // Resolve sampled format upgrades before dispatch_enc_cs inserts
            // the copy-to-dispatch barrier. A newly enabled length table can
            // change the pipeline key, so look it up again in that case.
            if feo_m7_dispatch_encode(self, dp) != 0 {
                ps = (api.pipeline)(cs);
                if ps.is_null() {
                    return;
                }
            }
            let enc = (api.encoder)(cs, dp.indirect);
            if self.has_as != 0 {
                feo_m7_dispatch_as_barrier();
            }
            (api.bind)(enc, ps);
            if self.loops != 0 {
                (api.args)(enc, (api.loop_state)(cs), 28);
            }
            if groups != 0 {
                let slot = feo_transfer_arena((groups * self.spill as u64) as usize);
                (api.args)(enc, slot.gpu, 30);
                static FIRST: AtomicBool = AtomicBool::new(false);
                if once(&FIRST) {
                    dm_log(c"[dm] [nvn-mtl] compute shader %s: %u bytes of threadgroup memory a workgroup, past Metal's %d, from a device buffer (first dispatch %llu workgroups)".as_ptr(),self.key,self.spill,32768i32,groups);
                }
            }
            if dp.indirect != 0 {
                ind.copy_dimensions(enc);
            }
            dp.issue(enc, ind, Size(x as usize, y as usize, z as usize));
            (api.snapshot)(cs, enc);
        }
    }
}

impl Indirect {
    unsafe fn copy_dimensions(&self, enc: Id) {
        unsafe {
            let mut offset = 0;
            let dst = feo_m7_dispatch_dimensions(&mut offset);
            if dst.is_null() {
                return;
            }
            let copy = |at: usize| {
                msg!(enc,c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:",Id=>self.buffer,usize=>self.offset as usize,
                    Id=>dst,usize=>at,usize=>12;());
            };
            copy(offset);
            if dm_sdk_ounce() != 0 {
                copy(offset.wrapping_sub(0x200).wrapping_add(4));
            }
            msg!(enc,c"barrierAfterEncoderStages:beforeEncoderStages:visibilityOptions:",usize=>1<<28,usize=>1<<27,usize=>feo_m7_dispatch_visibility();());
        }
    }
}

impl Dispatch {
    unsafe fn issue(&self, enc: Id, ind: &Indirect, tg: Size) {
        unsafe {
            if self.indirect != 0 {
                (feo_m7_dispatch_commands.indirect)(enc, ind.gpu, tg);
            } else {
                let [x, y, z] = self.grid.map(|v| v as usize);
                (feo_m7_dispatch_commands.direct)(enc, Size(x, y, z), tg);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m7_dispatch_compute(dp: &Dispatch) {
    unsafe {
        let mut ind = Indirect {
            buffer: ptr::null_mut(),
            offset: 0,
            gpu: 0,
        };
        if dp.indirect != 0 {
            if mtl_gpu_addr(
                dp.indirect,
                12,
                &mut ind.buffer,
                &mut ind.offset,
                &mut ind.gpu,
            ) == 0
            {
                if red(94) {
                    dm_log(c"[dm] [nvn-mtl] [RED] indirect dispatch skipped: argument address %#llx is in no memory pool".as_ptr(),dp.indirect);
                }
                return;
            }
            static FIRST: AtomicBool = AtomicBool::new(false);
            if once(&FIRST) {
                dm_log(c"[dm] [nvn-mtl] indirect dispatch: first time (the GPU reads the threadgroup counts from %#llx)".as_ptr(),dp.indirect);
            }
        }
        let mut kernel = MaybeUninit::uninit();
        if feo_m7_dispatch_resolve(dp, &ind, kernel.as_mut_ptr()) == 0 {
            return;
        }
        let kernel = kernel.assume_init();
        // Resolve transfers a +1 reference. NvProg owns the selected shader.
        let _program = Owned(kernel.program);
        kernel.run(dp, &ind);
    }
}

#[cfg(test)]
#[path = "checks/metal_m7_dispatch.rs"]
mod tests;
