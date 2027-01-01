// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan image creation, subresource layouts and memory binding. The host
//! owns the handle allocation, strong Metal references and live registry.
//! Vulkan guarantees live handles, valid input spans and exclusive access
//! for binding and destruction. No Rust reference spans a mutating ARC call.

use std::{ffi::c_void, mem::offset_of, ptr};

type Handle = *mut c_void;
type Input = *const c_void;

const SUCCESS: i32 = 0;
const OUT_OF_DEVICE_MEMORY: i32 = -2;
const FORMAT_NOT_SUPPORTED: i32 = -11;

const IMAGE_2D: u32 = 1;
const IMAGE_3D: u32 = 2;
const LINEAR: u32 = 1;
const MUTABLE_FORMAT: u32 = 0x08;
const CUBE_COMPATIBLE: u32 = 0x10;
const TRANSFER_SRC: u32 = 0x01;
const TRANSFER_DST: u32 = 0x02;
const STORAGE: u32 = 0x08;
const COLOR_ATTACHMENT: u32 = 0x10;
const DEPTH_ATTACHMENT: u32 = 0x20;
const INPUT_ATTACHMENT: u32 = 0x80;

// Metal texture types and usage flags.
const TEX_2D: usize = 2;
const TEX_2D_ARRAY: usize = 3;
const TEX_MS: usize = 4;
const TEX_CUBE: usize = 5;
const TEX_CUBE_ARRAY: usize = 6;
const TEX_3D: usize = 7;
const TEX_MS_ARRAY: usize = 8;
const READ: usize = 1;
const WRITE: usize = 2;
const RENDER: usize = 4;
const FORMAT_VIEW: usize = 16;
const DEPTH32_STENCIL8: usize = 260;

#[repr(C)]
pub(crate) struct Format {
    vk: u32,
    pub(crate) pixel: usize,
    vertex: usize,
    bytes: u8,
    block_width: u8,
    block_height: u8,
    kind: u8,
    pub(crate) conversion: u8,
}

const COLOR: u8 = 0;
const INTEGER: u8 = 1;

#[repr(C)]
pub(crate) struct Image {
    pub(crate) texture: Handle,
    pub(crate) format: *const Format,
    pub(crate) vk: u32,
    pub(crate) image_type: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) layers: u32,
    pub(crate) samples: u32,
    pub(crate) size: u64,
    pub(crate) serial: u64,
    pub(crate) usage: u32,
    pub(crate) pitch: u32,
    pub(crate) buffer: Handle,
    pub(crate) offset: u64,
    pub(crate) shadow: *mut u8,
    pub(crate) synced: u8,
    pub(crate) swap: i32,
}

// Prefix of VkImageCreateInfo through usage.
#[repr(C)]
pub(crate) struct CreateInfo {
    tag: u32,
    next: Input,
    flags: u32,
    image_type: u32,
    pub(crate) vk: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) layers: u32,
    samples: u32,
    pub(crate) tiling: u32,
    usage: u32,
}

#[repr(C)]
pub(crate) struct Plan {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) layers: u32,
    pub(crate) samples: u32,
    pub(crate) texture_type: usize,
    pub(crate) array_length: usize,
    pub(crate) usage: usize,
}

#[repr(C)]
struct Chained<T> {
    tag: u32,
    next: Handle,
    value: T,
}

#[repr(C)]
struct Requirements {
    size: u64,
    alignment: u64,
    memory_types: u32,
}

#[repr(C)]
struct Subresource {
    aspect: u32,
    level: u32,
    layer: u32,
}

#[repr(C)]
struct Layout {
    offset: u64,
    size: u64,
    row_pitch: u64,
    array_pitch: u64,
    depth_pitch: u64,
}

#[repr(C)]
struct Bind {
    tag: u32,
    next: Input,
    image: *mut Image,
    memory: Handle,
    offset: u64,
}

const _: () = {
    assert!(size_of::<Format>() == 32 && offset_of!(Format, conversion) == 28);
    assert!(size_of::<Image>() == 104 && offset_of!(Image, swap) == 100);
    assert!(offset_of!(Image, size) == 48 && offset_of!(Image, pitch) == 68);
    assert!(offset_of!(Image, offset) == 80 && offset_of!(CreateInfo, usage) == 56);
    assert!(size_of::<Plan>() == 48 && offset_of!(Plan, texture_type) == 24);
    assert!(size_of::<Requirements>() == 24 && offset_of!(Chained<Requirements>, value) == 16);
    assert!(size_of::<Layout>() == 40 && size_of::<Bind>() == 40);
};

unsafe extern "C" {
    // Shared Vulkan format and device queries.
    fn feo_vk_fmt_of(format: u32) -> Input;
    fn feo_vk_image_view_formats_supported(next: Input) -> i32;
    fn feo_vk_img_bytes(
        f: Input,
        w: u32,
        h: u32,
        d: u32,
        mips: u32,
        layers: u32,
        samples: u32,
    ) -> u64;
    fn feo_vk_dedicated_req(next: Handle);
    fn feo_vk_conv_ob(conversion: i32) -> u32;
    fn memcmp(a: Input, b: Input, len: usize) -> i32;
    fn feo_vk_image_resize(ptr: Handle, size: usize) -> Handle;

    fn feo_vk_image_init();
    fn feo_vk_image_alignment(pixel: usize) -> usize;
    fn feo_vk_image_unmapped(format: u32);
    fn feo_vk_image_create(ci: &CreateInfo, f: &Format, plan: *mut Plan) -> *mut Image;
    fn feo_vk_image_publish(image: *mut Image, linear: i32);
    fn feo_vk_image_detach(image: *mut Image) -> i32;
    fn feo_vk_image_dispose(image: *mut Image);
    fn feo_vk_image_bind(
        image: *mut Image,
        mem: Handle,
        offset: u64,
        usage: usize,
        converted: i32,
    ) -> i32;
    fn feo_vk_image_track(image: *mut Image);
}

impl CreateInfo {
    // Only uncompressed color images with a single 2D subresource can
    // directly share linear backing storage with the guest.
    fn linear(&self, f: &Format) -> bool {
        self.tiling == LINEAR
            && self.image_type == IMAGE_2D
            && self.mips <= 1
            && self.layers <= 1
            && self.samples <= 1
            && matches!(f.kind, COLOR | INTEGER)
    }

    fn plan(&self, f: &Format) -> Plan {
        let layers = self.layers.max(1);
        let samples = self.samples.max(1);
        let array = layers > 1;
        let cube = self.flags & CUBE_COMPATIBLE != 0 && layers.is_multiple_of(6);
        // The shader translator represents 1D textures as one-row 2D
        // textures so they can also have mip levels and be rendered to.
        let texture_type = match (self.image_type, samples > 1, cube, array) {
            (IMAGE_3D, ..) => TEX_3D,
            (_, true, _, true) => TEX_MS_ARRAY,
            (_, true, _, false) => TEX_MS,
            (_, _, true, _) if layers > 6 => TEX_CUBE_ARRAY,
            (_, _, true, _) => TEX_CUBE,
            (_, _, _, true) => TEX_2D_ARRAY,
            _ => TEX_2D,
        };
        let mut usage = READ;
        // Transfer destinations may be cleared in a render pass. Reading
        // back a multisampled color source may require a resolve pass.
        if self.usage & (COLOR_ATTACHMENT | DEPTH_ATTACHMENT | INPUT_ATTACHMENT | TRANSFER_DST) != 0
            || (samples > 1 && self.usage & TRANSFER_SRC != 0 && f.kind == COLOR)
        {
            usage |= RENDER;
        }
        if self.usage & STORAGE != 0 {
            usage |= WRITE;
        }
        // Metal requires a format view for the stencil aspect even if
        // Vulkan did not request a mutable image.
        if self.flags & MUTABLE_FORMAT != 0 || f.pixel == DEPTH32_STENCIL8 {
            usage |= FORMAT_VIEW;
        }
        Plan {
            width: self.width,
            height: self.height.max(1),
            depth: self.depth.max(1),
            mips: self.mips.max(1),
            layers,
            samples,
            texture_type,
            array_length: (if cube { layers / 6 } else { layers }) as usize,
            usage,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateImage(
    _device: Handle,
    ci: &CreateInfo,
    _allocator: Input,
    out: *mut *mut Image,
) -> i32 {
    unsafe {
        feo_vk_image_init();
        if feo_vk_image_view_formats_supported(ci.next) == 0 {
            return FORMAT_NOT_SUPPORTED;
        }
        let format = feo_vk_fmt_of(ci.vk).cast::<Format>();
        let Some(f) = format.as_ref().filter(|f| f.pixel != 0) else {
            feo_vk_image_unmapped(ci.vk);
            return FORMAT_NOT_SUPPORTED;
        };
        let linear = ci.linear(f);
        let mut plan = ci.plan(f);
        let mut pitch = 0;
        let descriptor = if linear {
            let alignment = match feo_vk_image_alignment(f.pixel) {
                0 => 256,
                n => n,
            };
            let row = plan.width as usize * usize::from(f.bytes);
            pitch = (row.div_ceil(alignment) * alignment) as u32;
            plan.depth = 1;
            ptr::null_mut()
        } else {
            &raw mut plan
        };
        let image = feo_vk_image_create(ci, f, descriptor);
        if image.is_null() {
            return OUT_OF_DEVICE_MEMORY;
        }
        // The guest always accounts for the original format, including
        // packed formats that use wider textures on Metal.
        (*image).format = format;
        (*image).vk = ci.vk;
        (*image).image_type = ci.image_type;
        (*image).width = plan.width;
        (*image).height = plan.height;
        (*image).depth = plan.depth;
        (*image).mips = plan.mips;
        (*image).layers = plan.layers;
        (*image).samples = plan.samples;
        (*image).usage = ci.usage;
        (*image).pitch = pitch;
        (*image).size = if linear {
            u64::from(pitch) * u64::from(plan.height)
        } else {
            feo_vk_img_bytes(
                format.cast(),
                plan.width,
                plan.height,
                plan.depth,
                plan.mips,
                plan.layers,
                plan.samples,
            )
        };
        feo_vk_image_publish(image, i32::from(linear));
        out.write(image);
        SUCCESS
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyImage(_device: Handle, image: *mut Image, _allocator: Input) {
    // Only registered images are ours to release. Swapchain images are
    // owned by their parent and a repeated destroy has no live entry.
    // Detach before reading any field through the possibly stale handle.
    unsafe {
        if !image.is_null() && feo_vk_image_detach(image) != 0 {
            feo_vk_image_dispose(image);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetImageMemoryRequirements(
    _device: Handle,
    image: *const Image,
    out: *mut Requirements,
) {
    unsafe {
        (*out).alignment = 4096;
        (*out).size = (*image).size.wrapping_add(4095) & !4095;
        (*out).memory_types = 7;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetImageMemoryRequirements2(
    device: Handle,
    info: &Chained<*const Image>,
    out: *mut Chained<Requirements>,
) {
    unsafe {
        h_vkGetImageMemoryRequirements(device, info.value, &raw mut (*out).value);
        feo_vk_dedicated_req((*out).next);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetImageSubresourceLayout(
    _device: Handle,
    image: *const Image,
    sub: *const Subresource,
    out: *mut Layout,
) {
    // Submit may concurrently update the shadow state. Access only
    // immutable layout fields through the handle, never the whole image.
    let pitch = unsafe { (*image).pitch };
    if pitch != 0 {
        let size = unsafe { (*image).size };
        let layout = Layout {
            offset: 0,
            size,
            row_pitch: u64::from(pitch),
            array_pitch: size,
            depth_pitch: size,
        };
        unsafe { out.write(layout) };
        return;
    }
    let sub = unsafe { &*sub };
    let f = unsafe { &*(*image).format };
    let (width, height, depth) = unsafe { ((*image).width, (*image).height, (*image).depth) };
    // All layers of the earlier mips precede this mip. Sum them in a
    // single call to the same format calculation used on creation.
    let prefix = unsafe {
        feo_vk_img_bytes(
            (*image).format.cast(),
            width,
            height,
            depth,
            sub.level.min((*image).mips),
            (*image).layers,
            (*image).samples,
        )
    };
    let extent = |n: u32| n.wrapping_shr(sub.level).max(1);
    let blocks = |n: u32, block: u8| {
        let b = u32::from(block);
        u64::from(extent(n).wrapping_add(b - 1) / b)
    };
    let row_pitch = blocks(width, f.block_width) * u64::from(f.bytes);
    let depth_pitch = row_pitch.wrapping_mul(blocks(height, f.block_height));
    let array_pitch = depth_pitch.wrapping_mul(u64::from(extent(depth)));
    let layout = Layout {
        offset: prefix.wrapping_add(array_pitch.wrapping_mul(u64::from(sub.layer))),
        size: array_pitch,
        row_pitch,
        array_pitch,
        depth_pitch,
    };
    unsafe { out.write(layout) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkBindImageMemory(
    _device: Handle,
    image: *mut Image,
    memory: Handle,
    offset: u64,
) -> i32 {
    unsafe {
        if (*image).pitch == 0 {
            return SUCCESS;
        }
        // Converted formats use a separate texture populated from a
        // shadow copy on submit. Only direct aliases inherit write usage.
        // A converted image must appear exactly once in the submit list.
        // A repeated bind would orphan its first shadow and registration.
        if !(*image).shadow.is_null() {
            return OUT_OF_DEVICE_MEMORY;
        }
        let f = &*(*image).format;
        let converted = f.conversion != 0;
        if converted && u64::from((*image).width) * u64::from(f.bytes) > u64::from((*image).pitch) {
            return OUT_OF_DEVICE_MEMORY;
        }
        let mut usage = READ;
        if !converted {
            if (*image).usage & COLOR_ATTACHMENT != 0 {
                usage |= RENDER;
            }
            if (*image).usage & STORAGE != 0 {
                usage |= WRITE;
            }
        }
        if feo_vk_image_bind(image, memory, offset, usage, i32::from(converted)) == 0 {
            return OUT_OF_DEVICE_MEMORY;
        }
        if converted {
            (*image).offset = offset;
            (*image).synced = 0;
            feo_vk_image_track(image);
        }
        SUCCESS
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkBindImageMemory2(
    device: Handle,
    count: u32,
    bindings: *const Bind,
) -> i32 {
    for i in 0..count {
        let b = unsafe { &*bindings.add(i as usize) };
        let result = unsafe { h_vkBindImageMemory(device, b.image, b.memory, b.offset) };
        if result != SUCCESS {
            return result;
        }
    }
    SUCCESS
}

type ImageHandle = *mut Image;

// The renderer and teardown share the list under g_convmu. Keep its C
// allocation and capacity, with unordered removal and no shrink on release.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_image_slots(
    image: ImageHandle,
    add: i32,
    list: &mut *mut ImageHandle,
    count: &mut usize,
    capacity: &mut usize,
) {
    if add != 0 {
        if *count == *capacity {
            let n = if *capacity == 0 { 256 } else { *capacity * 2 };
            *list =
                unsafe { feo_vk_image_resize((*list).cast(), n * size_of::<ImageHandle>()).cast() };
            *capacity = n;
        }
        unsafe { (*list).add(*count).write(image) };
        *count += 1;
    } else if *count != 0 {
        let entries = unsafe { std::slice::from_raw_parts_mut(*list, *count) };
        if let Some(index) = entries.iter().position(|&entry| entry == image) {
            *count -= 1;
            entries[index] = entries[*count];
        }
    }
}

// Return the expanded bytes per row, or zero if no upload is needed. The
// locked submit path holds the backing buffer and reuses scratch storage
// between images. Compare the whole pitched allocation, including padding.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn feo_vk_image_stage(
    image: &Image,
    backing: *const u8,
    length: usize,
    scratch: &mut *mut u8,
    capacity: &mut usize,
) -> usize {
    unsafe {
        let offset = image.offset as usize;
        let size = image.size as usize;
        if backing.is_null() || offset > length || size > length - offset {
            return 0;
        }
        let src = backing.add(offset);
        if image.synced != 0 && memcmp(src.cast(), image.shadow.cast(), size) == 0 {
            return 0;
        }
        let bytes = feo_vk_conv_ob(i32::from((*image.format).conversion)) as usize;
        let row = image.width as usize * bytes;
        let Some(needed) = row.checked_mul(image.height as usize) else {
            return 0;
        };
        if needed == 0 || needed > isize::MAX as usize {
            return 0;
        }
        ptr::copy_nonoverlapping(src, image.shadow, size);
        if needed > *capacity {
            *scratch = feo_vk_image_resize((*scratch).cast(), needed).cast();
            *capacity = needed;
        }
        row
    }
}
