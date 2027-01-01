//! CPU-side Metal replay adapters. The input already contains the packed
//! row, virtual-pool and texture lifetime changes from formats and metal_ops.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

#[path = "metal_driver_archive.rs"]
mod archive;
#[path = "metal_driver_bindings.rs"]
mod bindings;
#[path = "metal_driver_commands.rs"]
mod commands;
#[path = "metal_driver_dirty.rs"]
mod dirty;
#[path = "metal_driver_indices.rs"]
mod indices;
#[path = "metal_driver_learning.rs"]
mod learning;
#[path = "metal_driver_mdx.rs"]
mod mdx;
#[path = "metal_driver_pack.rs"]
mod pack;
#[path = "metal_driver_pass.rs"]
mod pass;
#[path = "metal_driver_pending.rs"]
mod pending;
#[path = "metal_driver_pool.rs"]
mod pool;
#[path = "metal_driver_reports.rs"]
mod reports;
#[path = "metal_driver_shader_map.rs"]
mod shader_map;
#[path = "metal_driver_spans.rs"]
mod spans;
#[path = "metal_driver_sparse.rs"]
mod sparse;
#[path = "metal_driver_state.rs"]
mod state;
#[path = "metal_driver_vertex.rs"]
mod vertex;
#[path = "metal_driver_write.rs"]
mod write;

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

pub fn apply(tree: &Path) -> Result<()> {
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

    Ok(fs::write(path, src)?)
}
