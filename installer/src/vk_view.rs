// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan owns the view and sampler descriptions. Keep the strong
//! assignments, autorelease pools and Metal object creation together.
use anyhow::{Context, Result};

const BRIDGE: &str = r#"// Metal image-view and sampler attachments
typedef struct {
    MTLPixelFormat pixel;
    MTLTextureType kind;
    uint32_t base_level, levels, base_layer, layers;
    uint8_t swizzle[4];
    uint32_t whole;
} feo_vk_view_plan;
typedef struct {
    uint32_t mag, min, mip, address[3], anisotropy, compare, op, border, normalized;
    float bias, min_lod, max_lod;
} feo_vk_sampler_plan;
_Static_assert(sizeof(feo_vk_view_plan) == 40 && sizeof(feo_vk_sampler_plan) == 56 &&
    sizeof(VkImageViewCreateInfo) == 80 && __builtin_offsetof(VkImageViewCreateInfo, image) == 24 &&
    sizeof(VkSamplerCreateInfo) == 80 && __builtin_offsetof(VkSamplerCreateInfo, mipLodBias) == 44 &&
    sizeof(struct VkImageView_T) == 24 && sizeof(struct VkSampler_T) == 16 &&
    __builtin_offsetof(struct VkImage_T, samples) == 44 && __builtin_offsetof(fmt_t, pf) == 8,
    "Vulkan sampler and view ABI");

void feo_vk_view_attach(VkImageView v, const feo_vk_view_plan *p) {
    VkImage im = v->img;
    if (p->whole && p->pixel == im->tex.pixelFormat && p->kind == im->tex.textureType) v->tex = im->tex;
    else @autoreleasepool {
        const uint8_t *s = p->swizzle;
        NSRange slices = p->kind == MTLTextureType3D ? NSMakeRange(0, 1) : NSMakeRange(p->base_layer, p->layers);
        v->tex = [im->tex newTextureViewWithPixelFormat:p->pixel textureType:p->kind levels:NSMakeRange(p->base_level, p->levels)
            slices:slices swizzle:MTLTextureSwizzleChannelsMake(s[0], s[1], s[2], s[3])];
        if (!v->tex) LOG("[vk] [RED] cannot create image view: format %d → %lu type %lu levels %u+%u layers %u+%u",
            im->fmt, (unsigned long)p->pixel, (unsigned long)p->kind, p->base_level, p->levels, p->base_layer, p->layers);
    }
    vk_live_add(v, dtor_iview);
}
void feo_vk_sampler_attach(VkSampler s, const feo_vk_sampler_plan *p) {
    dev_init();
    @autoreleasepool {
        MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
        sd.minFilter = p->min; sd.magFilter = p->mag; sd.mipFilter = p->mip;
        sd.sAddressMode = p->address[0]; sd.tAddressMode = p->address[1]; sd.rAddressMode = p->address[2];
        sd.maxAnisotropy = p->anisotropy;
        if (p->compare) sd.compareFunction = p->op;
        sd.borderColor = p->border; sd.lodMinClamp = p->min_lod; sd.lodMaxClamp = p->max_lod;
        sd.normalizedCoordinates = p->normalized; sd.lodBias = p->bias;
        s->ref = [VkSamplerMetal new]; s->ref.descriptor = [sd copy];
        s->s = [g_dev newSamplerStateWithDescriptor:sd]; s->ref.state = s->s;
        if (!s->s) LOG("[vk] [RED] cannot create the sampler");
        vk_live_add(s, dtor_samp);
    }
}
void feo_vk_view_drop(VkImageView v) { dtor_iview(v); }
void feo_vk_sampler_drop(VkSampler s) { dtor_samp(s); }
VKB_RUST(vkCreateImageView, VkResult, VkDevice d, const VkImageViewCreateInfo *ci, const VkAllocationCallbacks *a, VkImageView *out);
VKB_RUST(vkDestroyImageView, void, VkDevice d, VkImageView v, const VkAllocationCallbacks *a);
VKB_RUST(vkCreateSampler, VkResult, VkDevice d, const VkSamplerCreateInfo *ci, const VkAllocationCallbacks *a, VkSampler *out);
VKB_RUST(vkDestroySampler, void, VkDevice d, VkSampler s, const VkAllocationCallbacks *a);

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static MTLTextureSwizzle swz(")
        .context("Vulkan swizzles")?;
    let end = start
        + text[start..]
            .find("// ---------- Descriptor sets")
            .context("Vulkan view section")?;
    text.replace_range(start..end, BRIDGE);
    Ok(())
}
