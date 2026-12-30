//! Verify the pinned texture descriptor ABI, format table and every mip query.
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
mod parity;
use layout::{Fmt, TexDesc, TexLayout, g_nvn_fmt_lut};
use parity::Rng;
use std::{hint::black_box, time::Instant};

type Desc = *const TexDesc;
type Out = *mut u32;
unsafe extern "C" {
    static ref_g_nvn_fmt_lut: [Fmt; 256];
}
parity::paired! {
    fn nvn_tex_layout(d:Desc,out:*mut TexLayout);
    fn nvn_tex_data_size(l:*const TexLayout) -> u64;
    fn nvn_tex_storage_class(d:Desc,generation:i32) -> i32;
    fn nvn_tex_level_gobs(d:Desc,level:u32) -> u32;
    fn nvn_tex_level_offset(d:Desc,level:u32) -> u64;
    fn nvn_tex_level_tiles(d:Desc,level:u32,h:Out,z:Out);
    fn nvn_tex_sparse_tiles(d:Desc,w:Out,h:Out,z:Out) -> i32;
    fn nvn_tbuf_rows(n:u64,bpb:u32,align:u32,w:Out,h:Out,row:Out) -> i32;
}

fn pick(rng: &mut Rng, input: &[i32]) -> i32 {
    input[rng.word() as usize % input.len()]
}

fn descriptor(i: u32, rng: &mut Rng) -> TexDesc {
    let mut d = TexDesc {
        target: (rng.word() % 11) as i32,
        format: (i % 260) as i32 - 2,
        flags: pick(
            rng,
            &[
                0, 4, 8, 16, 0x20, 0x28, 0x40, 0x44, 0x200, 0x2000, 0x2200, 0x208,
            ],
        ),
        samples: pick(rng, &[0, 1, 2, 4, 8]),
        width: rng.word() % 16385,
        height: rng.word() % 8193,
        depth: rng.word() % 513,
        levels: rng.word() % 16,
        gob_order: (i & 1) as u16,
        ..TexDesc::default()
    };
    if i.is_multiple_of(3) {
        d.pkg_layout = 1 + (rng.word() & 0xfff) as u16
    }
    if i.is_multiple_of(5) {
        d.stride = rng.word() % 32768
    }
    if i.is_multiple_of(7) {
        d.height = 0
    }
    if i.is_multiple_of(11) {
        d.depth = 0
    }
    if i.is_multiple_of(17) {
        d.width = 0
    }
    d
}

fn check(i: u32, rng: &mut Rng) {
    let d = descriptor(i, rng);
    let (mut a, mut b) = (TexLayout::default(), TexLayout::default());
    let fields = |l: TexLayout| {
        (
            l.size,
            l.layer_size,
            l.align,
            l.layers,
            l.bpb,
            l.tile_h,
            l.tile_d,
        )
    };
    let (mut w, mut h, mut z) = (0, 0, 0);
    let (mut rw, mut rh, mut rz) = (0, 0, 0);
    // SAFETY: all pointers refer to independent live inputs and output fields.
    // Sizes and shifts are restricted to the C reference's defined domain.
    unsafe {
        native::nvn_tex_layout(&d, &mut a);
        reference::nvn_tex_layout(&d, &mut b);
        assert_eq!(fields(a), fields(b), "trial {i}, {d:?}");
        assert_eq!(
            native::nvn_tex_data_size(&a),
            reference::nvn_tex_data_size(&b)
        );
        for generation in 0..=1 {
            assert_eq!(
                native::nvn_tex_storage_class(&d, generation),
                reference::nvn_tex_storage_class(&d, generation)
            );
        }
        assert_eq!(
            native::nvn_tex_sparse_tiles(&d, &mut w, &mut h, &mut z),
            reference::nvn_tex_sparse_tiles(&d, &mut rw, &mut rh, &mut rz)
        );
        assert_eq!((w, h, z), (rw, rh, rz), "sparse trial {i}");
        for level in 0..=d.levels {
            assert_eq!(
                native::nvn_tex_level_gobs(&d, level),
                reference::nvn_tex_level_gobs(&d, level)
            );
            assert_eq!(
                native::nvn_tex_level_offset(&d, level),
                reference::nvn_tex_level_offset(&d, level)
            );
            native::nvn_tex_level_tiles(&d, level, &mut w, &mut h);
            reference::nvn_tex_level_tiles(&d, level, &mut rw, &mut rh);
            assert_eq!((w, h), (rw, rh), "trial {i} level {level}");
        }
        let n = u64::from(rng.word());
        let align = rng.word() % 257;
        assert_eq!(
            native::nvn_tbuf_rows(n, a.bpb, align, &mut w, &mut h, &mut z),
            reference::nvn_tbuf_rows(n, b.bpb, align, &mut rw, &mut rh, &mut rz)
        );
        assert_eq!((w, h, z), (rw, rh, rz), "row plan {i}");
    }
}

const REPEATS: usize = 200;
const PAIRS: usize = 9;
fn measure(inputs: &[TexDesc], which: usize, query: bool) -> (u64, f64) {
    // Use the same indirect dispatch for both variants. Passing the function
    // pointers through black_box prevents inlining only one of the two.
    let layout = black_box([reference::nvn_tex_layout, native::nvn_tex_layout][which]);
    let tiles = black_box([reference::nvn_tex_level_tiles, native::nvn_tex_level_tiles][which]);
    let gobs = black_box([reference::nvn_tex_level_gobs, native::nvn_tex_level_gobs][which]);
    let offset = black_box(
        [
            reference::nvn_tex_level_offset,
            native::nvn_tex_level_offset,
        ][which],
    );
    let mut sum = 0u64;
    let start = Instant::now();
    for pass in 0..REPEATS {
        for (i, d) in inputs.iter().enumerate() {
            let mut value = TexLayout::default();
            let level = (pass + i) as u32 % d.levels;
            let (mut h, mut z) = (0, 0);
            // SAFETY: each descriptor has nonzero levels. The result slots are local.
            unsafe {
                layout(d, &mut value);
                if query {
                    tiles(d, level, &mut h, &mut z);
                    sum = sum
                        .wrapping_add(u64::from(h + z + gobs(d, level)))
                        .wrapping_add(offset(d, level));
                }
            }
            sum = sum.wrapping_add(value.size);
        }
    }
    (
        black_box(sum),
        start.elapsed().as_secs_f64() * 1e9 / (inputs.len() * REPEATS) as f64,
    )
}

fn benchmark(inputs: &[TexDesc], query: bool) {
    let mut times = [[0.0; PAIRS]; 2];
    for i in 0..PAIRS {
        let (first, a) = measure(inputs, i % 2, query);
        let (second, b) = measure(inputs, 1 - i % 2, query);
        assert_eq!(first, second, "benchmark checksum");
        times[i % 2][i] = a;
        times[1 - i % 2][i] = b;
    }
    for samples in &mut times {
        samples.sort_unstable_by(f64::total_cmp);
    }
    let [c, rust] = times.map(|v| v[PAIRS / 2]);
    let label = if query {
        "layout + level queries"
    } else {
        "layout"
    };
    println!(
        "{label}, {PAIRS} pairs of {} calls, median C {c:.2} ns, Rust {rust:.2} ns, {:.2}x",
        REPEATS * inputs.len(),
        c / rust
    );
}

fn main() {
    // SAFETY: the immutable reference table has exactly 256 three-byte entries.
    for (i, (a, b)) in g_nvn_fmt_lut
        .iter()
        .zip(unsafe { &ref_g_nvn_fmt_lut })
        .enumerate()
    {
        assert_eq!((a.bpb, a.bw, a.bh), (b.bpb, b.bw, b.bh), "format {i}");
    }
    let mut rng = Rng(0xa12c9e4b);
    for i in 0..100_000 {
        check(i, &mut rng);
    }
    println!("All 256 formats and 100000 descriptors matched");
    let inputs: Vec<_> = (0..1024)
        .map(|_| TexDesc {
            target: pick(&mut rng, &[1, 1, 1, 2, 4, 8]),
            format: pick(
                &mut rng,
                &[1, 0x25, 0x33, 0x41, 0x49, 0x50, 0x7d, 0x8b, 0x9c],
            ),
            flags: pick(&mut rng, &[0, 0, 0, 8, 0x20, 0x200]),
            width: 32 << (rng.word() % 8),
            height: 32 << (rng.word() % 8),
            depth: 1 << (rng.word() % 6),
            levels: 1 + rng.word() % 12,
            ..TexDesc::default()
        })
        .collect();
    benchmark(&inputs, false);
    benchmark(&inputs, true);
}
