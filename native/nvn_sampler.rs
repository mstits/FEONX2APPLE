// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// NVN gives the host opaque, byte-aligned storage. Only the first 48 bytes
// are live. Both kinds place the descriptor at byte eight, where games
// start hashing sampler state and the Metal descriptor pool reads it.
use core::ffi::{c_char, c_void};
use core::mem::offset_of;

#[repr(C)]
union Header {
    device: *mut c_void,
    tag: [u32; 2],
}

#[repr(C)]
struct Sampler {
    header: Header,
    params: Params,
}

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Params {
    min_filter: u8,
    mag_filter: u8,
    wrap_s: u8,
    wrap_t: u8,
    wrap_r: u8,
    compare_mode: u8,
    compare_func: u8,
    reduction: u8,
    lod_min: f32,
    lod_max: f32,
    lod_bias: f32,
    anisotropy: f32,
    // NVN compares the four color words bit-for-bit, including signed zero
    // and NaN payloads. The other floats use ordinary numerical equality.
    border: [u32; 4],
}

const _: () = {
    assert!(offset_of!(Sampler, params) == 8);
    assert!(offset_of!(Params, lod_min) == 8);
    assert!(offset_of!(Params, border) == 24);
    assert!(size_of::<Params>() == 40);
    assert!(size_of::<Sampler>() == 48);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerBuilderSetDefaults(builder: *mut Sampler) {
    // Leave the device header intact even before SetDevice has run.
    const LINEAR: u8 = 1;
    const REPEAT: u8 = 1;
    const LESS: u8 = 2;
    unsafe {
        (&raw mut (*builder).params).write_unaligned(Params {
            min_filter: LINEAR,
            mag_filter: LINEAR,
            wrap_s: REPEAT,
            wrap_t: REPEAT,
            wrap_r: REPEAT,
            compare_mode: 0,
            compare_func: LESS,
            reduction: 0,
            lod_min: 0.0,
            lod_max: 1000.0,
            lod_bias: 0.0,
            anisotropy: 1.0,
            border: [0; 4],
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerBuilderSetDevice(builder: *mut Sampler, device: *mut c_void) {
    unsafe { (&raw mut (*builder).header.device).write_unaligned(device) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerBuilderGetDevice(builder: *const Sampler) -> *mut c_void {
    unsafe { (&raw const (*builder).header.device).read_unaligned() }
}

// The builder and initialized object share the same getters. NVN enums
// cross the ABI as 32-bit values and occupy one byte in the descriptor.
macro_rules! scalar {
    ($set:ident, $builder:ident, $sampler:ident, $field:ident: $ty:ty) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(state: *mut Sampler, value: $ty) {
            unsafe { (&raw mut (*state).params.$field).write_unaligned(value as _) };
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $builder(state: *const Sampler) -> $ty {
            unsafe { (&raw const (*state).params.$field).read_unaligned() as $ty }
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $sampler(state: *const Sampler) -> $ty {
            unsafe { $builder(state) }
        }
    };
}

macro_rules! group {
    ($set:ident, $builder:ident, $sampler:ident, $($field:ident: $ty:ty),+) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(state: *mut Sampler, $($field: $ty),+) {
            unsafe {
                $((&raw mut (*state).params.$field).write_unaligned($field as _);)+
            }
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $builder(state: *const Sampler, $($field: *mut $ty),+) {
            unsafe {
                $($field.write_unaligned((&raw const (*state).params.$field).read_unaligned() as $ty);)+
            }
        }

        #[unsafe(no_mangle)]
        unsafe extern "C" fn $sampler(state: *const Sampler, $($field: *mut $ty),+) {
            unsafe { $builder(state, $($field),+) }
        }
    };
}

group!(h_nvnSamplerBuilderSetMinMagFilter, h_nvnSamplerBuilderGetMinMagFilter,
    h_nvnSamplerGetMinMagFilter, min_filter: u32, mag_filter: u32);
group!(h_nvnSamplerBuilderSetWrapMode, h_nvnSamplerBuilderGetWrapMode,
    h_nvnSamplerGetWrapMode, wrap_s: u32, wrap_t: u32, wrap_r: u32);
group!(h_nvnSamplerBuilderSetCompare, h_nvnSamplerBuilderGetCompare,
    h_nvnSamplerGetCompare, compare_mode: u32, compare_func: u32);
group!(h_nvnSamplerBuilderSetLodClamp, h_nvnSamplerBuilderGetLodClamp,
    h_nvnSamplerGetLodClamp, lod_min: f32, lod_max: f32);
scalar!(h_nvnSamplerBuilderSetLodBias, h_nvnSamplerBuilderGetLodBias,
    h_nvnSamplerGetLodBias, lod_bias: f32);
scalar!(h_nvnSamplerBuilderSetMaxAnisotropy, h_nvnSamplerBuilderGetMaxAnisotropy,
    h_nvnSamplerGetMaxAnisotropy, anisotropy: f32);
scalar!(h_nvnSamplerBuilderSetReductionFilter, h_nvnSamplerBuilderGetReductionFilter,
    h_nvnSamplerGetReductionFilter, reduction: u32);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerBuilderSetBorderColor(state: *mut Sampler, color: *const f32) {
    unsafe {
        (&raw mut (*state).params.border)
            .write_unaligned(color.cast::<[u32; 4]>().read_unaligned());
    }
}

// Metal selects fixed border colors numerically for integer textures too.
macro_rules! integer_color {
    ($set:ident, $ty:ty) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $set(state: *mut Sampler, color: *const $ty) {
            let words = unsafe { color.cast::<[$ty; 4]>().read_unaligned() };
            let bits = words.map(|v| (v as f32).to_bits());
            unsafe { (&raw mut (*state).params.border).write_unaligned(bits) };
        }
    };
}

integer_color!(h_nvnSamplerBuilderSetBorderColori, i32);
integer_color!(h_nvnSamplerBuilderSetBorderColorui, u32);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerBuilderGetBorderColor(state: *const Sampler, color: *mut f32) {
    unsafe {
        let bits = (&raw const (*state).params.border).read_unaligned();
        color.cast::<[u32; 4]>().write_unaligned(bits);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerGetBorderColor(state: *const Sampler, color: *mut f32) {
    unsafe { h_nvnSamplerBuilderGetBorderColor(state, color) };
}

// The pinned Metal backend has no LOD snap or sampler label state.
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerBuilderSetLodSnap(_state: *mut Sampler, _value: f32) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerSetDebugLabel(_state: *mut Sampler, _label: *const c_char) {}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerInitialize(state: *mut Sampler, builder: *const Sampler) -> u8 {
    let header = Header {
        tag: [u32::from_le_bytes(*b"SMP\0"), 0],
    };
    unsafe {
        (&raw mut (*state).header).write_unaligned(header);
        core::ptr::copy(
            (&raw const (*builder).params).cast::<u8>(),
            (&raw mut (*state).params).cast::<u8>(),
            size_of::<Params>(),
        );
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerFinalize(state: *mut Sampler) {
    unsafe { (&raw mut (*state).header.tag[0]).write_unaligned(0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnSamplerCompare(left: *const Sampler, right: *const Sampler) -> u8 {
    unsafe {
        let a = (&raw const (*left).params).read_unaligned();
        let b = (&raw const (*right).params).read_unaligned();
        u8::from(a == b)
    }
}
