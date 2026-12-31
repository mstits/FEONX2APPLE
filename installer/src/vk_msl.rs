//! Only the SPIRV-Cross C++ API and its exceptions stay on this side of the ABI.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let vk = tree.join("dm/gfx/vk");
    pinned(
        &vk.join("vk_spirv.h"),
        "6d00f058433367e4eda1890bebdc59f52551458f791b18da6ba5d586b4f0c0d0",
    )?;
    let path = vk.join("vk_spirv.cpp");
    // Pin the intermediate file too. Only accept the output of vk_prepare.
    let prepared = pinned(
        &path,
        "18552521e133798c601bad3014102dd4815005cffde53a4054865d4b88b2095f",
    )?;
    let start = prepared
        .find("extern \"C\" int feo_vk_prepare(")
        .context("Missing Vulkan preparation ABI")?;
    let end = prepared
        .find("bool is_ident_char(")
        .context("Missing Vulkan preparation boundary")?;
    let callback = prepared
        .get(start..end)
        .context("Invalid Vulkan preparation bridge")?;
    const SHIM: &str = include_str!("../../native/vk_spirv.cpp");
    fs::write(path, SHIM.replace("// @PREPARATION@", callback))?;
    Ok(())
}
