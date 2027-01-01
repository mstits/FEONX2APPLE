//! Preserve Vulkan PFN checks and delegate the two lookups to the Rust
//! dispatcher, which already indexes the image's swhle section.
use anyhow::{Context, Result};

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let from = text
        .find("static void *vk_lookup(")
        .context("Vulkan lookup")?;
    let to = from
        + text[from..]
            .find("#include \"hle_vk_teardown.inc\"")
            .context("Vulkan teardown")?;
    text.replace_range(
        from..to,
        r#"VK_RUST(vkGetInstanceProcAddr, PFN_vkVoidFunction, VkInstance i, const char *name);
VK_RUST(vkGetDeviceProcAddr, PFN_vkVoidFunction, VkDevice d, const char *name);
"#,
    );
    Ok(())
}
