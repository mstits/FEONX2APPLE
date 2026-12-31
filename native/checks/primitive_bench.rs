//! Baseline and candidate Rust NVN primitive assembly, same input, alternating run order.
use std::{hint::black_box, time::Instant};
type Input = *const u32;
type Output = *mut u32;
unsafe extern "C" {
    fn nvn_geo_assemble(
        prim: i32,
        src: Input,
        n: usize,
        restart: i32,
        index: u32,
        out: Output,
        capacity: usize,
    ) -> usize;
    fn candidate_nvn_geo_assemble(
        prim: i32,
        src: Input,
        n: usize,
        restart: i32,
        index: u32,
        out: Output,
        capacity: usize,
    ) -> usize;
    fn nvn_expand_primitive(
        out: Output,
        src: *const u8,
        n: u32,
        bytes: u32,
        prim: u32,
        restart: i32,
        index: u32,
    ) -> u32;
    fn candidate_nvn_expand_primitive(
        out: Output,
        src: *const u8,
        n: u32,
        bytes: u32,
        prim: u32,
        restart: i32,
        index: u32,
    ) -> u32;
}
fn random(x: &mut u32) -> u32 {
    *x ^= *x << 13;
    *x ^= *x >> 17;
    *x ^= *x << 5;
    *x
}
fn median(x: &mut [f64]) -> f64 {
    x.sort_unstable_by(f64::total_cmp);
    let m = x.len() / 2;
    if x.len().is_multiple_of(2) {
        (x[m - 1] + x[m]) * 0.5
    } else {
        x[m]
    }
}
fn sample(layout: u32, spacing: usize, n: usize, rounds: usize) {
    let mut seed = 120994;
    let geo = black_box([nvn_geo_assemble, candidate_nvn_geo_assemble]);
    let expand = black_box([nvn_expand_primitive, candidate_nvn_expand_primitive]);
    let mut src = vec![0u8; n * 4 + 4];
    let mut out = [vec![0u32; n * 4 + 8], vec![0u32; n * 4 + 8]];
    let mut times = [Vec::new(), Vec::new()];
    let mut ratios = Vec::new();
    let mut wins = 0;
    let mut sum = 0;
    let bytes = if layout == 0 { 4 } else { layout };
    let restart = i32::from(spacing != 0);
    let marker = u32::MAX >> (32 - bytes * 8);
    let iters = 32768usize.div_ceil(n);
    for i in 0..rounds + 12 {
        let start_at = random(&mut seed) as usize;
        let offset = i % 4;
        let data = &mut src[offset..][..n * bytes as usize];
        for (j, slot) in data.chunks_exact_mut(bytes as usize).enumerate() {
            let is_stop = if spacing == 1 {
                random(&mut seed).is_multiple_of(64)
            } else {
                spacing > 0 && (start_at + j).is_multiple_of(spacing)
            };
            let value = if is_stop {
                marker
            } else {
                random(&mut seed) & (marker >> 1)
            };
            slot.copy_from_slice(&value.to_ne_bytes()[..bytes as usize]);
        }
        out[0].fill(0xcdcdcdcd);
        out[1].fill(0xcdcdcdcd);
        let prim = [2, 3, 5, 6, 7, 8, 11][i % 7];
        let cap = n * 4;
        // Both functions read exactly n possibly unaligned indices and
        // write up to four words per input. Compare guards as well as data.
        let mut elapsed = [0.0; 2];
        let mut size = [0; 2];
        for j in 0..2 {
            let k = (i + j) % 2;
            let p = out[k].as_mut_ptr();
            let start = Instant::now();
            for _ in 0..iters {
                size[k] = unsafe {
                    match layout {
                        0 => geo[k](prim, data.as_ptr().cast(), n, restart, u32::MAX, p, cap),
                        _ => expand[k](p, data.as_ptr(), n as u32, bytes, 4, restart, marker)
                            as usize,
                    }
                };
            }
            elapsed[k] = start.elapsed().as_secs_f64() * 1.0e6 / iters as f64;
        }
        assert!(size[0] == size[1] && size[0] <= cap && out[0] == out[1]);
        sum += size[0];
        if i >= 12 {
            times[0].push(elapsed[0]);
            times[1].push(elapsed[1]);
            ratios.push(elapsed[0] / elapsed[1]);
            wins += usize::from(elapsed[0] > elapsed[1]);
        }
    }
    println!(
        "layout{layout} gap {spacing:5} n{n} median {:.3} -> {:.3} us, paired {:.3}x ({wins}/{rounds}) words{sum}",
        median(&mut times[0]),
        median(&mut times[1]),
        median(&mut ratios)
    );
}
fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|x| x.parse().ok())
        .unwrap_or(224);
    println!("layout0 = geometry, layout1/2/4 = indexed triangle expansion in bytes");
    println!("gap 0 = restart off, gap 1 = random 1 in 64, other gaps = periodic markers");
    for layout in [0, 1, 2, 4] {
        for spacing in [0, 65536, 127, 1, 32, 16, 8, 4] {
            sample(layout, spacing, 8192, rounds);
        }
    }
}
