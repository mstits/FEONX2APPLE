// SPDX-License-Identifier: MIT
//! Run the same placement and package scenarios with the production layout,
//! format table, physical-page index and mip-grid implementation on each side.
#[path = "../formats.rs"]
mod formats;
#[path = "../layout.rs"]
mod layout;
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[cfg(port)]
#[path = "../metal_more_texture.rs"]
mod metal_more_texture;
#[path = "../metal_sparse.rs"]
mod metal_sparse;
#[path = "../metal_tiles.rs"]
mod metal_tiles;
#[path = "../texture.rs"]
mod texture;

unsafe extern "C" {
    fn run_cases(hardware: i32);
}
fn main() {
    unsafe { run_cases(i32::from(std::env::args().any(|s| s == "--metal"))) }
}
