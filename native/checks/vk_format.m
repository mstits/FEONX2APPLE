// Compare hle_vk.m's CPU-only Vulkan format logic with the Rust host exports.
#import <Metal/Metal.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <assert.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "formats.inc"
struct VkImage_T {
    const fmt_t *f;
    uint32_t w, h, pitch;
    uint8_t *shadow;
};
static MTLReadWriteTextureTier g_rw_tex_tier, mock_tier;
static unsigned inits;
static void dev_init(void) { ++inits; g_rw_tex_tier = mock_tier; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define h_vkGetPhysicalDeviceImageFormatProperties ref_vkGetPhysicalDeviceImageFormatProperties
#include "original.inc"
#undef h_vkGetPhysicalDeviceImageFormatProperties
#undef VK
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name
#include "staged.inc"
static void staged_unpack(VkImage im, uint8_t *g_conv_tmp) {
#include "unpack.inc"
}

static uint32_t seed = 0x3b7a462d;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static unsigned lookups, mapped, props, clears, sizes, images, chains, uploads;

static void verify_mapping(VkFormat vk) {
    const fmt_t *a = fmt_of(vk), *b = feo_vk_fmt_of(vk);
    assert(b == feo_vk_fmt_of(vk));
    assert(!!a == !!b);
    assert(fmt_has_depth(a) == feo_vk_fmt_has_depth(b));
    assert(fmt_has_stencil(a) == feo_vk_fmt_has_stencil(b));
    assert(fmt_is_signed_int(a) == feo_vk_fmt_is_signed_int(b));
    ++lookups;

    for (unsigned tier = 0; tier < 4; ++tier) {
        VkFormatProperties x, y;
        memset(&x, 0x5a, sizeof x);
        memset(&y, 0x5a, sizeof y);
        mock_tier = tier;
        unsigned before = inits;
        ref_vkGetPhysicalDeviceFormatProperties(NULL, vk, &x);
        g_rw_tex_tier = 0;
        h_vkGetPhysicalDeviceFormatProperties(NULL, vk, &y);
        assert(inits == before + 2 && !memcmp(&x, &y, sizeof x));
        ++props;
    }

    for (unsigned i = 0; i < 12; ++i) {
        VkClearColorValue c = {.uint32 = {0x80000000u, 0xffffffffu, 0x7f800000u, 0x7fffffffu}};
        if (i) for (unsigned j = 0; j < 4; ++j) c.uint32[j] = next();
        MTLClearColor x = fmt_clear_color(a, &c), y = feo_vk_fmt_clear_color(b, &c);
        assert(!memcmp(&x, &y, sizeof x));
        ++clears;
    }
    if (!a) return;
    assert(a->vk == b->vk && a->pf == b->pf && a->vf == b->vf && a->bytes == b->bytes);
    assert(a->bw == b->bw && a->bh == b->bh && a->kind == b->kind && a->conv == b->conv);
    ++mapped;

    for (unsigned i = 0; i < 256; ++i) {
        uint32_t w = i < 16 ? i : next() % 16385;
        uint32_t h = i < 16 ? 15 - i : next() % 16385;
        uint32_t d = i % 3 ? 1 : next() % 2049;
        uint32_t mips = i % 16, layers = next() % 2049, samples = 1u << (i % 4);
        if (i == 255) w = h = d = layers = samples = UINT32_MAX;
        assert(img_bytes(a, w, h, d, mips, layers, samples) ==
               feo_vk_img_bytes(b, w, h, d, mips, layers, samples));
        ++sizes;
    }
}

// Compare v1's unchanged failure output with its pinned implementation, then
// exercise v2's distinct zero-on-error and conditional pNext write semantics.
static void verify_images(VkFormat vk, unsigned scenario) {
    VkImageType type = scenario % 3;
    VkImageTiling tiling = (scenario / 3) % 2;
    VkImageUsageFlags usage = ((scenario / 6) % 4) << 4 | (next() & 15);
    VkImageCreateFlags flags = ((scenario / 24) % 2) << 4 | (next() & 15);
    VkImageFormatProperties a, b;
    memset(&a, 0xa5, sizeof a);
    memset(&b, 0xa5, sizeof b);
    VkResult x = ref_vkGetPhysicalDeviceImageFormatProperties(NULL, vk, type, tiling, usage, flags, &a);
    VkResult y = h_vkGetPhysicalDeviceImageFormatProperties(NULL, vk, type, tiling, usage, flags, &b);
    assert(x == y && !memcmp(&a, &b, sizeof a));
    ++images;

    VkFormat views[] = {VK_FORMAT_R8_UNORM, VK_FORMAT_A4B4G4R4_UNORM_PACK16, vk};
    VkImageFormatListCreateInfo tail = {
        VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, NULL, scenario % 4, views
    };
    VkPhysicalDeviceExternalImageFormatInfo external = {
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO, &tail,
        scenario % 5 == 1 ? VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT : 0
    };
    VkBaseInStructure unknown = {VK_STRUCTURE_TYPE_APPLICATION_INFO, (const void *)&external};
    VkFormat extra = scenario % 7 ? VK_FORMAT_BC1_RGB_SRGB_BLOCK : VK_FORMAT_R32G32B32_SFLOAT;
    VkImageFormatListCreateInfo list = {
        VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, &unknown, scenario % 2,
        scenario % 2 ? &extra : NULL
    };
    VkPhysicalDeviceImageFormatInfo2 info = {
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2, scenario % 11 ? &list : NULL,
        vk, type, tiling, usage, flags
    };
    assert(image_view_formats_supported(info.pNext) == feo_vk_image_view_formats_supported(info.pNext));

    VkExternalImageFormatProperties extensions[3], initial[3], expected[3];
    memset(extensions, 0xc3, sizeof extensions);
    for (unsigned i = 0; i < 3; ++i) {
        extensions[i].sType = i == 1 ? VK_STRUCTURE_TYPE_APPLICATION_INFO :
                                        VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES;
        extensions[i].pNext = i < 2 ? &extensions[i+1] : NULL;
    }
    memcpy(initial, extensions, sizeof initial);
    VkImageFormatProperties2 left, right;
    memset(&left, 0xa5, sizeof left);
    left.sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2;
    left.pNext = scenario % 13 ? extensions : NULL;
    memcpy(&right, &left, sizeof right);
    x = ref_vkGetPhysicalDeviceImageFormatProperties2(NULL, &info, &left);
    memcpy(expected, extensions, sizeof expected);
    memcpy(extensions, initial, sizeof initial);
    y = h_vkGetPhysicalDeviceImageFormatProperties2(NULL, &info, &right);
    assert(x == y && !memcmp(&left, &right, sizeof left));
    assert(!memcmp(extensions, expected, sizeof expected));
    ++chains;

    VkSparseImageMemoryRequirements r, s;
    memset(&r, 0xa5, sizeof r);
    memset(&s, 0xa5, sizeof s);
    uint32_t m = next(), n = m;
    ref_vkGetImageSparseMemoryRequirements(NULL, NULL, &m, scenario % 2 ? &r : NULL);
    h_vkGetImageSparseMemoryRequirements(NULL, NULL, &n, scenario % 2 ? &s : NULL);
    assert(m == n && !memcmp(&r, &s, sizeof r));
}

static void verify_upload(int conv, unsigned round) {
    const uint32_t in = conv == CV_R4G4 ? 1 : 2;
    const uint32_t out = conv_ob(conv);
    assert(out == feo_vk_conv_ob(conv));
    // The last run exhausts every packed 8- or 16-bit input for each converter.
    uint32_t w = round == 256 ? 256 : round;
    uint32_t h = round == 256 ? 256 : next() % 12;
    uint32_t stride = in * w + next() % 19;
    size_t offset = 1 + next() % 15;
    size_t src_size = offset + (size_t)stride * h;
    size_t dst_size = offset + (size_t)w * h * out + 31;
    uint8_t *src = malloc(src_size), *a = malloc(dst_size), *b = malloc(dst_size);
    assert(src && a && b);
    memset(src, 0xdd, src_size);
    memset(a, 0x55, dst_size);
    memset(b, 0x55, dst_size);
    for (uint32_t row = 0; row < h; ++row) {
        for (uint32_t col = 0; col < w; ++col) {
            uint32_t v = round == 256 ? row * w + col : next() >> 16;
            uint8_t *p = src + offset + row * stride + col * in;
            p[0] = v;
            if (in == 2) p[1] = v >> 8;
        }
    }
    fmt_t format = {.conv = conv};
    struct VkImage_T image = {&format, w, h, stride, src + offset};
    conv_unpack(&image, image.shadow, a + offset);
    staged_unpack(&image, b + offset);
    assert(!memcmp(a, b, dst_size));
    ++uploads;
    free(src);
    free(a);
    free(b);
}

int main(void) {
    for (unsigned n = 0; n < 512; ++n) {
        VkFormat vk = n < 256 ? n : n < 264 ? VK_FORMAT_A4R4G4B4_UNORM_PACK16 + n - 258 :
                      n == 264 ? UINT32_MAX : next() | 0x80000000u;
        verify_mapping(vk);
        for (unsigned i = 0; i < 48; ++i) verify_images(vk, i);
    }
    assert(mapped == sizeof g_fmts / sizeof *g_fmts + sizeof g_fmts_ext / sizeof *g_fmts_ext);
    for (int conv = CV_NONE; conv <= CV_D24; ++conv)
        for (unsigned i = 0; i <= 256; ++i) verify_upload(conv, i);
    printf("Vulkan: %u format lookups (%u mapped), %u tier queries, %u clears, %u image sizes, "
           "%u image and sparse queries, %u extension chains, %u packed uploads passed\n",
           lookups, mapped, props, clears, sizes, images, chains, uploads);
}
