//! Install the exception boundary for the pinned C++ SPIRV-Cross API.
//! Preparation and the public translation entry points both live in Rust.
use crate::pinned;
use anyhow::Result;
use std::{fs, path::Path};

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let vk = tree.join("dm/gfx/vk");
    pinned(
        &vk.join("vk_spirv.h"),
        "6d00f058433367e4eda1890bebdc59f52551458f791b18da6ba5d586b4f0c0d0",
    )?;
    let path = vk.join("vk_spirv.cpp");
    pinned(
        &path,
        "2241e3c0d717bdf2e289d9857db91036f525176e9b746484aba0e0a8ca5836d5",
    )?;
    fs::write(path, include_bytes!("../../native/vk_spirv.cpp"))?;
    Ok(())
}
