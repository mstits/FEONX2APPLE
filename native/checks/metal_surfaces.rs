// SPDX-License-Identifier: MIT
//! Compare state after each operation, including complete guest writes,
//! cached page handles and the order of notifications.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[cfg(surfaces_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(surfaces_port)]
#[path = "../metal_surfaces.rs"]
mod metal_surfaces;
#[path = "../texture.rs"]
mod texture;

use layout::{TexDesc, g_nvn_fmt_lut};
use std::{
    env,
    hint::black_box,
    io::{self, Write},
    time::Instant,
};
unsafe extern "C" {
    fn setup();
    fn finish();
    fn state_step(
        d: *const TexDesc,
        ser: u64,
        bits: u32,
        op: u32,
        offset: usize,
        len: usize,
        out: *mut u64,
    );
    fn movie_step(
        d: *const TexDesc,
        ser: u64,
        op: u32,
        width: u32,
        height: u32,
        src: *const u8,
        dst: *mut u8,
        out: *mut u64,
    );
    fn patch_step(
        d: *const TexDesc,
        r: *const i32,
        level: u32,
        layer: u32,
        bits: u32,
        src: *const u8,
        dst: *mut u8,
        out: *mut u64,
    );
    fn compare_pair(a: *const TexDesc, b: *const TexDesc) -> i32;
    fn bench(src: *const u8, dst: *mut u8, count: u32) -> u32;
}
struct Rng(u64);
impl Rng {
    fn pick(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 19) as u32 % n
    }
}

fn main() {
    let mut rng = Rng(0x173649812a);
    let src: Vec<_> = (0..1 << 20).map(|_| rng.pick(256) as u8).collect();
    let mut dst = vec![171; 1 << 22];
    if env::args().nth(1).is_some() {
        let start = Instant::now();
        let checksum = unsafe { bench(black_box(src.as_ptr()), dst.as_mut_ptr(), 8192) };
        println!(
            "{} 256 MiB tiled region write {:?} sum={checksum}",
            if cfg!(surfaces_port) { "Rust" } else { "pin" },
            start.elapsed()
        );
        return;
    }
    unsafe { setup() };
    let mut out = io::BufWriter::new(io::stdout().lock());
    let base = TexDesc {
        target: 1,
        format: 1,
        width: 64,
        height: 64,
        depth: 1,
        levels: 1,
        ..Default::default()
    };
    for i in 0..16384 {
        let mut d = base;
        let mut bits = rng.pick(1 << 22);
        if i % 3 == 0 {
            d.target = rng.pick(11) as i32;
            d.format = rng.pick(156) as i32;
            d.flags = rng.pick(128) as i32;
            d.samples = rng.pick(3) as i32;
        } else {
            bits &= 0x43ff
        }
        let op = match rng.pick(36) {
            13..=21 => 0,
            22..=26 => 1,
            27..=30 => 9,
            31..=35 => 3,
            n => n,
        };
        let mut words = [0; 17];
        let ser = rng.pick(240) as u64;
        let off = rng.pick(4096) as usize * 512;
        let len = rng.pick(160) as usize * 512;
        unsafe { state_step(&d, ser, bits, op, off, len, words.as_mut_ptr()) };
        writeln!(out, "state {i} {words:?}").unwrap();
    }
    for i in 0..1024 {
        let mut small = base;
        small.width = 1 + rng.pick(256);
        small.height = 1 + rng.pick(256);
        small.format = [1, 13, 37, 0x41, 0x79][rng.pick(5) as usize];
        small.target = 5;
        small.samples = 4;
        let large = TexDesc {
            width: small.width * 2 + i % 2,
            height: small.height * 2,
            format: small.format,
            ..base
        };
        unsafe {
            writeln!(
                out,
                "pair {i} {} {}",
                compare_pair(&large, &small),
                compare_pair(&small, &large)
            )
            .unwrap()
        }
    }
    for i in 0..3072 {
        let mut words = [0; 10];
        let d = TexDesc {
            format: if (i / 68) % 2 == 0 { 1 } else { 13 },
            ..base
        };
        let op = match i % 68 {
            0 | 3 | 4 | 7 | 8 | 9 | 16 | 32 | 34 | 40 => 0,
            1..=15 => 7,
            17 => 6,
            30 => 8,
            31 => 5,
            36 => 1,
            37 => 2,
            64 => 3,
            67 => 4,
            _ => 9,
        };
        let ser = if op == 0 || op == 1 {
            1
        } else {
            1 + rng.pick(14) as u64
        };
        let width = 1 + rng.pick(64);
        let height = 1 + rng.pick(64);
        dst[..17408].fill(171);
        unsafe {
            movie_step(
                &d,
                ser,
                op,
                width,
                height,
                src.as_ptr().add(i),
                dst.as_mut_ptr(),
                words.as_mut_ptr(),
            )
        }
        writeln!(out, "movie {i} {words:?}").unwrap();
        out.write_all(&dst[..17408]).unwrap();
    }
    let mut accepted = 0;
    for i in 0..1024 {
        let mut words = [0; 17];
        let target = [1, 2, 4, 8, 9][rng.pick(5) as usize];
        let format = [1, 13, 37, 0x41, 0x43, 0x79, 0x7d, 0x8a][rng.pick(8) as usize];
        let f = g_nvn_fmt_lut[format];
        let level = rng.pick(3);
        let d = TexDesc {
            target,
            format: format as i32,
            width: 64,
            height: 64,
            levels: 3,
            depth: match target {
                2 | 4 => 4,
                9 => 2,
                _ => 1,
            },
            gob_order: (i % 2) as u16,
            ..base
        };
        let side = 64 >> level;
        let x = (rng.pick(2) * u32::from(f.bw)) as i32;
        let y = (rng.pick(2) * u32::from(f.bh)) as i32;
        let depth = if target == 4 || target == 8 || target == 9 {
            3
        } else {
            1
        };
        let r = [x, y, 0, side - x - i % 9 / 8, side - y, depth];
        let bits = rng.pick(256) & if i < 256 { 0x83 } else { 0xff };
        let layer = if target == 4 { rng.pick(3) } else { 0 };
        dst[..1 << 20].fill(171);
        unsafe {
            patch_step(
                &d,
                r.as_ptr(),
                level,
                layer,
                bits,
                src.as_ptr(),
                dst.as_mut_ptr(),
                words.as_mut_ptr(),
            )
        }
        accepted += words[1];
        writeln!(out, "patch {i} {words:?}").unwrap();
        let len = words[7] as usize;
        out.write_all(&dst[..len + 32]).unwrap();
    }
    assert!(accepted >= 500);
    unsafe { finish() }
}
