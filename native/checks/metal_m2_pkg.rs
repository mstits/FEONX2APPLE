// SPDX-License-Identifier: MIT
//! Deterministic synthetic inputs shared by the staged package drivers.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(pkg_port)]
#[path = "../metal_m2_pkg.rs"]
mod metal_m2_pkg;
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../nvn_owner.rs"]
mod nvn_owner;
#[path = "../texture.rs"]
mod texture;
use layout::TexDesc;
use std::io::{self, Write};

unsafe extern "C" {
    fn test_init(hardware: i32);
    fn test_desc(spec: TexDesc, seed: u32, pf: u32, mask: u64, out: *mut u64);
    fn test_edges(bytes: *mut u8, len: usize, seed: u32, out: *mut u64);
    fn test_pool(seed: u32, out: *mut u64);
    fn test_upgrade(seed: u32, out: *mut u64);
    fn test_import(seed: u32, out: *mut u64);
}
fn run(output: &mut impl Write, call: impl FnOnce(*mut u64)) {
    let mut result = [0u64; 16];
    call(result.as_mut_ptr());
    for item in result {
        output.write_all(&item.to_le_bytes()).unwrap();
    }
}
fn main() {
    let hardware = std::env::args().nth(1).as_deref() == Some("1");
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut rng = 0xa55a5aa5da7a4501u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng as u32
    };
    unsafe {
        test_init(i32::from(hardware));
    }
    for i in 0..8192 {
        let seed = next();
        let spec = TexDesc {
            target: (next() % 12) as i32,
            format: (next() % 168) as i32,
            flags: [0, 0, 0, 2, 4, 8, 16, 32][i % 8],
            samples: [0, 1, 2, 4, 8, 16][i % 6],
            width: if i % 11 == 0 {
                next() % 40000
            } else {
                next() % 16385
            },
            height: next() % 4097,
            depth: if i % 31 == 0 {
                next() % 4096
            } else {
                next() % 16
            },
            levels: next() % 20,
            ..TexDesc::default()
        };
        let pf = [
            10, 13, 14, 23, 24, 33, 34, 40, 53, 54, 70, 71, 73, 74, 93, 103, 104, 123, 124,
        ][i % 19];
        let mask = if i % 3 == 0 {
            u64::from(next()) << 32 | u64::from(next())
        } else {
            1 << (next() % 60)
        };
        run(&mut output, |out| unsafe {
            test_desc(spec, seed, pf, mask, out)
        });
    }
    let mut storage = vec![0u8; 128 * 1024];
    let aligned = storage.as_ptr().align_offset(16384);
    for i in 0..1024 {
        let seed = next();
        let start = aligned
            + if i % 8 == 0 {
                0
            } else {
                next() as usize % 16384
            };
        let length = match i % 16 {
            0 => 16384,
            1 => 0,
            2 => 1,
            3 => 32767,
            4 => 32768,
            5 => 32769,
            _ => next() as usize % 81920,
        };
        let data = &mut storage[start..start + length];
        for (k, b) in data.iter_mut().enumerate() {
            *b = seed.wrapping_add(k as u32) as u8;
        }
        run(&mut output, |out| unsafe {
            test_edges(data.as_mut_ptr(), data.len(), seed, out)
        });
    }
    for seed in 1..=256 {
        run(&mut output, |out| unsafe { test_pool(seed, out) });
        if hardware {
            run(&mut output, |out| unsafe { test_upgrade(seed, out) });
            run(&mut output, |out| unsafe { test_import(seed, out) });
        }
    }
}
