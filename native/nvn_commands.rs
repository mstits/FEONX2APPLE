// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN command records consumed by the Metal replay loop. Keep the command
// memory allocator, segment callbacks and statistics in the owning host. The
// allocator may call back into the guest, so never hold references to guest
// memory across an allocation. All addresses and records are little-endian.
use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

type Cmd = *mut c_void;

unsafe extern "C" {
    // Reserves the entire aligned record, writes its header and returns the payload.
    fn feo_nvn_commands_alloc(c: Cmd, op: u32, size: u32) -> *mut u8;
    fn feo_nvn_commands_origin(c: Cmd) -> i32;
    fn feo_nvn_commands_compact() -> i32;
    fn dm_log(format: *const c_char, ...);
}

// nvn_obj.h. Compact opcodes put up to 24 argument bits above the low byte.
#[repr(u32)]
#[derive(Clone, Copy)]
enum Op {
    ClearColor = 9,
    ClearDepthStencil = 10,
    Viewports = 11,
    Scissor = 12,
    DepthRange = 13,
    Stencil = 23,
    PolygonOffset = 24,
    Draw = 25,
    Dispatch = 27,
    Barrier = 28,
    TexturePool = 29,
    SamplerPool = 30,
    BlendColor = 33,
    ClearBuffer = 39,
    DepthClamp = 40,
    RenderCondition = 41,
    TransformBind = 43,
    TransformState = 44,
    RasterizerDiscard = 45,
    ViewportSwizzle = 46,
    PrimitiveRestart = 48,
    AlphaRef = 52,
    PatchSize = 58,
    LineWidth = 59,
    RayDispatch = 63,
    DepthBounds = 64,
    ReportValue = 65,
    CompactViewports = 0x86,
    CompactStencil = 0x87,
    CompactBarrier = 0x90,
    CompactRestart = 0x91,
    CompactScissor = 0x92,
}

#[inline]
fn compact() -> bool {
    unsafe { feo_nvn_commands_compact() != 0 }
}

#[inline]
fn enabled(value: u32) -> u32 {
    u32::from(value as u8 != 0)
}

// All fixed payloads have explicit internal padding. Zero any final alignment
// bytes as well, including on the fast path that reuses old command memory.
#[inline]
unsafe fn reserve(c: Cmd, op: Op, args: u32, bytes: usize) -> *mut u8 {
    let padded = bytes.next_multiple_of(8);
    let p = unsafe { feo_nvn_commands_alloc(c, op as u32 | args << 8, (padded + 8) as u32) };
    if padded != bytes {
        unsafe { p.add(bytes).write_bytes(0, padded - bytes) };
    }
    p
}

#[inline]
unsafe fn record<T: Copy>(c: Cmd, op: Op, value: T) {
    let p = unsafe { reserve(c, op, 0, size_of::<T>()) };
    unsafe { p.cast::<T>().write_unaligned(value) };
}

#[inline]
unsafe fn header(c: Cmd, op: Op, args: u32) {
    unsafe { reserve(c, op, args, 0) };
}

macro_rules! log_once {
    ($format:literal $(, $value:expr)* $(,)?) => {{
        static SEEN: AtomicBool = AtomicBool::new(false);
        if !SEEN.load(Ordering::Relaxed) && !SEEN.swap(true, Ordering::Relaxed) {
            unsafe { dm_log($format.as_ptr() $(, $value)*) };
        }
    }};
}

// Keep float bits intact. Integer clears are converted to float when recorded
// and converted back to the attachment format during replay.
#[repr(C)]
#[derive(Clone, Copy)]
struct ClearColor {
    index: i32,
    mask: i32,
    rgba: [f32; 4],
}

macro_rules! clear_color {
    ($name:ident, $ty:ty, $convert:expr) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(c: Cmd, index: i32, rgba: *const $ty, mask: i32) {
            let p = unsafe { reserve(c, Op::ClearColor, 0, size_of::<ClearColor>()) };
            let color = unsafe { rgba.cast::<[$ty; 4]>().read_unaligned() };
            let rgba = color.map($convert);
            unsafe {
                p.cast::<ClearColor>()
                    .write_unaligned(ClearColor { index, mask, rgba })
            };
        }
    };
}
clear_color!(h_nvnCommandBufferClearColor, f32, core::convert::identity);
clear_color!(h_nvnCommandBufferClearColori, i32, |v| v as f32);
clear_color!(h_nvnCommandBufferClearColorui, u32, |v| v as f32);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferClearDepthStencil(
    c: Cmd,
    depth: f32,
    depth_mask: u32,
    stencil: i32,
    stencil_mask: i32,
) {
    let data = [
        depth.to_bits(),
        depth_mask & 255,
        stencil as u32,
        stencil_mask as u32,
    ];
    unsafe { record(c, Op::ClearDepthStencil, data) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetBlendColor(c: Cmd, values: *const f32) {
    let dst = unsafe { reserve(c, Op::BlendColor, 0, 16) };
    unsafe { ptr::copy_nonoverlapping(values.cast::<u8>(), dst, 16) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferReportValue(c: Cmd, value: u32, address: u64) {
    unsafe { record(c, Op::ReportValue, [address, u64::from(value)]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferClearBuffer(c: Cmd, address: u64, size: usize, value: u32) {
    unsafe { record(c, Op::ClearBuffer, [address, size as u64, u64::from(value)]) };
}

// Match slots_fit(0, first, n, 16) == n, including empty ranges. Avoid
// computing first + n for malformed guest values close to INT_MAX.
fn viewport_range(first: i32, n: i32) -> bool {
    n == 0 || (n > 0 && (0..16).contains(&first) && n <= 16 - first)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetViewports(
    c: Cmd,
    first: i32,
    n: i32,
    values: *const f32,
) {
    if !viewport_range(first, n) {
        unsafe { dm_log(c"[dm] [RED] SetViewports first=%d n=%d".as_ptr(), first, n) };
        return;
    }
    if first >= 0 && compact() {
        let origin = (unsafe { feo_nvn_commands_origin(c) } as u32).wrapping_add(1);
        let args = first as u32 | (n as u32) << 8 | origin << 16;
        let len = 16 * n as usize;
        let dst = unsafe { reserve(c, Op::CompactViewports, args, len) };
        if len != 0 {
            unsafe { ptr::copy_nonoverlapping(values.cast::<u8>(), dst, len) };
        }
        return;
    }

    // The original six-float layout repurposes viewport 0's near slot for
    // the device origin. Zero denotes a capture made before this convention.
    const SIZE: usize = 8 + 16 * 24;
    unsafe {
        let dst = reserve(c, Op::Viewports, 0, SIZE);
        dst.cast::<[i32; 2]>().write_unaligned([first, n]);
        let rows = dst.add(8);
        rows.write_bytes(0, SIZE - 8);
        for i in 0..n as usize {
            ptr::copy_nonoverlapping(values.add(i * 4).cast::<u8>(), rows.add(i * 24), 16);
        }
        rows.add(16)
            .cast::<i32>()
            .write_unaligned(feo_nvn_commands_origin(c).wrapping_add(1));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetViewport(c: Cmd, x: i32, y: i32, w: i32, h: i32) {
    let v = [x, y, w, h].map(|v| v as f32);
    unsafe { h_nvnCommandBufferSetViewports(c, 0, 1, v.as_ptr()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetViewportSwizzles(
    c: Cmd,
    first: i32,
    n: i32,
    s: *const u32,
) {
    if !viewport_range(first, n) {
        unsafe {
            dm_log(
                c"[dm] [RED] SetViewportSwizzles first=%d n=%d".as_ptr(),
                first,
                n,
            )
        };
        return;
    }
    unsafe {
        let dst = reserve(c, Op::ViewportSwizzle, 0, 8 + 64);
        dst.cast::<[i32; 2]>().write_unaligned([first, n]);
        let rows = dst.add(8);
        rows.write_bytes(0, 64);
        for i in 0..n as usize * 4 {
            // XOR with the identity swizzle so the default is all zeroes.
            let source = s.add(i).read_unaligned() as u8;
            rows.add(i).write((source ^ (2 * (i as u8 & 3))) & 7);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetScissor(c: Cmd, x: i32, y: i32, w: i32, h: i32) {
    let rect = [x, y, w, h];
    if compact() && rect.iter().all(|&v| (v as u32) < 65536) {
        unsafe { record(c, Op::CompactScissor, rect.map(|v| v as u16)) };
    } else {
        unsafe { record(c, Op::Scissor, rect) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetScissors(c: Cmd, first: i32, n: i32, r: *const i32) {
    if first == 0 && n > 0 {
        let [x, y, w, h] = unsafe { r.cast::<[i32; 4]>().read_unaligned() };
        unsafe { h_nvnCommandBufferSetScissor(c, x, y, w, h) };
    }
    if first.wrapping_add(n) > 1 {
        log_once!(
            c"[dm] [nvn] SetScissors first=%d n=%d: the host uses only index 0",
            first,
            n
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetDepthRange(c: Cmd, near: f32, far: f32) {
    unsafe { record(c, Op::DepthRange, [near, far]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetDepthRanges(c: Cmd, first: i32, n: i32, r: *const f32) {
    if first == 0 && n > 0 {
        let [near, far] = unsafe { r.cast::<[f32; 2]>().read_unaligned() };
        unsafe { h_nvnCommandBufferSetDepthRange(c, near, far) };
    }
    if first.wrapping_add(n) > 1 {
        log_once!(
            c"[dm] [nvn] SetDepthRanges first=%d n=%d: the host uses only index 0",
            first,
            n
        );
    }
}

#[inline]
unsafe fn stencil(c: Cmd, face: u32, which: usize, value: i32) {
    if face < 4 && (value as u32) < 1 << 20 && compact() {
        let args = face | (which as u32) << 2 | (value as u32) << 4;
        unsafe { header(c, Op::CompactStencil, args) };
    } else {
        let mut fields = [face as i32, 0, 0, 0, which as i32];
        fields[which + 1] = value;
        unsafe { record(c, Op::Stencil, fields) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetStencilValueMask(c: Cmd, face: u32, mask: i32) {
    unsafe { stencil(c, face, 0, mask) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetStencilMask(c: Cmd, face: u32, mask: i32) {
    unsafe { stencil(c, face, 1, mask) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetStencilRef(c: Cmd, face: u32, value: i32) {
    unsafe { stencil(c, face, 2, value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetPolygonOffsetClamp(
    c: Cmd,
    factor: f32,
    units: f32,
    clamp: f32,
) {
    unsafe { record(c, Op::PolygonOffset, [factor, units, clamp]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBarrier(c: Cmd, bits: i32) {
    if (bits as u32) < 1 << 24 && compact() {
        unsafe { header(c, Op::CompactBarrier, bits as u32) };
    } else {
        unsafe { record(c, Op::Barrier, [bits, 0]) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetPrimitiveRestart(c: Cmd, enable: u32, index: i32) {
    let on = enabled(enable);
    let ix = index as u32;
    if (ix == u32::MAX || ix < 1 << 22) && compact() {
        let args = on | if ix == u32::MAX { 2 } else { ix << 2 };
        unsafe { header(c, Op::CompactRestart, args) };
    } else {
        unsafe { record(c, Op::PrimitiveRestart, [on, ix]) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetRenderEnable(c: Cmd, enable: u32) {
    let mode = if enabled(enable) != 0 { 2u64 } else { 3 };
    unsafe { record(c, Op::RenderCondition, [mode, 0]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetRenderEnableConditional(c: Cmd, mode: u32, address: u64) {
    unsafe { record(c, Op::RenderCondition, [u64::from(mode & 1), address]) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetDepthBounds(c: Cmd, enable: u32, lo: f32, hi: f32) {
    unsafe {
        record(
            c,
            Op::DepthBounds,
            [enabled(enable), lo.to_bits(), hi.to_bits()],
        )
    };
}

macro_rules! scalar {
    ($name:ident, $op:ident, $ty:ty, $convert:expr) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(c: Cmd, value: $ty) {
            unsafe { record(c, Op::$op, ($convert)(value)) };
        }
    };
    ($name:ident, $op:ident, $ty:ty) => {
        scalar!($name, $op, $ty, core::convert::identity);
    };
}
scalar!(h_nvnCommandBufferSetPatchSize, PatchSize, i32);
scalar!(h_nvnCommandBufferSetDepthClamp, DepthClamp, u32, enabled);
scalar!(
    h_nvnCommandBufferSetRasterizerDiscard,
    RasterizerDiscard,
    u32,
    enabled
);
scalar!(h_nvnCommandBufferSetLineWidth, LineWidth, f32);
scalar!(h_nvnCommandBufferSetAlphaRef, AlphaRef, f32);
scalar!(h_nvnCommandBufferSetTexturePool, TexturePool, *const c_void);
scalar!(h_nvnCommandBufferSetSamplerPool, SamplerPool, *const c_void);

// The guest thunk tail-calls the entry point. Forward LR before a prologue
// can overwrite it, so diagnostics show the original guest dispatch site.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDispatchCompute(_: Cmd, _: i32, _: i32, _: i32) {
    core::arch::naked_asm!("mov x4, x30", "mov x5, xzr", "b {dispatch}", dispatch = sym dispatch);
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDispatchComputeIndirect(_: Cmd, _: u64) {
    core::arch::naked_asm!(
        "mov x5, x1",
        "mov x4, x30",
        "mov x3, xzr",
        "mov x2, xzr",
        "mov x1, xzr",
        "b {dispatch}",
        dispatch = sym dispatch,
    );
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Dispatch {
    groups: [i32; 3],
    pad: u32,
    caller: u64,
    indirect: u64,
}

unsafe extern "C" fn dispatch(c: Cmd, x: i32, y: i32, z: i32, caller: u64, indirect: u64) {
    let data = Dispatch {
        groups: [x, y, z],
        pad: 0,
        caller,
        indirect,
    };
    unsafe { record(c, Op::Dispatch, data) };
}

type RayTable = [u64; 3]; // GPU address, size, stride
#[repr(C)]
struct RayDispatch {
    raygen: u64,
    miss: RayTable,
    hit: RayTable,
    callable: RayTable,
    dimensions: [u32; 3],
    pad: u32,
}

fn valid_dispatch(w: u32, h: u32, d: u32) -> bool {
    if w == 0 || h == 0 || d == 0 {
        return true; // replay treats any zero dimension as empty
    }
    const LIMIT: u64 = 1 << 30;
    let xy = u64::from(w) * u64::from(h);
    let bits = |v: u32| 32 - (v - 1).leading_zeros();
    xy <= LIMIT && xy * u64::from(d) <= LIMIT && bits(w) + bits(h) + bits(d) <= 32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDispatchRays(
    c: Cmd,
    raygen: u64,
    miss: *const RayTable,
    hit: *const RayTable,
    callable: *const RayTable,
    w: u32,
    h: u32,
    d: u32,
) {
    if !valid_dispatch(w, h, d) {
        unsafe {
            dm_log(
                c"[dm] FATAL [RED] unsupported RT dispatch dimensions %u x %u x %u".as_ptr(),
                w,
                h,
                d,
            )
        };
        std::process::abort();
    }
    if miss.is_null() || hit.is_null() || callable.is_null() {
        unsafe {
            dm_log(c"[dm] FATAL [RED] RT dispatch requires three CPU table descriptions".as_ptr())
        };
        std::process::abort();
    }
    // Snapshot only the CPU descriptions. GPU contents may change later.
    unsafe {
        let p = reserve(c, Op::RayDispatch, 0, size_of::<RayDispatch>());
        p.cast::<RayDispatch>().write_unaligned(RayDispatch {
            raygen,
            miss: miss.read_unaligned(),
            hit: hit.read_unaligned(),
            callable: callable.read_unaligned(),
            dimensions: [w, h, d],
            pad: 0,
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDispatchRaysIndirect(
    _: Cmd,
    _: u64,
    _: *const RayTable,
    _: *const RayTable,
    _: *const RayTable,
    _: u64,
) {
    unsafe {
        dm_log(
            c"[dm] FATAL [RED] RT indirect-dispatch GPU command payload is not implemented"
                .as_ptr(),
        )
    };
    std::process::abort();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindTransformFeedbackBuffer(
    c: Cmd,
    index: i32,
    address: u64,
    size: usize,
) {
    unsafe {
        record(
            c,
            Op::TransformBind,
            [u64::from(index as u32), address, size as u64],
        )
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindTransformFeedbackBuffers(
    c: Cmd,
    first: i32,
    count: i32,
    ranges: *const [u64; 2],
) {
    for i in 0..count {
        let [address, size] = unsafe { ranges.add(i as usize).read_unaligned() };
        unsafe {
            h_nvnCommandBufferBindTransformFeedbackBuffer(
                c,
                first.wrapping_add(i),
                address,
                size as usize,
            )
        };
    }
}

macro_rules! transform {
    ($name:ident, $state:literal) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(c: Cmd, address: u64) {
            unsafe { record(c, Op::TransformState, [$state, address]) };
        }
    };
}

transform!(h_nvnCommandBufferBeginTransformFeedback, 0);
transform!(h_nvnCommandBufferEndTransformFeedback, 1);
transform!(h_nvnCommandBufferPauseTransformFeedback, 2);
transform!(h_nvnCommandBufferResumeTransformFeedback, 3);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawTransformFeedback(c: Cmd, primitive: u32, address: u64) {
    // A full p_draw, one instance. The counter follows the 16-byte prefix.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Draw {
        primitive: u32,
        first: i32,
        count: i32,
        instances: i32,
        base_instance: i32,
        pad: u32,
        indirect: u64,
        multi_count: u64,
        multi_index: i32,
        reserved: u32,
    }
    let data = Draw {
        primitive,
        first: 0,
        count: 0,
        instances: 1,
        base_instance: 0,
        pad: 0,
        indirect: address.wrapping_add(16),
        multi_count: 0,
        multi_index: 0,
        reserved: 0,
    };
    unsafe { record(c, Op::Draw, data) };
}

// Preserve host diagnostics for unsupported state, including the first
// non-default call for each diagnostic.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetComputeEnable(_: Cmd, enable: u32) {
    if enabled(enable) == 0 {
        log_once!(c"[dm] [RED] nvnCommandBufferSetComputeEnable 0: dispatches are not skipped");
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetPointSize(_: Cmd, _: f32) {
    log_once!(c"[dm] [nvn] SetPointSize: the point size comes from the shader");
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetSampleMask(_: Cmd, mask: i32) {
    if mask as u16 != u16::MAX {
        log_once!(
            c"[dm] [nvn] SetSampleMask %#x: ignored by the host for now",
            mask as u32
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetConservativeRasterEnable(_: Cmd, enable: u32) {
    if enabled(enable) != 0 {
        log_once!(c"[dm] [nvn] SetConservativeRasterEnable on: ignored by the host for now");
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetConservativeRasterDilate(_: Cmd, amount: f32) {
    if amount != 0.0 {
        log_once!(
            c"[dm] [nvn] SetConservativeRasterDilate %g: ignored by the host for now",
            f64::from(amount)
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetSubpixelPrecisionBias(_: Cmd, x: i32, y: i32) {
    if x != 0 || y != 0 {
        log_once!(
            c"[dm] [nvn] SetSubpixelPrecisionBias %d,%d: ignored by the host for now",
            x,
            y
        );
    }
}

// Metal already keeps per-sample depth and can retain discarded attachments.
// Tegra cache and compression hints have no corresponding command on Metal.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDiscardColor(_: Cmd, _: i32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDiscardDepthStencil(_: Cmd) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferResolveDepthBuffer(_: Cmd) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetTiledCacheAction(_: Cmd, _: u32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetTiledCacheTileSize(_: Cmd, _: i32, _: i32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetColorReductionEnable(_: Cmd, _: u32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetColorReductionThresholds(_: Cmd, _: i32, _: *const i32) {}
