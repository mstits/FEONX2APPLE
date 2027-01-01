// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan formats, image support queries and CPU expansion of packed textures.
//! The renderer retains format pointers and compares them for identity.

use std::{ffi::c_void, ptr, slice};

const COLOR: u8 = 0;
const INT: u8 = 1;
const DEPTH: u8 = 2;
const DEPTH_STENCIL: u8 = 3;
const STENCIL: u8 = 4;
const BLOCK: u8 = 5;

// Shared with the Metal conversion kernels. D24 is GPU-only.
const NONE: u8 = 0;
const R4G4: u8 = 1;
const B4G4R4A4: u8 = 2;
const B5G6R5: u8 = 3;
const B5G5R5A1: u8 = 4;
const A4R4G4B4: u8 = 5;
const A4B4G4R4: u8 = 6;
const D24: u8 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Format {
    vk: u32,
    pub(crate) pixel: usize,
    vertex: usize,
    bytes: u8,
    width: u8,
    height: u8,
    pub(crate) kind: u8,
    pub(crate) conversion: u8,
}

const fn tex(vk: u32, pixel: usize, vertex: usize, bytes: u8, kind: u8, conversion: u8) -> Format {
    Format {
        vk,
        pixel,
        vertex,
        bytes,
        width: 1,
        height: 1,
        kind,
        conversion,
    }
}

const fn block(vk: u32, pixel: usize, bytes: u8, width: u8, height: u8) -> Format {
    Format {
        width,
        height,
        ..tex(vk, pixel, 0, bytes, BLOCK, NONE)
    }
}

// Numeric Vulkan and Metal enum values are checked against both SDKs by
// vk_format.sh. A zero pixel or vertex value denotes an unavailable mapping.
// Guest bytes are per texel or compressed block, before any conversion.
static FORMATS: [Format; 185] = {
    let rows = [
        tex(1, 30, 0, 1, COLOR, R4G4),            // R4G4_UNORM_PACK8
        tex(2, 42, 0, 2, COLOR, NONE),            // R4G4B4A4_UNORM_PACK16
        tex(3, 70, 0, 2, COLOR, B4G4R4A4),        // B4G4R4A4_UNORM_PACK16
        tex(4, 40, 0, 2, COLOR, NONE),            // R5G6B5_UNORM_PACK16
        tex(5, 70, 0, 2, COLOR, B5G6R5),          // B5G6R5_UNORM_PACK16
        tex(6, 41, 0, 2, COLOR, NONE),            // R5G5B5A1_UNORM_PACK16
        tex(7, 70, 0, 2, COLOR, B5G5R5A1),        // B5G5R5A1_UNORM_PACK16
        tex(8, 43, 0, 2, COLOR, NONE),            // A1R5G5B5_UNORM_PACK16
        tex(9, 10, 47, 1, COLOR, NONE),           // R8_UNORM
        tex(10, 12, 48, 1, COLOR, NONE),          // R8_SNORM
        tex(11, 0, 45, 1, COLOR, NONE),           // R8_USCALED
        tex(12, 0, 46, 1, COLOR, NONE),           // R8_SSCALED
        tex(13, 13, 45, 1, INT, NONE),            // R8_UINT
        tex(14, 14, 46, 1, INT, NONE),            // R8_SINT
        tex(16, 30, 7, 2, COLOR, NONE),           // R8G8_UNORM
        tex(17, 32, 10, 2, COLOR, NONE),          // R8G8_SNORM
        tex(18, 0, 1, 2, COLOR, NONE),            // R8G8_USCALED
        tex(19, 0, 4, 2, COLOR, NONE),            // R8G8_SSCALED
        tex(20, 33, 1, 2, INT, NONE),             // R8G8_UINT
        tex(21, 34, 4, 2, INT, NONE),             // R8G8_SINT
        tex(23, 0, 8, 3, COLOR, NONE),            // R8G8B8_UNORM
        tex(24, 0, 11, 3, COLOR, NONE),           // R8G8B8_SNORM
        tex(25, 0, 2, 3, COLOR, NONE),            // R8G8B8_USCALED
        tex(26, 0, 5, 3, COLOR, NONE),            // R8G8B8_SSCALED
        tex(27, 0, 2, 3, COLOR, NONE),            // R8G8B8_UINT
        tex(28, 0, 5, 3, COLOR, NONE),            // R8G8B8_SINT
        tex(37, 70, 9, 4, COLOR, NONE),           // R8G8B8A8_UNORM
        tex(38, 72, 12, 4, COLOR, NONE),          // R8G8B8A8_SNORM
        tex(39, 0, 3, 4, COLOR, NONE),            // R8G8B8A8_USCALED
        tex(40, 0, 6, 4, COLOR, NONE),            // R8G8B8A8_SSCALED
        tex(41, 73, 3, 4, INT, NONE),             // R8G8B8A8_UINT
        tex(42, 74, 6, 4, INT, NONE),             // R8G8B8A8_SINT
        tex(43, 71, 0, 4, COLOR, NONE),           // R8G8B8A8_SRGB
        tex(44, 80, 42, 4, COLOR, NONE),          // B8G8R8A8_UNORM
        tex(50, 81, 0, 4, COLOR, NONE),           // B8G8R8A8_SRGB
        tex(51, 70, 9, 4, COLOR, NONE),           // A8B8G8R8_UNORM_PACK32
        tex(57, 71, 0, 4, COLOR, NONE),           // A8B8G8R8_SRGB_PACK32
        tex(64, 90, 41, 4, COLOR, NONE),          // A2B10G10R10_UNORM_PACK32
        tex(65, 0, 40, 4, COLOR, NONE),           // A2B10G10R10_SNORM_PACK32
        tex(68, 91, 0, 4, INT, NONE),             // A2B10G10R10_UINT_PACK32
        tex(70, 20, 51, 2, COLOR, NONE),          // R16_UNORM
        tex(71, 22, 52, 2, COLOR, NONE),          // R16_SNORM
        tex(72, 0, 49, 2, COLOR, NONE),           // R16_USCALED
        tex(73, 0, 50, 2, COLOR, NONE),           // R16_SSCALED
        tex(74, 23, 49, 2, INT, NONE),            // R16_UINT
        tex(75, 24, 50, 2, INT, NONE),            // R16_SINT
        tex(76, 25, 53, 2, COLOR, NONE),          // R16_SFLOAT
        tex(77, 60, 19, 4, COLOR, NONE),          // R16G16_UNORM
        tex(78, 62, 22, 4, COLOR, NONE),          // R16G16_SNORM
        tex(79, 0, 13, 4, COLOR, NONE),           // R16G16_USCALED
        tex(80, 0, 16, 4, COLOR, NONE),           // R16G16_SSCALED
        tex(81, 63, 13, 4, INT, NONE),            // R16G16_UINT
        tex(82, 64, 16, 4, INT, NONE),            // R16G16_SINT
        tex(83, 65, 25, 4, COLOR, NONE),          // R16G16_SFLOAT
        tex(84, 0, 20, 6, COLOR, NONE),           // R16G16B16_UNORM
        tex(85, 0, 23, 6, COLOR, NONE),           // R16G16B16_SNORM
        tex(86, 0, 14, 6, COLOR, NONE),           // R16G16B16_USCALED
        tex(87, 0, 17, 6, COLOR, NONE),           // R16G16B16_SSCALED
        tex(88, 0, 14, 6, COLOR, NONE),           // R16G16B16_UINT
        tex(89, 0, 17, 6, COLOR, NONE),           // R16G16B16_SINT
        tex(90, 0, 26, 6, COLOR, NONE),           // R16G16B16_SFLOAT
        tex(91, 110, 21, 8, COLOR, NONE),         // R16G16B16A16_UNORM
        tex(92, 112, 24, 8, COLOR, NONE),         // R16G16B16A16_SNORM
        tex(93, 0, 15, 8, COLOR, NONE),           // R16G16B16A16_USCALED
        tex(94, 0, 18, 8, COLOR, NONE),           // R16G16B16A16_SSCALED
        tex(95, 113, 15, 8, INT, NONE),           // R16G16B16A16_UINT
        tex(96, 114, 18, 8, INT, NONE),           // R16G16B16A16_SINT
        tex(97, 115, 27, 8, COLOR, NONE),         // R16G16B16A16_SFLOAT
        tex(98, 53, 36, 4, INT, NONE),            // R32_UINT
        tex(99, 54, 32, 4, INT, NONE),            // R32_SINT
        tex(100, 55, 28, 4, COLOR, NONE),         // R32_SFLOAT
        tex(101, 103, 37, 8, INT, NONE),          // R32G32_UINT
        tex(102, 104, 33, 8, INT, NONE),          // R32G32_SINT
        tex(103, 105, 29, 8, COLOR, NONE),        // R32G32_SFLOAT
        tex(104, 0, 38, 12, INT, NONE),           // R32G32B32_UINT
        tex(105, 0, 34, 12, INT, NONE),           // R32G32B32_SINT
        tex(106, 0, 30, 12, COLOR, NONE),         // R32G32B32_SFLOAT
        tex(107, 123, 39, 16, INT, NONE),         // R32G32B32A32_UINT
        tex(108, 124, 35, 16, INT, NONE),         // R32G32B32A32_SINT
        tex(109, 125, 31, 16, COLOR, NONE),       // R32G32B32A32_SFLOAT
        tex(122, 92, 54, 4, COLOR, NONE),         // B10G11R11_UFLOAT_PACK32
        tex(123, 93, 55, 4, COLOR, NONE),         // E5B9G9R9_UFLOAT_PACK32
        tex(124, 250, 0, 2, DEPTH, NONE),         // D16_UNORM
        tex(125, 252, 0, 4, DEPTH, D24),          // X8_D24_UNORM_PACK32
        tex(126, 252, 0, 4, DEPTH, NONE),         // D32_SFLOAT
        tex(127, 253, 0, 1, STENCIL, NONE),       // S8_UINT
        tex(129, 260, 0, 4, DEPTH_STENCIL, D24),  // D24_UNORM_S8_UINT
        tex(130, 260, 0, 8, DEPTH_STENCIL, NONE), // D32_SFLOAT_S8_UINT
        block(131, 130, 8, 4, 4),                 // BC1_RGB_UNORM_BLOCK
        block(132, 131, 8, 4, 4),                 // BC1_RGB_SRGB_BLOCK
        block(133, 130, 8, 4, 4),                 // BC1_RGBA_UNORM_BLOCK
        block(134, 131, 8, 4, 4),                 // BC1_RGBA_SRGB_BLOCK
        block(135, 132, 16, 4, 4),                // BC2_UNORM_BLOCK
        block(136, 133, 16, 4, 4),                // BC2_SRGB_BLOCK
        block(137, 134, 16, 4, 4),                // BC3_UNORM_BLOCK
        block(138, 135, 16, 4, 4),                // BC3_SRGB_BLOCK
        block(139, 140, 8, 4, 4),                 // BC4_UNORM_BLOCK
        block(140, 141, 8, 4, 4),                 // BC4_SNORM_BLOCK
        block(141, 142, 16, 4, 4),                // BC5_UNORM_BLOCK
        block(142, 143, 16, 4, 4),                // BC5_SNORM_BLOCK
        block(143, 151, 16, 4, 4),                // BC6H_UFLOAT_BLOCK
        block(144, 150, 16, 4, 4),                // BC6H_SFLOAT_BLOCK
        block(145, 152, 16, 4, 4),                // BC7_UNORM_BLOCK
        block(146, 153, 16, 4, 4),                // BC7_SRGB_BLOCK
        block(147, 180, 8, 4, 4),                 // ETC2_R8G8B8_UNORM_BLOCK
        block(148, 181, 8, 4, 4),                 // ETC2_R8G8B8_SRGB_BLOCK
        block(149, 182, 8, 4, 4),                 // ETC2_R8G8B8A1_UNORM_BLOCK
        block(150, 183, 8, 4, 4),                 // ETC2_R8G8B8A1_SRGB_BLOCK
        block(151, 178, 16, 4, 4),                // ETC2_R8G8B8A8_UNORM_BLOCK
        block(152, 179, 16, 4, 4),                // ETC2_R8G8B8A8_SRGB_BLOCK
        block(153, 170, 8, 4, 4),                 // EAC_R11_UNORM_BLOCK
        block(154, 172, 8, 4, 4),                 // EAC_R11_SNORM_BLOCK
        block(155, 174, 16, 4, 4),                // EAC_R11G11_UNORM_BLOCK
        block(156, 176, 16, 4, 4),                // EAC_R11G11_SNORM_BLOCK
        block(157, 204, 16, 4, 4),                // ASTC_4x4_UNORM_BLOCK
        block(158, 186, 16, 4, 4),                // ASTC_4x4_SRGB_BLOCK
        block(159, 205, 16, 5, 4),                // ASTC_5x4_UNORM_BLOCK
        block(160, 187, 16, 5, 4),                // ASTC_5x4_SRGB_BLOCK
        block(161, 206, 16, 5, 5),                // ASTC_5x5_UNORM_BLOCK
        block(162, 188, 16, 5, 5),                // ASTC_5x5_SRGB_BLOCK
        block(163, 207, 16, 6, 5),                // ASTC_6x5_UNORM_BLOCK
        block(164, 189, 16, 6, 5),                // ASTC_6x5_SRGB_BLOCK
        block(165, 208, 16, 6, 6),                // ASTC_6x6_UNORM_BLOCK
        block(166, 190, 16, 6, 6),                // ASTC_6x6_SRGB_BLOCK
        block(167, 210, 16, 8, 5),                // ASTC_8x5_UNORM_BLOCK
        block(168, 192, 16, 8, 5),                // ASTC_8x5_SRGB_BLOCK
        block(169, 211, 16, 8, 6),                // ASTC_8x6_UNORM_BLOCK
        block(170, 193, 16, 8, 6),                // ASTC_8x6_SRGB_BLOCK
        block(171, 212, 16, 8, 8),                // ASTC_8x8_UNORM_BLOCK
        block(172, 194, 16, 8, 8),                // ASTC_8x8_SRGB_BLOCK
        block(173, 213, 16, 10, 5),               // ASTC_10x5_UNORM_BLOCK
        block(174, 195, 16, 10, 5),               // ASTC_10x5_SRGB_BLOCK
        block(175, 214, 16, 10, 6),               // ASTC_10x6_UNORM_BLOCK
        block(176, 196, 16, 10, 6),               // ASTC_10x6_SRGB_BLOCK
        block(177, 215, 16, 10, 8),               // ASTC_10x8_UNORM_BLOCK
        block(178, 197, 16, 10, 8),               // ASTC_10x8_SRGB_BLOCK
        block(179, 216, 16, 10, 10),              // ASTC_10x10_UNORM_BLOCK
        block(180, 198, 16, 10, 10),              // ASTC_10x10_SRGB_BLOCK
        block(181, 217, 16, 12, 10),              // ASTC_12x10_UNORM_BLOCK
        block(182, 199, 16, 12, 10),              // ASTC_12x10_SRGB_BLOCK
        block(183, 218, 16, 12, 12),              // ASTC_12x12_UNORM_BLOCK
        block(184, 200, 16, 12, 12),              // ASTC_12x12_SRGB_BLOCK
    ];
    let mut formats = [tex(0, 0, 0, 0, COLOR, NONE); 185];
    let mut i = 0;
    while i < rows.len() {
        let index = rows[i].vk as usize;
        assert!(index > 0 && formats[index].bytes == 0);
        formats[index] = rows[i];
        i += 1;
    }
    formats
};

// EXT_4444_formats has alpha in the high nibble. Metal's native ABGR4
// corresponds to Vulkan R4G4B4A4, so both extensions use expanded RGBA8.
static EXT_4444: [Format; 2] = [
    tex(1_000_340_000, 70, 0, 2, COLOR, A4R4G4B4),
    tex(1_000_340_001, 70, 0, 2, COLOR, A4B4G4R4),
];

fn format(vk: u32) -> Option<&'static Format> {
    match vk {
        1_000_340_000 => Some(&EXT_4444[0]),
        1_000_340_001 => Some(&EXT_4444[1]),
        _ => FORMATS.get(vk as usize).filter(|f| f.bytes != 0),
    }
}

impl Format {
    fn signed(&self) -> bool {
        self.kind == INT && matches!(self.vk, 14 | 21 | 42 | 75 | 82 | 96 | 99 | 102 | 105 | 108)
    }

    fn storage(&self, tier: usize) -> bool {
        match self.vk {
            // R32 uint, sint, float.
            98..=100 => matches!(tier, 1 | 2),
            // R8, RGBA8, R16, RGBA16 and RGBA32.
            9 | 13 | 14 | 37 | 41 | 42 | 74..=76 | 95..=97 | 107..=109 => tier == 2,
            _ => false,
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_vk_fmt_of(vk: u32) -> *const Format {
    format(vk).map_or(ptr::null(), ptr::from_ref)
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_fmt_has_depth(f: Option<&Format>) -> i32 {
    i32::from(f.is_some_and(|f| matches!(f.kind, DEPTH | DEPTH_STENCIL)))
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_fmt_has_stencil(f: Option<&Format>) -> i32 {
    i32::from(f.is_some_and(|f| matches!(f.kind, STENCIL | DEPTH_STENCIL)))
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_fmt_is_signed_int(f: Option<&Format>) -> i32 {
    i32::from(f.is_some_and(Format::signed))
}

#[repr(C)]
pub(crate) struct ClearColor([f64; 4]);

// VkClearColorValue is a union. Reading an unsigned channel as signed can
// saturate a clear, and a floating-point channel must retain its bit pattern.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_vk_fmt_clear_color(
    f: Option<&Format>,
    value: &[u32; 4],
) -> ClearColor {
    ClearColor(match f {
        Some(f) if f.signed() => value.map(|v| f64::from(v as i32)),
        Some(f) if f.kind == INT => value.map(f64::from),
        _ => value.map(|v| f64::from(f32::from_bits(v))),
    })
}

unsafe extern "C" {
    fn feo_vk_texture_tier() -> usize;
}

#[repr(C)]
#[derive(Default)]
struct FormatProperties {
    linear: u32,
    optimal: u32,
    buffer: u32,
}

fn properties(vk: u32, tier: usize) -> FormatProperties {
    const SAMPLED: u32 = 0x0001;
    const STORAGE: u32 = 0x0002;
    const UNIFORM_TEXEL_BUFFER: u32 = 0x0008;
    const VERTEX_BUFFER: u32 = 0x0040;
    const COLOR_ATTACHMENT: u32 = 0x0080;
    const BLEND: u32 = 0x0100;
    const DEPTH_ATTACHMENT: u32 = 0x0200;
    const BLIT_SRC: u32 = 0x0400;
    const BLIT_DST: u32 = 0x0800;
    const FILTER_LINEAR: u32 = 0x1000;
    const TRANSFER_SRC_DST: u32 = 0xc000;

    let mut p = FormatProperties::default();
    let Some(f) = format(vk) else { return p };
    if f.vertex != 0 {
        p.buffer = VERTEX_BUFFER;
    }
    if f.pixel == 0 {
        return p;
    }
    p.optimal = SAMPLED | TRANSFER_SRC_DST | BLIT_SRC;
    if !matches!(f.kind, INT | STENCIL) {
        p.optimal |= FILTER_LINEAR;
    }
    if f.storage(tier) {
        p.optimal |= STORAGE;
    }
    match f.kind {
        COLOR | INT => {
            p.optimal |= COLOR_ATTACHMENT | BLIT_DST;
            if f.kind == COLOR {
                p.optimal |= BLEND;
            }
            if f.conversion == NONE {
                p.buffer |= UNIFORM_TEXEL_BUFFER;
            }
            p.linear = p.optimal;
        }
        DEPTH | DEPTH_STENCIL | STENCIL => p.optimal |= DEPTH_ATTACHMENT,
        _ => {}
    }
    p
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceFormatProperties(
    _device: *mut c_void,
    vk: u32,
    out: *mut FormatProperties,
) {
    // Initialize the device on every query path, including unmapped formats.
    unsafe { out.write(properties(vk, feo_vk_texture_tier())) }
}

const FORMAT_NOT_SUPPORTED: i32 = -11;
const IMAGE_1D: u32 = 0;
const IMAGE_2D: u32 = 1;
const IMAGE_3D: u32 = 2;
const TILING_OPTIMAL: u32 = 0;
const CUBE_COMPATIBLE: u32 = 0x10;
const ATTACHMENT_USAGE: u32 = 0x10 | 0x20;

#[repr(C)]
#[derive(Default)]
struct ImageProperties {
    extent: [u32; 3],
    mip_levels: u32,
    array_layers: u32,
    samples: u32,
    resource_size: u64,
}

fn texture(vk: u32) -> bool {
    format(vk).is_some_and(|f| f.pixel != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceImageFormatProperties(
    _device: *mut c_void,
    vk: u32,
    image_type: u32,
    tiling: u32,
    usage: u32,
    flags: u32,
    out: *mut ImageProperties,
) -> i32 {
    if !texture(vk) {
        return FORMAT_NOT_SUPPORTED;
    }
    let multisample = image_type == IMAGE_2D
        && tiling == TILING_OPTIMAL
        && flags & CUBE_COMPATIBLE == 0
        && usage & ATTACHMENT_USAGE != 0;
    let p = ImageProperties {
        extent: match image_type {
            IMAGE_3D => [2048; 3],
            IMAGE_1D => [16384, 1, 1],
            _ => [16384, 16384, 1],
        },
        mip_levels: 15,
        array_layers: if image_type == IMAGE_3D { 1 } else { 2048 },
        samples: if multisample { 7 } else { 1 },
        resource_size: 1 << 32,
    };
    unsafe { out.write(p) };
    0
}

const EXTERNAL_IMAGE_INFO: u32 = 1_000_071_000;
const EXTERNAL_IMAGE_PROPERTIES: u32 = 1_000_071_001;
const IMAGE_FORMAT_LIST: u32 = 1_000_147_000;

// Vulkan provides an acyclic pNext chain with each sType selecting its
// concrete layout. Ignore other extensions without touching their payloads.
#[repr(C)]
struct Header {
    tag: u32,
    next: *mut Header,
}

#[repr(C)]
struct ImageInfo {
    header: Header,
    vk: u32,
    image_type: u32,
    tiling: u32,
    usage: u32,
    flags: u32,
}

#[repr(C)]
struct Chained<T> {
    header: Header,
    data: T,
}

#[repr(C)]
struct FormatList {
    count: u32,
    views: *const u32,
}

// Paired with the renderer's compile-time assertions in the installer.
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<Format>() == 32 && offset_of!(Format, conversion) == 28);
    assert!(size_of::<ClearColor>() == 32);
    assert!(size_of::<FormatProperties>() == 12);
    assert!(size_of::<ImageProperties>() == 32);
    assert!(offset_of!(ImageInfo, vk) == 16);
    assert!(offset_of!(Chained<ImageProperties>, data) == 16);
    assert!(offset_of!(Chained<FormatList>, data.views) == 24);
    assert!(offset_of!(Chained<[u32; 3]>, data) == 16);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_image_view_formats_supported(mut next: *const Header) -> i32 {
    while let Some(header) = unsafe { next.as_ref() } {
        if header.tag == IMAGE_FORMAT_LIST {
            let list = next.cast::<Chained<FormatList>>();
            let count = unsafe { (*list).data.count };
            for i in 0..count {
                if !texture(unsafe { *(*list).data.views.add(i as usize) }) {
                    return 0;
                }
            }
        }
        next = header.next;
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetPhysicalDeviceImageFormatProperties2(
    device: *mut c_void,
    info: &ImageInfo,
    out: *mut Chained<ImageProperties>,
) -> i32 {
    // The v2 API clears the embedded result even on error. Only touch the
    // external output after validating every requested view and handle.
    unsafe {
        let result = &raw mut (*out).data;
        result.write(ImageProperties::default());
        if feo_vk_image_view_formats_supported(info.header.next) == 0 {
            return FORMAT_NOT_SUPPORTED;
        }
        let mut input = info.header.next;
        while !input.is_null() {
            if (*input).tag == EXTERNAL_IMAGE_INFO && (*input.cast::<Chained<u32>>()).data != 0 {
                return FORMAT_NOT_SUPPORTED;
            }
            input = (*input).next;
        }
        let mut output = (*out).header.next;
        while !output.is_null() {
            if (*output).tag == EXTERNAL_IMAGE_PROPERTIES {
                (*output.cast::<Chained<[u32; 3]>>()).data = [0; 3];
            }
            output = (*output).next;
        }
        h_vkGetPhysicalDeviceImageFormatProperties(
            device,
            info.vk,
            info.image_type,
            info.tiling,
            info.usage,
            info.flags,
            result,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetImageSparseMemoryRequirements(
    _device: *mut c_void,
    _image: *mut c_void,
    count: *mut u32,
    _out: *mut c_void,
) {
    unsafe { count.write(0) }
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_img_bytes(
    f: &Format,
    w: u32,
    h: u32,
    d: u32,
    mips: u32,
    layers: u32,
    samples: u32,
) -> u64 {
    // Match the original unsigned arithmetic: round in 32 bits, then
    // accumulate VkDeviceSize in 64 bits, including compressed mip tails.
    let blocks = |n: u32, size: u8| {
        let size = u32::from(size);
        u64::from(n.wrapping_add(size - 1) / size)
    };
    let mut total = 0_u64;
    for level in 0..mips {
        let extent = |n: u32| n.wrapping_shr(level).max(1);
        let bytes = blocks(extent(w), f.width)
            .wrapping_mul(blocks(extent(h), f.height))
            .wrapping_mul(u64::from(extent(d)))
            .wrapping_mul(u64::from(f.bytes));
        total = total.wrapping_add(bytes);
    }
    total
        .wrapping_mul(u64::from(layers))
        .wrapping_mul(u64::from(samples))
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_conv_ob(conversion: i32) -> u32 {
    if conversion == i32::from(R4G4) { 2 } else { 4 }
}

fn x4(v: u16) -> u8 {
    (v as u8 & 15) * 17
}
fn x5(v: u16) -> u8 {
    let n = v as u8 & 31;
    (n << 3) | (n >> 2)
}
fn x6(v: u16) -> u8 {
    let n = v as u8 & 63;
    (n << 2) | (n >> 4)
}

// The caller owns distinct source and destination buffers. Read only the
// active texels in each pitched row. The tightly packed scratch buffer can
// be freshly allocated and uninitialized. Byte arrays allow odd row pitches.
unsafe fn expand<const IN: usize, const OUT: usize>(
    src: *const u8,
    dst: *mut u8,
    width: usize,
    height: usize,
    pitch: usize,
    convert: impl Fn([u8; IN]) -> [u8; OUT],
) {
    use std::mem::MaybeUninit;
    for y in 0..height {
        let input = unsafe { slice::from_raw_parts(src.add(y * pitch).cast::<[u8; IN]>(), width) };
        let output = unsafe {
            slice::from_raw_parts_mut(
                dst.add(y * width * OUT).cast::<MaybeUninit<[u8; OUT]>>(),
                width,
            )
        };
        for (pixel, slot) in input.iter().zip(output) {
            slot.write(convert(*pixel));
        }
    }
}

// Dispatch once per image, letting LLVM vectorize each fixed conversion.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_conv_unpack(
    conversion: i32,
    src: *const u8,
    dst: *mut u8,
    width: u32,
    height: u32,
    pitch: u32,
) {
    if width == 0 || height == 0 {
        return;
    }
    let (w, h, stride) = (width as usize, height as usize, pitch as usize);
    let Ok(conversion) = u8::try_from(conversion) else {
        return;
    };
    unsafe {
        match conversion {
            R4G4 => expand(src, dst, w, h, stride, |[v]| {
                [v >> 4, v & 15].map(|x| x * 17)
            }),
            B4G4R4A4 => expand(src, dst, w, h, stride, |bytes| {
                let v = u16::from_le_bytes(bytes);
                [v >> 4, v >> 8, v >> 12, v].map(x4)
            }),
            A4R4G4B4 => expand(src, dst, w, h, stride, |bytes| {
                let v = u16::from_le_bytes(bytes);
                [v >> 8, v >> 4, v, v >> 12].map(x4)
            }),
            A4B4G4R4 => expand(src, dst, w, h, stride, |bytes| {
                let v = u16::from_le_bytes(bytes);
                [v, v >> 4, v >> 8, v >> 12].map(x4)
            }),
            B5G6R5 => expand(src, dst, w, h, stride, |bytes| {
                let v = u16::from_le_bytes(bytes);
                [x5(v), x6(v >> 5), x5(v >> 11), 255]
            }),
            B5G5R5A1 => expand(src, dst, w, h, stride, |bytes| {
                let v = u16::from_le_bytes(bytes);
                [x5(v >> 1), x5(v >> 6), x5(v >> 11), (v as u8 & 1) * 255]
            }),
            _ => {}
        }
    }
}
