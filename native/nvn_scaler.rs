// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN2 scaler networks, dirty tile maps and acceleration structure commands
// from hle_nvn.c. Guest objects are opaque byte storage. Access only the live
// fields and never borrow guest memory across a command allocation callback.
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

type Cmd = *mut c_void;
type Texture = *const c_void;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn nvn_new_serial() -> u64;
    fn mtl_dlss_forget(serial: u64);
    fn feo_nvn_commands_alloc(c: Cmd, op: u32, size: u32) -> *mut u8;
    fn feo_nvn_tex_snap(
        record: *mut c_void,
        offset: usize,
        index: i32,
        texture: Texture,
        caller: u64,
    ) -> Texture;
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

macro_rules! output {
    ($out:ident, $value:expr) => {
        if !$out.is_null() {
            store!(*$out, $value);
        }
    };
}

// nvn_obj.h opcodes, with a fixed 8-byte header included in the allocation.
const CLEAR_BUF: u32 = 39;
const DLSS: u32 = 54;
const AS_BUILD: u32 = 60;
const AS_COPY: u32 = 61;
const BIND_AS: u32 = 62;

#[inline]
unsafe fn record<T>(c: Cmd, op: u32, payload: T) {
    const { assert!(size_of::<T>().is_multiple_of(8)) };
    let size = (8 + size_of::<T>()) as u32;
    let out = unsafe { feo_nvn_commands_alloc(c, op, size) };
    unsafe { out.cast::<T>().write_unaligned(payload) };
}

// The queue snapshots build and geometry descriptors at submission. Retain
// their addresses here even when the caller has already filled the arrays.
#[repr(C)]
struct Build {
    count: u64,
    builds: *const c_void,
    post_count: u64,
    post: *const c_void,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBuildAccelerationStructures(
    c: Cmd,
    count: u64,
    builds: *const c_void,
    post_count: u64,
    post: *const c_void,
) {
    let build = Build {
        count,
        builds,
        post_count,
        post,
    };
    unsafe { record(c, AS_BUILD, build) };
}

// The last word is the copy mode followed by four zero padding bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferCopyAccelerationStructure(c: Cmd, src: u64, dst: u64) {
    unsafe { record(c, AS_COPY, [src, dst, 0]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferCompactAccelerationStructure(c: Cmd, src: u64, dst: u64) {
    unsafe { record(c, AS_COPY, [src, dst, 1]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferRelocateAccelerationStructure(c: Cmd, addr: u64) {
    unsafe { record(c, AS_COPY, [addr, addr, 2]) };
}

#[repr(C)]
struct Binding {
    stage: i32,
    slot: i32,
    addr: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindAccelerationStructure(
    c: Cmd,
    stage: i32,
    slot: i32,
    addr: u64,
) {
    unsafe { record(c, BIND_AS, Binding { stage, slot, addr }) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindAccelerationStructures(
    c: Cmd,
    stage: i32,
    first: i32,
    count: i32,
    addresses: *const u64,
) {
    if !(0..9).contains(&stage)
        || !(0..=32).contains(&first)
        || !(0..=32 - first).contains(&count)
        || (count != 0 && addresses.is_null())
    {
        unsafe {
            dm_log(c"[dm] FATAL [RED] invalid acceleration-structure binding array".as_ptr())
        };
        std::process::abort();
    }
    for i in 0..count {
        let addr = unsafe { addresses.add(i as usize).read_unaligned() };
        unsafe { h_nvnCommandBufferBindAccelerationStructure(c, stage, first + i, addr) };
    }
}

// The Metal attachment controls compression independently of this guest hint.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetZCullZF32CompressionEnable(_: Cmd, _: u32) {}

// The MetalFX scaler belongs to the replay thread. Guest memory retains the
// configuration and a new serial for each lifetime at the same address.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Builder {
    width: i32,
    height: i32,
    method: i32,
    preset: i32,
    max_entries: i32,
    flags: u32,
}

#[repr(C)]
struct Network {
    builder: Builder,
    serial: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderSetDefaults(b: *mut Builder) {
    store!(
        *b,
        Builder {
            max_entries: 1,
            ..Builder::default()
        }
    );
}

// The host owns its device, descriptor IDs and backing storage. Preserve the
// guest allocation contract of one page for the network.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderSetDevice(_: *mut Builder, _: *mut c_void) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderSetTextureIDs(
    _: *mut Builder,
    _: *const c_void,
    _: *const i32,
    _: i32,
) {
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderSetStorage(_: *mut Builder, _: *mut c_void, _: usize) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderGetStorageSize(_: *const Builder) -> usize {
    0x1000
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderSetOutputResolution(
    b: *mut Builder,
    width: i32,
    height: i32,
) {
    store!((*b).width, width);
    store!((*b).height, height);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderGetOutputResolution(
    b: *const Builder,
    width: *mut i32,
    height: *mut i32,
) {
    output!(width, load!((*b).width));
    output!(height, load!((*b).height));
}

macro_rules! builder_field {
    ($field:ident, $ty:ty, $set:ident, $get:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(b: *mut Builder, value: $ty) {
            store!((*b).$field, value);
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(b: *const Builder) -> $ty {
            load!((*b).$field)
        }
    };
}

builder_field!(
    method,
    i32,
    h_nvnDlssNetworkBuilderSetMethod,
    h_nvnDlssNetworkBuilderGetMethod
);
builder_field!(
    preset,
    i32,
    h_nvnDlssNetworkBuilderSetPreset,
    h_nvnDlssNetworkBuilderGetPreset
);
builder_field!(
    flags,
    u32,
    h_nvnDlssNetworkBuilderSetFlags,
    h_nvnDlssNetworkBuilderGetFlags
);
builder_field!(
    max_entries,
    i32,
    h_nvnDlssNetworkBuilderSetMaxEvaluationEntries,
    h_nvnDlssNetworkBuilderGetMaxEvaluationEntries
);

fn scale(method: i32) -> i32 {
    match method {
        1 => 3,
        2 => 1,
        _ => 2,
    }
}

fn scaled(v: i32, factor: i32) -> i32 {
    v.wrapping_add(factor - 1) / factor
}

// The NVN order is optimal, smallest, largest. MetalFX accepts input sizes
// from one third of the output up through the native output resolution.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkBuilderGetOptimalSettings(
    b: *const Builder,
    ow: *mut i32,
    oh: *mut i32,
    minw: *mut i32,
    minh: *mut i32,
    maxw: *mut i32,
    maxh: *mut i32,
    sharpness: *mut f32,
) -> u8 {
    let factor = scale(load!((*b).method));
    output!(ow, scaled(load!((*b).width), factor));
    output!(oh, scaled(load!((*b).height), factor));
    output!(minw, scaled(load!((*b).width), 3));
    output!(minh, scaled(load!((*b).height), 3));
    output!(maxw, load!((*b).width));
    output!(maxh, load!((*b).height));
    output!(sharpness, 0.0);
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkInitialize(n: *mut Network, b: *const Builder) -> u8 {
    let builder = load!(*b);
    store!((*n).builder, builder);
    store!((*n).serial, unsafe { nvn_new_serial() });
    let message = c"[dm] [nvn] DLSS network %dx%d, method %d (input 1/%d), preset %d, flags %#x: \
                    MetalFX's temporal scaler stands in";
    unsafe {
        dm_log(
            message.as_ptr(),
            builder.width,
            builder.height,
            builder.method,
            scale(builder.method),
            builder.preset,
            builder.flags,
        );
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkFinalize(n: *mut Network) {
    if !n.is_null() {
        let serial = load!((*n).serial);
        if serial != 0 {
            unsafe { mtl_dlss_forget(serial) };
            store!((*n).serial, 0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssNetworkResize(n: *mut Network, w: i32, h: i32) -> u8 {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !n.is_null() && w > 0 && h > 0 {
        store!((*n).builder.width, w);
        store!((*n).builder.height, h);
    }
    if !LOGGED.load(Relaxed) && !LOGGED.swap(true, Relaxed) {
        unsafe { dm_log(c"[dm] [nvn] DLSS network resized to %dx%d".as_ptr(), w, h) };
    }
    1
}

const COLOR: usize = 0;
const DEPTH: usize = 1;
const MOTION: usize = 2;
const OUTPUT: usize = 3;
const BIAS: usize = 4;
const EXPOSURE: usize = 5;
const TEXTURES: usize = 6;

#[repr(C)]
#[derive(Default)]
struct Params {
    textures: [Texture; TEXTURES],
    input: [i32; 2],
    base: [[i32; 2]; TEXTURES],
    motion: [f32; 2],
    jitter: [f32; 2],
    pre_exposure: f32,
    reset: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetDefaults(p: *mut Params) {
    store!(
        *p,
        Params {
            motion: [1.0; 2],
            pre_exposure: 1.0,
            ..Params::default()
        }
    );
}

unsafe fn set_texture(p: *mut Params, slot: usize, texture: Texture, view: *const c_void) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    store!((*p).textures[slot], texture);
    if !view.is_null() && !LOGGED.load(Relaxed) && !LOGGED.swap(true, Relaxed) {
        unsafe {
            dm_log(c"[dm] [nvn] [RED] DLSS parameter %d given a texture view: the whole texture is used".as_ptr(), slot as i32);
        }
    }
}

macro_rules! texture {
    ($slot:ident, $set:ident $(, $base:ident)?) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(p: *mut Params, t: Texture, v: *const c_void) {
            unsafe { set_texture(p, $slot, t, v) };
        }

        $(
            #[unsafe(no_mangle)]
            unsafe extern "C" fn $base(p: *mut Params, x: i32, y: i32) {
                store!((*p).base[$slot], [x,y]);
            }
        )?
    };
}

texture!(
    COLOR,
    h_nvnDlssParametersSetInputColor,
    h_nvnDlssParametersSetInputColorSubrectangleBase
);
texture!(
    DEPTH,
    h_nvnDlssParametersSetDepth,
    h_nvnDlssParametersSetDepthSubrectangleBase
);
texture!(
    MOTION,
    h_nvnDlssParametersSetMotionVectors,
    h_nvnDlssParametersSetMotionVectorSubrectangleBase
);
texture!(
    OUTPUT,
    h_nvnDlssParametersSetOutputColor,
    h_nvnDlssParametersSetOutputSubrectangleBase
);
texture!(
    BIAS,
    h_nvnDlssParametersSetBiasCurrentColorMask,
    h_nvnDlssParametersSetBiasCurrentColorSubrectangleBase
);
texture!(EXPOSURE, h_nvnDlssParametersSetExposureTexture);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetInputSubrectangleSize(p: *mut Params, w: i32, h: i32) {
    store!((*p).input, [w, h]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetMotionVectorScale(p: *mut Params, x: f32, y: f32) {
    store!((*p).motion, [x, y]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetJitterOffset(p: *mut Params, x: f32, y: f32) {
    store!((*p).jitter, [x, y]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetPreExposure(p: *mut Params, value: f32) {
    store!((*p).pre_exposure, value);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetHistoryReset(p: *mut Params, on: u32) {
    // Only the low byte is defined for an NVNboolean.
    store!((*p).reset, on & 0xff);
}

// In-order evaluation needs no explicit frame-in-flight index.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDlssParametersSetEvaluationIndex(_: *mut Params, _: i32) {}

#[repr(C)]
struct Evaluation {
    textures: [Texture; TEXTURES],
    serial: u64,
    input: [i32; 2],
    output: [i32; 2],
    base: [[i32; 2]; TEXTURES],
    motion: [f32; 2],
    jitter: [f32; 2],
    pre_exposure: f32,
    flags: u32,
    reset: u32,
}

// The command thunk tail-calls this entry. Save LR before a prologue can
// replace the guest call site used to diagnose a stale texture.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferEvaluateDlss(_: Cmd, _: *const Network, _: *const Params) {
    core::arch::naked_asm!("mov x3, x30", "b {evaluate}", evaluate = sym evaluate);
}

unsafe extern "C" fn evaluate(c: Cmd, n: *const Network, p: *const Params, caller: u64) {
    const SNAP_OFFSET: usize = size_of::<Evaluation>();
    const TEX_SIZE: usize = 0x80;
    const PAYLOAD: usize = SNAP_OFFSET + TEXTURES * TEX_SIZE;
    let bytes = unsafe { feo_nvn_commands_alloc(c, DLSS, (8 + PAYLOAD) as u32) };
    // The record also reserves storage for absent textures. Their snapshots
    // and the trailing alignment bytes must be zero on reused command pages.
    unsafe { bytes.write_bytes(0, PAYLOAD) };
    let rec = bytes.cast::<Evaluation>();
    for slot in 0..TEXTURES {
        let texture = load!((*p).textures[slot]);
        let snap =
            unsafe { feo_nvn_tex_snap(bytes.cast(), SNAP_OFFSET, slot as i32, texture, caller) };
        store!((*rec).textures[slot], snap);
        store!((*rec).base[slot], load!((*p).base[slot]));
    }
    store!((*rec).serial, load!((*n).serial));
    store!((*rec).input, load!((*p).input));
    store!(
        (*rec).output,
        [load!((*n).builder.width), load!((*n).builder.height)]
    );
    store!((*rec).flags, load!((*n).builder.flags));
    store!((*rec).motion, load!((*p).motion));
    store!((*rec).jitter, load!((*p).jitter));
    store!((*rec).pre_exposure, load!((*p).pre_exposure));
    store!((*rec).reset, u32::from(load!((*p).reset) != 0));
}

// NVNdirtyTileMapParameters has 128 bytes of caller-provided storage. Keep
// its live 120-byte prefix, including the padding SetDefaults clears.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Region {
    offset: [i32; 3],
    width: i32,
    height: i32,
    depth: i32,
}

#[repr(C)]
#[derive(Default)]
struct Dirty {
    texture: Texture,
    handle: u64,
    region: Region,
    clear_mask: u32,
    table_size: u32,
    destination: u64,
    row_stride: u32,
    slice_stride: u32,
    stats: u64,
    table: u64,
    table_extra: u64,
    table_count: u32,
    tile_width: u32,
    tile_height: u32,
    flags: u32,
    depth_mask: u32,
    stencil_mask: u32,
    expand: [u8; 4],
    pad: u32,
}

impl Dirty {
    fn defaults() -> Self {
        Self {
            table_count: 1,
            tile_width: 16,
            tile_height: 16,
            ..Self::default()
        }
    }
}

const _: () = {
    assert!(size_of::<Builder>() == 24 && size_of::<Network>() == 32);
    assert!(size_of::<Params>() == 128 && offset_of!(Params, base) == 56);
    assert!(size_of::<Evaluation>() == 152 && offset_of!(Evaluation, reset) == 144);
    assert!(size_of::<Dirty>() == 120 && offset_of!(Dirty, expand) == 112);
    assert!(size_of::<Build>() == 32 && size_of::<Binding>() == 16);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDirtyTileMapParametersSetDefaults(p: *mut Dirty) {
    store!(*p, Dirty::defaults());
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDirtyTileMapParametersSetTexture(
    p: *mut Dirty,
    texture: Texture,
    handle: u64,
    region: *const Region,
) {
    store!((*p).texture, texture);
    store!((*p).handle, handle);
    if !region.is_null() {
        store!((*p).region, load!(*region));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDirtyTileMapParametersGetTexture(
    p: *const Dirty,
    texture: *mut Texture,
    handle: *mut u64,
    region: *mut Region,
) {
    output!(texture, load!((*p).texture));
    output!(handle, load!((*p).handle));
    output!(region, load!((*p).region));
}

macro_rules! dirty_fields {
    ($set:ident, $get:ident, $($field:ident : $ty:ty),+ $(,)?) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(p: *mut Dirty, $($field: $ty),+) {
            $(store!((*p).$field, $field);)+
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(p: *const Dirty, $($field: *mut $ty),+) {
            $(output!($field, load!((*p).$field));)+
        }
    };
}

dirty_fields!(h_nvnDirtyTileMapParametersSetInputs, h_nvnDirtyTileMapParametersGetInputs,
              flags: u32, clear_mask: u32, tile_width: u32, tile_height: u32);
dirty_fields!(h_nvnDirtyTileMapParametersSetOutputs, h_nvnDirtyTileMapParametersGetOutputs,
              destination: u64, row_stride: u32, slice_stride: u32, stats: u64);
dirty_fields!(h_nvnDirtyTileMapParametersSetDepthStencilMask, h_nvnDirtyTileMapParametersGetDepthStencilMask,
              depth_mask: u32, stencil_mask: u32);
dirty_fields!(h_nvnDirtyTileMapParametersSetConstantColorTable, h_nvnDirtyTileMapParametersGetConstantColorTable,
              table: u64, table_size: u32, table_count: u32, table_extra: u64);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDirtyTileMapParametersSetExpandFootprint(
    p: *mut Dirty,
    left: u8,
    right: u8,
    top: u8,
    bottom: u8,
) {
    store!((*p).expand, [left, right, top, bottom]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDirtyTileMapParametersGetExpandFootprint(
    p: *const Dirty,
    left: *mut u8,
    right: *mut u8,
    top: *mut u8,
    bottom: *mut u8,
) {
    output!(left, load!((*p).expand[0]));
    output!(right, load!((*p).expand[1]));
    output!(top, load!((*p).expand[2]));
    output!(bottom, load!((*p).expand[3]));
}

fn tile_count(extent: i32, tile: u32) -> u32 {
    let tile = if tile == 0 { 16 } else { tile };
    (extent.max(0) as u32).wrapping_add(tile - 1) / tile
}

#[inline]
unsafe fn clear(c: Cmd, address: u64, size: u64, value: u32) {
    unsafe { record(c, CLEAR_BUF, [address, size, u64::from(value)]) };
}

// Metal exposes no hardware fast-clear metadata. The host conservatively
// marks every tile dirty, with a separate count and seven reserved words.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferComputeDirtyTileMapEx(c: Cmd, p: *const Dirty) {
    if c.is_null() || p.is_null() {
        return;
    }
    let tx = tile_count(load!((*p).region.width), load!((*p).tile_width));
    let ty = tile_count(load!((*p).region.height), load!((*p).tile_height));
    let depth = load!((*p).region.depth).max(1) as u32;
    let packed = load!((*p).flags) & 1 != 0;
    let row = match load!((*p).row_stride) {
        0 if packed => tx.div_ceil(8),
        0 => tx,
        stride => stride,
    };
    let bytes = if depth == 1 {
        u64::from(row) * u64::from(ty)
    } else {
        // With multiple slices the implicit slice stride is a 32-bit value.
        let slice = match load!((*p).slice_stride) {
            0 => row.wrapping_mul(ty),
            stride => stride,
        };
        u64::from(slice) * u64::from(depth)
    };
    let dst = load!((*p).destination);
    if dst != 0 && bytes != 0 {
        let value = if packed { u32::MAX } else { 0x0101_0101 };
        unsafe { clear(c, dst, bytes, value) };
    }
    let stats = load!((*p).stats);
    if stats != 0 {
        let count = tx.wrapping_mul(ty).wrapping_mul(depth);
        unsafe { clear(c, stats, 4, count) };
        let reserved = load!((*p).stats).wrapping_add(4);
        unsafe { clear(c, reserved, 28, 0) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferComputeDirtyTileMap(
    c: Cmd,
    texture: Texture,
    handle: u64,
    region: *const Region,
    clear_mask: u32,
    destination: u64,
    row_stride: u32,
    slice_stride: u32,
) {
    let params = Dirty {
        texture,
        handle,
        region: if region.is_null() {
            Region::default()
        } else {
            load!(*region)
        },
        clear_mask,
        flags: 0x8000_0001,
        destination,
        row_stride,
        slice_stride,
        ..Dirty::defaults()
    };
    unsafe { h_nvnCommandBufferComputeDirtyTileMapEx(c, &params) };
}
