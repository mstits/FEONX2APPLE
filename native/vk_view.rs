// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan image-view and sampler planning. The device bridge owns the
//! Metal references shared by views, descriptors and sampler variants.
use std::{ffi::c_void, mem::MaybeUninit};

type Handle = *mut c_void;
type Input = *const c_void;

unsafe extern "C" {
    fn feo_vk_fmt_of(format: u32) -> Input;
    fn feo_vk_record_alloc(size: usize) -> Handle;
    fn feo_vk_memory_untrack(handle: Handle) -> i32;
    fn feo_vk_view_attach(view: *mut View, plan: *const ViewPlan);
    fn feo_vk_view_drop(view: Handle);
    fn feo_vk_sampler_attach(sampler: Handle, plan: *const SamplerPlan);
    fn feo_vk_sampler_drop(sampler: Handle);
}

// Immutable prefixes of fmt_t and VkImage_T. The source image is kept
// alive by the Vulkan caller for the entire view creation operation.
#[repr(C)]
struct Format {
    vk: u32,
    pixel: usize,
}
#[repr(C)]
pub(crate) struct Image {
    pub(crate) texture: Handle,
    format: *const Format,
    pub(crate) vk: u32,
    kind: u32,
    dimensions: [u32; 3],
    mips: u32,
    layers: u32,
    samples: u32,
}
#[repr(C)]
pub(crate) struct View {
    pub(crate) texture: Handle,
    pub(crate) image: *const Image,
    format: u32,
}
#[repr(C)]
struct ViewInfo {
    ty: u32,
    next: Input,
    flags: u32,
    image: *const Image,
    kind: u32,
    format: u32,
    components: [u32; 4],
    aspect: u32,
    base_level: u32,
    levels: u32,
    base_layer: u32,
    layers: u32,
}
#[repr(C)]
pub(crate) struct ViewPlan {
    pub(crate) pixel: usize,
    pub(crate) kind: usize,
    pub(crate) base_level: u32,
    pub(crate) levels: u32,
    pub(crate) base_layer: u32,
    pub(crate) layers: u32,
    pub(crate) swizzle: [u8; 4],
    pub(crate) whole: u32,
}

fn texture_kind(view: u32, multisample: bool) -> usize {
    match view {
        2 => 7, // 3D
        3 => 5, // cube
        4 => 3, // 1D array, stored as one-row 2D array
        5 if multisample => 8,
        5 => 3,
        6 => 6, // cube array
        _ if multisample => 4,
        _ => 2,
    }
}

fn subresources(base: u32, count: u32, total: u32) -> u32 {
    if count == u32::MAX {
        total.wrapping_sub(base)
    } else {
        count
    }
}

fn view_plan(info: &ViewInfo, image: &Image, mut pixel: usize) -> ViewPlan {
    let levels = subresources(info.base_level, info.levels, image.mips);
    let layers = subresources(info.base_layer, info.layers, image.layers);
    let kind = texture_kind(info.kind, image.samples > 1);
    if info.aspect == 4 && pixel == 260 {
        pixel = 261; // stencil-only view of Depth32Float_Stencil8
    }
    let identity = [2, 3, 4, 5];
    let mut swizzle = identity;
    for (dst, src) in swizzle.iter_mut().zip(info.components) {
        if (1..=6).contains(&src) {
            *dst = (src - 1) as u8;
        }
    }
    // Metal's BC1 decoder has punch-through alpha even for Vulkan's two
    // RGB variants. Supply opaque alpha for those source images.
    if matches!(image.vk, 131 | 132) {
        swizzle[3] = 1;
    }
    let whole = info.base_level == 0
        && levels == image.mips
        && info.base_layer == 0
        && layers == image.layers
        && swizzle == identity;
    ViewPlan {
        pixel,
        kind,
        base_level: info.base_level,
        levels,
        base_layer: info.base_layer,
        layers,
        swizzle,
        whole: whole.into(),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateImageView(
    _: Handle,
    info: *const ViewInfo,
    _: Input,
    out: *mut *mut View,
) -> i32 {
    unsafe {
        let info = &*info;
        let image = &*info.image;
        let requested = feo_vk_fmt_of(info.format).cast::<Format>();
        let (vk, pixel) = match requested.as_ref().filter(|f| f.pixel != 0) {
            Some(f) => (info.format, f.pixel),
            None => (image.vk, (*image.format).pixel),
        };
        let view = feo_vk_record_alloc(size_of::<View>()).cast::<View>();
        (*view).image = info.image;
        (*view).format = vk;
        feo_vk_view_attach(view, &view_plan(info, image, pixel));
        out.write(view);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyImageView(_: Handle, view: Handle, _: Input) {
    unsafe {
        if !view.is_null() && feo_vk_memory_untrack(view) != 0 {
            feo_vk_view_drop(view);
        }
    }
}

#[repr(C)]
struct SamplerInfo {
    ty: u32,
    next: Input,
    flags: u32,
    mag: u32,
    min: u32,
    mip: u32,
    address: [u32; 3],
    bias: f32,
    anisotropy: u32,
    max_anisotropy: MaybeUninit<f32>,
    compare: u32,
    op: MaybeUninit<u32>,
    min_lod: f32,
    max_lod: f32,
    border: u32,
    unnormalized: u32,
}

#[repr(C)]
pub(crate) struct SamplerPlan {
    pub(crate) mag: u32,
    pub(crate) min: u32,
    pub(crate) mip: u32,
    pub(crate) address: [u32; 3],
    pub(crate) anisotropy: u32,
    pub(crate) compare: u32,
    pub(crate) op: u32,
    pub(crate) border: u32,
    pub(crate) normalized: u32,
    pub(crate) bias: f32,
    pub(crate) min_lod: f32,
    pub(crate) max_lod: f32,
}

fn address(mode: u32) -> u32 {
    match mode {
        0 => 2, // repeat
        1 => 3, // mirror repeat
        3 => 5, // clamp to border
        4 => 1, // mirror clamp to edge
        _ => 0, // clamp to edge
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateSampler(
    _: Handle,
    info: *const SamplerInfo,
    _: Input,
    out: *mut Handle,
) -> i32 {
    unsafe {
        let info = &*info;
        // The corresponding values can be omitted when disabled. Vulkan
        // compare ops have the same ordinal as MTLCompareFunction.
        let anisotropy = if info.anisotropy != 0 {
            (info.max_anisotropy.assume_init() as u32).clamp(1, 16)
        } else {
            1
        };
        let op = if info.compare != 0 {
            info.op.assume_init()
        } else {
            0
        };
        let plan = SamplerPlan {
            mag: u32::from(info.mag == 1),
            min: u32::from(info.min == 1),
            mip: 1 + u32::from(info.mip == 1),
            address: info.address.map(address),
            anisotropy,
            compare: info.compare,
            op,
            border: (info.border / 2).min(2),
            normalized: u32::from(info.unnormalized == 0),
            // Like fmaxf(bias, -15), NaN selects the finite operand.
            bias: if info.bias.is_nan() {
                -15.0
            } else {
                info.bias.clamp(-15.0, 15.0)
            },
            min_lod: info.min_lod,
            max_lod: info.max_lod,
        };
        let sampler = feo_vk_record_alloc(size_of::<[Handle; 2]>());
        feo_vk_sampler_attach(sampler, &plan);
        out.write(sampler);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroySampler(_: Handle, sampler: Handle, _: Input) {
    unsafe {
        if !sampler.is_null() && feo_vk_memory_untrack(sampler) != 0 {
            feo_vk_sampler_drop(sampler);
        }
    }
}

const _: () = {
    assert!(size_of::<View>() == 24 && size_of::<ViewInfo>() == 80);
    assert!(size_of::<Image>() == 48 && size_of::<ViewPlan>() == 40);
    assert!(size_of::<SamplerInfo>() == 80 && size_of::<SamplerPlan>() == 56);
};
