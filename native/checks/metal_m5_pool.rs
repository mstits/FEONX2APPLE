// SPDX-License-Identifier: MIT
//! Walk histories for the pinned and Rust sampled-table implementations.
#[cfg(pool_port)]
#[allow(dead_code)]
#[path = "../layout.rs"]
mod layout;
#[cfg(pool_port)]
#[path = "../metal_late_pool.rs"]
mod metal_late_pool;
#[cfg(pool_port)]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(pool_port)]
#[path = "../metal_m5_pool.rs"]
mod metal_m5_pool;
unsafe extern "C" {
    fn sampled_step(parameters: *const u32, rows: *const u32);
}
fn main() {
    for round in 0..320u64 {
        let mut seed = 0x27f0d21a11c34951_u64.wrapping_add(round);
        let mut rng = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u32
        };
        let n = if round == 319 {
            32779
        } else {
            20 + rng() % 256
        };
        let mut rows: Vec<_> = (0..n).map(|_| rng()).collect();
        if round == 319 {
            rows.fill(0x20)
        }
        let sampler = (round % 6 == 0) as u32;
        let tt = if sampler != 0 {
            0
        } else {
            [2, 3, 5, 6, 9][round as usize % 5]
        };
        let pf = rng() % 3;
        let base = if round % 2 == 0 { 0 } else { rng() % 10 };
        // Fresh builds, unchanged draws, pool and serial notes, resize,
        // lost register or storage records, owner and submission resets,
        // memory pressure, delayed walks and a final unstructured event.
        for event in [
            1,
            0,
            2,
            8,
            4,
            16,
            32,
            64,
            128,
            256,
            512,
            1024,
            2048,
            4096,
            8192,
            16384,
            32768,
            32 | 2,
            2 | 65536,
            2 | 131072,
            256 | 131072,
            256 | 16 | 131072,
            512 | 2 | 16,
            1,
            rng() & 0x3fffe,
        ] {
            let params = [
                event,
                base,
                n,
                n + 32,
                sampler,
                tt,
                pf,
                rng() % n,
                rng(),
                rng() % (n + 1),
            ];
            unsafe { sampled_step(params.as_ptr(), rows.as_ptr()) }
        }
    }
}
