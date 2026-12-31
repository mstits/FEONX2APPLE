//! Bridge the pinned Vulkan renderer's Metal-facing types to native/vk_format.rs.
use anyhow::{Context, Result};

const DECLARATIONS: &str = r#"_Static_assert(sizeof(fmt_t) == 32 && __builtin_offsetof(fmt_t, pf) == 8 &&
               __builtin_offsetof(fmt_t, vf) == 16 && __builtin_offsetof(fmt_t, bytes) == 24 &&
               __builtin_offsetof(fmt_t, conv) == 28 && K_BLOCK == 5 && CV_D24 == 7,
               "Vulkan format ABI");
_Static_assert(sizeof(MTLClearColor) == 32 && sizeof(VkClearColorValue) == 16 &&
               sizeof(VkFormatProperties) == 12 && sizeof(VkImageFormatProperties) == 32 &&
               __builtin_offsetof(VkImageFormatProperties2, imageFormatProperties) == 16 &&
               __builtin_offsetof(VkPhysicalDeviceImageFormatInfo2, format) == 16 &&
               __builtin_offsetof(VkImageFormatListCreateInfo, pViewFormats) == 24 &&
               __builtin_offsetof(VkExternalImageFormatProperties, externalMemoryProperties) == 16 &&
               sizeof(VkExternalMemoryProperties) == 12, "Vulkan format properties ABI");

extern const fmt_t *feo_vk_fmt_of(VkFormat);
extern int feo_vk_fmt_has_depth(const fmt_t *);
extern int feo_vk_fmt_has_stencil(const fmt_t *);
extern int feo_vk_fmt_is_signed_int(const fmt_t *);
extern MTLClearColor feo_vk_fmt_clear_color(const fmt_t *, const VkClearColorValue *);
extern int feo_vk_image_view_formats_supported(const void *);
extern VkDeviceSize feo_vk_img_bytes(const fmt_t *, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t);
extern uint32_t feo_vk_conv_ob(int);
extern void feo_vk_conv_unpack(int, const uint8_t *, uint8_t *, uint32_t, uint32_t, uint32_t);

"#;

const PROPERTIES: &str = r#"NSUInteger feo_vk_texture_tier(void) { dev_init(); return g_rw_tex_tier; }
VK_RUST(vkGetPhysicalDeviceFormatProperties, void, VkPhysicalDevice pd, VkFormat format, VkFormatProperties *p);
VK_RUST(vkGetPhysicalDeviceImageFormatProperties, VkResult, VkPhysicalDevice pd, VkFormat format, VkImageType type, VkImageTiling tiling, VkImageUsageFlags usage,
        VkImageCreateFlags flags, VkImageFormatProperties *p);
VK_RUST(vkGetPhysicalDeviceImageFormatProperties2, VkResult, VkPhysicalDevice pd, const VkPhysicalDeviceImageFormatInfo2 *i, VkImageFormatProperties2 *p);
VK_RUST(vkGetImageSparseMemoryRequirements, void, VkDevice d, VkImage i, uint32_t *n, VkSparseImageMemoryRequirements *r);
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("#define FC(v, p, x, b)", "enum { CV_NONE, CV_R4G4", ""),
        (
            "#define FX(v, p, b, c)",
            "// ---------- Device-wide state",
            "",
        ),
        (
            "static int storage_image_supported(",
            "VK(vkGetImageSparseMemoryRequirements,",
            PROPERTIES,
        ),
        ("VK(vkGetImageSparseMemoryRequirements,", "\n", ""),
        (
            "static VkDeviceSize img_bytes(",
            "// ---------- Converted formats",
            "",
        ),
        (
            "static uint32_t x4(",
            "// Before a submit: every converted",
            "",
        ),
        (
            "conv_unpack(im, im->shadow, g_conv_tmp)",
            ";",
            "feo_vk_conv_unpack(im->f->conv, im->shadow, g_conv_tmp, im->w, im->h, im->pitch)",
        ),
    ] {
        let from = text.find(start).context("Missing Vulkan format start")?;
        let to = from
            + text[from..]
                .find(end)
                .context("Missing Vulkan format end")?;
        text.replace_range(from..to, replacement);
    }
    for name in [
        "fmt_of",
        "fmt_has_depth",
        "fmt_has_stencil",
        "fmt_is_signed_int",
        "fmt_clear_color",
        "image_view_formats_supported",
        "img_bytes",
        "conv_ob",
    ] {
        *text = text.replace(&format!("{name}("), &format!("feo_vk_{name}("));
    }
    let state = text
        .find("// ---------- Device-wide state")
        .context("Missing Vulkan state")?;
    text.insert_str(state, DECLARATIONS);
    Ok(())
}
