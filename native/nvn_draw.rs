// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Draws and texture operations in the NVN command stream. The host owns
//! command segments and can call back into guest code when reserving space.
//! Do not borrow guest storage across this boundary. The record layouts and
//! compact argument fields are shared with the Metal reader in nvn_obj.h.

use core::{
    arch::naked_asm,
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

type Cmd = *mut c_void;
type Arg = *const c_void;

unsafe extern "C" {
    fn feo_nvn_commands_alloc(c: Cmd, op: u32, size: u32) -> *mut u8;
    fn feo_nvn_commands_compact() -> i32;
    fn mtl_tex_gpu_written(texture: Arg);
    fn module_of(address: Arg) -> *mut c_void;
    fn dm_log(format: *const c_char, ...);
}

const SET_TARGETS: u32 = 8;
const DRAW: u32 = 25;
const DRAW_INDEXED: u32 = 26;
const BUFFER_TO_TEXTURE: u32 = 31;
const TEXTURE_TO_BUFFER: u32 = 34;
const TEXTURE_TO_TEXTURE: u32 = 36;
const CLEAR_TEXTURE: u32 = 38;
const DRAW_TEXTURE: u32 = 51;
const MULTI_DRAW: u32 = 55;
const COMPACT_DRAW: u32 = 0x80;
const COMPACT_INSTANCED: u32 = 0x81;
const COMPACT_INDIRECT: u32 = 0x82;
const COMPACT_INDEXED: u32 = 0x83;
const COMPACT_INDEXED_INSTANCED: u32 = 0x84;
const COMPACT_INDEXED_INDIRECT: u32 = 0x85;

const MESH_TASKS: u32 = 0x40;
const MESH_TASKS_3D: u32 = 0x41;
const INLINE_LIMIT: i32 = 7;

// Fixed records have explicit zero padding. The allocator writes the
// eight-byte header and accounts for the entire record in one operation.
#[inline]
unsafe fn emit<T: Copy>(c: Cmd, op: u32, payload: T) {
    const { assert!(size_of::<T>().is_multiple_of(8)) };
    let dst = unsafe { feo_nvn_commands_alloc(c, op, (8 + size_of::<T>()) as u32) };
    unsafe { dst.cast::<T>().write_unaligned(payload) };
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Draw {
    primitive: u32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    pad: u32,
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Indexed {
    primitive: u32,
    index_type: u32,
    count: i32,
    base_vertex: i32,
    base_instance: i32,
    instances: i32,
    buffer: u64,
}

// Direct draws finish at the end of Draw or Indexed. The GPU reads the
// indirect arguments and optional count at execution time.
#[repr(C)]
#[derive(Copy, Clone)]
struct Indirect<T> {
    draw: T,
    address: u64,
    count_address: u64,
    index: i32,
    pad: u32,
}

#[inline]
unsafe fn canonical<T: Copy>(
    c: Cmd,
    op: u32,
    draw: T,
    address: u64,
    count_address: u64,
    index: i32,
) {
    if address == 0 && count_address == 0 {
        unsafe { emit(c, op, draw) };
    } else {
        let data = Indirect {
            draw,
            address,
            count_address,
            index,
            pad: 0,
        };
        unsafe { emit(c, op, data) };
    }
}

#[inline]
unsafe fn draw(c: Cmd, d: Draw, address: u64, count_address: u64, index: i32) {
    if count_address == 0 && d.primitive < 256 && unsafe { feo_nvn_commands_compact() } != 0 {
        let args = d.primitive << 8;
        if address != 0 {
            unsafe { emit(c, COMPACT_INDIRECT | args, address) };
        } else if d.instances == 1 && d.base_instance == 0 {
            unsafe { emit(c, COMPACT_DRAW | args, [d.first, d.count]) };
        } else {
            let data = [d.first, d.count, d.base_instance, d.instances];
            unsafe { emit(c, COMPACT_INSTANCED | args, data) };
        }
    } else {
        unsafe { canonical(c, DRAW, d, address, count_address, index) };
    }
}

#[inline]
fn pair(low: i32, high: i32) -> u64 {
    u64::from(low as u32) | u64::from(high as u32) << 32
}

#[inline]
unsafe fn indexed(c: Cmd, d: Indexed, address: u64, count_address: u64, index: i32) {
    if count_address == 0
        && (d.primitive | d.index_type) < 256
        && unsafe { feo_nvn_commands_compact() } != 0
    {
        let args = d.primitive << 8 | d.index_type << 16;
        let single = d.instances == 1 && d.base_instance == 0;
        if address != 0 {
            if single && d.count == 0 && d.base_vertex == 0 {
                unsafe { emit(c, COMPACT_INDEXED_INDIRECT | args, [d.buffer, address]) };
                return;
            }
        } else {
            let first = pair(d.count, d.base_vertex);
            if single {
                unsafe { emit(c, COMPACT_INDEXED | args, [first, d.buffer]) };
            } else {
                let data = [first, pair(d.base_instance, d.instances), d.buffer];
                unsafe { emit(c, COMPACT_INDEXED_INSTANCED | args, data) };
            }
            return;
        }
    }
    unsafe { canonical(c, DRAW_INDEXED, d, address, count_address, index) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawArrays(c: Cmd, primitive: u32, first: i32, count: i32) {
    unsafe { h_nvnCommandBufferDrawArraysInstanced(c, primitive, first, count, 0, 1) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawArraysInstanced(
    c: Cmd,
    primitive: u32,
    first: i32,
    count: i32,
    base_instance: i32,
    instances: i32,
) {
    let data = Draw {
        primitive,
        first,
        count,
        instances,
        base_instance,
        pad: 0,
    };
    unsafe { draw(c, data, 0, 0, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawArraysIndirect(c: Cmd, primitive: u32, address: u64) {
    let data = Draw {
        primitive,
        instances: 1,
        ..Draw::default()
    };
    unsafe { draw(c, data, address, 0, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawElements(
    c: Cmd,
    primitive: u32,
    index_type: u32,
    count: i32,
    buffer: u64,
) {
    unsafe {
        h_nvnCommandBufferDrawElementsInstanced(c, primitive, index_type, count, buffer, 0, 0, 1)
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawElementsBaseVertex(
    c: Cmd,
    primitive: u32,
    index_type: u32,
    count: i32,
    buffer: u64,
    base_vertex: i32,
) {
    unsafe {
        h_nvnCommandBufferDrawElementsInstanced(
            c,
            primitive,
            index_type,
            count,
            buffer,
            base_vertex,
            0,
            1,
        )
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawElementsInstanced(
    c: Cmd,
    primitive: u32,
    index_type: u32,
    count: i32,
    buffer: u64,
    base_vertex: i32,
    base_instance: i32,
    instances: i32,
) {
    let data = Indexed {
        primitive,
        index_type,
        count,
        base_vertex,
        base_instance,
        instances,
        buffer,
    };
    unsafe { indexed(c, data, 0, 0, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawElementsIndirect(
    c: Cmd,
    primitive: u32,
    index_type: u32,
    buffer: u64,
    address: u64,
) {
    let data = Indexed {
        primitive,
        index_type,
        buffer,
        instances: 1,
        ..Indexed::default()
    };
    unsafe { indexed(c, data, address, 0, 0) };
}

#[repr(C)]
#[derive(Copy, Clone)]
struct Multi {
    address: u64,
    count_address: u64,
    buffer: u64,
    stride: isize,
    limit: i32,
    primitive: u32,
    index_type: u32,
    pad: u32,
}

#[inline]
fn at(address: u64, index: i32, stride: isize) -> u64 {
    address.wrapping_add((index as u64).wrapping_mul(stride as u64))
}

// Small ranges retain the per-draw count guard. Larger ranges stay together
// for the GPU's indirect command buffer or range masking path.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferMultiDrawArraysIndirectCount(
    c: Cmd,
    primitive: u32,
    address: u64,
    count_address: u64,
    limit: i32,
    stride: isize,
) {
    if limit > INLINE_LIMIT {
        let data = Multi {
            address,
            count_address,
            buffer: 0,
            stride,
            limit,
            primitive,
            index_type: u32::MAX,
            pad: 0,
        };
        unsafe { emit(c, MULTI_DRAW, data) };
    } else {
        let data = Draw {
            primitive,
            instances: 1,
            ..Draw::default()
        };
        for i in 0..limit {
            unsafe { draw(c, data, at(address, i, stride), count_address, i) };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferMultiDrawElementsIndirectCount(
    c: Cmd,
    primitive: u32,
    index_type: u32,
    buffer: u64,
    address: u64,
    count_address: u64,
    limit: i32,
    stride: isize,
) {
    if limit > INLINE_LIMIT {
        let data = Multi {
            address,
            count_address,
            buffer,
            stride,
            limit,
            primitive,
            index_type,
            pad: 0,
        };
        unsafe { emit(c, MULTI_DRAW, data) };
    } else {
        let data = Indexed {
            primitive,
            index_type,
            buffer,
            instances: 1,
            ..Indexed::default()
        };
        for i in 0..limit {
            unsafe { indexed(c, data, at(address, i, stride), count_address, i) };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawMeshTasks(c: Cmd, first: i32, count: i32) {
    unsafe { h_nvnCommandBufferDrawArrays(c, MESH_TASKS, first, count) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawMeshTasks3D(c: Cmd, x: i32, y: i32, z: i32) {
    if x <= 0 || y <= 0 || z <= 0 {
        return;
    }
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if (y > 1 || z > 1) && !LOGGED.load(Relaxed) && !LOGGED.swap(true, Relaxed) {
        let groups = (i64::from(x) * i64::from(y)).wrapping_mul(i64::from(z));
        unsafe {
            dm_log(
                c"[dm] [nvn] DrawMeshTasks3D %dx%dx%d: linearized to %lld 1D workgroups".as_ptr(),
                x,
                y,
                z,
                groups,
            )
        };
    }
    // The replay shader interprets count, instances and base instance as XYZ.
    unsafe { h_nvnCommandBufferDrawArraysInstanced(c, MESH_TASKS_3D, 0, x, z, y) };
}

macro_rules! indirect_mesh {
    ($single:ident, $many:ident, $primitive:ident, $packed:literal) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $single(c: Cmd, address: u64) {
            unsafe { h_nvnCommandBufferDrawArraysIndirect(c, $primitive, address) };
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $many(c: Cmd, address: u64, count: i32, stride: isize) {
            let step = if stride == 0 { $packed } else { stride };
            for i in 0..count {
                unsafe { $single(c, at(address, i, step)) };
            }
        }
    };
}
indirect_mesh!(
    h_nvnCommandBufferDrawMeshTasksIndirect,
    h_nvnCommandBufferMultiDrawMeshTasksIndirect,
    MESH_TASKS,
    8
);
indirect_mesh!(
    h_nvnCommandBufferDrawMeshTasks3DIndirect,
    h_nvnCommandBufferMultiDrawMeshTasks3DIndirect,
    MESH_TASKS_3D,
    12
);

// Metal shades all pixels. The per-tile rate hints have no record.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindShadingRateImage(_: Cmd, _: Arg, _: Arg) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferShadingRateImagePalette(_: Cmd, _: i32, _: i32, _: Arg) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetShadingRatePaletteMode(_: Cmd, _: i32) {}

// The host keeps sample-location enable flags in the multisample state
// and uses Metal's sample positions. An array update leaves the state intact.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnMultisampleStateSetSampleLocations(
    _: *mut c_void,
    _: i32,
    _: i32,
    _: *const f32,
) {
}

// Guests may request this hook before creating a device. The host has no
// NVN debugger to attach, so both settings leave the device state unchanged.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSetExternalDebuggerEnabledNVX(_: u8) {}

#[repr(C)]
#[derive(Copy, Clone)]
struct TexturedRect {
    handle: u64,
    destination: [f32; 4],
    source: [f32; 4],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferDrawTexture(
    c: Cmd,
    handle: u64,
    destination: *const [f32; 4],
    source: *const [f32; 4],
) {
    let data = TexturedRect {
        handle: u64::from(handle as u32),
        destination: unsafe { destination.read_unaligned() },
        source: unsafe { source.read_unaligned() },
    };
    unsafe { emit(c, DRAW_TEXTURE, data) };
}

// Record-owned texture snapshots keep the command valid when a caller
// finalizes, frees or reuses a texture object before submitting the list.
type View = [u8; 16];
type Region = [i32; 6];
const TEXTURE_BYTES: usize = 128;
const RESOLVE: i32 = 0x4000_0000;

#[repr(C)]
struct ModulePrefix {
    name: [c_char; 16],
    dir: *const c_char,
    base: usize,
}

#[cold]
unsafe fn invalid_texture(texture: Arg, index: i32, caller: u64) {
    static REPORTS: AtomicU32 = AtomicU32::new(0);
    if REPORTS.load(Relaxed) >= 4 || REPORTS.fetch_add(1, Relaxed) >= 4 {
        return;
    }
    let module = unsafe { module_of(caller as Arg) }.cast::<ModulePrefix>();
    let (name, offset) = if module.is_null() {
        (c"?".as_ptr(), caller)
    } else {
        unsafe {
            (
                (&raw const (*module).name).cast(),
                caller.wrapping_sub((*module).base as u64),
            )
        }
    };
    let q = unsafe { texture.cast::<[u64; 6]>().read_unaligned() };
    unsafe {
        dm_log(c"[dm] [RED] texture object invalid while recording (uninitialized or already finalized): %p index %d, call site %s+%#llx, object start %llx %llx %llx %llx %llx %llx; read again at submit".as_ptr(),
            texture, index, name, offset, q[0], q[1], q[2], q[3], q[4], q[5])
    };
}

// Shared by command recording and DLSS. offset is the aligned payload size.
// Every slot belongs to the record, even for missing or invalid textures.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_tex_snap(
    record: Cmd,
    offset: usize,
    index: i32,
    texture: Arg,
    caller: u64,
) -> Arg {
    if texture.is_null() {
        return ptr::null();
    }
    let dst = unsafe {
        record
            .cast::<u8>()
            .add(offset + index as usize * TEXTURE_BYTES)
    };
    unsafe { ptr::copy_nonoverlapping(texture.cast::<u8>(), dst, TEXTURE_BYTES) };
    if unsafe { dst.cast::<u32>().read_unaligned() } == u32::from_le_bytes(*b"TEX\0") {
        dst.cast()
    } else {
        // A finalized object may be initialized again before replay. Keep the
        // original address so the reader can check it again at submission.
        unsafe { invalid_texture(texture, index, caller) };
        texture
    }
}

#[inline]
unsafe fn reserve<T>(c: Cmd, op: u32, textures: usize, extra: usize) -> *mut T {
    const { assert!(size_of::<T>().is_multiple_of(8)) };
    let bytes = size_of::<T>() + textures * TEXTURE_BYTES + extra;
    let p = unsafe { feo_nvn_commands_alloc(c, op, (8 + bytes) as u32) };
    // Clear padding and absent views. Snapshot slots are filled separately.
    unsafe { p.write_bytes(0, size_of::<T>()) };
    p.cast()
}

#[inline]
unsafe fn store_snapshot<T>(record: *mut T, index: usize, texture: Arg, caller: u64) -> Arg {
    if texture.is_null() {
        unsafe {
            record
                .cast::<u8>()
                .add(size_of::<T>() + index * TEXTURE_BYTES)
                .write_bytes(0, TEXTURE_BYTES)
        };
        ptr::null()
    } else {
        unsafe { feo_nvn_tex_snap(record.cast(), size_of::<T>(), index as i32, texture, caller) }
    }
}

#[inline]
unsafe fn mark_written(texture: Arg) {
    if !texture.is_null() {
        unsafe { mtl_tex_gpu_written(texture) };
    }
}

#[inline]
unsafe fn optional(array: *const Arg, index: usize) -> Arg {
    if array.is_null() {
        ptr::null()
    } else {
        unsafe { array.add(index).read_unaligned() }
    }
}

#[inline]
unsafe fn view(source: Arg) -> (View, u8) {
    if source.is_null() {
        ([0; 16], 0)
    } else {
        (unsafe { source.cast::<View>().read_unaligned() }, 1)
    }
}

// The original thunk tail-calls each recording handler. Forward the caller's
// PC to the invalid-texture diagnostic before a Rust prologue can change LR.
macro_rules! with_caller {
    ($name:ident ($($ty:ty),*), $instruction:literal, $target:path) => {
        #[unsafe(naked)]
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name($(_: $ty),*) {
            naked_asm!($instruction, "b {handler}", handler = sym $target);
        }
    };
}

#[repr(C, packed)]
struct Targets {
    count: i32,
    pad: u32,
    colors: [Arg; 8],
    views: [View; 8],
    has_view: [u8; 8],
    depth: Arg,
    depth_view: View,
    has_depth_view: u8,
    tail: [u8; 7],
}

with_caller!(
    h_nvnCommandBufferSetRenderTargets(Cmd, i32, *const Arg, *const Arg, Arg, Arg),
    "mov x6, x30",
    set_targets
);
unsafe extern "C" fn set_targets(
    c: Cmd,
    count: i32,
    colors: *const Arg,
    views: *const Arg,
    depth: Arg,
    depth_view: Arg,
    caller: u64,
) {
    if !(0..=8).contains(&count) {
        unsafe { dm_log(c"[dm] [RED] SetRenderTargets count %d".as_ptr(), count) };
    }
    let n = count.clamp(0, 8) as usize;
    unsafe {
        let p = reserve::<Targets>(c, SET_TARGETS, n + 1, 0);
        (*p).count = n as i32;
        for i in 0..n {
            (*p).colors[i] = store_snapshot(p, i, optional(colors, i), caller);
            ((*p).views[i], (*p).has_view[i]) = view(optional(views, i));
        }
        (*p).depth = store_snapshot(p, n, depth, caller);
        ((*p).depth_view, (*p).has_depth_view) = view(depth_view);
        for i in 0..n {
            mark_written((*p).colors[i]);
        }
        mark_written((*p).depth);
    }
}

// These two command-buffer fields are persistent state. Only copies with
// a nonzero stride use the extension after the texture snapshot.
#[repr(C, packed)]
struct CommandPrefix {
    prefix: [u8; 72],
    row: isize,
    image: isize,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetCopyRowStride(c: Cmd, stride: isize) {
    unsafe { (*c.cast::<CommandPrefix>()).row = stride };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetCopyImageStride(c: Cmd, stride: isize) {
    unsafe { (*c.cast::<CommandPrefix>()).image = stride };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetCopyRowStride(c: Arg) -> isize {
    unsafe { (*c.cast::<CommandPrefix>()).row }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferGetCopyImageStride(c: Arg) -> isize {
    unsafe { (*c.cast::<CommandPrefix>()).image }
}

#[repr(C, packed)]
struct BufferCopy {
    address: u64,
    texture: Arg,
    view: View,
    has_view: u8,
    pad: [u8; 3],
    region: Region,
    flags: i32,
}

with_caller!(
    h_nvnCommandBufferCopyBufferToTexture(Cmd, u64, Arg, Arg, *const Region, i32),
    "mov x6, x30",
    buffer_to_texture
);
with_caller!(
    h_nvnCommandBufferCopyTextureToBuffer(Cmd, Arg, Arg, *const Region, u64, i32),
    "mov x6, x30",
    texture_to_buffer
);
unsafe extern "C" fn buffer_to_texture(
    c: Cmd,
    src: u64,
    texture: Arg,
    v: Arg,
    region: *const Region,
    flags: i32,
    caller: u64,
) {
    unsafe { copy_buffer::<BUFFER_TO_TEXTURE>(c, src, texture, v, region, flags, caller) };
}

unsafe extern "C" fn texture_to_buffer(
    c: Cmd,
    texture: Arg,
    v: Arg,
    region: *const Region,
    dst: u64,
    flags: i32,
    caller: u64,
) {
    unsafe { copy_buffer::<TEXTURE_TO_BUFFER>(c, dst, texture, v, region, flags, caller) };
}

#[inline]
unsafe fn copy_buffer<const OP: u32>(
    c: Cmd,
    address: u64,
    texture: Arg,
    v: Arg,
    region: *const Region,
    flags: i32,
    caller: u64,
) {
    let cmd = c.cast::<CommandPrefix>();
    unsafe {
        let extended = (*cmd).row != 0 || (*cmd).image != 0;
        let p = reserve::<BufferCopy>(c, OP, 1, if extended { 16 } else { 0 });
        if extended {
            // A memory callback may have changed the strides during reserve.
            let tail = p.cast::<u8>().add(size_of::<BufferCopy>() + TEXTURE_BYTES);
            tail.cast::<[isize; 2]>()
                .write_unaligned([(*cmd).row, (*cmd).image]);
        }
        (*p).address = address;
        (*p).texture = store_snapshot(p, 0, texture, caller);
        ((*p).view, (*p).has_view) = view(v);
        (*p).region = region.read_unaligned();
        (*p).flags = flags;
        if OP == BUFFER_TO_TEXTURE {
            mark_written((*p).texture);
        }
    }
}

#[repr(C, packed)]
struct Clear {
    texture: Arg,
    view: View,
    has_view: u8,
    is_uint: u8,
    pad: [u8; 2],
    region: Region,
    mask: i32,
    color: [u32; 4],
}

with_caller!(
    h_nvnCommandBufferClearTexture(Cmd, Arg, Arg, *const Region, *const f32, i32),
    "mov x6, x30",
    clear::<false>
);
with_caller!(
    h_nvnCommandBufferClearTextureui(Cmd, Arg, Arg, *const Region, *const u32, i32),
    "mov x6, x30",
    clear::<true>
);
unsafe extern "C" fn clear<const UINT: bool>(
    c: Cmd,
    texture: Arg,
    v: Arg,
    region: *const Region,
    color: *const [u32; 4],
    mask: i32,
    caller: u64,
) {
    unsafe {
        let p = reserve::<Clear>(c, CLEAR_TEXTURE, 1, 0);
        (*p).texture = store_snapshot(p, 0, texture, caller);
        mark_written((*p).texture);
        ((*p).view, (*p).has_view) = view(v);
        (*p).region = region.read_unaligned();
        (*p).mask = mask;
        (*p).is_uint = u8::from(UINT);
        (*p).color = color.read_unaligned();
    }
}

#[repr(C, packed)]
struct TextureCopy {
    src: Arg,
    dst: Arg,
    src_view: View,
    dst_view: View,
    has_src: u8,
    has_dst: u8,
    pad: [u8; 2],
    src_region: Region,
    dst_region: Region,
    flags: i32,
}

unsafe fn texture_pair(
    c: Cmd,
    src: Arg,
    sv: Arg,
    dst: Arg,
    dv: Arg,
    caller: u64,
) -> *mut TextureCopy {
    unsafe {
        let p = reserve::<TextureCopy>(c, TEXTURE_TO_TEXTURE, 2, 0);
        (*p).src = store_snapshot(p, 0, src, caller);
        (*p).dst = store_snapshot(p, 1, dst, caller);
        ((*p).src_view, (*p).has_src) = view(sv);
        ((*p).dst_view, (*p).has_dst) = view(dv);
        p
    }
}

// All eight argument registers are live. Preserve the frame chain and put
// the extra caller PC at the ABI's first outgoing stack argument location.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferCopyTextureToTexture(
    _: Cmd,
    _: Arg,
    _: Arg,
    _: *const Region,
    _: Arg,
    _: Arg,
    _: *const Region,
    _: i32,
) {
    naked_asm!(
        "sub sp, sp, #32",
        "stp x29, x30, [sp, #16]",
        "add x29, sp, #16",
        "str x30, [sp]",
        "bl {handler}",
        "ldp x29, x30, [sp, #16]",
        "add sp, sp, #32",
        "ret",
        handler = sym copy_texture,
    );
}

unsafe extern "C" fn copy_texture(
    c: Cmd,
    src: Arg,
    sv: Arg,
    sr: *const Region,
    dst: Arg,
    dv: Arg,
    dr: *const Region,
    flags: i32,
    caller: u64,
) {
    unsafe {
        let p = texture_pair(c, src, sv, dst, dv, caller);
        (*p).src_region = sr.read_unaligned();
        (*p).dst_region = dr.read_unaligned();
        (*p).flags = flags;
        mark_written((*p).dst);
    }
}

#[repr(C, packed)]
struct TexturePrefix {
    magic: u32,
    descriptor: [u32; 4],
    width: i32,
    height: i32,
}

unsafe fn whole(texture: Arg) -> Region {
    if texture.is_null() {
        return [0; 6];
    }
    let t = texture.cast::<TexturePrefix>();
    unsafe { [0, 0, 0, (*t).width, (*t).height, 1] }
}

// Both tiled variants have the same resolve semantics and command order.
with_caller!(
    h_nvnCommandBufferDownsample(Cmd, Arg, Arg),
    "mov x3, x30",
    downsample
);
with_caller!(
    h_nvnCommandBufferTiledDownsample(Cmd, Arg, Arg),
    "mov x3, x30",
    downsample
);
with_caller!(
    h_nvnCommandBufferDownsampleTextureView(Cmd, Arg, Arg, Arg, Arg),
    "mov x5, x30",
    resolve
);
with_caller!(
    h_nvnCommandBufferTiledDownsampleTextureView(Cmd, Arg, Arg, Arg, Arg),
    "mov x5, x30",
    resolve
);

unsafe extern "C" fn downsample(c: Cmd, src: Arg, dst: Arg, caller: u64) {
    unsafe { resolve(c, src, ptr::null(), dst, ptr::null(), caller) };
}
unsafe extern "C" fn resolve(c: Cmd, src: Arg, sv: Arg, dst: Arg, dv: Arg, caller: u64) {
    unsafe {
        let p = texture_pair(c, src, sv, dst, dv, caller);
        mark_written((*p).dst);
        (*p).src_region = whole((*p).src);
        (*p).dst_region = whole((*p).dst);
        (*p).flags = RESOLVE;
    }
}

const _: () = {
    assert!(size_of::<Draw>() == 24 && size_of::<Indirect<Draw>>() == 48);
    assert!(size_of::<Indexed>() == 32 && size_of::<Indirect<Indexed>>() == 56);
    assert!(size_of::<Multi>() == 48 && size_of::<TexturedRect>() == 40);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<Clear>() == 72 && size_of::<TextureCopy>() == 104);
    assert!(size_of::<BufferCopy>() == 64 && offset_of!(BufferCopy, region) == 36);
    assert!(offset_of!(TexturePrefix, width) == 20 && offset_of!(CommandPrefix, image) == 80);
};
