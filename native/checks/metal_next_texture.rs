// SPDX-License-Identifier: MIT
//! Compare the staged renderer against its previous revision using the
//! production NVN layout, tile-band planner, package rules and Metal formats.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_attachments.rs"]
mod metal_attachments;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_m2_render.rs"]
mod metal_m2_render;
#[path = "../metal_m7_dispatch.rs"]
mod metal_m7_dispatch;
#[cfg(port)]
#[path = "../metal_next_texture.rs"]
mod metal_next_texture;
#[path = "../metal_residency.rs"]
mod metal_residency;
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../texture.rs"]
mod texture;

unsafe extern "C" {
    fn stores(i: u32, seed: u32) -> u64;
    fn trims();
    fn copies(hardware: i32);
}

fn main() {
    unsafe { trims() };
    unsafe { copies(i32::from(std::env::args().any(|s| s == "--metal"))) };
    for i in 1..=768u32 {
        let seed = i.wrapping_mul(0x9e3779b9);
        println!("{i}: {:016x}", unsafe { stores(i, seed) });
    }
}
