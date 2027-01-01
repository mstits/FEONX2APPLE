// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Host-free differential inputs for the render compiler. The two sides use
//! identical real Metal descriptors and the pinned pending-test shader doubles.

#[cfg(not(feo_host_msl))]
#[path = "../../installer/src/metal_m4_pso.rs"]
mod adapter;
#[cfg(not(feo_host_msl))]
fn main() {
    let path = std::env::args_os().nth(1).unwrap();
    let original = std::fs::read_to_string(path).unwrap();
    let adapted = adapter::apply(&original).unwrap();
    assert!(adapter::apply(&adapted).is_err());
    print!("{adapted}");
}

#[cfg(feo_host_msl)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(feo_host_msl)]
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(feo_host_msl)]
#[path = "../metal_pipeline.rs"]
mod metal_pipeline;
#[cfg(feo_host_msl)]
#[path = "../metal_vertex.rs"]
mod metal_vertex;
#[cfg(feo_host_msl)]
#[path = "../pipeline.rs"]
mod pipeline;
#[cfg(feo_host_msl)]
#[path = "../metal_m4_pso.rs"]
mod port;

#[cfg(feo_host_msl)]
mod differential {
    use crate::metal_library::{
        Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send, string,
    };
    use core::ffi::{CStr, c_char};

    #[derive(Clone, Copy)]
    #[repr(C)]
    struct Pair {
        v: u32,
        f: u32,
    }
    type Key = [u64; 53];
    type Base = [u64; 112];
    type Formats = [u32; 8];

    unsafe extern "C" {
        fn objc_autoreleasePoolPush() -> Id;
        fn objc_autoreleasePoolPop(pool: Id);
        fn feo_test_set(w: u32, seed: u64, vs: Id, fs: Id, d: Id);
        fn pso_col4(dst: Id, src: Id);
        fn ref_pso_col4(dst: Id, src: Id);
        fn pbase_key_of_sb(d: Id, off: u64, pair: Pair, k: *mut Base);
        fn ref_pbase_key_of_sb(d: Id, off: u64, pair: Pair, k: *mut Base);
        fn pso_desc_formats_valid(d: Id, slot: *mut i32, format: *mut u32) -> i32;
        fn ref_pso_desc_formats_valid(d: Id, slot: *mut i32, format: *mut u32) -> i32;
        fn pso_key_fill(
            k: *mut Key,
            vs: Id,
            fs: Id,
            colors: *const Formats,
            depth: u32,
            stencil: u32,
            samples: u32,
            merged: i32,
        );
        fn ref_pso_key_fill(
            k: *mut Key,
            vs: Id,
            fs: Id,
            colors: *const Formats,
            depth: u32,
            stencil: u32,
            samples: u32,
            merged: i32,
        );
        fn pso_off(k: *const Key, fs: Id, merged: i32) -> u64;
        fn ref_pso_off(k: *const Key, fs: Id, merged: i32) -> u64;
        fn sb_checked_need3(a: Id, b: Id, c: Id) -> u8;
        fn ref_sb_checked_need3(a: Id, b: Id, c: Id) -> u8;
        fn sb_mask_for(sh: Id, value: u8) -> u32;
        fn ref_sb_mask_for(sh: Id, value: u8) -> u32;
        fn cps_off(cs: Id, border: i32, mark: i32, sparse: i32) -> i32;
        fn ref_cps_off(cs: Id, border: i32, mark: i32, sparse: i32) -> i32;
        fn feo_m4_hint(fs: Id, colors: *const Formats, buf: *mut c_char, n: usize)
        -> *const c_char;
        fn ref_pso_fout_hint(
            fs: Id,
            colors: *const Formats,
            buf: *mut c_char,
            n: usize,
        ) -> *const c_char;
        fn mtl_pso_line(buf: *mut c_char, n: usize);
        fn ref_mtl_pso_line(buf: *mut c_char, n: usize);
    }

    unsafe fn element(array: Id, i: usize) -> Id {
        unsafe { send!(array,c"objectAtIndexedSubscript:",usize=>i;Id) }
    }
    unsafe fn color(c: Id) -> [usize; 9] {
        unsafe {
            [
                send!(c,c"pixelFormat";usize),
                send!(c,c"writeMask";usize),
                send!(c,c"blendingState";isize) as usize,
                send!(c,c"sourceRGBBlendFactor";usize),
                send!(c,c"destinationRGBBlendFactor";usize),
                send!(c,c"sourceAlphaBlendFactor";usize),
                send!(c,c"destinationAlphaBlendFactor";usize),
                send!(c,c"rgbBlendOperation";usize),
                send!(c,c"alphaBlendOperation";usize),
            ]
        }
    }

    unsafe fn check_descriptor(d: Id, seed: u64, i: u32, colors: &Formats) {
        unsafe {
            let label = match i % 5 {
                0 => Some(c"built whole"),
                1 => Some(c"pulling base"),
                2 => Some(c"built whole, colour map inherited"),
                _ => None,
            };
            // New descriptors start unlabeled. Metal rejects setLabel:nil.
            if let Some(label) = label {
                send!(d,c"setLabel:",Id=>string(label);());
            } else {
                assert!(send!(d,c"label";Id).is_null());
            }
            send!(d,c"setRasterSampleCount:",usize=>1<<(i%3);());
            send!(d,c"setRasterizationEnabled:",bool=>i%7!=0;());
            send!(d,c"setAlphaToCoverageEnabled:",bool=>i&8!=0;());
            send!(d,c"setInputPrimitiveTopology:",usize=>(seed&3) as usize;());
            send!(d,c"setMaxVertexAmplificationCount:",usize=>1+(i as usize&1);());
            send!(d,c"setSupportIndirectCommandBuffers:",bool=>i&16!=0;());
            if i & 32 != 0 {
                let vd =
                    send!(objc_getClass(c"MTLVertexDescriptor".as_ptr()),c"vertexDescriptor";Id);
                let idx = i as usize % 31;
                let a = element(send!(vd,c"attributes";Id), idx);
                let l = element(send!(vd,c"layouts";Id), idx);
                send!(a,c"setFormat:",usize=>30;());
                send!(a,c"setOffset:",usize=>((seed>>16)&255) as usize;());
                send!(a,c"setBufferIndex:",usize=>idx;());
                send!(l,c"setStride:",usize=>4+((seed>>24)&127) as usize;());
                send!(l,c"setStepFunction:",usize=>1+((seed>>40)&1) as usize;());
                send!(l,c"setStepRate:",usize=>1+(i as usize%9);());
                send!(d,c"setVertexDescriptor:",Id=>vd;());
            }
            let a = Owned(send!(objc_getClass(c"MTL4RenderPipelineDescriptor".as_ptr()),c"new";Id));
            let b = Owned(send!(objc_getClass(c"MTL4RenderPipelineDescriptor".as_ptr()),c"new";Id));
            for (index, &pf) in colors.iter().enumerate() {
                let c = element(send!(d,c"colorAttachments";Id), index);
                let v = (seed >> (index * 4)) as usize;
                send!(c,c"setPixelFormat:",usize=>pf as usize;());
                send!(c,c"setWriteMask:",usize=>v&15;());
                send!(c,c"setBlendingEnabled:",bool=>v&16!=0;());
                send!(c,c"setSourceRGBBlendFactor:",usize=>v%15;());
                send!(c,c"setDestinationRGBBlendFactor:",usize=>(v>>5)%15;());
                send!(c,c"setSourceAlphaBlendFactor:",usize=>(v>>9)%15;());
                send!(c,c"setDestinationAlphaBlendFactor:",usize=>(v>>13)%15;());
                send!(c,c"setRgbBlendOperation:",usize=>(v>>17)%5;());
                send!(c,c"setAlphaBlendOperation:",usize=>(v>>21)%5;());
                let reference = element(send!(a.0,c"colorAttachments";Id), index);
                let port = element(send!(b.0,c"colorAttachments";Id), index);
                ref_pso_col4(reference, c);
                pso_col4(port, c);
                assert_eq!(color(reference), color(port), "color {i}/{index}");
            }
            let pair = Pair {
                v: seed as u32,
                f: (seed >> 32) as u32,
            };
            let mut first = [0; 112];
            let mut second = [u64::MAX; 112];
            ref_pbase_key_of_sb(d, seed, pair, &mut first);
            pbase_key_of_sb(d, seed, pair, &mut second);
            assert_eq!(first, second, "base key {i}");
            let (mut a1, mut a2, mut b1, mut b2) = (0, 0, 0, 0);
            let a = ref_pso_desc_formats_valid(d, &mut a1, &mut a2);
            let b = pso_desc_formats_valid(d, &mut b1, &mut b2);
            assert_eq!((a, a1, a2), (b, b1, b2), "validation {i}");
        }
    }

    unsafe fn check_keys(vs: Id, fs: Id, i: u32, colors: &Formats) {
        unsafe {
            let depth = [0, 250, 252, 260][i as usize % 4];
            let stencil = [0, 253, 260, 261][i as usize / 4 % 4];
            let merged = (i & 1) as i32;
            let mut first = [0; 53];
            let mut second = [u64::MAX; 53];
            ref_pso_key_fill(
                &mut first,
                vs,
                fs,
                colors,
                depth,
                stencil,
                1 << (i % 3),
                merged,
            );
            pso_key_fill(
                &mut second,
                vs,
                fs,
                colors,
                depth,
                stencil,
                1 << (i % 3),
                merged,
            );
            assert_eq!(first, second, "descriptor key {i}");
            assert_eq!(
                ref_pso_off(&first, fs, merged),
                pso_off(&second, fs, merged),
                "flags {i}"
            );
            assert_eq!(
                ref_sb_checked_need3(vs, fs, vs),
                sb_checked_need3(vs, fs, vs),
                "count {i}"
            );
            assert_eq!(
                ref_sb_mask_for(vs, i as u8),
                sb_mask_for(vs, i as u8),
                "mask {i}"
            );
            let (border, mark, sparse) = ((i & 1) as i32, (i & 2) as i32, (i & 4) as i32);
            assert_eq!(
                ref_cps_off(fs, border, mark, sparse),
                cps_off(fs, border, mark, sparse),
                "compute {i}"
            );
            let mut a = [0; 200];
            let mut b = [0; 200];
            let n = 1 + i as usize % 199;
            let left = ref_pso_fout_hint(fs, colors, a.as_mut_ptr(), n);
            let right = feo_m4_hint(fs, colors, b.as_mut_ptr(), n);
            assert_eq!(CStr::from_ptr(left), CStr::from_ptr(right), "hint {i}");
        }
    }

    unsafe fn check_report(i: u32) {
        unsafe {
            let mut a = [0; 1600];
            let mut b = [0; 1600];
            ref_mtl_pso_line(a.as_mut_ptr(), a.len());
            mtl_pso_line(b.as_mut_ptr(), b.len());
            if i != 0 {
                assert_eq!(
                    CStr::from_ptr(a.as_ptr()),
                    CStr::from_ptr(b.as_ptr()),
                    "report {i}"
                );
            }
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn feo_test_matrix(vs: Id, fs: Id) {
        unsafe {
            check_report(0);
            let mut seed = 0x991a_3366_1289_aa01u64;
            for i in 0..512 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let pool = objc_autoreleasePoolPush();
                {
                    let d = Owned(
                        send!(objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr()),c"new";Id),
                    );
                    feo_test_set(i, seed, vs, fs, d.0);
                    let formats = [
                        0, 10, 13, 14, 70, 73, 74, 80, 90, 91, 103, 104, 112, 113, 114, 125,
                    ];
                    let colors =
                        core::array::from_fn(|j| formats[((seed >> (j * 4)) & 15) as usize]);
                    check_descriptor(d.0, seed, i, &colors);
                    check_keys(vs, fs, i, &colors);
                    check_report(i + 1);
                }
                objc_autoreleasePoolPop(pool);
            }
        }
    }
}
