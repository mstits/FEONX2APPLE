// SPDX-License-Identifier: MIT
//! Run both renderers on the same sequence of synthetic passes. Metal owns
//! the descriptors, but no device, command queue or game is required.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_attachments.rs"]
mod metal_attachments;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(ported)]
#[path = "../metal_m2_render.rs"]
mod metal_m2_render;
#[cfg(ported)]
#[path = "../metal_m2_timing.rs"]
mod metal_m2_timing;
#[path = "../metal_state.rs"]
mod metal_state;
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../pipeline.rs"]
mod pipeline;
#[path = "../texture.rs"]
mod texture;

unsafe extern "C" {
    fn render_trial(round: u32, seed: u32) -> u64;
}
fn main() {
    let mut seed = 0x51a0_6fb3u32;
    for round in 0..8192 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let result = unsafe { render_trial(round, seed) };
        println!("{round} {result:016x}");
    }
}

// The fixture has no sparse page mappings. Ordinary address ranges can
// still overlap, and overflowing ends conservatively indicate aliasing.
#[unsafe(no_mangle)]
extern "C" fn nvn_sparse_ranges_overlap(a: u64, na: u64, b: u64, nb: u64) -> i32 {
    if na == 0 || nb == 0 {
        return 0;
    }
    match (a.checked_add(na), b.checked_add(nb)) {
        (Some(a1), Some(b1)) => i32::from(a < b1 && b < a1),
        _ => 1,
    }
}
