// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Converted upload and readback run on the same command buffer as the blit.
//! This preserves ordering for GPU-generated data without waiting on the CPU.
use super::*;

const COPY_BUFFER_IMAGE: u32 = 12;
const COPY_IMAGE_BUFFER: u32 = 16;
const STORAGE_PRIVATE: usize = 2 << 4;

#[repr(C)]
struct CopyCommand {
    src: Id,
    dst: Id,
    count: u32,
    regions: [u64; 0], // aligned tail of VkBufferImageCopy records
}

#[repr(C)]
struct Conversion {
    offset: u64,
    packed_row: u64,
    packed_slice: u64,
    expanded_row: u64,
    expanded_slice: u64,
    conversion: u32,
    width: u32,
    height: u32,
    depth: u32,
    expanded_bytes: u32,
    pad: u32,
}

#[repr(C)]
struct Region {
    params: Conversion,
    staging: u64,
    offset: u64,
    row: u64,
    stride: u64,
    image_pitch: u64,
    origin: Triple,
    size: Triple,
    options: usize,
    count: u32,
    layer: u32,
    level: u32,
}

const _: () = {
    assert!(offset_of!(CopyCommand, regions) == 24);
    assert!(size_of::<Conversion>() == 64 && offset_of!(Conversion, width) == 44);
    assert!(size_of::<Region>() == 176 && offset_of!(Region, origin) == 104);
};

unsafe extern "C" {
    fn feo_vk_buffer_regions(
        state: Id,
        image: *const Image,
        buffer: Id,
        readback: i32,
        base: u64,
        length: u64,
        max_staging: u64,
        count: u32,
        regions: *const u64,
    );
}

struct Cache {
    library: Owned,
    pipelines: [Owned; 2],
    failed: bool,
}
const fn empty() -> Cache {
    Cache {
        library: Owned::empty(),
        pipelines: [Owned::empty(), Owned::empty()],
        failed: false,
    }
}
static CACHE: QueueCache<Cache> = QueueCache(UnsafeCell::new(empty()));

pub(super) unsafe fn reset() {
    unsafe { *CACHE.0.get() = empty() }
}

const CONVERSION_SOURCE: &CStr = match CStr::from_bytes_with_nul(
    concat!(
        include_str!(concat!(env!("FEO_VK_MSL"), "/conv_msl.metal")),
        "\0"
    )
    .as_bytes(),
) {
    Ok(source) => source,
    Err(_) => panic!("invalid Vulkan conversion shader"),
};

unsafe fn pipeline(pack: bool) -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        let slot = &mut cache.pipelines[usize::from(pack)];
        if !slot.0.is_null() || cache.failed {
            return slot.0;
        }
        let mut error = null_mut();
        if cache.library.0.is_null() {
            let options = Owned(new(c"MTLCompileOptions"));
            // Safe math is required to retain the specified D24 NaN handling.
            let mode = sel_registerName(c"setMathMode:".as_ptr());
            if msg!(options.0, "respondsToSelector:" => bool, mode => Id) {
                msg!(options.0, "setMathMode:" => (), 0 => isize);
            } else {
                msg!(options.0, "setFastMathEnabled:" => (), false => bool);
            }
            cache.library = library(CONVERSION_SOURCE, options.0, &mut error);
        }
        let name = if pack {
            c"conv_pack_buf"
        } else {
            c"conv_unpack_buf"
        };
        *slot = compute_pipeline(cache.library.0, name, &mut error);
        if slot.0.is_null() {
            cache.failed = true;
            let description = if error.is_null() {
                c"missing function".as_ptr()
            } else {
                error_text(error)
            };
            let direction = if pack { c"pack" } else { c"unpack" };
            dm_log(
                c"[dm] [vk] [RED] converted format copy kernel (%s): %s".as_ptr(),
                direction.as_ptr(),
                description,
            );
        }
        slot.0
    }
}

unsafe fn dispatch(state: Id, pipeline: Id, src: Id, dst: Id, params: &Conversion) {
    unsafe {
        split_for_transfer(state);
        let compute = msg!((*state.cast::<Replay>()).cb, "computeCommandEncoder" => Id);
        if compute.is_null() {
            red_once!("cannot create compute encoder for converted format copy");
            return;
        }
        msg!(compute, "setComputePipelineState:" => (), pipeline => Id);
        set_buffer(compute, src, 0, 0);
        set_buffer(compute, dst, 0, 1);
        msg!(compute, "setBytes:length:atIndex:" => (), params => *const Conversion, size_of::<Conversion>() => usize, 2 => usize);
        let grid = Triple(
            params.width.div_ceil(16) as usize,
            params.height.div_ceil(16) as usize,
            params.depth as usize,
        );
        msg!(compute, "dispatchThreadgroups:threadsPerThreadgroup:" => (), grid => Triple, Triple(16, 16, 1) => Triple);
        msg!(compute, "endEncoding" => ());
    }
}

pub(crate) unsafe fn transfer_buffer(state: Id, op: u32, command: Id) {
    unsafe {
        let x = &*command.cast::<CopyCommand>();
        let readback = op == COPY_IMAGE_BUFFER;
        let (image, buffer) = if readback {
            (x.src, x.dst)
        } else {
            (x.dst, x.src)
        };
        let image = &*image.cast::<Image>();
        let buffer = &*buffer.cast::<Buffer>();
        if buffer.memory.is_null() || image.texture.is_null() {
            if readback {
                red_once!("the readback buffer has no bound memory or the image was not created");
            } else {
                red_once!("the upload buffer has no bound memory or the image was not created");
            }
            return;
        }
        // Keep the backing buffer alive across each synchronous callback.
        let metal = Owned(retain(feo_vk_mem_buf(buffer.memory)));
        let (length, limit) = if (*image.format).conversion != 0 {
            (
                msg!(metal.0, "length" => u64),
                msg!(device(), "maxBufferLength" => u64),
            )
        } else {
            (0, 0)
        };
        feo_vk_buffer_regions(
            state,
            image,
            metal.0,
            i32::from(readback),
            buffer.offset as u64,
            length,
            limit,
            x.count,
            command.byte_add(offset_of!(CopyCommand, regions)).cast(),
        );
        N_COPY.fetch_add(u64::from(x.count), Ordering::SeqCst);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_encode_buffer(
    state: Id,
    image: &Image,
    raw: Id,
    readback: i32,
    p: &Region,
) {
    unsafe {
        let readback = readback != 0;
        let staging;
        let (pso, transfer) = if p.staging != 0 {
            let pso = pipeline(readback);
            if pso.is_null() {
                return;
            }
            staging = Owned(
                msg!(device(), "newBufferWithLength:options:" => Id, p.staging => u64, STORAGE_PRIVATE => usize),
            );
            if staging.0.is_null() {
                if readback {
                    red_once!(
                        "cannot allocate %llu-byte staging buffer for converted readback (format %d)",
                        p.staging,
                        image.vk as i32
                    );
                } else {
                    red_once!(
                        "cannot allocate %llu-byte staging buffer for converted upload (format %d)",
                        p.staging,
                        image.vk as i32
                    );
                }
                return;
            }
            if !readback {
                dispatch(state, pso, raw, staging.0, &p.params);
            }
            (pso, staging.0)
        } else {
            (null_mut(), raw)
        };
        let op = if readback {
            COPY_IMAGE_BUFFER
        } else {
            COPY_BUFFER_IMAGE
        };
        let encoder = blit(state, op);
        for i in 0..p.count {
            let offset = p.offset.wrapping_add(u64::from(i).wrapping_mul(p.stride));
            let layer = p.layer.wrapping_add(i) as usize;
            if readback {
                msg!(encoder, "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:options:" => (),
                     image.texture => Id, layer => usize, p.level as usize => usize, p.origin => Triple, p.size => Triple,
                     transfer => Id, offset => u64, p.row => u64, p.image_pitch => u64, p.options => usize);
            } else {
                msg!(encoder, "copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:options:" => (),
                     transfer => Id, offset => u64, p.row => u64, p.image_pitch => u64, p.size => Triple,
                     image.texture => Id, layer => usize, p.level as usize => usize, p.origin => Triple, p.options => usize);
            }
        }
        if readback && p.staging != 0 {
            dispatch(state, pso, transfer, raw, &p.params);
        }
    }
}
