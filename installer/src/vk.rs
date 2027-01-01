//! Replace the Rust-owned pieces in one pass over the pinned Metal host.
//! VK_RUST keeps the engine's PFN checks and Mach-O registration order.
use crate::{
    pinned, vk_caps, vk_cmd, vk_desc, vk_format, vk_image, vk_lookup, vk_memory, vk_pipeline,
    vk_record, vk_submit, vk_swap, vk_sync, vk_view,
};
use anyhow::{Context, Result};
use std::{fs, path::Path};

const REGISTER: &str = r#"#define VK_RUST(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name; \
    DM_REGISTER("swhle", hle_ent, e_##name, {#name, (void *)h_##name})
// Keep the host stack switch for Vulkan calls that may enter Metal.
#define VKB_RUST(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name; \
    extern const char h_##name##_bs[]; \
    __asm__(".text\n.p2align 2\n.globl _h_" #name "_bs\n.private_extern _h_" #name "_bs\n_h_" #name "_bs:\n" \
            "    adrp x16, _h_" #name "@PAGE\n    add x16, x16, _h_" #name "@PAGEOFF\n    b _dm_bigstack_enter\n"); \
    DM_REGISTER("swhle", hle_ent, e_##name, {#name, (void *)h_##name##_bs})
// VKB: Metal calls above retain the big host stack entry.
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/vk/hle_vk.m");
    let mut text = pinned(
        &path,
        "090eb43be743482734ef0964c9203447a977b367dd227098ac72a960b2026dbd",
    )?;
    let first = text.find("// VK:").context("Vulkan declarations")?;
    let aliases = text.find("// VK_ALIAS:").context("Vulkan aliases")?;
    text.replace_range(first..aliases, REGISTER);
    vk_caps::apply(&mut text)?;
    vk_format::apply(&mut text)?;
    vk_desc::apply(&mut text)?;
    vk_record::apply(&mut text)?;
    vk_cmd::apply(&mut text)?;
    vk_memory::apply(&mut text)?;
    vk_image::apply(&mut text)?;
    vk_view::apply(&mut text)?;
    vk_pipeline::apply(&mut text)?;
    vk_submit::apply(&mut text)?;
    vk_sync::apply(&mut text)?;
    vk_swap::apply(&mut text)?;
    vk_lookup::apply(&mut text)?;
    crate::vk_table::apply(&mut text)?;
    crate::vk_shader::apply(&mut text)?;
    crate::vk_pass::apply(&mut text)?;
    crate::vk_bind::apply(&mut text)?;
    crate::vk_draw::apply(&mut text)?;
    crate::vk_fan::apply(&mut text)?;
    crate::vk_transfer::apply(&mut text)?;
    crate::vk_replay::apply(&mut text)?;
    fs::write(path, text)?;
    Ok(())
}
