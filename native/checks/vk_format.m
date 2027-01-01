// SPDX-License-Identifier: MIT
// Compare hle_vk.m's CPU-only Vulkan format logic with the Rust host exports.
#import <Metal/Metal.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <pthread.h>
#include <string.h>

#include "formats.inc"
struct VkImage_T {
    const fmt_t *f;
    uint32_t w, h, pitch;
    uint8_t *shadow;
};
MTLReadWriteTextureTier g_rw_tex_tier, mock_tier;
unsigned inits;
static void dev_init(void) { ++inits; g_rw_tex_tier = mock_tier; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
#define VK(name, ret, ...) ret ref_##name(__VA_ARGS__)
#define h_vkGetPhysicalDeviceImageFormatProperties ref_vkGetPhysicalDeviceImageFormatProperties
#include "original.inc"
#undef h_vkGetPhysicalDeviceImageFormatProperties
#undef VK
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name
#include "staged.inc"
void staged_unpack(VkImage im, uint8_t *g_conv_tmp) {
#include "unpack.inc"
}

// Give the Rust harness access to the unmodified private functions.
#define EXPORT(name) __typeof__(&name) const ref_##name = name
EXPORT(fmt_of);
EXPORT(fmt_has_depth);
EXPORT(fmt_has_stencil);
EXPORT(fmt_is_signed_int);
EXPORT(fmt_clear_color);
EXPORT(img_bytes);
EXPORT(image_view_formats_supported);
EXPORT(conv_ob);
EXPORT(conv_unpack);
const size_t reference_format_count =
    sizeof g_fmts / sizeof *g_fmts + sizeof g_fmts_ext / sizeof *g_fmts_ext;

_Static_assert(sizeof(VkSparseImageMemoryRequirements) == 48, "sparse output");
_Static_assert(sizeof(VkExternalImageFormatProperties) == 32, "external output");
_Static_assert(sizeof(VkImageFormatProperties2) == 48, "image output");
_Static_assert(sizeof(struct VkImage_T) == 32 && offsetof(struct VkImage_T, pitch) == 16, "image ABI");
_Static_assert(CV_NONE == 0 && CV_R4G4 == 1 && CV_D24 == 7, "conversion range");
_Static_assert(VK_FORMAT_R8_UNORM == 9 && VK_FORMAT_R32G32B32_SFLOAT == 106 &&
               VK_FORMAT_BC1_RGB_SRGB_BLOCK == 132 && VK_FORMAT_A4R4G4B4_UNORM_PACK16 == 1000340000 &&
               VK_FORMAT_A4B4G4R4_UNORM_PACK16 == 1000340001, "view formats");
_Static_assert(VK_STRUCTURE_TYPE_APPLICATION_INFO == 0 && VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT == 1 &&
               VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2 == 1000059003 &&
               VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2 == 1000059004 &&
               VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO == 1000071000 &&
               VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES == 1000071001 &&
               VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO == 1000147000, "extension tags");
