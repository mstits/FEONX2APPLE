// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN texture builders, view selectors and object queries from hle_nvn.c.
// The API passes opaque guest storage. Only touch the live nvn_obj.h prefix,
// using unaligned field accesses so no Rust reference borrows guest memory.
use crate::layout::{
    TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_layout, nvn_tex_level_offset, nvn_tex_sparse_tiles,
    nvn_tex_storage_class,
};
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed},
};

#[repr(C)]
struct Pool {
    magic: u32,
    flags: u32,
    mem: *mut u8,
    size: u64,
    vp: *mut c_void,
    vmode: i32,
    asked: u8,
    addr_whole: u8,
    has_buffer: u8,
}

#[repr(C)]
struct Builder {
    dev: *mut c_void,
    d: TexDesc,
    pool: *mut Pool,
    off: isize,
    has_layout: u8,
    layout: [u8; 8],
    pkg_data: *const c_void,
    mode: u8,
    swz: u16,
    gl_name: u32,
}

#[repr(C)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    mode: u8,
    swz: u16,
    storage: TexLayout,
    mem: *mut u8,
    pool: *mut Pool,
    off: isize,
    layout: [u8; 8],
    serial: u64,
}

#[repr(C)]
struct View {
    flags: u8,
    target: u8,
    base: u8,
    levels: u8,
    format: u16,
    layer: u16,
    layers: u16,
    swz: [u8; 4],
    reserved: u16,
}

const _: () = {
    assert!(size_of::<Pool>() == 40 && offset_of!(Pool, asked) == 36);
    assert!(size_of::<Builder>() == 96 && offset_of!(Builder, mode) == 88);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, mode) == 45);
    assert!(offset_of!(Texture, pool) == 96 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<View>() == 16 && offset_of!(View, swz) == 10);
};

unsafe extern "C" {
    fn dm_sdk_ounce() -> i32;
    fn dm_log(format: *const c_char, ...);
    fn feo_nvn_vpool_taken(pool: *const c_void);
    fn mtl_pool_addressed(mem: *const c_void, size: u64);
    fn mtl_vtouch_add(mem: *const c_void, size: u64);
}

macro_rules! load {
    ($field:expr) => {
        unsafe { (&raw const $field).read_unaligned() }
    };
}

macro_rules! store {
    ($field:expr, $value:expr) => {{
        let value = $value;
        unsafe { (&raw mut $field).write_unaligned(value) };
    }};
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetDefaults(b: *mut Builder) {
    // Keep the device pointer intact, even on a first call before SetDevice.
    const START: usize = offset_of!(Builder, d);
    unsafe {
        b.cast::<u8>()
            .add(START)
            .write_bytes(0, size_of::<Builder>() - START)
    };
    store!((*b).d.target, 1); // NVN_TEXTURE_TARGET_2D
    store!((*b).d.levels, 1);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetDevice(b: *mut Builder, dev: *mut c_void) {
    store!((*b).dev, dev);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderGetDevice(b: *const Builder) -> *mut c_void {
    load!((*b).dev)
}

macro_rules! property {
    ($field:ident, $ty:ty, $set:ident, $builder:ident, $texture:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(b: *mut Builder, value: $ty) {
            store!((*b).d.$field, value as _);
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $builder(b: *const Builder) -> $ty {
            load!((*b).d.$field) as $ty
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $texture(t: *const Texture) -> $ty {
            load!((*t).d.$field) as $ty
        }
    };
}

property!(
    flags,
    i32,
    h_nvnTextureBuilderSetFlags,
    h_nvnTextureBuilderGetFlags,
    h_nvnTextureGetFlags
);
property!(
    target,
    i32,
    h_nvnTextureBuilderSetTarget,
    h_nvnTextureBuilderGetTarget,
    h_nvnTextureGetTarget
);
property!(
    format,
    i32,
    h_nvnTextureBuilderSetFormat,
    h_nvnTextureBuilderGetFormat,
    h_nvnTextureGetFormat
);
property!(
    width,
    i32,
    h_nvnTextureBuilderSetWidth,
    h_nvnTextureBuilderGetWidth,
    h_nvnTextureGetWidth
);
property!(
    height,
    i32,
    h_nvnTextureBuilderSetHeight,
    h_nvnTextureBuilderGetHeight,
    h_nvnTextureGetHeight
);
property!(
    depth,
    i32,
    h_nvnTextureBuilderSetDepth,
    h_nvnTextureBuilderGetDepth,
    h_nvnTextureGetDepth
);
property!(
    levels,
    i32,
    h_nvnTextureBuilderSetLevels,
    h_nvnTextureBuilderGetLevels,
    h_nvnTextureGetLevels
);
property!(
    samples,
    i32,
    h_nvnTextureBuilderSetSamples,
    h_nvnTextureBuilderGetSamples,
    h_nvnTextureGetSamples
);
property!(
    stride,
    isize,
    h_nvnTextureBuilderSetStride,
    h_nvnTextureBuilderGetStride,
    h_nvnTextureGetStride
);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetSize1D(b: *mut Builder, w: i32) {
    unsafe { h_nvnTextureBuilderSetSize3D(b, w, 1, 1) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetSize2D(b: *mut Builder, w: i32, h: i32) {
    unsafe { h_nvnTextureBuilderSetSize3D(b, w, h, 1) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetSize3D(b: *mut Builder, w: i32, h: i32, d: i32) {
    store!((*b).d.width, w as u32);
    store!((*b).d.height, h as u32);
    store!((*b).d.depth, d as u32);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetGLTextureName(b: *mut Builder, name: u32) {
    store!((*b).gl_name, name);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderGetGLTextureName(b: *const Builder) -> u32 {
    load!((*b).gl_name)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetStorage(b: *mut Builder, pool: *mut Pool, off: isize) {
    store!((*b).pool, pool);
    store!((*b).off, off);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetPackagedTextureData(
    b: *mut Builder,
    data: *const c_void,
) {
    store!((*b).pkg_data, data);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderGetPackagedTextureData(b: *const Builder) -> *const c_void {
    load!((*b).pkg_data)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetPackagedTextureLayout(
    b: *mut Builder,
    layout: *const [u8; 8],
) {
    store!((*b).has_layout, u8::from(!layout.is_null()));
    let packed = if layout.is_null() {
        0
    } else {
        let bytes = load!(*layout);
        store!((*b).layout, bytes);
        1 + (u16::from_le_bytes([bytes[0], bytes[1]]) & 0xfff)
    };
    store!((*b).d.pkg_layout, packed);
}

const SET_SWIZZLE: u8 = 1;
const STENCIL: u8 = 2;
const IDENTITY: [i32; 4] = [2, 3, 4, 5];

fn swizzle(mode: u8, packed: u16) -> u16 {
    if mode & SET_SWIZZLE != 0 {
        packed
    } else {
        2 | 3 << 3 | 4 << 6 | 5 << 9
    }
}

fn log_swizzle(view: bool, channels: [i32; 4]) {
    static BUILDER: AtomicBool = AtomicBool::new(false);
    static VIEW: AtomicBool = AtomicBool::new(false);
    let once = if view { &VIEW } else { &BUILDER };
    if channels != IDENTITY && !once.load(Relaxed) && !once.swap(true, Relaxed) {
        let object = if view { c"View" } else { c"Builder" };
        let [r, g, b, a] = channels;
        unsafe {
            let msg = c"[dm] [nvn] Texture%sSetSwizzle not identity (%d %d %d %d): \
                        remapped with a Metal view when sampling";
            dm_log(msg.as_ptr(), object.as_ptr(), r, g, b, a);
        }
    }
}

unsafe fn write_swizzle(outputs: [*mut i32; 4], values: [i32; 4]) {
    for (out, value) in outputs.into_iter().zip(values) {
        if !out.is_null() {
            store!(*out, value);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetSwizzle(
    builder: *mut Builder,
    r: i32,
    g: i32,
    b: i32,
    a: i32,
) {
    let channels = [r, g, b, a];
    let packed = (r & 7) | (g & 7) << 3 | (b & 7) << 6 | (a & 7) << 9;
    store!((*builder).mode, load!((*builder).mode) | SET_SWIZZLE);
    store!((*builder).swz, packed as u16);
    log_swizzle(false, channels);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderSetDepthStencilMode(b: *mut Builder, mode: i32) {
    let flags = load!((*b).mode) & !STENCIL;
    store!((*b).mode, flags | if mode == 1 { STENCIL } else { 0 });
}

fn layout(d: &TexDesc) -> TexLayout {
    let mut storage = TexLayout::default();
    unsafe { nvn_tex_layout(d, &mut storage) };
    storage
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderGetStorageSize(b: *const Builder) -> usize {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    let d = load!((*b).d);
    let storage = layout(&d);
    if storage.bpb == 0 {
        unsafe {
            dm_log(
                c"[dm] [RED] TextureBuilderGetStorageSize unknown format %#x".as_ptr(),
                d.format as u32,
            )
        };
    }
    // Once the first 16 packaged layouts are reported, avoid modifying a
    // shared counter on every subsequent storage query.
    if load!((*b).has_layout) != 0 && LOGGED.load(Relaxed) < 16 && LOGGED.fetch_add(1, Relaxed) < 16
    {
        let bytes = load!((*b).layout).map(u32::from);
        let msg = c"[dm] [nvn] packaged texture %ux%ux%u levels %u format %#x target %d layout bytes \
                    %02x%02x%02x%02x%02x%02x%02x%02x → block height log2=%u width alignment log2=%u size %#llx";
        unsafe {
            dm_log(
                msg.as_ptr(),
                d.width,
                d.height,
                d.depth,
                d.levels,
                d.format as u32,
                d.target,
                bytes[0],
                bytes[1],
                bytes[2],
                bytes[3],
                bytes[4],
                bytes[5],
                bytes[6],
                bytes[7],
                storage.tile_h,
                bytes[1] & 15,
                storage.size,
            );
        }
    }
    storage.size as usize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderGetStorageAlignment(b: *const Builder) -> usize {
    layout(&load!((*b).d)).align as usize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureGetStorageSize(t: *const Texture) -> i32 {
    load!((*t).storage.size) as i32
}

// Non-adaptive Tegra ZCull saves 32 bytes per 32x32 region plus a 224-byte
// header. STENCIL8 is eligible only with ZCULL_SUPPORT_STENCIL.
fn zcull_size(d: &TexDesc) -> usize {
    if !(matches!(d.format, 0x32..=0x36) || d.format == 0x31 && d.flags & 0x400 != 0) {
        return 0;
    }
    let regions = u64::from(d.width.div_ceil(32)) * u64::from(d.height.div_ceil(32));
    regions
        .wrapping_mul(u64::from(d.depth.max(1)))
        .wrapping_mul(32)
        .wrapping_add(224) as usize
}

fn sparse_layout(d: &TexDesc) -> [u32; 8] {
    let (mut w, mut h, mut z) = (0, 0, 0);
    let count = unsafe { nvn_tex_sparse_tiles(d, &mut w, &mut h, &mut z) };
    [count as u32, w, h, z, 0, 0, 0, 0]
}

unsafe fn view_offset(d: &TexDesc, layer_size: u64, v: *const View) -> isize {
    if v.is_null() {
        return 0;
    }
    let flags = load!((*v).flags);
    let mut offset = 0;
    if flags & LEVELS != 0 {
        let base = load!((*v).base);
        offset = unsafe { nvn_tex_level_offset(d, u32::from(base)) };
    }
    if flags & LAYERS != 0 {
        offset = offset.wrapping_add(u64::from(load!((*v).layer)).wrapping_mul(layer_size));
    }
    offset as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureBuilderGetViewOffset(b: *const Builder, v: *const View) -> isize {
    let d = load!((*b).d);
    unsafe { view_offset(&d, layout(&d).layer_size, v) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureGetViewOffset(t: *const Texture, v: *const View) -> isize {
    let d = load!((*t).d);
    let layer_size = load!((*t).storage.layer_size);
    unsafe { view_offset(&d, layer_size, v) }
}

// Builder and texture expose the same queries, but their descriptor and
// bit-field offsets differ. Keep both APIs on the same implementation.
macro_rules! queries {
    ($ty:ty, $pool:ident, $off:ident, $raw:ident, $class:ident, $zcull:ident,
        $sparse:ident, $mode:ident, $swz:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $pool(obj: *const $ty) -> *mut Pool {
            load!((*obj).pool)
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $off(obj: *const $ty) -> isize {
            load!((*obj).off)
        }
        // Preserve the host's unprototyped raw class convention for both objects.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $raw(_: *const $ty) -> i32 {
            1
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $class(obj: *const $ty) -> i32 {
            let d = load!((*obj).d);
            unsafe { nvn_tex_storage_class(&d, dm_sdk_ounce()) }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $zcull(obj: *const $ty) -> usize {
            zcull_size(&load!((*obj).d))
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $sparse(obj: *const $ty, out: *mut [u32; 8]) {
            store!(*out, sparse_layout(&load!((*obj).d)));
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $mode(obj: *const $ty) -> i32 {
            i32::from(load!((*obj).mode) & STENCIL != 0)
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $swz(
            obj: *const $ty,
            r: *mut i32,
            g: *mut i32,
            b: *mut i32,
            a: *mut i32,
        ) {
            let bits = swizzle(load!((*obj).mode), load!((*obj).swz));
            let channels = [0, 3, 6, 9].map(|shift| i32::from((bits >> shift) & 7));
            unsafe { write_swizzle([r, g, b, a], channels) };
        }
    };
}

queries!(
    Builder,
    h_nvnTextureBuilderGetMemoryPool,
    h_nvnTextureBuilderGetMemoryOffset,
    h_nvnTextureBuilderGetRawStorageClass,
    h_nvnTextureBuilderGetStorageClass,
    h_nvnTextureBuilderGetZCullStorageSize,
    h_nvnTextureBuilderGetSparseTileLayout,
    h_nvnTextureBuilderGetDepthStencilMode,
    h_nvnTextureBuilderGetSwizzle
);
queries!(
    Texture,
    h_nvnTextureGetMemoryPool,
    h_nvnTextureGetMemoryOffset,
    h_nvnTextureGetRawStorageClass,
    h_nvnTextureGetStorageClass,
    h_nvnTextureGetZCullStorageSize,
    h_nvnTextureGetSparseTileLayout,
    h_nvnTextureGetDepthStencilMode,
    h_nvnTextureGetSwizzle
);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureCompare(a: *const Texture, b: *const Texture) -> u8 {
    // TexDesc has no padding. Its entire representation participates, including
    // packaged alignment and the device's GOB order, unlike the texture serial.
    let x = unsafe { (&raw const (*a).d).cast::<[u32; 10]>().read_unaligned() };
    let y = unsafe { (&raw const (*b).d).cast::<[u32; 10]>().read_unaligned() };
    u8::from(
        x == y
            && load!((*a).mem) == load!((*b).mem)
            && swizzle(load!((*a).mode), load!((*a).swz))
                == swizzle(load!((*b).mode), load!((*b).swz)),
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureSetDebugLabel(_: *mut Texture, _: *const c_char) {}

fn private_texels(d: &TexDesc, pool_flags: u32) -> bool {
    const BUFFER: i32 = 10;
    const LINEAR: i32 = 0x10 | 0x40;
    const IMAGE: i32 = 4;
    const COMPRESSIBLE: i32 = 8;
    const CPU_NO_ACCESS_OR_UNCACHED: u32 = 1 | 2;
    if d.target == BUFFER || d.flags & LINEAR != 0 {
        return false;
    }
    pool_flags & CPU_NO_ACCESS_OR_UNCACHED != 0
        || d.flags & COMPRESSIBLE != 0
        || (d.flags & IMAGE != 0
            && g_nvn_fmt_lut
                .get(d.format as usize)
                .is_none_or(|f| f.bw == 1 && f.bh == 1))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureGetTextureAddress(t: *const Texture) -> u64 {
    let pool = load!((*t).pool);
    if pool.is_null() {
        return 0;
    }
    // Taking the address freezes virtual mapping choices even when Metal
    // owns all texels privately and raw GPU loads cannot access this range.
    unsafe { feo_nvn_vpool_taken(pool.cast()) };
    let addr = load!((*pool).mem).wrapping_offset(load!((*t).off));
    if !private_texels(&load!((*t).d), load!((*pool).flags)) {
        unsafe { AtomicU8::from_ptr(&raw mut (*pool).asked).store(1, Relaxed) };
        let size = load!((*t).storage.size).max(1);
        unsafe {
            mtl_pool_addressed(addr.cast(), size);
            mtl_vtouch_add(addr.cast(), size);
        }
    }
    addr as u64
}

// Six presence bits share a byte with a two-bit depth/stencil mode.
const LEVELS: u8 = 1;
const LAYERS: u8 = 2;
const FORMAT: u8 = 4;
const TARGET: u8 = 8;
const SWIZZLE: u8 = 16;
const DS_MODE: u8 = 32;
const PRESENT: u8 = 63;

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewSetDefaults(v: *mut View) {
    unsafe { v.cast::<u8>().write_bytes(0, size_of::<View>()) };
}

macro_rules! view_range {
    ($bit:ident, $base:ident, $count:ident, $set:ident, $get:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(v: *mut View, first: i32, count: i32) {
            store!((*v).flags, load!((*v).flags) | $bit);
            store!((*v).$base, first as _);
            store!((*v).$count, count as _);
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(v: *const View, first: *mut i32, count: *mut i32) -> u8 {
            store!(*first, i32::from(load!((*v).$base)));
            store!(*count, i32::from(load!((*v).$count)));
            u8::from(load!((*v).flags) & $bit != 0)
        }
    };
}

view_range!(
    LEVELS,
    base,
    levels,
    h_nvnTextureViewSetLevels,
    h_nvnTextureViewGetLevels
);
view_range!(
    LAYERS,
    layer,
    layers,
    h_nvnTextureViewSetLayers,
    h_nvnTextureViewGetLayers
);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewSetFormat(v: *mut View, format: i32) {
    store!((*v).flags, load!((*v).flags) | FORMAT);
    store!((*v).format, format as u16);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewGetFormat(v: *const View, out: *mut i32) -> u8 {
    if !out.is_null() {
        store!(*out, i32::from(load!((*v).format)));
    }
    u8::from(load!((*v).flags) & FORMAT != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewSetTarget(v: *mut View, target: i32) {
    store!((*v).flags, load!((*v).flags) | TARGET);
    store!((*v).target, target as u8);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewGetTarget(v: *const View, out: *mut i32) -> u8 {
    store!(*out, i32::from(load!((*v).target)));
    u8::from(load!((*v).flags) & TARGET != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewSetDepthStencilMode(v: *mut View, mode: i32) {
    let flags = load!((*v).flags) & PRESENT;
    store!((*v).flags, flags | DS_MODE | (mode as u8) << 6);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewGetDepthStencilMode(v: *const View, out: *mut i32) -> u8 {
    let flags = load!((*v).flags);
    if !out.is_null() {
        store!(*out, i32::from(flags >> 6));
    }
    u8::from(flags & DS_MODE != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewSetSwizzle(v: *mut View, r: i32, g: i32, b: i32, a: i32) {
    let channels = [r, g, b, a];
    store!((*v).flags, load!((*v).flags) | SWIZZLE);
    store!((*v).swz, channels.map(|c| c as u8));
    log_swizzle(true, channels);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewGetSwizzle(
    v: *const View,
    r: *mut i32,
    g: *mut i32,
    b: *mut i32,
    a: *mut i32,
) -> u8 {
    let set = load!((*v).flags) & SWIZZLE != 0;
    let channels = if set {
        load!((*v).swz).map(i32::from)
    } else {
        IDENTITY
    };
    unsafe { write_swizzle([r, g, b, a], channels) };
    u8::from(set)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnTextureViewCompare(a: *const View, b: *const View) -> u8 {
    // Ignore stale bytes for selectors the caller did not override.
    let x = load!(*a);
    let y = load!(*b);
    let flags = x.flags & PRESENT;
    u8::from(
        flags == y.flags & PRESENT
            && (flags & LEVELS == 0 || (x.base, x.levels) == (y.base, y.levels))
            && (flags & LAYERS == 0 || (x.layer, x.layers) == (y.layer, y.layers))
            && (flags & FORMAT == 0 || x.format == y.format)
            && (flags & TARGET == 0 || x.target == y.target)
            && (flags & SWIZZLE == 0 || x.swz == y.swz)
            && (flags & DS_MODE == 0 || x.flags >> 6 == y.flags >> 6),
    )
}

// Lifecycle and readback share the exact object prefixes above.
#[cfg(feo_host_msl)]
#[path = "nvn_resource.rs"]
mod resource;

#[cfg(feo_host_msl)]
#[path = "nvn_write.rs"]
mod nvn_write;
