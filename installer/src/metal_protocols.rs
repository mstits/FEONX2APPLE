// SPDX-License-Identifier: MIT
//! Metal 4 render and compute encoders share MTL4CommandEncoder. Neither
//! inherits the pre-Metal-4 MTLCommandEncoder protocol.
use crate::pinned;
use anyhow::{Result, ensure};
use std::{fs, path::Path};

fn change(src: &mut String, before: &str, after: &str, count: usize) -> Result<()> {
    ensure!(
        src.matches(before).count() == count,
        "Expected {count} Metal binding sites for {before:?}"
    );
    *src = src.replace(before, after);
    Ok(())
}

pub(super) fn bindings(src: &mut String) -> Result<()> {
    // Three draw calls used to cast through untyped id for the old entry point.
    change(src, "(id<MTLCommandEncoder>)(id)en", "en", 3)?;
    change(
        src,
        "id<MTLCommandEncoder> en",
        "id<MTL4CommandEncoder> en",
        12,
    )?;
    change(
        src,
        "enc_c_args((id<MTLComputeCommandEncoder>)en,",
        "enc_c_args((id<MTL4ComputeCommandEncoder>)en,",
        1,
    )?;
    Ok(())
}

// Both caches distinguish an absent entry from a failed lookup (NSNull).
// The cache value is an object, while the loader and PSO remain typed.
pub(super) fn geometry(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/nvn/nvn_geometry.inc");
    let mut src = pinned(
        &path,
        "2607d871d628fa38a86b34c8d89ab19b433da4c52afdb616951ecec1c10daebc",
    )?;
    change(
        &mut src,
        r#"g_geo_mesh_runfn_gen++; g_geo_mesh_runfn[[NSValue valueWithPointer:(__bridge const void *)f]] = geo_mesh_entry(lib, [@"dm_mesh_run" stringByAppendingString:[((id<MTLFunction>)f).name substringFromIndex:7]]) ?: NSNull.null;"#,
        r#"g_geo_mesh_runfn_gen++;
            id twin = geo_mesh_entry(lib, [@"dm_mesh_run" stringByAppendingString:[((id<MTLFunction>)f).name substringFromIndex:7]]);
            g_geo_mesh_runfn[[NSValue valueWithPointer:(__bridge const void *)f]] = twin ?: NSNull.null;"#,
        1,
    )?;
    change(
        &mut src,
        "os_unfair_lock_lock(&g_pso_mesh_lock); hm_put_id(&g_pso_mesh, &kk, p ?: NSNull.null);",
        "id cached = p;\n            os_unfair_lock_lock(&g_pso_mesh_lock); hm_put_id(&g_pso_mesh, &kk, cached ?: NSNull.null);",
        1,
    )?;
    fs::write(path, src)?;
    Ok(())
}
