//! Keep the pinned Vulkan signatures and registration order. Only Metal
//! initialization and references to shared host objects need C accessors.
use anyhow::{Context, Result, ensure};

const HOST: &str = r#"VkInstance feo_vk_instance(int log) { g_log = log; return &g_inst; }
VkPhysicalDevice feo_vk_physical_device(void) { return &g_pdev; }
VkDevice feo_vk_device(void) { dev_init(); return &g_device; }
VkQueue feo_vk_queue(void) { return &g_queue; }
uint32_t feo_vk_viewports(void) { return max_viewports(); }
int feo_vk_timestamps(int init) { if (init) dev_init(); return g_ts_ok; }
extern void feo_vk_dedicated_req(void *);
#define dedicated_req feo_vk_dedicated_req
_Static_assert(MAX_PUSH_DESCRIPTORS == 32 && VK_KHR_PUSH_DESCRIPTOR_SPEC_VERSION == 2, "push descriptor capabilities");
_Static_assert(sizeof(struct VkSurfaceKHR_T) == sizeof(void *), "VI surface layout");
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (first, after, expected, prefix) in [
        (
            "static VkResult fill_names(",
            "// Apple Metal's read-write texture",
            16,
            HOST,
        ),
        (
            "static VkExtent2D surf_ext(",
            "// ---------- Memory and buffers",
            14,
            "",
        ),
    ] {
        let start = text.find(first).context("Vulkan capabilities start")?;
        let end = start
            + text[start..]
                .find(after)
                .context("Vulkan capabilities end")?;
        let mut out = String::from(prefix);
        let mut count = 0;
        for line in text[start..end].lines() {
            let (prefix, rest) = if let Some(rest) = line.strip_prefix("VK(") {
                ("VK_RUST(", rest)
            } else if let Some(rest) = line.strip_prefix("VKB(") {
                ("VKB_RUST(", rest)
            } else {
                continue;
            };
            let (signature, _) = rest
                .split_once(" {")
                .context("Vulkan capability signature")?;
            out.push_str(prefix);
            out.push_str(signature);
            out.push_str(";\n");
            count += 1;
        }
        ensure!(
            count == expected,
            "Expected {expected} Vulkan capability exports at {first}"
        );
        text.replace_range(start..end, &out);
    }
    Ok(())
}
