// SPDX-License-Identifier: MIT
//! Synthetic Metal uploads and sparse mapping traces. Use the actual host
//! layout, deswizzle, heap allocator and physical page index on both sides.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(port)]
#[path = "../metal_library.rs"]
mod metal_library;
#[cfg(port)]
#[path = "../metal_m2_sparse.rs"]
mod metal_m2_sparse;
#[path = "../metal_sparse.rs"]
mod metal_sparse;
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../texture.rs"]
mod texture;

use layout::TexDesc;
unsafe extern "C" {
    fn prepare(mem: *mut u8);
    fn check_staging(seed: u32) -> u64;
    fn check_upload(d: TexDesc, seed: u32) -> u64;
    fn check_sparse(d: TexDesc, seed: u32) -> u64;
}

fn main() {
    let mut arena = vec![0u8; (16 << 20) + 65536];
    let base = arena.as_mut_ptr().addr().next_multiple_of(65536) - arena.as_mut_ptr().addr();
    let arena = &mut arena[base..][..16 << 20];
    for (i, b) in arena.iter_mut().enumerate() {
        *b = if i & 0x7f < 16 {
            0
        } else {
            ((i * 131) ^ (i >> 13)) as u8
        };
    }
    unsafe { prepare(arena.as_mut_ptr()) }
    for n in 1..=320u32 {
        let seed = n.wrapping_mul(0x9e3779b9);
        let mut d = TexDesc {
            target: [1, 2, 3, 4, 8, 9][(seed % 6) as usize],
            format: [
                0x11, 0x23, 0x0a, 0x79, 0x81, 0x19, 0x39, 0x3c, 0x41, 0x50, 0x29, 0x1d,
            ][((seed >> 7) % 12) as usize],
            width: 8 + (seed >> 16) % 57,
            height: 1 + (seed >> 11) % 36,
            depth: 1 + (seed >> 19) % 8,
            levels: 1 + (seed >> 9) % 4,
            gob_order: (seed & 1) as u16,
            ..TexDesc::default()
        };
        if d.target == 9 {
            d.depth = 12
        }
        if d.target == 3 {
            d.height = d.depth
        }
        if n % 11 == 0 {
            d.target = 4;
            d.format = 0x29;
            d.depth = 32;
            d.levels = 3
        }
        if n % 13 == 0 {
            d.target = 1;
            d.depth = 1;
            d.levels = 1;
            d.format = 0x11;
            d.flags = 0x10;
            d.stride = if n & 1 == 0 {
                d.width * 3
            } else {
                d.width * 4 + 16
            };
        }
        let staging = unsafe { check_staging(seed) };
        let upload = unsafe { check_upload(d, seed) };
        println!("upload {n} {staging:016x} {upload:016x}");
        for target in [1, 2, 4] {
            let mut sparse = TexDesc {
                target,
                flags: 0x20,
                format: [0x11, 0x29, 0x06, 0x01][(seed >> 11) as usize % 4],
                width: 512,
                height: 512,
                depth: if target == 2 { 128 } else { 2 },
                levels: 8,
                gob_order: ((seed >> 4) & 1) as u16,
                ..TexDesc::default()
            };
            let (mut w, mut h, mut z) = (0, 0, 0);
            unsafe {
                layout::nvn_tex_sparse_tiles(&sparse, &mut w, &mut h, &mut z);
            }
            assert!(w > 0 && h > 0 && z > 0);
            sparse.width = w * (1 + (seed >> 4) % 3) + (seed >> 2) % w;
            sparse.height = h * (1 + (seed >> 8) % 3) + (seed >> 16) % h;
            sparse.depth = match target {
                1 => 1,
                2 => z + (seed >> 8) % z,
                _ => 1 + (seed >> 10) % 3,
            };
            let mut info = layout::TexLayout::default();
            unsafe { layout::nvn_tex_layout(&sparse, &mut info) };
            assert!(info.size > 0 && info.size <= arena.len() as u64);
            let trace = unsafe { check_sparse(sparse, seed) };
            println!("sparse {target} {n} {trace:016x}");
        }
    }
}
