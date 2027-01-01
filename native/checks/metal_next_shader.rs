// SPDX-License-Identifier: MIT
// Link the same production kernels to both renderers. Only the staged port
// imports the additional shader module's entry points.
#![no_main]
#[path = "../metal_helpers.rs"]
mod metal_helpers;
#[path = "../metal_library.rs"]
mod metal_library;
#[path = "../metal_m3_draw.rs"]
mod metal_m3_draw;
#[path = "../metal_m3_handles.rs"]
mod metal_m3_handles;
#[path = "../metal_m3_libraries.rs"]
mod metal_m3_libraries;
#[path = "../metal_manifest.rs"]
mod metal_manifest;
#[path = "../metal_next_shader.rs"]
mod metal_next_shader;
#[path = "../metal_pipeline.rs"]
mod metal_pipeline;
#[path = "../metal_shader_map.rs"]
mod metal_shader_map;
#[path = "../pipeline.rs"]
mod pipeline;
#[path = "../reflection.rs"]
mod reflection;
