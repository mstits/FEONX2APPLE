// SPDX-License-Identifier: MIT
//! Compare Rust linear-image expansion and the pinned Vulkan GPU decoder.
//! Both uploads go through private Metal textures. The GPU also packs the
//! Rust result back into the original pitched layout on the same submission.
#[allow(dead_code)]
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../vk_format.rs"]
mod vk_format;

use metal_library::{
    ErrorOut, Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
};
use std::{
    ffi::{CStr, c_char},
    ptr::null_mut,
    slice,
};

#[repr(C)]
struct Format {
    vk: u32,
    pixel: usize,
    vertex: usize,
    bytes: u8,
    width: u8,
    height: u8,
    kind: u8,
    conversion: u8,
}

// Minimal VkImage_T in the existing vk_format.m reference fixture.
#[repr(C)]
struct LinearImage {
    format: *const Format,
    w: u32,
    h: u32,
    pitch: u32,
    shadow: *mut u8,
}

// conv_copy_params_t in hle_vk.m. Metal ulong and NSUInteger are both
// eight bytes on Apple silicon. Origins and sizes are passed by value.
#[repr(C)]
#[derive(Debug)]
struct Params {
    offset: usize,
    pitch: usize,
    plane: usize,
    row_bytes: usize,
    image_bytes: usize,
    conversion: u32,
    width: u32,
    height: u32,
    depth: u32,
    expanded: u32,
    pad: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Triple(usize, usize, usize);
const _: () = {
    assert!(size_of::<Format>() == 32 && std::mem::offset_of!(Format, conversion) == 28);
    assert!(size_of::<LinearImage>() == 32 && std::mem::offset_of!(LinearImage, pitch) == 16);
    assert!(size_of::<Params>() == 64);
    assert!(size_of::<Triple>() == 24);
};

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    static conv_msl: c_char;
    fn conv_unpack(image: *const LinearImage, src: *const u8, dst: *mut u8);
    fn feo_vk_fmt_of(vk: u32) -> *const Format;
    fn feo_vk_conv_ob(conv: i32) -> u32;
    fn feo_vk_conv_unpack(conv: i32, src: *const u8, dst: *mut u8, w: u32, h: u32, pitch: u32);
}

struct Pool(Id);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

fn text(obj: Id) -> String {
    // SAFETY: only NSString values borrowed within the active pool.
    unsafe {
        let s = send!(obj, c"UTF8String"; *const c_char);
        if s.is_null() {
            return "no description".into();
        }
        CStr::from_ptr(s).to_string_lossy().into_owned()
    }
}
fn error_text(error: Id) -> String {
    unsafe { text(send!(error, c"localizedDescription"; Id)) }
}

struct Gpu {
    device: Owned,
    queue: Owned,
    unpack: Owned,
    pack: Owned,
}
impl Gpu {
    fn new() -> Self {
        // SAFETY: selectors use the Metal SDK signatures. new* and
        // MTLCreateSystemDefaultDevice return owned references.
        unsafe {
            let device = Owned(MTLCreateSystemDefaultDevice());
            assert!(!device.0.is_null(), "No Metal device");
            let queue = Owned(send!(device.0, c"newCommandQueue"; Id));
            assert!(!queue.0.is_null());
            let options = Owned(send!(objc_getClass(c"MTLCompileOptions".as_ptr()), c"new"; Id));
            send!(options.0, c"setMathMode:", isize => 0; ()); // MTLMathModeSafe
            let mut error = null_mut();
            let source = string(CStr::from_ptr(&raw const conv_msl));
            let lib = Owned(send!(device.0, c"newLibraryWithSource:options:error:",
                Id => source, Id => options.0, ErrorOut => &mut error; Id));
            assert!(!lib.0.is_null(), "{}", error_text(error));
            let pipeline = |name: &CStr| {
                let f = Owned(send!(lib.0, c"newFunctionWithName:", Id => string(name); Id));
                assert!(!f.0.is_null(), "Missing {name:?}");
                let mut error = null_mut();
                let state = Owned(
                    send!(device.0, c"newComputePipelineStateWithFunction:error:",
                    Id => f.0, ErrorOut => &mut error; Id),
                );
                assert!(!state.0.is_null(), "{}", error_text(error));
                state
            };
            let unpack = pipeline(c"conv_unpack_buf");
            let pack = pipeline(c"conv_pack_buf");
            println!(
                "Vulkan packed textures on {}",
                text(send!(device.0, c"name"; Id))
            );
            Self {
                device,
                queue,
                unpack,
                pack,
            }
        }
    }

    fn shared(&self, bytes: &[u8]) -> Owned {
        // The initializer copies the entire input before returning.
        let b = Owned(unsafe {
            send!(self.device.0, c"newBufferWithBytes:length:options:",
            *const u8 => bytes.as_ptr(), usize => bytes.len(), usize => 0; Id)
        });
        assert!(!b.0.is_null());
        b
    }
}

fn dispatch(command: Id, pipeline: Id, src: Id, dst: Id, p: &Params) {
    // Match the pinned 16x16 dispatch including the partial last group.
    unsafe {
        let enc = send!(command, c"computeCommandEncoder"; Id);
        assert!(!enc.is_null());
        send!(enc, c"setComputePipelineState:", Id => pipeline; ());
        for (i, b) in [src, dst].into_iter().enumerate() {
            send!(enc, c"setBuffer:offset:atIndex:", Id => b, usize => 0, usize => i; ());
        }
        send!(enc, c"setBytes:length:atIndex:", *const Params => p, usize => size_of::<Params>(), usize => 2; ());
        let grid = Triple(
            p.width.div_ceil(16) as usize,
            p.height.div_ceil(16) as usize,
            p.depth as usize,
        );
        send!(enc, c"dispatchThreadgroups:threadsPerThreadgroup:", Triple => grid, Triple => Triple(16, 16, 1); ());
        send!(enc, c"endEncoding"; ());
    }
}

struct Image {
    texture: Owned,
    level: usize,
    origin: Triple,
    volume: bool,
}
impl Image {
    fn new(dev: Id, pixel: usize, p: &Params, trial: usize) -> Self {
        let level = trial / 3 % 3;
        let volume = trial % 3 == 2;
        let kind = [2, 3, 7][trial % 3]; // 2D, 2DArray, 3D
        let z = if kind == 2 { 0 } else { trial % 2 };
        let origin = Triple(trial % 5, trial / 5 % 3, z);
        let layers = p.depth as usize + z;
        // SAFETY: extents include the destination offset at this mip.
        let texture = unsafe {
            let desc = Owned(send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()), c"new"; Id));
            send!(desc.0, c"setTextureType:", usize => kind; ());
            send!(desc.0, c"setPixelFormat:", usize => pixel; ());
            send!(desc.0, c"setStorageMode:", usize => 2; ()); // private
            send!(desc.0, c"setWidth:", usize => (p.width as usize + origin.0) << level; ());
            send!(desc.0, c"setHeight:", usize => (p.height as usize + origin.1) << level; ());
            send!(desc.0, c"setMipmapLevelCount:", usize => level + 1; ());
            if volume {
                send!(desc.0, c"setDepth:", usize => layers << level; ());
            } else {
                send!(desc.0, c"setArrayLength:", usize => layers; ());
            }
            Owned(send!(dev, c"newTextureWithDescriptor:", Id => desc.0; Id))
        };
        assert!(!texture.0.is_null(), "Texture allocation failed {p:?}");
        Self {
            texture,
            level,
            origin,
            volume,
        }
    }

    fn roundtrip(&self, enc: Id, src: Id, dst: Id, p: &Params) {
        let d = p.depth as usize;
        let size = Triple(
            p.width as usize,
            p.height as usize,
            if self.volume { d } else { 1 },
        );
        let Triple(x, y, z) = self.origin;
        let origin = Triple(x, y, if self.volume { z } else { 0 });
        let slices = if self.volume { 1 } else { d };
        // Write all slices before reading any, so aliases between layers
        // are observable. The same buffer pitch applies at every mip.
        unsafe {
            for i in 0..slices {
                let layer = if self.volume { 0 } else { z + i };
                send!(enc, c"copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
                    Id => src, usize => i * p.image_bytes, usize => p.row_bytes, usize => p.image_bytes,
                    Triple => size, Id => self.texture.0, usize => layer, usize => self.level, Triple => origin; ());
            }
            for i in 0..slices {
                let layer = if self.volume { 0 } else { z + i };
                send!(enc, c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:",
                    Id => self.texture.0, usize => layer, usize => self.level, Triple => origin, Triple => size,
                    Id => dst, usize => i * p.image_bytes, usize => p.row_bytes, usize => p.image_bytes; ());
            }
        }
    }
}

fn verify(what: &str, got: &[u8], want: &[u8], p: &Params) {
    assert_eq!(got.len(), want.len());
    if let Some(i) = got.iter().zip(want).position(|(a, b)| a != b) {
        panic!(
            "{what} byte {i} was {}, expected {} for {p:?}",
            got[i], want[i]
        );
    }
}
fn readback(what: &str, buffer: &Owned, expected: &[u8], p: &Params) {
    // SAFETY: the caller has waited for completion. The shared buffer is
    // still retained and no GPU or CPU writer is active.
    unsafe {
        assert_eq!(send!(buffer.0, c"length"; usize), expected.len());
        let data = send!(buffer.0, c"contents"; *const u8);
        assert!(!data.is_null());
        verify(
            what,
            slice::from_raw_parts(data, expected.len()),
            expected,
            p,
        );
    }
}

fn trial(gpu: &Gpu, format: &Format, case: usize) -> usize {
    let _pool = Pool::new();
    let input = format.bytes as usize;
    let conversion = i32::from(format.conversion);
    let expanded = unsafe { feo_vk_conv_ob(conversion) };
    assert_eq!(expanded as usize, 2 * input);
    // The first image enumerates every possible packed value. Later
    // extents straddle threadgroup and vector boundaries in both axes.
    let sizes = [
        1, 2, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 95, 96, 97,
    ];
    let band = case / sizes.len();
    let (w, h) = match case {
        0 => (256, 256),
        1 => (1, 1),
        _ => (
            sizes[(case + band) % sizes.len()],
            sizes[(5 * band + case % 3) % sizes.len()],
        ),
    };
    let d = if case.is_multiple_of(3) {
        1
    } else {
        2 + (case / 9 + case / 3) % 3
    };
    let row_bytes = w * expanded as usize;
    let pitch = (w + case * 7 % 19) * input;
    let p = Params {
        offset: 4 * (case % 11),
        pitch,
        plane: pitch * (h + case % 4),
        row_bytes,
        image_bytes: row_bytes * h,
        conversion: conversion as u32,
        width: w as u32,
        height: h as u32,
        depth: d as u32,
        expanded,
        pad: 0,
    };
    let n = p.image_bytes * d;
    let mut packed = vec![0xa7; p.offset + d * p.plane + 64];
    let mut result = vec![0x59; packed.len()];
    let mut reference = vec![0x32; n];
    let mut rust = vec![0xcc; n];
    let mut rnd = 1 + case as u32 * 269 + p.conversion;
    for z in 0..d {
        let off = p.offset + z * p.plane;
        let first = z * p.image_bytes;
        for y in 0..h {
            let start = off + y * p.pitch;
            let range = start..start + w * input;
            for (i, texel) in packed[range.clone()].chunks_exact_mut(input).enumerate() {
                rnd = rnd.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let word = if case == 0 {
                    (y * w + i) as u16
                } else {
                    (rnd >> 16) as u16
                };
                texel.copy_from_slice(&word.to_le_bytes()[..input]);
            }
            result[range.clone()].copy_from_slice(&packed[range]);
        }
        let image = LinearImage {
            format,
            w: p.width,
            h: p.height,
            pitch: pitch as u32,
            shadow: null_mut(),
        };
        // SAFETY: each layer has h complete pitched source rows and exactly
        // h tightly packed output rows. None of the allocations overlap.
        unsafe {
            conv_unpack(
                &image,
                packed[off..].as_ptr(),
                reference[first..].as_mut_ptr(),
            );
            feo_vk_conv_unpack(
                conversion,
                packed[off..].as_ptr(),
                rust[first..].as_mut_ptr(),
                p.width,
                p.height,
                pitch as u32,
            )
        };
    }
    verify("Rust expansion", &rust, &reference, &p);
    let cpu_input = gpu.shared(&rust);
    let gpu_input = gpu.shared(&packed);
    let mut expected = reference;
    expected.resize(n + 64, 0xe1);
    let initial = vec![0xe1; expected.len()];
    let cpu_out = gpu.shared(&initial);
    let gpu_out = gpu.shared(&initial);
    let packed_out = gpu.shared(&vec![0x59; packed.len()]);
    let cpu_image = Image::new(gpu.device.0, format.pixel, &p, case);
    let gpu_image = Image::new(gpu.device.0, format.pixel, &p, case);
    // SAFETY: both private textures and every buffer remain live through
    // completion. Tracked resources order compute, blit and compute again.
    unsafe {
        let scratch = Owned(
            send!(gpu.device.0, c"newBufferWithLength:options:", usize => n, usize => 2 << 4; Id),
        );
        assert!(!scratch.0.is_null());
        let command = send!(gpu.queue.0, c"commandBuffer"; Id);
        assert!(!command.is_null());
        dispatch(command, gpu.unpack.0, gpu_input.0, scratch.0, &p);
        let blit = send!(command, c"blitCommandEncoder"; Id);
        assert!(!blit.is_null());
        gpu_image.roundtrip(blit, scratch.0, gpu_out.0, &p);
        cpu_image.roundtrip(blit, cpu_input.0, cpu_out.0, &p);
        send!(blit, c"endEncoding"; ());
        dispatch(command, gpu.pack.0, cpu_out.0, packed_out.0, &p);
        send!(command, c"commit"; ());
        send!(command, c"waitUntilCompleted"; ());
        assert_eq!(
            send!(command, c"status"; usize),
            4,
            "{p:?}: {}",
            error_text(send!(command, c"error"; Id))
        );
    }
    readback("GPU decode and texture copy", &gpu_out, &expected, &p);
    readback("Rust upload and texture copy", &cpu_out, &expected, &p);
    readback(
        "GPU repack including pitch and guards",
        &packed_out,
        &result,
        &p,
    );
    w * h * d
}

// Compare one complete linear image per call with the pin. This includes
// CPU unpacking only, independent of command submission and GPU readback.
fn benchmark(format: &Format) {
    use std::{hint::black_box, time::Instant};
    const WIDTH: u32 = 512;
    const HEIGHT: u32 = 512;
    const PITCH: u32 = WIDTH * 2;
    let image = LinearImage {
        format,
        w: WIDTH,
        h: HEIGHT,
        pitch: PITCH,
        shadow: null_mut(),
    };
    let mut src = vec![0_u8; (PITCH * HEIGHT) as usize];
    let mut outputs = [
        vec![0; (WIDTH * HEIGHT * 4) as usize],
        vec![0; (WIDTH * HEIGHT * 4) as usize],
    ];
    let mut samples = [Vec::new(), Vec::new()];
    // Keep each side a single indirect call. In particular, the test
    // compiler must not specialize the Rust path for these dimensions.
    let original: unsafe extern "C" fn(*const LinearImage, *const u8, *mut u8) =
        black_box(conv_unpack);
    let candidate: unsafe extern "C" fn(i32, *const u8, *mut u8, u32, u32, u32) =
        black_box(feo_vk_conv_unpack);
    let mut seed = 761_u32;
    for i in 0..208 {
        for word in src.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *word = seed.to_le_bytes();
        }
        for k in [i % 2, 1 - i % 2] {
            let dst = black_box(outputs[k].as_mut_ptr());
            let input = black_box(src.as_ptr());
            let start = Instant::now();
            // SAFETY: the input contains WIDTH * HEIGHT two-byte pixels.
            // Each output can hold the complete expanded RGBA8 image.
            unsafe {
                if k == 0 {
                    original(&image, input, dst);
                } else {
                    candidate(
                        i32::from(format.conversion),
                        input,
                        dst,
                        WIDTH,
                        HEIGHT,
                        PITCH,
                    );
                }
            }
            let elapsed = start.elapsed().as_secs_f64() * 1e6;
            if i >= 8 {
                samples[k].push(elapsed);
            }
        }
        assert!(
            outputs[0] == outputs[1],
            "B5G6R5 benchmark mismatch on pair {i}"
        );
    }
    let [pin, rust] = samples.map(|mut times| {
        times.sort_unstable_by(f64::total_cmp);
        (times[99] + times[100]) / 2.0
    });
    println!(
        "512x512 B5G6R5 CPU expansion, 200 alternating pairs, median {pin:.2} us pinned and {rust:.2} us Rust"
    );
}

fn main() {
    let _pool = Pool::new();
    let gpu = Gpu::new();
    let mut texels = 0;
    const TRIALS: usize = 216;
    let formats = [1, 3, 5, 7, 1_000_340_000, 1_000_340_001];
    for (i, vk) in formats.into_iter().enumerate() {
        // SAFETY: the production table returns static format records.
        let f = unsafe { feo_vk_fmt_of(vk).as_ref() }.expect("Missing packed Vulkan format");
        assert_eq!((f.vk, f.conversion), (vk, i as u8 + 1));
        assert_eq!((f.bytes, f.pixel), if i == 0 { (1, 30) } else { (2, 70) });
        for case in 0..TRIALS {
            texels += trial(&gpu, f, case);
        }
        if vk == 5 && std::env::var("FEO_BENCH").as_deref() == Ok("1") {
            benchmark(f);
        }
    }
    println!(
        "{} submissions across six packed formats, {} texture round trips, {texels} texels matched",
        TRIALS * formats.len(),
        2 * TRIALS * formats.len()
    );
}
