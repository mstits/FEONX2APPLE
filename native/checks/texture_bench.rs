//! CPU stand-in gathers with alternating order, independent outputs and guard bytes.
#[path = "../layout.rs"]
mod layout;
mod parity;
#[path = "../texture.rs"]
mod texture;

use layout::{TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_layout};
use parity::Rng;
use std::{hint::black_box, time::Instant};

type Pick =
    unsafe extern "C" fn(*const TexDesc, u32, u32, *const u8, u32, *mut u8, u32, u32) -> i32;
parity::paired! {
    fn nvn_deswizzle_pick(d:*const TexDesc,level:u32,layer:u32,src:*const u8,step:u32,dst:*mut u8,nx:u32,ny:u32) -> i32;
}
unsafe extern "C" {
    fn old_nvn_deswizzle_pick(
        d: *const TexDesc,
        level: u32,
        layer: u32,
        src: *const u8,
        step: u32,
        dst: *mut u8,
        nx: u32,
        ny: u32,
    ) -> i32;
}

const PAIRS: usize = 256;
const WARMUP: usize = 12;

fn median(mut samples: [f64; PAIRS]) -> f64 {
    samples.sort_unstable_by(f64::total_cmp);
    (samples[PAIRS / 2 - 1] + samples[PAIRS / 2]) * 0.5
}

fn trial(base: Pick, format: i32, width: u32, height: u32, rotate: bool) {
    let mut d = TexDesc {
        target: 1,
        format,
        width,
        height,
        levels: 1,
        ..Default::default()
    };
    let mut layout = TexLayout::default();
    unsafe { nvn_tex_layout(&d, &mut layout) };
    let fmt = g_nvn_fmt_lut[format as usize];
    let bx = width.div_ceil(fmt.bw.into());
    let by = height.div_ceil(fmt.bh.into());
    // Match the host's per-layer limit of 4 KiB for a sampled stand-in.
    let mut step = 2;
    while (bx / step).max(1) * (by / step).max(1) * layout.bpb > 4096 {
        step += 1;
    }
    let (nx, ny) = ((bx / step).max(1), (by / step).max(1));
    let span = (nx * ny * layout.bpb) as usize + 64;
    let stride = layout.size as usize;
    let (images, calls) = if rotate {
        ((24 * 1024 * 1024 / stride).max(4), 32)
    } else {
        (1, 64)
    };
    let mut src = vec![0u8; stride * images + 32];
    let mut rng = Rng(1234567);
    for word in src.as_chunks_mut::<4>().0 {
        *word = rng.word().to_ne_bytes();
    }
    let mut dst = [vec![0; span * calls], vec![0; span * calls]];
    let variants = black_box([base, native::nvn_deswizzle_pick]);
    let mut samples = [[0.0; PAIRS]; 2];
    let mut ratios = [0.0; PAIRS];
    for i in 0..PAIRS + WARMUP {
        // Visit every pair of source and destination alignments modulo 16.
        let offsets = (73 * i + 43) & 255;
        let first = rng.word() as usize % images;
        d.gob_order = (rng.word() & 1) as u16;
        dst[0].fill(0xcd);
        dst[1].fill(0xcd);
        for k in [i % 2, 1 - i % 2] {
            let out = dst[k][offsets >> 4..].as_mut_ptr();
            let start = Instant::now();
            for j in 0..calls {
                let input = src[(first + j) % images * stride + (offsets & 15)..].as_ptr();
                // SAFETY: each source has a full level and each call writes
                // one packed grid inside a distinct padded destination span.
                let rc = unsafe { variants[k](&d, 0, 0, input, step, out.add(j * span), nx, ny) };
                assert_eq!(rc, 0);
            }
            if i >= WARMUP {
                samples[k][i - WARMUP] = start.elapsed().as_secs_f64() * 1e9 / calls as f64;
            }
        }
        assert!(dst[0] == dst[1], "sampling mismatch on {d:?} pair {i}");
        if let Some(p) = i.checked_sub(WARMUP) {
            ratios[p] = samples[0][p] / samples[1][p];
        }
    }
    let mode = if rotate { "rotating" } else { "reused" };
    let [before, after] = samples.map(median);
    println!(
        "{mode} format {format:#x} {width}x{height} to {nx}x{ny} blocks, median {before:.1} -> {after:.1} ns, paired {:.3}x",
        median(ratios)
    );
}

fn main() {
    for (name, base) in [
        ("Rust 627a5697", old_nvn_deswizzle_pick as Pick),
        ("pinned C", reference::nvn_deswizzle_pick),
    ] {
        println!("Stand-in sampling, {name} vs current Rust, {PAIRS} pairs per case");
        for (f, w, h) in [
            (0x4b, 256, 256),
            (0x4f, 512, 512),
            (0x4d, 256, 256),
            (0x4d, 512, 512),
            (0x4d, 1024, 1024),
            (0x4e, 1920, 1080),
            (0x41, 512, 512),
            (0x41, 1024, 1024),
            (0x25, 128, 128),
            (0x25, 256, 256),
            (0x25, 512, 512),
            (0x25, 1024, 1024),
            (5, 256, 256),
            (1, 512, 512),
            (0x25, 253, 129),
            (0x25, 2048, 4),
            (0x25, 8, 2048),
            (0x25, 1, 2048),
            (0x4e, 47, 53),
            (0x4e, 512, 1024),
        ] {
            trial(base, f, w, h, false);
            if matches!((f, w), (0x4b | 0x4d | 0x4f, _) | (0x25, 256 | 512)) {
                trial(base, f, w, h, true);
            }
        }
    }
}
