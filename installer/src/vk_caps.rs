//! Keep the pinned Vulkan signatures and registration order. Only Metal
//! initialization and references to shared host objects need C accessors.
use anyhow::{Context, Result, ensure};

const HOST: &str = r#"VkInstance feo_vk_instance(int log) { g_log = log; return &g_inst; }
VkPhysicalDevice feo_vk_physical_device(void) { return &g_pdev; }
VkQueue feo_vk_queue(void) { return &g_queue; }
uint32_t feo_vk_viewports(void) { return max_viewports(); }
int feo_vk_timestamps(int init) { if (init) dev_init(); return g_ts_ok; }
extern void feo_vk_dedicated_req(void *);
static inline void dedicated_req(void *pn) { feo_vk_dedicated_req(pn); }
_Static_assert(MAX_PUSH_DESCRIPTORS == 32 && VK_KHR_PUSH_DESCRIPTOR_SPEC_VERSION == 2, "push descriptor capabilities");
_Static_assert(sizeof(struct VkSurfaceKHR_T) == sizeof(void *), "VI surface layout");
"#;

const CREATE_DEVICE: &str = r#"extern VkResult feo_vk_create_device(const VkDeviceCreateInfo *, VkDevice, VkDevice *);
VKB(vkCreateDevice, VkResult, VkPhysicalDevice pd, const VkDeviceCreateInfo *ci, const VkAllocationCallbacks *a, VkDevice *out) {
    (void)pd; (void)a; dev_init();
    return feo_vk_create_device(ci, &g_device, out);
}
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
            if let Some(rest) = line.strip_prefix("VK(") {
                let (signature, _) = rest
                    .split_once(" {")
                    .context("Vulkan capability signature")?;
                out.push_str("VK_RUST(");
                out.push_str(signature);
                out.push_str(";\n");
            } else if line.starts_with("VKB(vkCreateDevice,") {
                out.push_str(CREATE_DEVICE);
            } else {
                continue;
            }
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
