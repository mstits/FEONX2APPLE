//! Replace the Rust-owned pieces in one pass over the pinned Metal host.
//! VK_RUST keeps the engine's PFN checks and Mach-O registration order.
use crate::{pinned, vk_caps, vk_cmd, vk_desc, vk_format, vk_record};
use anyhow::{Context, Result};
use std::{fs, path::Path};

const REGISTER: &str = r#"#define VK_RUST(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name; \
    DM_REGISTER("swhle", hle_ent, e_##name, {#name, (void *)h_##name})
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/vk/hle_vk.m");
    let mut text = pinned(
        &path,
        "090eb43be743482734ef0964c9203447a977b367dd227098ac72a960b2026dbd",
    )?;
    let at = text
        .find("// VKB:")
        .context("Missing Vulkan registration macros")?;
    text.insert_str(at, REGISTER);
    vk_caps::apply(&mut text)?;
    vk_format::apply(&mut text)?;
    vk_desc::apply(&mut text)?;
    vk_record::apply(&mut text)?;
    vk_cmd::apply(&mut text)?;
    fs::write(path, text)?;
    Ok(())
}
