// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN devices, descriptor handles and NVN2 program builders. Only the live
//! prefixes below belong to us. The caller owns the remaining object storage.
use crate::profile::Game;
use core::{
    ffi::{c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU32,
        Ordering::{Relaxed, SeqCst},
    },
};
use std::sync::Mutex;

type Text = *const c_char;
type Ptr = *mut c_void;

unsafe extern "C" {
    fn feo_nvn_device_lookup(name: Text) -> Ptr;
    fn feo_nvn_logging() -> i32;
    fn dm_log(format: Text, ...);
    fn dm_game_cur() -> *const Game;
    fn dm_sdk_major() -> i32;
    fn dm_sdk_ounce() -> i32;
    fn dm_sdk_nvn1_minor() -> i32;
    fn dm_sdk_nvn2_item(item: u32, out: *mut i32) -> i32;
    fn dm_glslc_gpu_code(major: *mut i32, minor: *mut i32) -> i32;
    fn guest_ns() -> u64;
    fn getenv(name: Text) -> *mut c_char;
    fn sscanf(text: Text, fmt: Text, ...) -> i32;

    static mut nvn_timestamp_ns: i32;
    fn mtl_set_origin_lower_left(on: i32);
    fn mtl_set_depth_zero(on: i32);
    fn mtl_device_reset_depth();
    fn mtl_as_sizes(build: *const c_void, storage: *mut u64, scratch: *mut u64, update: *mut u64);
}

// Four-byte alignment is enough for the two atomic words. Guest objects
// need not give the trailing debug pointers native pointer alignment.
#[repr(C, packed(4))]
struct DebugPointers {
    callback: Ptr,
    data: Ptr,
}

// dev_t_ in nvn_obj.h. Command recording and replay also read the two modes
// atomically. Initialization and finalization require exclusive device access.
#[repr(C)]
struct Device {
    magic: u32,
    flags: u32,
    origin: AtomicU32,
    depth: AtomicU32,
    debug: DebugPointers,
}

const _: () = {
    assert!(size_of::<Device>() == 32);
    assert!(offset_of!(Device, origin) == 8);
    assert!(offset_of!(Device, depth) == 12);
    assert!(align_of::<Device>() == 4);
    assert!(offset_of!(Device, debug) == 16);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceBuilderSetDefaults(b: *mut i32) {
    unsafe { b.write_unaligned(0) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceBuilderSetFlags(b: *mut i32, flags: i32) {
    unsafe { b.write_unaligned(flags) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceBuilderGetFlags(b: *const i32) -> i32 {
    unsafe { b.read_unaligned() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceInitialize(device: *mut Device, builder: *const u32) -> u8 {
    unsafe {
        device.write_bytes(0, 1);
        (*device).magic = u32::from_le_bytes(*b"DEV\0");
        (*device).flags = builder.read_unaligned();
        nvn_timestamp_ns = dm_sdk_ounce();
        (*device).origin.store(0, SeqCst);
        mtl_set_origin_lower_left(1);
        mtl_device_reset_depth();
        if feo_nvn_logging() != 0 {
            dm_log(
                c"[dm] [nvn] DeviceInitialize %p flags=%#x".as_ptr(),
                device,
                (*device).flags,
            );
        }
    }
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceFinalize(device: *mut Device) {
    unsafe { (*device).magic = 0 };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetProcAddress(_: *const Device, name: Text) -> Ptr {
    unsafe { feo_nvn_device_lookup(name) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetFlags(device: *const Device) -> i32 {
    unsafe { (*device).flags as i32 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceInstallDebugCallback(
    device: *mut Device,
    callback: Ptr,
    data: Ptr,
    enable: u32,
) {
    // NVN passes booleans without extending the low byte.
    unsafe {
        (*device).debug.callback = if enable as u8 == 0 {
            ptr::null_mut()
        } else {
            callback
        };
        (*device).debug.data = data;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGenerateDebugDomainId(_: *const Device, _: Text) -> i32 {
    static NEXT: AtomicI32 = AtomicI32::new(1);
    NEXT.fetch_add(1, SeqCst)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceSetWindowOriginMode(device: *mut Device, mode: u32) {
    let label = if mode == 0 {
        c"lower left (GL)"
    } else {
        c"upper left (as D3D / Metal)"
    };
    unsafe {
        (*device).origin.store(mode, SeqCst);
        mtl_set_origin_lower_left(i32::from(mode == 0));
        dm_log(c"[dm] [nvn] window origin %s".as_ptr(), label.as_ptr());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceSetDepthMode(device: *mut Device, mode: u32) {
    let label = if mode == 0 {
        c"near=-w (GL)"
    } else {
        c"near=0 (as D3D / Metal)"
    };
    unsafe {
        (*device).depth.store(mode, SeqCst);
        mtl_set_depth_zero(i32::from(mode != 0));
        dm_log(c"[dm] [nvn] depth mode %s".as_ptr(), label.as_ptr());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetWindowOriginMode(device: *const Device) -> u32 {
    unsafe { (*device).origin.load(SeqCst) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetDepthMode(device: *const Device) -> u32 {
    unsafe { (*device).depth.load(SeqCst) }
}

// Device item numbers index the pinned X1 and NVN2 capability tables.
// Preserve the X1 separate sampler limit (0x5f) and the host's 16 vertex
// bindings (0x06). For a runtime-only NVN2 item use the X1 value if present.
const RT: i32 = -1;
#[rustfmt::skip]
const X1: [i32; 0x69] = [
    /* 0x00 */ 55, 15, 14, 65_536, 256, 8, 16, 4,
    /* 0x08 */ 16, 32, 16, 4, 4, 4, 16, 32,
    /* 0x10 */ 32, 256, 256, 4, 8, 512, 256, 2,
    /* 0x18 */ 256, 4_096, 131_072, 16, 1_536, 1_024, 64, 1_536,
    /* 0x20 */ 65_535, 65_535, 65_535, 8, 1_048_576, 4_096, 16, 4_096,
    /* 0x28 */ 1, 1, 1, 262_144, 15, 2_048, 1, 1,
    /* 0x30 */ 14, 5, 1, 8, 8, 4, 32, 128,
    /* 0x38 */ 32, 128, 65_536, 1, 4, 16_384, 134_217_728, 2_048,
    /* 0x40 */ 16_384, 16_384, 1, 1, 1, 1, 5, 1,
    /* 0x48 */ 1, 1, 1, 1, 1, 16, 1_024, 32,
    /* 0x50 */ 4_096, 65_536, 65_536, 256, 16_384, 262_144, 4_096, 1,
    /* 0x58 */ 4, 2, 0, 4_096, 16_384, 4_096, 128, 32,
    /* 0x60 */ 65_535, 1, 32, 256, 16, 65_535, 65_535, 256,
    /* 0x68 */ 16_383,
];
#[rustfmt::skip]
const NVN2: [i32; 0xaa] = [
    /* 0x00 */ 231, 39, 14, 65_536, 256, 8, 16, 4,
    /* 0x08 */ 16, 32, 16, 4, 4, 4, 32, 32,
    /* 0x10 */ 32, 256, 256, 4, 8, 512, 256, RT,
    /* 0x18 */ RT, 4_096, 16_384, 16, 1_024, 1_024, 64, 1_024,
    /* 0x20 */ 2_147_483_647, 65_535, 65_535, 8, 1_048_576, 4_096, 16, 4_096,
    /* 0x28 */ 1, 1, 1, RT, 16, RT, 201, 201,
    /* 0x30 */ 20, 0, 1, 8, 8, 4, 32, RT,
    /* 0x38 */ RT, 128, RT, 1, 4, RT, RT, RT,
    /* 0x40 */ RT, RT, 1, 1, 1, 1, 5, 1,
    /* 0x48 */ 1, 1, 1, 1, 1, 16, 2_048, 32,
    /* 0x50 */ 4_096, 65_536, 65_536, 256, 16_384, 262_144, 4_096, 1,
    /* 0x58 */ 4, 2, 0, 4_096, 16_384, 4_096, 128, 32,
    /* 0x60 */ 65_535, 1, RT, 256, 16, 65_535, 65_535, 256,
    /* 0x68 */ 1, 16, 16, 16, 1, 1, 1, 256,
    /* 0x70 */ 0, 16, 8, 16, 32, 31, 536_870_912, 16_777_216,
    /* 0x78 */ 16_777_216, 1_073_741_824, 32, 1, 64, RT, 1, 2_147_483_647,
    /* 0x80 */ 32, 32, 4_194_303, 512, 256, 32, 16_383, RT,
    /* 0x88 */ 8, 0, 0, 4, 256, 16, 0, 1,
    /* 0x90 */ 31, 0, 64, 1, 58_368, 24_576, 0, 256,
    /* 0x98 */ 262_144, RT, RT, 0, 201, 14, 201, 20,
    /* 0xa0 */ 163_840, 8, 4, 256, 256, 4, 65_536, 201,
    /* 0xa8 */ 5, 1,
];

fn default_api() -> [i32; 2] {
    unsafe {
        let profile = dm_game_cur();
        let major = (*profile).nvn_api_major;
        if major > 0 {
            let minor = (*profile).nvn_api_minor;
            dm_log(
                c"[dm] [nvn] device API %d.%d (game profile device_api)".as_ptr(),
                major,
                minor,
            );
            return [major, minor];
        }
        let sdk = dm_sdk_major();
        let ounce = dm_sdk_ounce() != 0;
        let [major, minor] = if ounce {
            let mut minor = 0;
            if dm_sdk_nvn2_item(1, &mut minor) == 0 {
                minor = NVN2[1];
            }
            [NVN2[0], minor]
        } else if (0..=10).contains(&sdk) {
            let minor = dm_sdk_nvn1_minor();
            [53, if minor < 0 { 313 } else { minor }]
        } else {
            [X1[0], X1[1]]
        };
        let suffix = if ounce { c", Switch 2" } else { c"" };
        if sdk < 0 {
            dm_log(
                c"[dm] [nvn] device API %d.%d (SDK unknown%s)".as_ptr(),
                major,
                minor,
                suffix.as_ptr(),
            );
        } else {
            dm_log(
                c"[dm] [nvn] device API %d.%d (SDK %d%s)".as_ptr(),
                major,
                minor,
                sdk,
                suffix.as_ptr(),
            );
        }
        [major, minor]
    }
}

fn api() -> [i32; 2] {
    // Retain scanf's partial overrides. A negative major requests a new
    // lookup on the next call, as in the driver's process-wide cache.
    static API: Mutex<[i32; 2]> = Mutex::new([-1; 2]);
    let mut api = API.lock().unwrap_or_else(|err| err.into_inner());
    if api[0] < 0 {
        let [mut major, mut minor] = default_api();
        unsafe {
            let text = getenv(c"DM_NVN_API".as_ptr());
            if !text.is_null() {
                sscanf(text, c"%d.%d".as_ptr(), &raw mut major, &raw mut minor);
            }
        }
        *api = [major, minor];
    }
    *api
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetInteger(_: *const Device, what: u32, out: *mut i32) {
    let index = what as usize;
    let item = if unsafe { dm_sdk_ounce() } != 0 {
        NVN2.get(index).copied()
    } else {
        None
    };
    if let Some(mut value) = item
        && index > 1
        && value != RT
    {
        unsafe {
            dm_sdk_nvn2_item(what, &mut value);
            out.write_unaligned(value);
            if feo_nvn_logging() != 0 {
                dm_log(
                    c"[dm] [nvn] DeviceGetInteger %#x -> %d (NVN2)".as_ptr(),
                    what,
                    value,
                );
            }
        }
        return;
    }
    let Some(&base) = X1.get(index) else {
        let reason = if item == Some(RT) {
            c"NVN2 reads it from the GPU at run time, not known here"
        } else {
            c"unknown item"
        };
        unsafe {
            dm_log(
                c"[dm] [RED] nvnDeviceGetInteger item %#x: %s; returning 0".as_ptr(),
                what,
                reason.as_ptr(),
            );
            out.write_unaligned(0);
        }
        return;
    };
    let value = match what {
        0 | 1 => api()[index],
        0x2e | 0x30 => {
            // The translator supports at least GPU code 1.16. A newer
            // compiler supplied by the guest raises that floor.
            let (mut major, mut minor) = (0, 0);
            let (major, minor) = if unsafe { dm_glslc_gpu_code(&mut major, &mut minor) } != 0 {
                (major, minor).max((1, 16))
            } else {
                (1, 16)
            };
            if what == 0x2e { major } else { minor }
        }
        _ => base,
    };
    unsafe {
        out.write_unaligned(value);
        if feo_nvn_logging() != 0 {
            dm_log(
                c"[dm] [nvn] DeviceGetInteger %#x -> %d".as_ptr(),
                what,
                value,
            );
        }
    }
}

// Separate handles sign-extend indices, while combined and fetch-only
// handles widen unsigned 32-bit indices. Their sampler field starts at bit 20.
#[repr(C)]
struct SeparateHandle {
    value: u64,
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetImageHandle(_: *const Device, id: i32) -> u64 {
    id as u64
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetSeparateTextureHandle(
    _: *const Device,
    id: i32,
) -> SeparateHandle {
    SeparateHandle { value: id as u64 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetSeparateSamplerHandle(
    _: *const Device,
    id: i32,
) -> SeparateHandle {
    SeparateHandle {
        value: (id as u64) << 20,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetTextureHandle(
    _: *const Device,
    texture: i32,
    sampler: i32,
) -> u64 {
    u64::from(texture as u32) | (u64::from(sampler as u32) << 20)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetTexelFetchHandle(_: *const Device, texture: i32) -> u64 {
    u64::from(texture as u32)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetUniformBufferHandle(
    _: *const Device,
    address: u64,
    size: usize,
) -> u64 {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.load(Relaxed) && !LOGGED.swap(true, Relaxed) {
        unsafe {
            dm_log(
                c"[dm] [nvn] DeviceGetUniformBufferHandle address %#llx size %#zx (first call)"
                    .as_ptr(),
                address,
                size,
            );
        }
    }
    // Ampere descriptors count 16-byte units in both fields.
    let units = (size as u64).wrapping_add(15) >> 4;
    ((address >> 4) & ((1 << 45) - 1)) | (units.min((1 << 19) - 1) << 45)
}

#[repr(C)]
struct Counter {
    counter: u64,
    timestamp: u64,
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetTimestampInNanoseconds(
    _: *const Device,
    data: *const Counter,
) -> u64 {
    let ticks = unsafe { (&raw const (*data).timestamp).read_unaligned() };
    if unsafe { nvn_timestamp_ns } != 0 {
        ticks
    } else {
        // 614.4 MHz on X1. Keep long guest uptimes exact.
        (u128::from(ticks) * 625 / 384) as u64
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceGetCurrentTimestampInNanoseconds(_: *const Device) -> u64 {
    unsafe { guest_ns() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceCalculateAccelerationStructureMemoryRequirements(
    _: *const Device,
    build: *const c_void,
    storage: *mut u64,
    scratch: *mut u64,
    update: *mut u64,
) {
    unsafe { mtl_as_sizes(build, storage, scratch, update) };
}

// Metal owns clear values, shader caching and recorded command storage.
// The NVN registration calls acknowledge success and NVN2 reports slot zero.
macro_rules! fast_clear {
    ($name:ident, $index:ident, $value:ty $(, $extra:ty)?) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(_: *mut Device, _: $value $(, _: $extra)?) -> u8 { 1 }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $index(_: *mut Device, _: $value $(, _: $extra)?) -> i32 { 0 }
    };
}
fast_clear!(
    h_nvnDeviceRegisterFastClearColor,
    h_nvnDeviceRegisterFastClearColorIndex,
    *const f32,
    u32
);
fast_clear!(
    h_nvnDeviceRegisterFastClearColori,
    h_nvnDeviceRegisterFastClearColoriIndex,
    *const i32,
    u32
);
fast_clear!(
    h_nvnDeviceRegisterFastClearColorui,
    h_nvnDeviceRegisterFastClearColoruiIndex,
    *const u32,
    u32
);
fast_clear!(
    h_nvnDeviceRegisterFastClearDepth,
    h_nvnDeviceRegisterFastClearDepthIndex,
    f32
);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceRegisterFastClearStencil(_: *mut Device, _: i32) -> u8 {
    1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceRegisterFastClearStencilIndex(
    _: *mut Device,
    _: i32,
    _: u32,
) -> i32 {
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceSetIntermediateShaderCache(_: *mut Device, _: i32) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceSetDebugLabel(_: *mut Device, _: Text) {}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnDeviceFinalizeCommandHandle(_: *mut Device, _: u64) {}

// Mirrors prog_builder_t. The two arrays remain borrowed until the guest
// initializes a program, so setters store only counts and pointers.
#[repr(C, packed)]
struct ProgramBuilder {
    device: *mut Device,
    shaders: *const c_void,
    modules: *const c_void,
    count: i32,
    module_count: i32,
    trace_depth: u32,
    callable_depth: u32,
    flags: u32,
    _pad: u32,
}
const _: () = {
    assert!(size_of::<ProgramBuilder>() == 48);
    assert!(offset_of!(ProgramBuilder, count) == 24);
    assert!(offset_of!(ProgramBuilder, flags) == 40);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnProgramBuilderSetDefaults(b: *mut ProgramBuilder) {
    // Preserve the device slot even when it is still uninitialized. Reset
    // trailing padding as well, matching the ABI's bytewise reset.
    const START: usize = offset_of!(ProgramBuilder, shaders);
    unsafe {
        b.byte_add(START)
            .cast::<u8>()
            .write_bytes(0, size_of::<ProgramBuilder>() - START);
        (*b).trace_depth = 2;
        (*b).callable_depth = 2;
    }
}
macro_rules! property {
    ($set:ident, $get:ident, $field:ident: $ty:ty) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(b: *mut ProgramBuilder, value: $ty) {
            unsafe { (*b).$field = value };
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get(b: *const ProgramBuilder) -> $ty {
            unsafe { (*b).$field }
        }
    };
}
property!(h_nvnProgramBuilderSetDevice, h_nvnProgramBuilderGetDevice, device: *mut Device);
property!(h_nvnProgramBuilderSetMaxTraceRecursionDepth, h_nvnProgramBuilderGetMaxTraceRecursionDepth, trace_depth: u32);
property!(h_nvnProgramBuilderSetMaxCallableRecursionDepth, h_nvnProgramBuilderGetMaxCallableRecursionDepth, callable_depth: u32);
property!(h_nvnProgramBuilderSetProgramRayTracingFlags, h_nvnProgramBuilderGetProgramRayTracingFlags, flags: u32);

macro_rules! shader_array {
    ($set:ident, $get_count:ident, $get_data:ident, $count:ident, $data:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(b: *mut ProgramBuilder, count: i32, data: *const c_void) {
            unsafe {
                (*b).$count = count;
                (*b).$data = data;
            }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get_count(b: *const ProgramBuilder) -> i32 {
            unsafe { (*b).$count }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $get_data(b: *const ProgramBuilder) -> *const c_void {
            unsafe { (*b).$data }
        }
    };
}
shader_array!(
    h_nvnProgramBuilderSetShaders,
    h_nvnProgramBuilderGetShaderCount,
    h_nvnProgramBuilderGetShaders,
    count,
    shaders
);
shader_array!(
    h_nvnProgramBuilderSetRayTracingModules,
    h_nvnProgramBuilderGetRayTracingModuleCount,
    h_nvnProgramBuilderGetRayTracingModuleData,
    module_count,
    modules
);
