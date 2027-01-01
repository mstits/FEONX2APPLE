// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
use super::*;
use std::ffi::CString;

unsafe extern "C" {
    fn pin_block(format: usize) -> usize;
    fn pin_integer(format: usize) -> i32;
    fn pin_cap(size: u64, env: *const c_char) -> u32;
    fn pin_access(
        list: *const Binding,
        count: i32,
        ubo: *const Bound,
        ssbo: *const Bound,
        extent: *const u32,
        read_only: u32,
        indirect: u64,
        out: *mut [u64; 3],
    ) -> i32;
}

#[test]
fn format_tables_match_driver() {
    for pf in 0..512 {
        unsafe {
            assert_eq!(
                feo_m7_dispatch_block_bytes(pf),
                pin_block(pf),
                "block size {pf}"
            );
            assert_eq!(
                feo_m7_dispatch_integer_depth(pf),
                pin_integer(pf),
                "channel type {pf}"
            );
        }
    }
}

#[test]
fn cap_matches_driver_and_rotation_respects_pressure() {
    let cases = [
        "",
        "0",
        "00",
        "-1",
        "-199",
        "1024",
        "54x",
        "999999999999999999999999",
        "4294967296",
        "+48",
        "  123",
        "16 ",
        "abc",
    ];
    for n in 0..1024 {
        let bytes = match n % 8 {
            0 => 0,
            1 => (6u64 << 30) - 1,
            2 => 6u64 << 30,
            _ => (n as u64) << 25,
        };
        let value = if n % 2 == 0 {
            cases[(n / 2) % cases.len()].to_owned()
        } else {
            (n * 757).to_string()
        };
        let value = CString::new(value).unwrap();
        let env = if n % 17 == 0 {
            ptr::null()
        } else {
            value.as_ptr()
        };
        unsafe {
            assert_eq!(pso_cache_cap_for(bytes, env), pin_cap(bytes, env));
        }
        let cap = n as u32 + 2;
        let mut last = 500;
        assert_eq!(
            rotation(
                cap,
                false,
                0,
                [cap, 0, 0, 0, 0],
                &mut last,
                || unreachable!()
            ),
            Rotation::Idle
        );
        assert_eq!(
            rotation(cap, false, 0, [0, 0, cap, 0, 0], &mut last, || 700),
            Rotation::Idle
        );
        assert_eq!(
            rotation(cap, false, 0, [0, 0, cap, cap, 0], &mut last, || 800),
            Rotation::Rotate
        );
        assert_eq!(last, 800);
        assert_eq!(
            rotation(cap, true, 1, [0; 5], &mut last, || unreachable!()),
            Rotation::Drain
        );
        assert_eq!(
            rotation(cap, true, 0, [0, 0, 0, 0, cap / 2], &mut last, || 900),
            Rotation::Rotate
        );
        assert_eq!(last, 900);
    }
}

struct Random(u64);
impl Random {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 23) as usize % n
    }
}

#[test]
fn reflected_dispatch_addresses_match_driver() {
    let mut rng = Random(42);
    for n in 0..4096 {
        let mut slots = || -> [Bound; 16] {
            core::array::from_fn(|_| Bound {
                slot: MaybeUninit::uninit(),
                address: match rng.next(31) {
                    0 => 0,
                    1 => u64::MAX - 5,
                    2 => 0x8100,
                    _ => 0x1000 + 64 * rng.next(64) as u64,
                },
                size: rng.next(1000) as u64,
            })
        };
        let u = slots();
        let s = slots();
        let extent: [u32; 16] = core::array::from_fn(|_| rng.next(128) as u32);
        let extent = if n % 3 == 0 {
            ptr::null()
        } else {
            extent.as_ptr()
        };
        let count = rng.next(32);
        let list: Vec<_> = (0..count)
            .map(|_| Binding {
                kind: if n % 7 == 0 {
                    rng.next(48) as u8
                } else {
                    [1, 6, 6, 12, 2, 7, 8, 9, 10, 11, 26, 32, 34, 35][rng.next(14)]
                },
                write: rng.next(2) as u8,
                reg: rng.next(if n % 2 == 0 { 20 } else { 16 }) as u16,
                unused: MaybeUninit::uninit(),
                tail: MaybeUninit::uninit(),
            })
            .collect();
        let bindings = StageBindings {
            list: list.as_ptr(),
            ubo: u.as_ptr(),
            ssbo: s.as_ptr(),
            count: count as i32,
            slot: 5,
            stage: 5,
            read_only: rng.next(65536) as u32,
            unknown: 0,
            dynamic: 0,
        };
        let ind = match n % 5 {
            0 => 0,
            1 => 0x8100,
            _ => 0x2000,
        };
        let mut out = [[0u64; 3]; 64];
        let expected = unsafe {
            pin_access(
                bindings.list,
                bindings.count,
                bindings.ubo,
                bindings.ssbo,
                extent,
                bindings.read_only,
                ind,
                out.as_mut_ptr(),
            )
        };
        let mut access = Access::new();
        let valid = unsafe { access.collect(&bindings, extent, ind).is_some() };
        assert_eq!(valid, expected >= 0, "case {n}");
        if valid {
            assert_eq!(access.n, expected as usize);
            for (actual, want) in access.spans().iter().zip(out) {
                assert_eq!(
                    [actual.lo, actual.hi, actual.write as u64],
                    want,
                    "case {n}"
                );
            }
        }
    }
}

#[test]
fn staging_round_trip_preserves_guest_padding() {
    let mut rng = Random(98765);
    for _ in 0..2048 {
        let unit = 1 << rng.next(5);
        let bytes = (1 + rng.next(32)) * unit;
        let (rows, slices) = (1 + rng.next(16), 1 + rng.next(5));
        let block = Blocks {
            bytes,
            rows,
            slices,
            x: 0,
            y: 0,
            unit,
        };
        let row = bytes + rng.next(9);
        let pitch = Pitch {
            row,
            image: row * rows + rng.next(33),
        };
        let offset = rng.next(64);
        for upload in [false, true] {
            let staged = block.staging(upload, offset, pitch, unit);
            let aligned =
                offset % unit == 0 && row % unit == 0 && (slices == 1 || pitch.image % unit == 0);
            assert_eq!(staged.is_none(), aligned);
            let Some((arena, mode)) = staged else {
                continue;
            };
            assert_eq!(arena.row % unit, 0);
            assert_eq!(arena.image % unit, 0);
            let mut map = vec![usize::MAX; arena.image * slices];
            block.spans(pitch, arena, mode, |g, a, n| {
                assert!(g + n <= pitch.image * slices);
                for (i, k) in map[a..a + n].iter_mut().enumerate() {
                    *k = g + i;
                }
            });
            for z in 0..slices {
                for y in 0..rows {
                    let start = z * arena.image + y * arena.row;
                    for (x, &guest) in map[start..start + bytes].iter().enumerate() {
                        assert_eq!(guest, z * pitch.image + y * pitch.row + x);
                    }
                }
            }
        }
    }
}

#[test]
fn depth_layout_and_draw_bounds() {
    for w in 1..1025 {
        let pitch = Pitch {
            row: w * 4,
            image: w * 4 * 3,
        };
        let (d, s) = depth_plan(Size(w, 3, 2), 1, 3, pitch).unwrap();
        assert!(d.row >= pitch.row && s.row >= w);
        assert_eq!(d.row % 256, 0);
        assert_eq!(s.row % 256, 0);
        assert!(depth_plan(Size(w, 3, 2), 2, 3, pitch).is_none());
        assert!(
            depth_plan(
                Size(w, 3, 2),
                1,
                3,
                Pitch {
                    image: pitch.image - 1,
                    ..pitch
                }
            )
            .is_none()
        );
        let rect = draw_scissor(
            [w as f32 + 0.5, 9., 0., 1.],
            Some(&[0, 3, 1024, 3]),
            1024,
            9,
        );
        assert_eq!(rect, Some(Scissor(0, 3, w, 3)));
        let source = Region {
            x: 10,
            y: 11,
            width: w as i32,
            height: 4,
            ..Region::default()
        };
        let dest = Region {
            width: 2 * w as i32,
            height: 2,
            ..Region::default()
        };
        let p = parameters(source, dest, CLAMP | MIRROR_X, 2048, 16);
        assert_eq!(
            p,
            [
                10. + w as f32,
                11.,
                -0.5,
                2.,
                0.,
                0.,
                2048.,
                16.,
                10.5,
                11.5,
                9.5 + w as f32,
                14.5
            ]
        );
        assert_eq!(allowed_copy(source, dest, EDGE, 70, 70), None);
        assert_eq!(allowed_copy(source, dest, 0, 260, 260), Some(true));
        assert_eq!(spill_groups([w as u32, 0, 2]), 1);
        assert_eq!(spill_groups([w as u32, 3, 2]), w as u64 * 6);
    }
}
