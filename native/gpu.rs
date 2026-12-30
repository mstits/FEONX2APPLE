//! Apple GPU dispatch for block-linear texture uploads. These are the seven
//! entry points from nvn_deswizzle_gpu.h. A rejected encode returns -1 before
//! recording commands, so the host can use the CPU transfer path.
use super::{Level, Params, Request, TexDesc, plan};
use crate::metal_library::{
    ErrorOut, Id, Owned, host_msl_lib, objc_msgSend, sel_registerName, send, string,
};
use core::{ffi::CStr, ptr::null_mut};
use std::sync::OnceLock;

struct Pipelines {
    device: usize,
    normal: Owned,
    direct: Owned,
    sparse: Owned,
}
// SAFETY: Apple compute pipeline states are immutable, thread-safe and retain
// their device. Publish the complete set once, never a half-initialized cache.
unsafe impl Send for Pipelines {}
unsafe impl Sync for Pipelines {}
static PIPELINES: OnceLock<Pipelines> = OnceLock::new();

unsafe fn pipeline(device: Id, library: Id, name: &CStr) -> Owned {
    unsafe {
        let function = Owned(send!(library, c"newFunctionWithName:", Id => string(name); Id));
        if function.0.is_null() {
            return Owned(null_mut());
        }
        Owned(
            send!(device, c"newComputePipelineStateWithFunction:error:", Id => function.0, ErrorOut => null_mut(); Id),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswz_gpu_init(device: Id) -> i32 {
    if device.is_null() {
        return -1;
    }
    if PIPELINES.get().is_none() {
        // SAFETY: the caller passes a live MTLDevice. The library cache owns
        // the library, and we own +1 references to the created pipelines.
        unsafe {
            let lib = host_msl_lib(device, null_mut(), c"deswz".as_ptr(), null_mut());
            if lib.is_null() {
                return -1;
            }
            let normal = pipeline(device, lib, c"deswz");
            if normal.0.is_null() {
                return -1;
            }
            let _ = PIPELINES.set(Pipelines {
                device: device.addr(),
                normal,
                direct: pipeline(device, lib, c"deswz_direct"),
                sparse: pipeline(device, lib, c"deswz_sparse"),
            });
        }
    }
    if PIPELINES.get().is_some_and(|p| p.device == device.addr()) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_deswz_gpu_sparse_supported() -> i32 {
    i32::from(PIPELINES.get().is_some_and(|p| !p.sparse.0.is_null()))
}

fn direct_supported(d: &TexDesc) -> bool {
    d.format == 0x29
        && matches!(d.target, 4 | 9)
        && d.flags & 0x38 == 0
        && d.samples <= 1
        && (1..=64).contains(&d.width)
        && (1..=64).contains(&d.height)
        && d.depth >= 32
        && PIPELINES.get().is_some_and(|p| !p.direct.0.is_null())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswz_gpu_direct_supported(d: *const TexDesc) -> i32 {
    i32::from(unsafe { d.as_ref() }.is_some_and(direct_supported))
}

#[repr(C)]
struct Size(usize, usize, usize);
#[repr(C)]
struct ResourceId(u64);
#[repr(C)]
struct Direct {
    src: usize,
    base: usize,
    layer_stride: usize,
    width: u32,
    height: u32,
    layers: u32,
    level: u32,
    th: u32,
    gobs_x: u32,
    gob2: u32,
    reserved: u32,
}
const _: () = assert!(size_of::<Direct>() == 56 && size_of::<Size>() == 24);

fn groups(p: &Params) -> Size {
    Size(
        p.row_bytes.div_ceil(64) as usize,
        p.rows.div_ceil(8) as usize,
        p.layers.max(p.slices) as usize,
    )
}

unsafe fn dispatch(encoder: Id, groups: Size, threads: Size) {
    unsafe {
        send!(encoder, c"dispatchThreadgroups:threadsPerThreadgroup:", Size => groups, Size => threads; ())
    };
}

unsafe fn length(buffer: Id) -> usize {
    unsafe { send!(buffer, c"length"; usize) }
}

unsafe fn address(buffer: Id, offset: usize) -> Option<usize> {
    let base = unsafe { send!(buffer, c"gpuAddress"; usize) };
    if base == 0 {
        return None;
    }
    base.checked_add(offset)
}

// Only Params and Direct, matching deswz.metal, are copied to shared memory.
// Both have explicit layouts with no uninitialized padding.
unsafe fn upload<T>(buffer: Id, offset: usize, record: &T) -> Option<usize> {
    unsafe {
        if offset & 7 != 0 || offset.checked_add(size_of::<T>().max(64))? > length(buffer) {
            return None;
        }
        let gpu = address(buffer, offset)?;
        let contents = send!(buffer, c"contents"; *mut u8);
        if contents.is_null() {
            return None;
        }
        contents
            .add(offset)
            .copy_from_nonoverlapping(core::ptr::from_ref(record).cast(), size_of::<T>());
        Some(gpu)
    }
}

unsafe fn bind(enc: Id, table: Id, pipeline: Id, src: usize, params: usize) {
    unsafe {
        send!(enc, c"setArgumentTable:", Id => table; ());
        send!(enc, c"setComputePipelineState:", Id => pipeline; ());
        send!(table, c"setAddress:atIndex:", usize => src, usize => 0; ());
        send!(table, c"setAddress:atIndex:", usize => params, usize => 2; ());
    }
}

// SAFETY for all encode functions: the caller owns the live Metal encoder,
// resources and exclusive parameter allocation until GPU completion. Check all
// resource lengths, dispatch geometry and offsets before binding.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswz_gpu_encode(
    enc: Id,
    src: Id,
    src_off: usize,
    d: *const TexDesc,
    level: u32,
    layer: u32,
    dst: Id,
    dst_off: usize,
    pitch: usize,
) -> i32 {
    let (Some(pipelines), Some(d)) = (PIPELINES.get(), unsafe { d.as_ref() }) else {
        return -1;
    };
    if enc.is_null() || src.is_null() || dst.is_null() {
        return -1;
    }
    let Some(record) = plan(
        d,
        Request {
            src_off,
            src_available: unsafe { length(src) },
            dst_off,
            dst_available: unsafe { length(dst) },
            pitch,
            level,
            first: layer,
            count: 1,
            ..Request::default()
        },
    ) else {
        return -1;
    };
    unsafe {
        send!(enc, c"setComputePipelineState:", Id => pipelines.normal.0; ());
        send!(enc, c"setBuffer:offset:atIndex:", Id => src, usize => 0, usize => 0; ());
        send!(enc, c"setBuffer:offset:atIndex:", Id => dst, usize => 0, usize => 1; ());
        send!(enc, c"setBytes:length:atIndex:", *const Params => &record, usize => size_of::<Params>(), usize => 2; ());
        dispatch(enc, groups(&record), Size(32, 1, 1));
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswz_gpu_encode_layers_m4(
    enc: Id,
    table: Id,
    params: Id,
    params_off: usize,
    src: Id,
    buffer_off: usize,
    src_off: usize,
    sparse: i32,
    d: *const TexDesc,
    level: u32,
    first: u32,
    count: u32,
    dst: Id,
    dst_off: usize,
    pitch: usize,
    image: usize,
) -> i32 {
    let (Some(pipelines), Some(d)) = (PIPELINES.get(), unsafe { d.as_ref() }) else {
        return -1;
    };
    let state = if sparse != 0 {
        pipelines.sparse.0
    } else {
        pipelines.normal.0
    };
    if [state, enc, table, params, src, dst]
        .iter()
        .any(|v| v.is_null())
        || (sparse != 0 && buffer_off & 7 != 0)
    {
        return -1;
    }
    unsafe {
        let Some(src_available) = length(src).checked_sub(buffer_off) else {
            return -1;
        };
        let Some(record) = plan(
            d,
            Request {
                src_off,
                src_available,
                dst_off,
                dst_available: length(dst),
                pitch,
                image,
                level,
                first,
                count,
                sparse,
            },
        ) else {
            return -1;
        };
        let (Some(source), Some(destination)) = (address(src, buffer_off), address(dst, 0)) else {
            return -1;
        };
        let Some(block) = upload(params, params_off, &record) else {
            return -1;
        };
        bind(enc, table, state, source, block);
        send!(table, c"setAddress:atIndex:", usize => destination, usize => 1; ());
        dispatch(enc, groups(&record), Size(32, 1, 1));
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswz_gpu_encode_m4(
    enc: Id,
    table: Id,
    params: Id,
    params_off: usize,
    src: Id,
    buffer_off: usize,
    src_off: usize,
    sparse: i32,
    d: *const TexDesc,
    level: u32,
    layer: u32,
    dst: Id,
    dst_off: usize,
    pitch: usize,
) -> i32 {
    unsafe {
        nvn_deswz_gpu_encode_layers_m4(
            enc, table, params, params_off, src, buffer_off, src_off, sparse, d, level, layer, 1,
            dst, dst_off, pitch, 0,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_deswz_gpu_direct_m4(
    enc: Id,
    table: Id,
    params: Id,
    params_off: usize,
    src: Id,
    src_off: usize,
    d: *const TexDesc,
    level: u32,
    view: Id,
) -> i32 {
    let (Some(pipelines), Some(d)) = (PIPELINES.get(), unsafe { d.as_ref() }) else {
        return -1;
    };
    if !direct_supported(d)
        || [enc, table, params, src, view].iter().any(|v| v.is_null())
        || src_off & 7 != 0
    {
        return -1;
    }
    let Some(l) = (unsafe { Level::get(d, level, 0) }) else {
        return -1;
    };
    let Some((layout, ..)) = crate::layout::level_info(d, level) else {
        return -1;
    };
    const RGBA16_UINT: usize = 113;
    const TEXTURE_2D_ARRAY: usize = 3;
    unsafe {
        if l.bpb != 8
            || l.size[2] != 1
            || l.grid.td != 0
            || src_off
                .checked_add(layout.size as usize)
                .is_none_or(|end| end > length(src))
            || send!(view, c"pixelFormat"; usize) != RGBA16_UINT
            || send!(view, c"textureType"; usize) != TEXTURE_2D_ARRAY
            || send!(view, c"mipmapLevelCount"; usize) <= level as usize
            || send!(view, c"arrayLength"; usize) != l.layers as usize
            || send!(view, c"width"; usize) < d.width as usize
            || send!(view, c"height"; usize) < d.height as usize
        {
            return -1;
        }
        let record = Direct {
            src: src_off,
            base: l.base,
            layer_stride: l.layer_stride,
            width: (d.width >> level).max(1),
            height: (d.height >> level).max(1),
            layers: l.layers,
            level,
            th: l.grid.th,
            gobs_x: (l.grid.line / l.grid.block) as u32,
            gob2: u32::from(l.grid.order2),
            reserved: 0,
        };
        let Some(source) = address(src, 0) else {
            return -1;
        };
        let Some(block) = upload(params, params_off, &record) else {
            return -1;
        };
        bind(enc, table, pipelines.direct.0, source, block);
        let texture = send!(view, c"gpuResourceID"; ResourceId);
        send!(table, c"setTexture:atIndex:", ResourceId => texture, usize => 0; ());
        dispatch(
            enc,
            Size(
                record.width.div_ceil(8) as usize,
                record.height.div_ceil(4) as usize,
                l.layers as usize,
            ),
            Size(8, 4, 1),
        );
    }
    0
}
