// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan blits, resolves and buffer/image copies. Replay holds the queue
//! lock and retains the command arena and image handles. Each FFI callback
//! consumes one stack plan synchronously, including all its array layers.
//! Only the immutable image prefix is borrowed during replay.

use std::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr, slice,
    sync::atomic::{AtomicBool, Ordering},
};

type Handle = *mut c_void;
type Offset = [i32; 3];
type Extent = [u32; 3];

const COLOR: u8 = 0;
const INTEGER: u8 = 1;
const DEPTH: u8 = 2;
const DEPTH_STENCIL: u8 = 3;
const STENCIL: u8 = 4;
const BLOCK: u8 = 5;

const COLOR_ASPECT: u32 = 1;
const DEPTH_ASPECT: u32 = 2;
const STENCIL_ASPECT: u32 = 4;
const IMAGE_2D: u32 = 1;
const IMAGE_3D: u32 = 2;
const NEAREST: u32 = 0;
const DEPTH_OPTION: usize = 1;
const STENCIL_OPTION: usize = 2;

#[repr(C)]
struct Format {
    vk: u32,
    pixel: usize,
    vertex: usize,
    bytes: u8,
    block_width: u8,
    block_height: u8,
    kind: u8,
    conversion: u8,
}

#[repr(C)]
struct Image {
    texture: Handle,
    format: *const Format,
    vk: u32,
    kind: u32,
    extent: Extent,
    mips: u32,
    layers: u32,
    samples: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Layers {
    aspect: u32,
    level: u32,
    base: u32,
    count: u32,
}

#[repr(C)]
struct Blit {
    src: Layers,
    a: [Offset; 2],
    dst: Layers,
    b: [Offset; 2],
}

#[repr(C)]
struct Resolve {
    src: Layers,
    offset: Offset,
    dst: Layers,
    origin: Offset,
    size: Extent,
}

#[repr(C)]
struct BlitCommand {
    src: *const Image,
    dst: *const Image,
    filter: u32,
    count: u32,
    regions: [Blit; 0],
}

#[repr(C)]
struct ResolveCommand {
    src: *const Image,
    dst: *const Image,
    count: u32,
    regions: [Resolve; 0],
}

// Values 0..5 index the renderer's transfer fragment functions.
#[repr(u32)]
enum Op {
    Float,
    Uint,
    Int,
    ResolveUint,
    ResolveInt,
    Depth,
    Copy,
    Resolve,
}

#[repr(C)]
struct Transfer {
    src: Layers,
    dst: Layers,
    start: Offset,
    end: Offset,
    origin: Offset,
    size: Extent,
    temporary: [u32; 2],
    op: Op,
    filter: u32,
}

#[repr(C)]
struct BufferCopy {
    offset: u64,
    row_length: u32,
    image_height: u32,
    layers: Layers,
    origin: Offset,
    extent: Extent,
}

// Exact layout of ConvParams in the existing Metal compute shader.
#[repr(C)]
#[derive(Default)]
struct Conversion {
    offset: u64,
    packed_row: u64,
    packed_slice: u64,
    expanded_row: u64,
    expanded_slice: u64,
    conversion: u32,
    width: u32,
    height: u32,
    slices: u32,
    expanded_bytes: u32,
    pad: u32,
}

#[repr(C)]
struct BufferRegion {
    params: Conversion,
    staging: u64,
    offset: u64,
    row: u64,
    stride: u64,
    image_pitch: u64,
    origin: [usize; 3],
    size: [usize; 3],
    options: usize,
    count: u32,
    layer: u32,
    level: u32,
}

const _: () = {
    assert!(offset_of!(Image, extent) == 24 && offset_of!(Format, kind) == 27);
    assert!(offset_of!(ResolveCommand, regions) == 20 && size_of::<Resolve>() == 68);
    assert!(offset_of!(BlitCommand, regions) == 24 && size_of::<Blit>() == 80);
    assert!(size_of::<Transfer>() == 96 && size_of::<BufferCopy>() == 56);
    assert!(size_of::<Conversion>() == 64 && offset_of!(Conversion, conversion) == 40);
    assert!(size_of::<BufferRegion>() == 176 && offset_of!(BufferRegion, origin) == 104);
};

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn feo_vk_fmt_is_signed_int(f: *const c_void) -> i32;
    fn feo_vk_conv_ob(conversion: i32) -> u32;
    fn feo_vk_encode_image(state: Handle, src: &Image, dst: &Image, plan: &Transfer);
    fn feo_vk_encode_buffer(
        state: Handle,
        image: &Image,
        buffer: Handle,
        readback: i32,
        plan: &BufferRegion,
    );
}

// Match RED1's single diagnostic per site, including its process lifetime.
macro_rules! red_once {
    ($format:literal $(, $value:expr)* $(,)?) => {{
        static REPORTED: AtomicBool = AtomicBool::new(false);
        if !REPORTED.swap(true, Ordering::Relaxed) {
            unsafe { dm_log($format.as_ptr() $(, $value)*) };
        }
    }};
}

impl Image {
    fn mip(&self, level: u32) -> Extent {
        if level >= u32::BITS {
            return [1; 3];
        }
        self.extent.map(|v| (v >> level).max(1))
    }

    fn contains(&self, layers: Layers) -> bool {
        !self.texture.is_null()
            && layers.level < self.mips
            && layers.count != 0
            && layers.base < self.layers
            && layers.count <= self.layers - layers.base
    }

    // Resolve signedness once per command, even for multi-region copies.
    fn color_type(&self) -> (u8, bool) {
        // Every image retained by the renderer has a static format entry.
        let kind = unsafe { (*self.format).kind };
        let signed =
            kind == INTEGER && unsafe { feo_vk_fmt_is_signed_int(self.format.cast()) != 0 };
        (kind, signed)
    }
}

fn within(pos: Offset, extent: Extent) -> bool {
    pos.into_iter()
        .zip(extent)
        .all(|(n, limit)| n >= 0 && n as u32 <= limit)
}

struct Pair<'a> {
    a: &'a Image,
    b: &'a Image,
    src_kind: u8,
    signed: bool,
}

impl Pair<'_> {
    fn valid_layers(&self, src: Layers, dst: Layers) -> bool {
        self.a.contains(src)
            && self.b.contains(dst)
            && src.count == dst.count
            && src.aspect == dst.aspect
    }

    fn blit(&self, r: &Blit, filter: u32, (dst_kind, dst_signed): (u8, bool)) -> Option<Transfer> {
        let [a0, a1] = r.a;
        let [b0, b1] = r.b;
        let src = self.a.mip(r.src.level);
        let dst = self.b.mip(r.dst.level);
        if !self.valid_layers(r.src, r.dst)
            || !within(a0, src)
            || !within(a1, src)
            || !within(b0, dst)
            || !within(b1, dst)
        {
            red_once!(c"[dm] [vk] [RED] invalid or unsupported vkCmdBlitImage region");
            return None;
        }
        // The offset tests above bound each endpoint to 0..=i32::MAX.
        let delta = [b1[0] - b0[0], b1[1] - b0[1], b1[2] - b0[2]];
        let source_delta = [a1[0] - a0[0], a1[1] - a0[1], a1[2] - a0[2]];
        if delta.contains(&0) || source_delta.contains(&0) {
            return None;
        }
        let same = self.a.vk == self.b.vk;
        let nearest = filter == NEAREST;
        let aspect = r.src.aspect;
        let exact_aspect = match self.src_kind {
            COLOR | INTEGER | BLOCK => aspect == COLOR_ASPECT,
            DEPTH => aspect == DEPTH_ASPECT,
            STENCIL => aspect == STENCIL_ASPECT,
            DEPTH_STENCIL => aspect == DEPTH_ASPECT | STENCIL_ASPECT,
            _ => false,
        };
        // Native copies preserve compressed blocks and both depth/stencil
        // planes. A flipped or scaled region instead needs a draw.
        let copy = exact_aspect
            && same
            && self.a.kind == self.b.kind
            && delta == source_delta
            && delta[0] > 0
            && delta[1] > 0
            && delta[2] > 0
            && (nearest || matches!(self.src_kind, COLOR | BLOCK));
        if copy {
            return Some(Transfer {
                src: r.src,
                dst: r.dst,
                start: a0,
                end: [0; 3],
                origin: b0,
                size: delta.map(i32::unsigned_abs),
                temporary: [0; 2],
                op: Op::Copy,
                filter,
            });
        }
        let plane = self.a.kind != IMAGE_3D
            && self.b.kind != IMAGE_3D
            && a0[2] == 0
            && b0[2] == 0
            && a1[2] == 1
            && b1[2] == 1;
        let op = match (aspect, self.src_kind, dst_kind) {
            (DEPTH_ASPECT, DEPTH | DEPTH_STENCIL, _) if plane && same && nearest => Op::Depth,
            (COLOR_ASPECT, COLOR | BLOCK, COLOR) if plane => Op::Float,
            (COLOR_ASPECT, INTEGER, INTEGER) if plane && nearest && self.signed == dst_signed => {
                if self.signed {
                    Op::Int
                } else {
                    Op::Uint
                }
            }
            _ => {
                red_once!(c"[dm] [vk] [RED] unsupported vkCmdBlitImage format or region: format %d type %d (%d,%d,%d)-(%d,%d,%d) to %d type %d (%d,%d,%d)-(%d,%d,%d), aspect %#x filter %d",
                    self.a.vk as i32, self.a.kind as i32, a0[0], a0[1], a0[2], a1[0], a1[1], a1[2],
                    self.b.vk as i32, self.b.kind as i32, b0[0], b0[1], b0[2], b1[0], b1[1], b1[2], aspect, filter as i32);
                return None;
            }
        };
        // A Metal viewport has positive dimensions. Reflect the source
        // endpoints independently for each reversed destination axis.
        let x = usize::from(delta[0] < 0);
        let y = usize::from(delta[1] < 0);
        Some(Transfer {
            src: r.src,
            dst: r.dst,
            start: [r.a[x][0], r.a[y][1], 0],
            end: [r.a[1 - x][0], r.a[1 - y][1], 0],
            origin: [b0[0].min(b1[0]), b0[1].min(b1[1]), 0],
            size: delta.map(i32::unsigned_abs),
            temporary: [0; 2],
            op,
            filter,
        })
    }

    fn resolve(&self, r: &Resolve) -> Option<Transfer> {
        let src = self.a.mip(r.src.level);
        let dst = self.b.mip(r.dst.level);
        let fits = |p: Offset, ext: Extent| {
            p[2] == 0
                && within(p, ext)
                && r.size[0] <= ext[0] - p[0] as u32
                && r.size[1] <= ext[1] - p[1] as u32
        };
        if !self.valid_layers(r.src, r.dst)
            || r.src.aspect != COLOR_ASPECT
            || r.size[2] != 1
            || r.size[0] == 0
            || r.size[1] == 0
            || !fits(r.offset, src)
            || !fits(r.origin, dst)
        {
            red_once!(c"[dm] [vk] [RED] invalid or unsupported vkCmdResolveImage region");
            return None;
        }
        // Integer resolves read sample zero. Metal's native floating-point
        // resolve covers the full surface, so partial writes need a temporary.
        let mut temporary = [0; 2];
        let op = if self.src_kind == INTEGER {
            if self.signed {
                Op::ResolveInt
            } else {
                Op::ResolveUint
            }
        } else {
            if r.offset != [0; 3]
                || r.origin != [0; 3]
                || r.size[..2] != src[..2]
                || src[..2] != dst[..2]
            {
                temporary = [src[0], src[1]];
            }
            Op::Resolve
        };
        Some(Transfer {
            src: r.src,
            dst: r.dst,
            start: r.offset,
            end: [
                (r.offset[0] as u32 + r.size[0]) as i32,
                (r.offset[1] as u32 + r.size[1]) as i32,
                0,
            ],
            origin: r.origin,
            size: r.size,
            temporary,
            op,
            filter: NEAREST,
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_blit_image(state: Handle, command: *const BlitCommand) {
    // The recording arena stores the flexible array at offsetof(r).
    // This matters for c_resolve, whose array starts inside tail padding.
    let (a, b, filter, regions) = unsafe {
        (
            &*(*command).src,
            &*(*command).dst,
            (*command).filter,
            slice::from_raw_parts(
                ptr::addr_of!((*command).regions).cast::<Blit>(),
                (*command).count as usize,
            ),
        )
    };
    let (src_kind, signed) = a.color_type();
    let dst = b.color_type();
    let pair = Pair {
        a,
        b,
        src_kind,
        signed,
    };
    for region in regions {
        if let Some(plan) = pair.blit(region, filter, dst) {
            unsafe { feo_vk_encode_image(state, a, b, &plan) };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_resolve_image(state: Handle, command: *const ResolveCommand) {
    let (a, b, regions) = unsafe {
        (
            &*(*command).src,
            &*(*command).dst,
            slice::from_raw_parts(
                ptr::addr_of!((*command).regions).cast::<Resolve>(),
                (*command).count as usize,
            ),
        )
    };
    let (src_kind, signed) = a.color_type();
    if a.kind != IMAGE_2D || b.kind != IMAGE_2D || !matches!(src_kind, COLOR | INTEGER) {
        red_once!(c"[dm] [vk] [RED] vkCmdResolveImage requires a 2D color format");
        return;
    }
    let pair = Pair {
        a,
        b,
        src_kind,
        signed,
    };
    for region in regions {
        if let Some(plan) = pair.resolve(region) {
            unsafe { feo_vk_encode_image(state, a, b, &plan) };
        }
    }
}

#[cold]
fn size_overflow(vk: i32) {
    red_once!(
        c"[dm] [vk] [RED] converted format copy size overflow (format %d)",
        vk
    );
}

struct BufferTransfer<'a> {
    image: &'a Image,
    format: &'a Format,
    expanded_bytes: u32,
    readback: bool,
    base: u64,
    length: u64,
    max_staging: u64,
}

impl BufferTransfer<'_> {
    // A depth/stencil plane is tightly packed independently of the combined
    // texture's size. Stencil never goes through the D24 conversion kernel.
    fn layout(&self, r: &BufferCopy) -> (u64, u64, usize) {
        let (bytes, option) = match self.format.kind {
            DEPTH_STENCIL if r.layers.aspect & STENCIL_ASPECT != 0 => (1, STENCIL_OPTION),
            DEPTH_STENCIL => (4, DEPTH_OPTION),
            _ => (u64::from(self.format.bytes), 0),
        };
        let blocks = |pitch: u32, dimension: u32, block: u8| {
            let n = if pitch == 0 { dimension } else { pitch };
            let block = u32::from(block);
            u64::from(n.wrapping_add(block - 1) / block)
        };
        let row = blocks(r.row_length, r.extent[0], self.format.block_width) * bytes;
        let rows = blocks(r.image_height, r.extent[1], self.format.block_height);
        (row, rows, option)
    }

    fn region(&self, r: &BufferCopy) -> Option<BufferRegion> {
        let volume = self.image.kind == IMAGE_3D;
        let (row, rows, options) = self.layout(r);
        let stride = row.wrapping_mul(rows);
        let mut plan = BufferRegion {
            params: Conversion::default(),
            staging: 0,
            offset: self.base.wrapping_add(r.offset),
            row,
            stride,
            image_pitch: stride,
            origin: [
                r.origin[0] as usize,
                r.origin[1] as usize,
                if volume { r.origin[2] as usize } else { 0 },
            ],
            size: [
                r.extent[0] as usize,
                r.extent[1] as usize,
                if volume { r.extent[2] as usize } else { 1 },
            ],
            options,
            count: if volume { 1 } else { r.layers.count },
            layer: if volume { 0 } else { r.layers.base },
            level: r.layers.level,
        };
        if self.format.conversion != 0 && options != STENCIL_OPTION {
            self.convert(r, rows, &mut plan)?;
        }
        if !self.readback && !volume && self.image.layers <= 1 {
            plan.image_pitch = 0;
        }
        Some(plan)
    }

    fn convert(&self, r: &BufferCopy, image_rows: u64, plan: &mut BufferRegion) -> Option<()> {
        let volume = self.image.kind == IMAGE_3D;
        let [width, height, depth] = r.extent;
        let slices = if volume { depth } else { r.layers.count };
        if width == 0 || height == 0 || slices == 0 {
            return None;
        }
        let vk = self.image.vk as i32;
        if !self.image.contains(r.layers)
            || r.origin[0] < 0
            || r.origin[1] < 0
            || (volume && r.origin[2] < 0)
        {
            red_once!(
                c"[dm] [vk] [RED] converted format copy out of image bounds (format %d)",
                vk
            );
            return None;
        }
        let mip = self.image.mip(r.layers.level);
        let dimensions = if volume { 3 } else { 2 };
        if (0..dimensions)
            .any(|i| u64::from(r.origin[i] as u32) + u64::from(r.extent[i]) > u64::from(mip[i]))
        {
            red_once!(
                c"[dm] [vk] [RED] converted format copy region exceeds mip extent (format %d)",
                vk
            );
            return None;
        }

        let conversion = u32::from(self.format.conversion);
        let expanded_bytes = self.expanded_bytes;
        let expanded_row = u64::from(width) * u64::from(expanded_bytes);
        let Some(expanded_slice) = expanded_row.checked_mul(u64::from(height)) else {
            size_overflow(vk);
            return None;
        };
        let Some(total) = expanded_slice
            .checked_mul(u64::from(slices))
            .filter(|&size| size <= self.max_staging)
        else {
            red_once!(
                c"[dm] [vk] [RED] converted format copy buffer too large (format %d)",
                vk
            );
            return None;
        };

        // Include the last active row only, excluding trailing padding.
        // Reject wrapped offsets before they can reach the compute shader.
        let packed = (|| {
            let offset = self.base.checked_add(r.offset)?;
            let stride = plan.row.checked_mul(image_rows)?;
            let preceding = u64::from(slices - 1).checked_mul(stride)?;
            let rows = u64::from(height - 1).checked_mul(plan.row)?;
            let last = u64::from(width) * u64::from(self.format.bytes);
            Some((offset, preceding.checked_add(rows)?.checked_add(last)?))
        })();
        let Some((offset, needed)) = packed else {
            size_overflow(vk);
            return None;
        };
        if offset > self.length || needed > self.length - offset {
            red_once!(c"[dm] [vk] [RED] converted format copy exceeds buffer bounds (format %d, off %llu need %llu len %llu)",
                vk, offset, needed, self.length);
            return None;
        }
        plan.params = Conversion {
            offset,
            packed_row: plan.row,
            packed_slice: plan.stride,
            expanded_row,
            expanded_slice,
            conversion,
            width,
            height,
            slices,
            expanded_bytes,
            pad: 0,
        };
        plan.staging = total;
        plan.offset = 0;
        plan.row = expanded_row;
        plan.stride = expanded_slice;
        plan.image_pitch = expanded_slice;
        Some(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_buffer_regions(
    state: Handle,
    image: &Image,
    buffer: Handle,
    readback: i32,
    base: u64,
    length: u64,
    max_staging: u64,
    count: u32,
    regions: *const BufferCopy,
) {
    let format = unsafe { &*image.format };
    let transfer = BufferTransfer {
        image,
        format,
        expanded_bytes: if format.conversion == 0 {
            0
        } else {
            unsafe { feo_vk_conv_ob(i32::from(format.conversion)) }
        },
        readback: readback != 0,
        base,
        length,
        max_staging,
    };
    for i in 0..count {
        let region = unsafe { &*regions.add(i as usize) };
        if let Some(plan) = transfer.region(region) {
            unsafe { feo_vk_encode_buffer(state, image, buffer, readback, &plan) };
        }
    }
}
