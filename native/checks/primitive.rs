//! Differential checks for indexed draws, topology conversion and compact maps.
mod parity;
use parity::Rng;
use std::{
    ptr::{null, null_mut},
    time::Instant,
};

const TRIALS: usize = 200;
const MAX: usize = 512;
const CAP: usize = MAX * 4 + 8;
type In = *const u32;
type Out = *mut u32;
parity::paired! {
    fn nvn_quad_strip_triangles(count:usize) -> usize;
    fn nvn_quad_strip_emit(out:Out, a:u32, b:u32, c:u32, d:u32);
    fn nvn_geo_capture_runs(ids:In, count:usize) -> usize;
    fn nvn_geo_compact_map(map:In, words:usize, lo:u32, ids:In, n:usize, out:Out) -> i32;
    fn nvn_geo_topology(prim:i32) -> i32;
    fn nvn_geo_width(topology:i32) -> i32;
    fn nvn_geo_assemble(prim:i32, src:In, n:usize, restart:i32, index:u32, out:Out, capacity:usize) -> usize;
    fn nvn_expand_primitive(out:Out, src:*const u8, n:u32, bytes:u32, prim:u32, restart:i32, index:u32) -> u32;
}

fn trial(pass: usize, rng: &mut Rng) {
    let n = if pass < 12 {
        pass
    } else {
        rng.word() as usize % MAX
    };
    let marker = (pass % 31) as u32;
    let mut input = [0; MAX];
    let mut ids = [0; MAX];
    let mut map = [0; MAX];
    for i in 0..n {
        input[i] = if rng.word().is_multiple_of(6) {
            marker
        } else {
            rng.word()
        };
        ids[i] = (2 * i + i / 17) as u32;
    }
    for slot in &mut map[..n] {
        *slot = ids[rng.word() as usize % n].wrapping_sub(marker);
    }
    if n > 0 && pass.is_multiple_of(3) {
        map[n / 2] = u32::MAX - marker;
    }
    let mut a = [0x5555_5555; CAP];
    let mut b = a;
    let src = input.as_ptr();
    let ids = ids.as_ptr();
    // SAFETY: every source has n entries. Output arrays cover four words
    // per index plus sentinel space. Null destinations request a count only.
    unsafe {
        assert_eq!(
            native::nvn_quad_strip_triangles(n),
            reference::nvn_quad_strip_triangles(n)
        );
        native::nvn_quad_strip_emit(a.as_mut_ptr(), 1, 3, 7, 11);
        reference::nvn_quad_strip_emit(b.as_mut_ptr(), 1, 3, 7, 11);
        assert_eq!(a, b);
        assert_eq!(
            native::nvn_geo_capture_runs(ids, n),
            reference::nvn_geo_capture_runs(ids, n)
        );
        assert_eq!(
            native::nvn_geo_compact_map(map.as_ptr(), n, marker, ids, n, a.as_mut_ptr()),
            reference::nvn_geo_compact_map(map.as_ptr(), n, marker, ids, n, b.as_mut_ptr())
        );
        assert_eq!(a, b);
        for restart in 0..=1 {
            for prim in -1..=13 {
                assert_eq!(
                    native::nvn_geo_topology(prim),
                    reference::nvn_geo_topology(prim)
                );
                assert_eq!(native::nvn_geo_width(prim), reference::nvn_geo_width(prim));
                let expected =
                    reference::nvn_geo_assemble(prim, src, n, restart, marker, null_mut(), 0);
                assert_eq!(
                    native::nvn_geo_assemble(prim, src, n, restart, marker, null_mut(), 0),
                    expected
                );
                if expected != 0 && expected != usize::MAX {
                    assert!(expected <= CAP);
                    a.fill(0xaaaa_aaaa);
                    b.fill(0xaaaa_aaaa);
                    assert_eq!(
                        native::nvn_geo_assemble(
                            prim,
                            src,
                            n,
                            restart,
                            marker,
                            a.as_mut_ptr(),
                            expected - 1
                        ),
                        usize::MAX
                    );
                    assert_eq!(a, b, "short destination modified on pass {pass}");
                }
                assert_eq!(
                    native::nvn_geo_assemble(prim, src, n, restart, marker, a.as_mut_ptr(), CAP),
                    expected
                );
                assert_eq!(
                    reference::nvn_geo_assemble(prim, src, n, restart, marker, b.as_mut_ptr(), CAP),
                    expected
                );
                assert_eq!(a, b, "assembly pass {pass} primitive {prim}");
            }
            for bytes in [0usize, 1, 2, 4] {
                let mut raw = [0u8; 4 * MAX + 1];
                let indices = if bytes == 0 {
                    null()
                } else {
                    // Start at byte one to exercise unaligned index buffers.
                    for (dst, num) in raw[1..].chunks_exact_mut(bytes).zip(&input[..n]) {
                        dst.copy_from_slice(&num.to_ne_bytes()[..bytes]);
                    }
                    raw[1..].as_ptr()
                };
                for prim in 4..=8 {
                    a.fill(0x2121_2121);
                    b.fill(0x2121_2121);
                    assert_eq!(
                        native::nvn_expand_primitive(
                            a.as_mut_ptr(),
                            indices,
                            n as u32,
                            bytes as u32,
                            prim,
                            restart,
                            marker
                        ),
                        reference::nvn_expand_primitive(
                            b.as_mut_ptr(),
                            indices,
                            n as u32,
                            bytes as u32,
                            prim,
                            restart,
                            marker
                        )
                    );
                    assert_eq!(a, b, "expansion pass {pass} primitive {prim} width {bytes}");
                }
            }
        }
    }
}

fn main() {
    let mut rng = Rng(45273);
    for pass in 0..TRIALS {
        trial(pass, &mut rng);
    }
    // The Rust ABI explicitly rejects invalid source spans before reading.
    unsafe {
        assert_eq!(
            native::nvn_geo_assemble(6, null(), usize::MAX, 0, 0, null_mut(), 0),
            usize::MAX
        );
        assert_eq!(
            native::nvn_geo_assemble(7, null(), 123, 1, 0, null_mut(), 0),
            usize::MAX
        );
    }
    println!("200 passes, 6000 geometry draws, 8000 expansions and 200 compact maps matched");

    const N: usize = 8192;
    const ROUNDS: usize = 7;
    let input: Vec<_> = (0..N)
        .map(|i| if i % 127 == 0 { u32::MAX } else { rng.word() })
        .collect();
    let mut buffers = [vec![0; 4 * N], vec![0; 4 * N]];
    let mut times = [[0.0; ROUNDS]; 2];
    let variants = [reference::nvn_geo_assemble, native::nvn_geo_assemble];
    for round in 0..ROUNDS {
        for j in 0..2 {
            let k = (round + j) % 2;
            let out = buffers[k].as_mut_ptr();
            let start = Instant::now();
            for i in 0..TRIALS {
                let prim = [2, 3, 5, 6, 7, 8, 11][i % 7];
                // SAFETY: disjoint input and output slices have N and 4*N elements.
                let n = unsafe {
                    variants[k](
                        prim,
                        input.as_ptr(),
                        N,
                        (i % 2) as i32,
                        u32::MAX,
                        out,
                        4 * N,
                    )
                };
                assert!(n <= 4 * N);
            }
            times[k][round] = start.elapsed().as_secs_f64() * 1e3;
        }
        assert_eq!(buffers[0], buffers[1]);
    }
    for pair in &mut times {
        pair.sort_unstable_by(f64::total_cmp);
    }
    let [c, rust] = times.map(|v| v[ROUNDS / 2]);
    println!(
        "{ROUNDS} pairs of {TRIALS} draws ({N} indices each), median C {c:.2} ms, Rust {rust:.2} ms ({:.2}x)",
        c / rust
    );
}
