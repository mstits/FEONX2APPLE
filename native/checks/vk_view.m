// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>

struct Trace {
    int newView, newSampler, copied, device, success, reused;
    VkFormat format;
    MTLPixelFormat pixel;
    MTLTextureType kind;
    NSRange levels, slices;
    MTLTextureSwizzleChannels channels;
    NSUInteger sampler[10];
    float bias, minLod, maxLod;
    char log[256];
};
static struct Trace trace;
static int fail;

@interface Texture : NSObject
@property MTLPixelFormat pixelFormat;
@property MTLTextureType textureType;
@end
@implementation Texture
- (id<MTLTexture>)newTextureViewWithPixelFormat:(MTLPixelFormat)pixel textureType:(MTLTextureType)kind
            levels:(NSRange)levels slices:(NSRange)slices swizzle:(MTLTextureSwizzleChannels)channels {
    ++trace.newView;
    trace.pixel = pixel; trace.kind = kind; trace.levels = levels; trace.slices = slices;
    trace.channels = channels;
    return fail ? nil : (id)[NSObject new];
}
@end

@interface Descriptor : NSObject <NSCopying>
@property NSUInteger minFilter, magFilter, mipFilter, sAddressMode, tAddressMode, rAddressMode;
@property NSUInteger maxAnisotropy, compareFunction, borderColor;
@property float lodMinClamp, lodMaxClamp, lodBias;
@property BOOL normalizedCoordinates;
@end
@implementation Descriptor
- (instancetype)init {
    if ((self = [super init])) self.compareFunction = 123;
    return self;
}
- (id)copyWithZone:(NSZone *)zone {
    (void)zone;
    ++trace.copied;
    return [Descriptor new];
}
@end
@interface Device : NSObject
@end
@implementation Device
- (id<MTLSamplerState>)newSamplerStateWithDescriptor:(Descriptor *)sd {
    ++trace.newSampler;
    NSUInteger values[] = {sd.minFilter, sd.magFilter, sd.mipFilter, sd.sAddressMode, sd.tAddressMode,
        sd.rAddressMode, sd.maxAnisotropy, sd.compareFunction, sd.borderColor, sd.normalizedCoordinates};
    memcpy(trace.sampler, values, sizeof values);
    trace.minLod = sd.lodMinClamp; trace.maxLod = sd.lodMaxClamp; trace.bias = sd.lodBias;
    return fail ? nil : (id)[NSObject new];
}
@end
@interface VkSamplerMetal : NSObject
@property(strong) Descriptor *descriptor;
@property(strong) id<MTLSamplerState> state;
@end
@implementation VkSamplerMetal
@end
static Device *g_dev;
static void dev_init(void) { ++trace.device; }
#define MTLSamplerDescriptor Descriptor
#define die(...) abort()
#define LOG(...) snprintf(trace.log, sizeof trace.log, __VA_ARGS__)
#include "types.inc"
#include "registry.inc"
extern const fmt_t *feo_vk_fmt_of(VkFormat);
#define VKB(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VKB_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(PFN_##name, __typeof__(&h_##name)), #name)
#include "reference.inc"
#include "adapted.inc"

static struct Trace view(const VkImageViewCreateInfo *info, int rust) {
    memset(&trace, 0, sizeof trace);
    PFN_vkCreateImageView make = rust ? h_vkCreateImageView : ref_vkCreateImageView;
    PFN_vkDestroyImageView drop = rust ? h_vkDestroyImageView : ref_vkDestroyImageView;
    __weak id weak;
    @autoreleasepool {
        VkImageView v = NULL;
        assert(make(NULL, info, NULL, &v) == VK_SUCCESS && v && v->img == info->image);
        assert(CFDictionaryGetCount(g_vk_live) == 1);
        weak = v->tex;
        trace.success = v->tex != nil; trace.format = v->fmt;
        trace.reused = v->tex == info->image->tex;
        drop(NULL, v, NULL);
        drop(NULL, v, NULL);
        drop(NULL, NULL, NULL);
    }
    assert((weak != nil) == trace.reused);
    assert(CFDictionaryGetCount(g_vk_live) == 0);
    return trace;
}

static struct Trace sampler(const VkSamplerCreateInfo *info, int rust) {
    memset(&trace, 0, sizeof trace);
    PFN_vkCreateSampler make = rust ? h_vkCreateSampler : ref_vkCreateSampler;
    PFN_vkDestroySampler drop = rust ? h_vkDestroySampler : ref_vkDestroySampler;
    __weak id weakState, weakRef, weakDescriptor;
    @autoreleasepool {
        VkSampler s = NULL;
        assert(make(NULL, info, NULL, &s) == VK_SUCCESS && s && s->ref);
        assert(s->ref.descriptor && s->s == s->ref.state && CFDictionaryGetCount(g_vk_live) == 1);
        weakRef = s->ref; weakState = s->s; weakDescriptor = s->ref.descriptor;
        trace.success = s->s != nil;
        drop(NULL, s, NULL);
        drop(NULL, s, NULL);
        drop(NULL, NULL, NULL);
    }
    assert(!weakRef && !weakState && !weakDescriptor);
    assert(CFDictionaryGetCount(g_vk_live) == 0);
    return trace;
}

static uint32_t seed = 0x7b49aaed;
static uint32_t next(void) { return seed = seed * 1664525u + 1013904223u; }
static float value(unsigned i) {
    const float cases[] = {NAN, INFINITY, -INFINITY, -0.f, 0.f, 1.f, 1.99f, 15.99f, 16.f, 100.f, -100.f};
    return i % 16 < 11 ? cases[i % 16] : (float)((int)(next() % 700) - 350) / 16;
}

int main(void) {
    g_dev = [Device new];
    unsigned reused = 0, failed = 0;
    for (unsigned round = 0; round < 1024; ++round) @autoreleasepool {
        fail = round % 13 == 7;
        VkFormat formats[] = {VK_FORMAT_R8_UNORM, VK_FORMAT_D32_SFLOAT_S8_UINT, VK_FORMAT_BC1_RGB_UNORM_BLOCK,
            VK_FORMAT_BC1_RGB_SRGB_BLOCK, VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_BC1_RGBA_SRGB_BLOCK};
        VkFormat fmt = formats[round % 6];
        Texture *texture = [Texture new];
        struct VkImage_T image = { .tex = (id)texture, .fmt = fmt, .f = fmt_of(fmt), .mips = 1 + next() % 8,
            .layers = 1 + next() % 18, .samples = round & 2 ? 4 : 1 };
        texture.pixelFormat = image.f->pf;
        texture.textureType = image.samples > 1 ? MTLTextureType2DMultisample : MTLTextureType2D;
        VkImageViewCreateInfo vi = { .image = &image, .format = fmt, .viewType = VK_IMAGE_VIEW_TYPE_2D,
            .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, VK_REMAINING_MIP_LEVELS, 0, VK_REMAINING_ARRAY_LAYERS} };
        if (round % 5) {
            vi.format = round % 7 == 0 ? VK_FORMAT_R8_SSCALED : round % 7 == 1 ? VK_FORMAT_UNDEFINED :
                        round % 7 == 2 ? VK_FORMAT_D32_SFLOAT_S8_UINT : formats[next() % 6];
            vi.viewType = round % 8;
            vi.components = (VkComponentMapping){next() % 8, next() % 8, next() % 8, next() % 8};
            vi.subresourceRange.aspectMask = round & 1 ? VK_IMAGE_ASPECT_STENCIL_BIT : VK_IMAGE_ASPECT_COLOR_BIT;
            vi.subresourceRange.baseMipLevel = next() % image.mips;
            vi.subresourceRange.baseArrayLayer = next() % image.layers;
            if (round & 4) vi.subresourceRange.levelCount = 1;
            if (round & 8) vi.subresourceRange.layerCount = 1;
        }
        struct Trace a = view(&vi, 0), b = view(&vi, 1);
        assert(!memcmp(&a, &b, sizeof a));
        reused += a.reused; failed += !a.success;
        VkSamplerCreateInfo si = { .magFilter = round % 3, .minFilter = round / 3 % 3, .mipmapMode = round % 2,
            .addressModeU = round % 6, .addressModeV = round / 6 % 6, .addressModeW = round / 36 % 6,
            .mipLodBias = value(round), .anisotropyEnable = (round >> 4) & 1, .maxAnisotropy = value(round + 3),
            .compareEnable = round & 1, .compareOp = round / 2 % 8, .minLod = value(round + 5), .maxLod = value(round + 7),
            .borderColor = round % 8, .unnormalizedCoordinates = (round >> 5) & 1 };
        a = sampler(&si, 0); b = sampler(&si, 1);
        assert(!memcmp(&a, &b, sizeof a) && a.success == !fail);
    }
    CFRelease(g_vk_live);
    assert(reused && failed);
    printf("Vulkan image views and samplers matched in 1024 rounds, %u reuses and %u view failures\n", reused, failed);
}
