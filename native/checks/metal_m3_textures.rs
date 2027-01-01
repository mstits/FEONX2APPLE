// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Built as a child of the standalone texture module by the comparison suite.
use super::*;
#[repr(C)]
#[derive(Clone, Copy)]
struct Shape {
    kind: usize,
    length: usize,
    mips: usize,
}

unsafe extern "C" {
    fn ref_class(pixel: usize) -> i32;
    fn ref_channels(
        r: *const Entry,
        pixel: usize,
        linear: i32,
        sw: *mut [u8; 4],
        format: *mut u32,
    ) -> i32;
    fn ref_warm(frame: u64, frames: u64, out: *mut [u64; 4]);
    fn ref_range(r: *const Entry, shape: Shape, shift: usize, out: *mut [usize; 5]) -> Id;
    fn ref_sampler(input: *const Sampler, rectangle: i32, candidate: Id) -> i32;
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

struct Random(u64);
impl Random {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((self.0 >> 32) as usize) % n
    }
}
#[test]
fn pinned_views() {
    let mut rng = Random(15197);
    let mut r: Entry = unsafe { core::mem::zeroed() };
    for i in 0..16_384 {
        r.tex.format = rng.next(192) as i32;
        r.tex.bits = rng.next(4) as u8;
        r.tex.swizzle = rng.next(4096) as u16;
        r.has_view = rng.next(2) as i32;
        r.params = View {
            flags: rng.next(256) as u8,
            format: rng.next(192) as u16,
            swizzle: core::array::from_fn(|_| rng.next(10) as u8),
            ..View::default()
        };
        let base = [250, 252, 260, 53, 103, 40, 42, 73][i % 8];
        let direct = rng.next(2) as i32;
        let (mut a, mut b) = ([0; 4], [0; 4]);
        let (mut pa, mut pb) = (0, 0);
        unsafe {
            let expected = ref_channels(&r, base, direct, &mut a, &mut pa);
            let result = treg_swizzle(&r, base, direct, &mut b, &mut pb);
            assert_eq!((expected, a, pa), (result, b, pb));
            assert_eq!(ref_class(i % 300), feo_texture_class(i % 300));
        }
        let shape = Shape {
            kind: rng.next(10),
            length: 1 + rng.next(42),
            mips: 1 + rng.next(12),
        };
        let shift = rng.next(9);
        // D2, array, 3D, MS, cube, cube-array, and an unmapped target.
        let (target, kind) = [
            (1, D2),
            (4, ARRAY),
            (2, D3),
            (5, MS),
            (8, CUBE),
            (9, CUBES),
            (10, shape.kind),
        ][rng.next(7)];
        r.tex.target = target;
        r.has_view = 1;
        let v = View {
            flags: rng.next(4) as u8,
            level: rng.next(20) as u8,
            levels: rng.next(14) as u8,
            layer: rng.next(50) as u16,
            layers: [0, 1, 2, 3, 6, 12, 36, 255][rng.next(8)],
            ..View::default()
        };
        r.params = v;
        let mut expected = [0; 5];
        let ok = !unsafe { ref_range(&r, shape, shift, &mut expected) }.is_null();
        let actual = mip_range(v, shift, shape.mips).ok().and_then(|m| {
            layer_range(v, shape.kind, kind, face_count(shape.kind, shape.length))
                .ok()
                .map(|layers| {
                    [
                        m.start,
                        m.len,
                        layers.slices.start,
                        layers.slices.len,
                        layers.kind,
                    ]
                })
        });
        assert_eq!(actual, ok.then_some(expected));
    }
}

#[test]
fn pinned_sampler_descriptors() {
    let mut rng = Random(121);
    for n in 0..4096 {
        let rect = n % 2 == 0;
        let sampler = Sampler {
            min: rng.next(6) as u8,
            mag: rng.next(2) as u8,
            wrap: core::array::from_fn(|_| rng.next(8) as u8),
            compare: rng.next(2) as u8,
            function: 1 + rng.next(8) as u8,
            reduction: rng.next(3) as u8,
            low: rng.next(24) as f32 * 0.5 - 2.0,
            high: rng.next(40) as f32 * 0.5 - 2.0,
            bias: rng.next(100) as f32 * 0.5 - 25.0,
            anisotropy: rng.next(24) as f32,
            border: core::array::from_fn(|_| rng.next(8) as f32 / 7.0),
        };
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let (mut primary, mut twin, mut weights) = (0, 0, [0.0; 4]);
            nvn_border(
                sampler.border.as_ptr(),
                sampler.wrap.as_ptr(),
                sampler.reduction.into(),
                &mut primary,
                &mut twin,
                weights.as_mut_ptr(),
            );
            let candidate = sampler.descriptor(
                rect,
                if rect {
                    1
                } else {
                    anisotropy(sampler.anisotropy)
                },
                primary,
            );
            assert_eq!(
                ref_sampler(&sampler, rect.into(), candidate.0),
                1,
                "{sampler:?}, rect={rect}"
            );
            drop(candidate);
            objc_autoreleasePoolPop(pool);
        }
    }
}

#[test]
fn pinned_mark_windows() {
    let mut rng = Random(103);
    let (mut streak, mut last, mut cooldown) = (0, 0, 0);
    let until = AtomicU64::new(2);
    let mut frame = 0;
    for _ in 0..8192 {
        frame += rng.next(3) as u64;
        let span = rng.next(10) as u64;
        let mut expected = [0; 4];
        unsafe {
            ref_warm(frame, span, &mut expected);
            feo_texture_warm(frame, span, &mut streak, &mut last, &mut cooldown, &until);
        }
        assert_eq!(expected, [until.load(Relaxed), streak, last, cooldown]);
    }
}
