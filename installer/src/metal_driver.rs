//! CPU-side Metal replay adapters. The input already contains the packed
//! row, virtual-pool and texture lifetime changes from formats and metal_ops.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

#[path = "metal_driver_archive.rs"]
mod archive;
#[path = "metal_driver_attachments.rs"]
mod attachments;
#[path = "metal_driver_bindings.rs"]
mod bindings;
#[path = "metal_driver_commands.rs"]
mod commands;
#[path = "metal_driver_dirty.rs"]
mod dirty;
#[path = "metal_driver_hazards.rs"]
mod hazards;
#[path = "metal_driver_indices.rs"]
mod indices;
#[path = "metal_driver_learning.rs"]
mod learning;
#[path = "metal_driver_manifest.rs"]
mod manifest;
#[path = "metal_driver_mdx.rs"]
mod mdx;
#[path = "metal_driver_pack.rs"]
mod pack;
#[path = "metal_driver_pass.rs"]
mod pass;
#[path = "metal_driver_pending.rs"]
mod pending;
#[path = "metal_driver_pipeline.rs"]
mod pipeline;
#[path = "metal_driver_pool.rs"]
mod pool;
#[path = "metal_driver_registry.rs"]
mod registry;
#[path = "metal_driver_reports.rs"]
mod reports;
#[path = "metal_driver_residency.rs"]
mod residency;
#[path = "metal_driver_shader_map.rs"]
mod shader_map;
#[path = "metal_driver_spans.rs"]
mod spans;
#[path = "metal_driver_sparse.rs"]
mod sparse;
#[path = "metal_driver_state.rs"]
mod state;
#[path = "metal_driver_surfaces.rs"]
mod surfaces;
#[path = "metal_driver_tiles.rs"]
mod tiles;
#[path = "metal_driver_timing.rs"]
mod timing;
#[path = "metal_driver_vertex.rs"]
mod vertex;
#[path = "metal_driver_write.rs"]
mod write;

#[path = "metal_late_alias.rs"]
mod late_alias;
#[path = "metal_late_buffers.rs"]
mod late_buffers;
#[path = "metal_late_defer.rs"]
mod late_defer;
#[path = "metal_late_export.rs"]
mod late_export;
#[path = "metal_late_hdr.rs"]
mod late_hdr;
#[path = "metal_late_image.rs"]
mod late_image;
#[path = "metal_late_indices.rs"]
mod late_indices;
#[path = "metal_late_link.rs"]
mod late_link;
#[path = "metal_late_pool.rs"]
mod late_pool;
#[path = "metal_late_warm.rs"]
mod late_warm;
#[path = "metal_m8.rs"]
mod m8;
#[path = "metal_m1.rs"]
mod metal_m1;

#[path = "metal_m2_movie.rs"]
mod m2_movie;
#[path = "metal_m2_pkg.rs"]
mod m2_pkg;
#[path = "metal_m2_render.rs"]
mod m2_render;
#[path = "metal_m2_resolve.rs"]
mod m2_resolve;
#[path = "metal_m2_sparse.rs"]
mod m2_sparse;

#[path = "metal_m3_align.rs"]
mod m3_align;
#[path = "metal_m3_arena.rs"]
mod m3_arena;
#[path = "metal_m3_convert.rs"]
mod m3_convert;
#[path = "metal_m3_descriptor.rs"]
mod m3_descriptor;
#[path = "metal_m3_draw.rs"]
mod m3_draw;
#[path = "metal_m3_fetch.rs"]
mod m3_fetch;
#[path = "metal_m3_functions.rs"]
mod m3_functions;
#[path = "metal_m3_handles.rs"]
mod m3_handles;
#[path = "metal_m3_libraries.rs"]
mod m3_libraries;
#[path = "metal_m3_queue.rs"]
mod m3_queue;
#[path = "metal_m3_textures.rs"]
mod m3_textures;
#[path = "metal_m3_views.rs"]
mod m3_views;

fn apply_m3(src: &mut String, tree: &Path) -> Result<()> {
    m3_align::apply(src)?;
    m3_arena::apply(src, tree)?;
    m3_convert::apply(src)?;
    m3_descriptor::apply(src)?;
    m3_draw::apply(src)?;
    m3_fetch::apply(src)?;
    m3_functions::apply(src)?;
    m3_handles::apply(src)?;
    m3_libraries::apply(src)?;
    m3_queue::apply(src)?;
    m3_textures::apply(src)?;
    m3_views::apply(src)?;
    Ok(())
}

#[path = "metal_m4.rs"]
mod m4;

#[path = "metal_m5.rs"]
mod m5;

#[path = "metal_m6_depth.rs"]
mod m6_depth;
#[path = "metal_m6_feedback.rs"]
mod m6_feedback;
#[path = "metal_m6_index.rs"]
mod m6_index;
#[path = "metal_m6_mdx.rs"]
mod m6_mdx;
#[path = "metal_m6_replay.rs"]
mod m6_replay;
#[path = "metal_m6_targets.rs"]
mod m6_targets;

#[path = "metal_m7_alias.rs"]
mod m7_alias;
#[path = "metal_m7_clear.rs"]
mod m7_clear;
#[path = "metal_m7_dispatch.rs"]
mod m7_dispatch;
#[path = "metal_m7_draw.rs"]
mod m7_draw;
#[path = "metal_m7_exec.rs"]
mod m7_exec;

fn apply_m7(src: &mut String) -> Result<()> {
    m7_draw::apply(src)?;
    m7_dispatch::apply(src)?;
    m7_alias::apply(src)?;
    m7_clear::apply(src)?;
    m7_exec::apply(src)
}

fn splice(src: &mut String, from: &str, until: &str, body: &str) -> Result<()> {
    let start = src
        .find(from)
        .with_context(|| format!("Missing Metal source anchor {from:?}"))?;
    let end = src[start..]
        .find(until)
        .with_context(|| format!("Missing Metal source anchor {until:?}"))?;
    src.replace_range(start..start + end, body);
    Ok(())
}

fn reference(tree: &Path) -> Result<String> {
    let path = tree.join("dm/gfx/nvn/nvn_mtl.m");
    let mut src = pinned(
        &path,
        "f4553edcd2c5682828d2700dd4ee0db1697f3c419d135fe14f3c78c21c416b88",
    )?;
    reports::apply(&mut src)?;
    pool::apply(&mut src)?;
    dirty::apply(&mut src)?;
    pending::apply(&mut src)?;
    write::apply(&mut src)?;
    mdx::apply(&mut src)?;
    bindings::apply(&mut src)?;
    commands::apply(&mut src)?;
    indices::apply(&mut src)?;
    learning::apply(&mut src)?;
    shader_map::apply(&mut src)?;
    sparse::apply(&mut src)?;
    archive::apply(&mut src)?;
    pack::apply(&mut src)?;
    pass::apply(&mut src)?;
    spans::apply(&mut src)?;
    state::apply(&mut src)?;
    vertex::apply(&mut src)?;
    attachments::apply(&mut src)?;
    hazards::apply(&mut src)?;
    manifest::apply(&mut src)?;
    pipeline::apply(&mut src)?;
    registry::apply(&mut src)?;
    residency::apply(&mut src)?;
    surfaces::apply(&mut src)?;
    tiles::apply(&mut src)?;
    timing::apply(&mut src)?;

    late_warm::apply(&mut src)?;
    late_export::apply(&mut src)?;
    late_pool::apply(&mut src)?;
    late_image::apply(&mut src)?;
    late_buffers::apply(&mut src)?;
    late_indices::apply(&mut src)?;
    late_defer::apply(&mut src)?;
    late_alias::apply(&mut src)?;
    late_hdr::apply(&mut src)?;
    late_link::apply(&mut src)?;

    Ok(src)
}

// Differential fixtures can use the intermediate renderer immediately
// before the resource and encoder ports. Installation always runs apply.
pub fn apply_reference(tree: &Path) -> Result<()> {
    fs::write(tree.join("dm/gfx/nvn/nvn_mtl.m"), reference(tree)?)?;
    Ok(())
}

fn pr25(tree: &Path) -> Result<String> {
    let mut src = reference(tree)?;
    metal_m1::apply(&mut src)?;
    m2_pkg::apply(&mut src)?;
    m2_sparse::apply(&mut src)?;
    m2_movie::apply(&mut src)?;
    m2_resolve::apply(&mut src)?;
    m2_render::apply(&mut src)?;
    apply_m3(&mut src, tree)?;
    m4::apply(&mut src)?;
    m5::apply(&mut src)?;
    m6_replay::apply(&mut src)?;
    m6_feedback::apply(&mut src)?;
    m6_depth::apply(&mut src)?;
    m6_index::apply(&mut src)?;
    m6_mdx::apply(&mut src)?;
    m6_targets::apply(&mut src)?;
    apply_m7(&mut src)?;
    m8::apply(&mut src)?;
    Ok(src)
}

// Differential tests load the last version before the Metal 4 protocol changes.
pub fn apply_pr25(tree: &Path) -> Result<()> {
    fs::write(tree.join("dm/gfx/nvn/nvn_mtl.m"), pr25(tree)?)?;
    Ok(())
}

#[path = "metal_next_binding.rs"]
mod next_binding;
#[path = "metal_next_compute.rs"]
mod next_compute;
#[path = "metal_next_pipeline.rs"]
mod next_pipeline;
#[path = "metal_next_present.rs"]
mod next_present;
#[path = "metal_next_replay.rs"]
mod next_replay;
#[path = "metal_next_shader.rs"]
mod next_shader;
#[path = "metal_next_submit.rs"]
mod next_submit;
#[path = "metal_next_texture.rs"]
mod next_texture;

fn pr26(tree: &Path) -> Result<String> {
    let mut src = pr25(tree)?;
    crate::metal_protocols::bindings(&mut src)?;
    next_submit::apply(&mut src)?;
    next_texture::apply(&mut src)?;
    next_shader::apply(&mut src)?;
    next_pipeline::apply(&mut src)?;
    next_binding::apply(&mut src)?;
    next_replay::apply(&mut src)?;
    next_compute::apply(&mut src)?;
    next_present::apply(&mut src)?;
    Ok(src)
}

pub fn apply_pr26(tree: &Path) -> Result<()> {
    fs::write(tree.join("dm/gfx/nvn/nvn_mtl.m"), pr26(tree)?)?;
    Ok(())
}

#[path = "metal_more_binding.rs"]
mod more_binding;
#[path = "metal_more_compute.rs"]
mod more_compute;
#[path = "metal_more_pipeline.rs"]
mod more_pipeline;
#[path = "metal_more_present.rs"]
mod more_present;
#[path = "metal_more_replay.rs"]
mod more_replay;
#[path = "metal_more_shader.rs"]
mod more_shader;
#[path = "metal_more_submit.rs"]
mod more_submit;
#[path = "metal_more_texture.rs"]
mod more_texture;

pub fn apply(tree: &Path) -> Result<()> {
    let mut src = pr26(tree)?;
    more_submit::apply(&mut src)?;
    more_texture::apply(&mut src)?;
    more_shader::apply(&mut src)?;
    more_pipeline::apply(&mut src)?;
    more_binding::apply(&mut src)?;
    more_replay::apply(&mut src)?;
    more_compute::apply(&mut src)?;
    more_present::apply(&mut src)?;
    fs::write(tree.join("dm/gfx/nvn/nvn_mtl.m"), src)?;
    Ok(())
}
