// SPDX-License-Identifier: MIT
#![no_main]
#[cfg(port)]
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../metal_m3_textures.rs"]
mod metal_m3_textures;
#[cfg(port)]
#[path = "../metal_more_shader.rs"]
mod metal_more_shader;
