// SPDX-License-Identifier: MIT
//! Packed components, padded rows, unaligned destinations and slice strides.
//! All buffers include guards which are compared with the reference too.
use anyhow::{Result, ensure};
use libloading::{Library, Symbol};
use std::time::{Duration, Instant};

type Expand = unsafe extern "C" fn(*mut u8, usize, usize, usize, usize, usize, i32, u32);
type Pack =
    unsafe extern "C" fn(*mut u8, usize, usize, *const u8, usize, usize, usize, usize, usize, i32);
type Swap = unsafe extern "C" fn(*mut u8, usize, usize, usize, usize, usize, i32);

struct Rows<'a> {
    packed: Symbol<'a, extern "C" fn(i32) -> i32>,
    comp: Symbol<'a, extern "C" fn(i32) -> i32>,
    alpha: Symbol<'a, extern "C" fn(i32) -> u32>,
    expand: Symbol<'a, Expand>,
    pack: Symbol<'a, Pack>,
    swap: Symbol<'a, Swap>,
}

impl<'a> Rows<'a> {
    fn load(lib: &'a Library) -> Result<Self> {
        // SAFETY: These are the six functions in the adapter declarations.
        // The library outlives the symbols, including all benchmark calls.
        unsafe {
            Ok(Self {
                packed: lib.get(b"rb_packed_shift")?,
                comp: lib.get(b"rgb3_comp_bytes")?,
                alpha: lib.get(b"rgb3_alpha_bits")?,
                expand: lib.get(b"rgb3_expand_rows")?,
                pack: lib.get(b"rgb3_pack_rows")?,
                swap: lib.get(b"rb_swap_rows")?,
            })
        }
    }
}

struct Random(u32);
impl Random {
    fn word(&mut self) -> usize {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0 as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.word() >> 16) as u8).collect()
    }
}

fn trial(pass: usize, rng: &mut Random, c: &Rows, rs: &Rows) -> Result<()> {
    let f = 0x19 + (pass % 12) as i32;
    let comp = (rs.comp)(f);
    let alpha = (rs.alpha)(f);
    let size = comp as usize;
    let width = 1 + pass % 211;
    let rows = 1 + rng.word() % 7;
    let depth = 1 + rng.word() % 4;
    let pitch = (width + pass % 3) * 4 * size;
    let image = rows * pitch + 16;
    let row = width * 3 * size;
    let dpitch = row + 16;
    let dimage = rows * dpitch + 16;
    let src = rng.bytes(image * depth + 32);
    let mut a = src.clone();
    let mut b = src.clone();
    let mut p = vec![0; dimage * depth + 32];
    let mut q = p.clone();
    // SAFETY: Each full image is allocated with row and image padding.
    // Expansion uses aligned component storage, packing uses memcpy or unaligned
    // stores. The one-byte displacement stays inside the 32-byte guard.
    unsafe {
        for (lib, bytes) in [(c, &mut a), (rs, &mut b)] {
            (lib.expand)(
                bytes.as_mut_ptr(),
                width,
                rows,
                depth,
                pitch,
                image,
                comp,
                alpha,
            );
        }
        ensure!(a == b, "expand pass {pass}");
        for (lib, input, out) in [(c, &a, &mut p), (rs, &b, &mut q)] {
            (lib.pack)(
                out[1..].as_mut_ptr(),
                dpitch,
                dimage,
                input.as_ptr(),
                pitch,
                image,
                width,
                rows,
                depth,
                comp,
            );
        }
        ensure!(p == q, "pack pass {pass}");
        for z in 0..depth {
            for y in 0..rows {
                let i = z * image + y * pitch;
                let j = 1 + z * dimage + y * dpitch;
                ensure!(
                    q[j..j + row] == src[i..i + row],
                    "round trip pass {pass}, {z}/{y}"
                );
            }
        }
        let shift = [4, 10, 11][pass % 3];
        for (lib, bytes) in [(c, &mut a), (rs, &mut b)] {
            (lib.swap)(
                bytes.as_mut_ptr(),
                2 * width,
                rows,
                depth,
                pitch,
                image,
                shift,
            );
        }
    }
    ensure!(a == b, "packed swap pass {pass}");
    Ok(())
}

const WIDTH: usize = 512;
const HEIGHT: usize = 128;
const N: usize = 200;
const PAIRS: usize = 7;

fn measure(rows: &Rows, comp: i32, buffers: &mut [Vec<u8>; 2]) -> Duration {
    let stride = WIDTH * 4 * comp as usize;
    let bytes = stride * HEIGHT;
    let [a, b] = buffers;
    let (mut a, mut b) = (a.as_mut_ptr(), b.as_mut_ptr());
    let now = Instant::now();
    for _ in 0..N {
        // SAFETY: Two disjoint full-size RGBA buffers. Each packed RGB row
        // fits in the same stride and is expanded on the next iteration.
        unsafe {
            (rows.expand)(a, WIDTH, HEIGHT, 1, stride, bytes, comp, 1);
            (rows.pack)(b, stride, bytes, a, stride, bytes, WIDTH, HEIGHT, 1, comp);
        }
        std::mem::swap(&mut a, &mut b);
    }
    now.elapsed()
}

pub(super) fn compare(reference: &Library, rust: &Library) -> Result<()> {
    let c = Rows::load(reference)?;
    let rs = Rows::load(rust)?;
    for f in 0..256 {
        assert_eq!((c.comp)(f), (rs.comp)(f));
        assert_eq!((c.alpha)(f), (rs.alpha)(f));
        assert_eq!((c.packed)(f), (rs.packed)(f));
    }
    let mut rng = Random(0xccbb8221);
    for pass in 0..2400 {
        trial(pass, &mut rng, &c, &rs)?;
    }
    println!("2400 seeded RGB conversion trials matched");
    for comp in [1, 2, 4] {
        let size = WIDTH * 4 * comp as usize * HEIGHT;
        let data = [rng.bytes(size), vec![0; size]];
        let mut buffers = [data.clone(), data];
        let mut timings = [Vec::new(), Vec::new()];
        let libs = [&c, &rs];
        for pair in 0..PAIRS {
            for i in [pair % 2, 1 - pair % 2] {
                timings[i].push(measure(libs[i], comp, &mut buffers[i]));
            }
            ensure!(buffers[0] == buffers[1], "benchmark mismatch {comp}/{pair}");
        }
        let [old, new] = timings.map(|mut samples| {
            samples.sort_unstable();
            samples[PAIRS / 2].as_secs_f64() * 1000.0
        });
        println!(
            "RGB{}: {PAIRS} pairs of {N} round trips at 512x128, median C {old:.2} ms / Rust {new:.2} ms ({:.2}x)",
            comp * 8,
            old / new
        );
    }
    Ok(())
}
