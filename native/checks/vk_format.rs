// SPDX-License-Identifier: MIT
//! Compare Vulkan format and upload exports with the pinned CPU renderer.
//! The staged declarations and unpack call are compiled in vk_format.m.
#[path = "../vk_format.rs"]
mod vk_format;
mod vk_texture_abi;
use std::{ffi::c_void, ptr::null_mut};
use vk_texture_abi::{Format, LinearImage};

#[repr(C)]
struct Clear([f64; 4]);

// Include the ABI padding explicitly to compare every sentinel byte, including
// fields that failed queries and unrecognized pNext nodes must leave alone.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chain<T> {
    tag: u32,
    pad: u32,
    next: *mut c_void,
    data: T,
}

#[repr(C)]
struct List {
    count: u32,
    views: *const u32,
}

type Properties = [u64; 4];
type External = Chain<[u32; 4]>;
const _: () = {
    assert!(size_of::<Chain<Properties>>() == 48);
    assert!(size_of::<External>() == 32);
    assert!(std::mem::offset_of!(Chain<List>, data.views) == 24);
};

macro_rules! queries {
    ($module:ident, $prefix:literal) => {
        mod $module {
            use super::*;
            unsafe extern "C" {
                #[link_name = concat!($prefix, "vkGetPhysicalDeviceFormatProperties")]
                pub fn format(device: *mut c_void, vk: u32, out: *mut [u32; 3]);
                #[link_name = concat!($prefix, "vkGetPhysicalDeviceImageFormatProperties")]
                pub fn image(
                    device: *mut c_void,
                    vk: u32,
                    kind: u32,
                    tiling: u32,
                    usage: u32,
                    flags: u32,
                    out: *mut Properties,
                ) -> i32;
                #[link_name = concat!($prefix, "vkGetPhysicalDeviceImageFormatProperties2")]
                pub fn image2(
                    device: *mut c_void,
                    info: *const Chain<[u32; 5]>,
                    out: *mut Chain<Properties>,
                ) -> i32;
                #[link_name = concat!($prefix, "vkGetImageSparseMemoryRequirements")]
                pub fn sparse(
                    device: *mut c_void,
                    image: *mut c_void,
                    n: *mut u32,
                    out: *mut [u64; 6],
                );
            }
        }
    };
}
queries!(pinned, "ref_");
queries!(host, "h_");

unsafe extern "C" {
    static reference_format_count: usize;
    static mut g_rw_tex_tier: usize;
    static mut mock_tier: usize;
    static mut inits: u32;
    static ref_fmt_of: unsafe extern "C" fn(u32) -> *const Format;
    static ref_fmt_has_depth: unsafe extern "C" fn(*const Format) -> i32;
    static ref_fmt_has_stencil: unsafe extern "C" fn(*const Format) -> i32;
    static ref_fmt_is_signed_int: unsafe extern "C" fn(*const Format) -> i32;
    static ref_fmt_clear_color: unsafe extern "C" fn(*const Format, *const [u32; 4]) -> Clear;
    static ref_image_view_formats_supported: unsafe extern "C" fn(*const c_void) -> i32;
    static ref_img_bytes: unsafe extern "C" fn(*const Format, u32, u32, u32, u32, u32, u32) -> u64;
    static ref_conv_ob: unsafe extern "C" fn(i32) -> u32;
    static ref_conv_unpack: unsafe extern "C" fn(*const LinearImage, *const u8, *mut u8);
    fn feo_vk_fmt_of(vk: u32) -> *const Format;
    fn feo_vk_fmt_has_depth(f: *const Format) -> i32;
    fn feo_vk_fmt_has_stencil(f: *const Format) -> i32;
    fn feo_vk_fmt_is_signed_int(f: *const Format) -> i32;
    fn feo_vk_fmt_clear_color(f: *const Format, value: *const [u32; 4]) -> Clear;
    fn feo_vk_image_view_formats_supported(next: *const c_void) -> i32;
    fn feo_vk_img_bytes(
        f: *const Format,
        w: u32,
        h: u32,
        d: u32,
        mips: u32,
        layers: u32,
        samples: u32,
    ) -> u64;
    fn feo_vk_conv_ob(conv: i32) -> u32;
    fn staged_unpack(image: *const LinearImage, dst: *mut u8);
}

struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0
    }
}

const LOOKUPS: u32 = 512;
const TIERS: usize = 4;
const CLEARS: u32 = 12;
const SIZES: usize = 256;
const SCENARIOS: u32 = 48;
// vk_format.m checks these against the SDK used to compile the pin.
const R8_UNORM: u32 = 9;
const R32G32B32_SFLOAT: u32 = 106;
const BC1_RGB_SRGB_BLOCK: u32 = 132;
const A4R4G4B4: u32 = 1_000_340_000;
const A4B4G4R4: u32 = 1_000_340_001;
const APPLICATION_INFO: u32 = 0;
const IMAGE_PROPERTIES: u32 = 1_000_059_003;
const IMAGE_INFO: u32 = 1_000_059_004;
const EXTERNAL_INFO: u32 = 1_000_071_000;
const EXTERNAL_PROPERTIES: u32 = 1_000_071_001;
const FORMAT_LIST: u32 = 1_000_147_000;

fn mapping(vk: u32, rng: &mut Random) -> bool {
    // Both lookups return null or a stable pointer to a static table entry.
    unsafe {
        let a = ref_fmt_of(vk);
        let b = feo_vk_fmt_of(vk);
        assert_eq!(b, feo_vk_fmt_of(vk));
        assert_eq!(a.as_ref(), b.as_ref(), "VkFormat {vk}");
        assert_eq!(ref_fmt_has_depth(a), feo_vk_fmt_has_depth(b));
        assert_eq!(ref_fmt_has_stencil(a), feo_vk_fmt_has_stencil(b));
        assert_eq!(ref_fmt_is_signed_int(a), feo_vk_fmt_is_signed_int(b));

        for tier in 0..TIERS {
            let mut x = [0x5a5a_5a5a; 3];
            let mut y = x;
            mock_tier = tier;
            let before = inits;
            pinned::format(null_mut(), vk, &mut x);
            g_rw_tex_tier = 0;
            host::format(null_mut(), vk, &mut y);
            let after = inits;
            assert_eq!(after, before + 2);
            assert_eq!(x, y, "VkFormat {vk}, tier {tier}");
        }
        for i in 0..CLEARS {
            let value = if i == 0 {
                [0x8000_0000, u32::MAX, 0x7f80_0000, 0x7fff_ffff]
            } else {
                std::array::from_fn(|_| rng.next())
            };
            let x = ref_fmt_clear_color(a, &value);
            let y = feo_vk_fmt_clear_color(b, &value);
            assert_eq!(
                x.0.map(f64::to_bits),
                y.0.map(f64::to_bits),
                "VkFormat {vk}, clear {i}"
            );
        }
        if a.is_null() {
            return false;
        }
        for i in 0..SIZES as u32 {
            let mut w = if i < 16 { i } else { rng.next() % 16385 };
            let mut h = if i < 16 { 15 - i } else { rng.next() % 16385 };
            let mut d = if i % 3 == 0 { rng.next() % 2049 } else { 1 };
            let mips = i % 16;
            let mut layers = rng.next() % 2049;
            let mut samples = 1 << (i % 4);
            if i == 255 {
                [w, h, d, layers, samples] = [u32::MAX; 5];
            }
            assert_eq!(
                ref_img_bytes(a, w, h, d, mips, layers, samples),
                feo_vk_img_bytes(b, w, h, d, mips, layers, samples),
                "VkFormat {vk}, size {i}"
            );
        }
        true
    }
}

fn input<T>(tag: u32, next: *mut c_void, data: T) -> Chain<T> {
    Chain {
        tag,
        next,
        data,
        pad: 0,
    }
}

fn images(vk: u32, scenario: u32, rng: &mut Random) {
    let kind = scenario % 3;
    let tiling = scenario / 3 % 2;
    let usage = ((scenario / 6 % 4) << 4) | (rng.next() & 15);
    let flags = ((scenario / 24 % 2) << 4) | (rng.next() & 15);
    let mut a = [0xa5a5_a5a5_a5a5_a5a5; 4];
    let mut b = a;
    // v1 leaves the output untouched on failure. v2 clears it on failure.
    unsafe {
        let x = pinned::image(null_mut(), vk, kind, tiling, usage, flags, &mut a);
        let y = host::image(null_mut(), vk, kind, tiling, usage, flags, &mut b);
        assert_eq!((x, a), (y, b), "VkFormat {vk}, v1 scenario {scenario}");
    }

    // All nodes are local, and their addresses remain stable until both calls return.
    let views = [R8_UNORM, A4B4G4R4, vk];
    let tail = input(
        FORMAT_LIST,
        null_mut(),
        List {
            count: scenario % 4,
            views: views.as_ptr(),
        },
    );
    let external = input(
        EXTERNAL_INFO,
        (&raw const tail).cast_mut().cast(),
        u32::from(scenario % 5 == 1),
    );
    let unknown = input(
        APPLICATION_INFO,
        (&raw const external).cast_mut().cast(),
        (),
    );
    let extra = if scenario.is_multiple_of(7) {
        R32G32B32_SFLOAT
    } else {
        BC1_RGB_SRGB_BLOCK
    };
    let list = input(
        FORMAT_LIST,
        (&raw const unknown).cast_mut().cast(),
        List {
            count: scenario % 2,
            views: if scenario.is_multiple_of(2) {
                std::ptr::null()
            } else {
                &extra
            },
        },
    );
    let next = if scenario.is_multiple_of(11) {
        null_mut()
    } else {
        (&raw const list).cast_mut().cast()
    };
    let info = input(IMAGE_INFO, next, [vk, kind, tiling, usage, flags]);

    // Reuse the same output addresses, including next pointers, so every
    // output word can be compared without normalizing addresses or padding.
    let mut extensions = [External {
        tag: EXTERNAL_PROPERTIES,
        pad: 0xc3c3_c3c3,
        next: null_mut(),
        data: [0xc3c3_c3c3; 4],
    }; 3];
    extensions[1].tag = APPLICATION_INFO;
    let base = &raw mut extensions;
    let links = base.cast::<External>();
    unsafe {
        (*links).next = links.add(1).cast();
        (*links.add(1)).next = links.add(2).cast();
        let initial = base.read();
        let mut left = Chain {
            tag: IMAGE_PROPERTIES,
            pad: 0xa5a5_a5a5,
            next: if scenario.is_multiple_of(13) {
                null_mut()
            } else {
                links.cast()
            },
            data: [0xa5a5_a5a5_a5a5_a5a5; 4],
        };
        let mut right = left;
        assert_eq!(
            ref_image_view_formats_supported(next),
            feo_vk_image_view_formats_supported(next)
        );
        let x = pinned::image2(null_mut(), &info, &mut left);
        let expected = base.replace(initial);
        let y = host::image2(null_mut(), &info, &mut right);
        assert_eq!(
            (x, left),
            (y, right),
            "VkFormat {vk}, v2 scenario {scenario}"
        );
        assert_eq!(
            expected,
            base.read(),
            "VkFormat {vk}, extensions {scenario}"
        );

        let mut m = rng.next();
        let mut n = m;
        let mut r = [0xa5a5_a5a5_a5a5_a5a5; 6];
        let mut s = r;
        let output = |p: *mut [u64; 6]| {
            if scenario.is_multiple_of(2) {
                null_mut()
            } else {
                p
            }
        };
        pinned::sparse(null_mut(), null_mut(), &mut m, output(&mut r));
        host::sparse(null_mut(), null_mut(), &mut n, output(&mut s));
        assert_eq!((m, r), (n, s), "VkFormat {vk}, sparse {scenario}");
    }
}

fn upload(conv: i32, w: u32, rng: &mut Random) {
    const R4G4: i32 = 1;
    let input = if conv == R4G4 { 1 } else { 2 };
    let out = unsafe { ref_conv_ob(conv) };
    assert_eq!(out, unsafe { feo_vk_conv_ob(conv) });
    // The last case exhausts every packed 8- or 16-bit value.
    let h = if w == 256 { 256 } else { rng.next() % 12 };
    let pitch = input * w + rng.next() % 19;
    let offset = 1 + (rng.next() % 15) as usize;
    let mut src = vec![0xdd; offset + (pitch * h) as usize];
    let mut a = vec![0x55; offset + (w * h * out) as usize + 31];
    let mut b = a.clone();
    for row in 0..h {
        for col in 0..w {
            let v = if w == 256 {
                row * w + col
            } else {
                rng.next() >> 16
            };
            let at = offset + (row * pitch + col * input) as usize;
            src[at..at + input as usize].copy_from_slice(&v.to_le_bytes()[..input as usize]);
        }
    }
    let format = Format {
        conversion: conv as u8,
        ..Format::default()
    };
    let image = LinearImage {
        format: &format,
        w,
        h,
        pitch,
        shadow: src[offset..].as_mut_ptr(),
    };
    unsafe {
        ref_conv_unpack(&image, image.shadow, a[offset..].as_mut_ptr());
        staged_unpack(&image, b[offset..].as_mut_ptr());
    }
    if let Some(at) = a.iter().zip(&b).position(|(x, y)| x != y) {
        panic!(
            "conversion {conv}, {w}x{h}, byte {at}: {} != {}",
            a[at], b[at]
        );
    }
}

// Clang links both halves to the same sanitizer runtime.
#[unsafe(export_name = "main")]
pub extern "C" fn compare() -> i32 {
    let mut rng = Random(0x3b7a_462d);
    let mut mapped = 0;
    for n in 0..LOOKUPS {
        let vk = match n {
            0..256 => n,
            256..264 => A4R4G4B4 + n - 258,
            264 => u32::MAX,
            _ => rng.next() | 0x8000_0000,
        };
        mapped += usize::from(mapping(vk, &mut rng));
        for i in 0..SCENARIOS {
            images(vk, i, &mut rng);
        }
    }
    assert_eq!(mapped, unsafe { reference_format_count });
    let mut uploads = 0;
    for conv in 0..=7 {
        for w in 0..=256 {
            upload(conv, w, &mut rng);
            uploads += 1;
        }
    }
    let props = LOOKUPS as usize * TIERS;
    let clears = LOOKUPS * CLEARS;
    let sizes = mapped * SIZES;
    let queries = LOOKUPS * SCENARIOS;
    println!(
        "Vulkan: {LOOKUPS} format lookups ({mapped} mapped), {props} tier queries, \
              {clears} clears, {sizes} image sizes, {queries} image and sparse queries, \
              {queries} extension chains, {uploads} packed uploads passed"
    );
    0
}
