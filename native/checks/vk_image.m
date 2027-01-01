// Compare the original Vulkan image paths with their installed Rust bindings.
// No MTLDevice, command queue, window or GPU is created.
#import <Metal/Metal.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <assert.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

@interface ImageDescriptor : NSObject
@property NSUInteger width, height, depth, mipmapLevelCount, sampleCount, arrayLength;
@property MTLTextureType textureType;
@property MTLPixelFormat pixelFormat;
@property MTLTextureUsage usage;
@property MTLStorageMode storageMode;
@property MTLResourceOptions resourceOptions;
@end
@implementation ImageDescriptor
+ (instancetype)texture2DDescriptorWithPixelFormat:(MTLPixelFormat)pf width:(NSUInteger)w
                                           height:(NSUInteger)h mipmapped:(BOOL)mipped {
    assert(!mipped);
    ImageDescriptor *d = [self new];
    d.width = w; d.height = h; d.pixelFormat = pf; d.textureType = MTLTextureType2D;
    d.depth = d.mipmapLevelCount = d.sampleCount = d.arrayLength = 1;
    return d;
}
@end

@protocol ImageBuffer <NSObject>
- (void *)contents;
- (NSUInteger)length;
- (id<MTLTexture>)newTextureWithDescriptor:(ImageDescriptor *)d
                                    offset:(NSUInteger)off bytesPerRow:(NSUInteger)row;
@end
#define MTLBuffer ImageBuffer
#define MTLTextureDescriptor ImageDescriptor
#include "types.inc"

typedef struct {
    NSUInteger width, height, depth, mips, samples, length, type, pf, usage, storage, options, offset, pitch, alias;
} Texture;
typedef struct {
    unsigned init, alignment, errors, warnings, logs, memory, requests, uploads;
    Texture descriptors[4];
    uint8_t data[4096];
} Capture;
static Capture expected, actual, *trace;
static NSUInteger alignment;
static unsigned reject_texture, reject_memory;
static uint8_t backing[32768];
static NSUInteger buffer_length = sizeof backing;
static int no_contents;

@interface MockTexture : NSObject
@end
@implementation MockTexture
- (void)replaceRegion:(MTLRegion)region mipmapLevel:(NSUInteger)level
            withBytes:(const void *)bytes bytesPerRow:(NSUInteger)pitch {
    assert(!level && !region.origin.x && !region.origin.y);
    size_t n = region.size.height * pitch;
    assert(n <= sizeof trace->data);
    ++trace->uploads;
    memcpy(trace->data, bytes, n);
}
@end

static id<MTLTexture> texture(ImageDescriptor *d, NSUInteger off, NSUInteger pitch, int alias) {
    assert(trace->requests < 4);
    trace->descriptors[trace->requests++] = (Texture){
        d.width, d.height, d.depth, d.mipmapLevelCount, d.sampleCount, d.arrayLength, d.textureType,
        d.pixelFormat, d.usage, d.storageMode, d.resourceOptions, off, pitch, alias
    };
    if (trace->requests == reject_texture) return nil;
    return (id<MTLTexture>)[MockTexture new];
}

@interface MockDevice : NSObject <ImageBuffer>
@end
@implementation MockDevice
- (NSUInteger)minimumLinearTextureAlignmentForPixelFormat:(MTLPixelFormat)pf {
    assert(pf);
    ++trace->alignment;
    return alignment;
}
- (id<MTLTexture>)newTextureWithDescriptor:(ImageDescriptor *)d { return texture(d, 0, 0, 0); }
- (id<MTLTexture>)newTextureWithDescriptor:(ImageDescriptor *)d offset:(NSUInteger)off
                              bytesPerRow:(NSUInteger)pitch { return texture(d, off, pitch, 1); }
- (void *)contents { return no_contents ? NULL : backing; }
- (NSUInteger)length { return buffer_length; }
@end

static MockDevice *g_dev, *buffer;
struct VkDeviceMemory_T { unsigned index; };
static struct VkDeviceMemory_T memory[3] = {{1}, {2}, {3}};
static void dev_init(void) { ++trace->init; }
static id<MTLBuffer> mem_buf(VkDeviceMemory m) {
    ++trace->memory;
    return m->index == reject_memory ? nil : (buffer ?: g_dev);
}
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
#include "lifetime.inc"
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
#define die(...) abort()
#define COUNT(field, ...) do { ++trace->field; if (0) fprintf(stderr, __VA_ARGS__); } while (0)
#define OLOG(...) COUNT(logs, __VA_ARGS__)
#define LOG(...) COUNT(errors, __VA_ARGS__)
#define RED1(...) COUNT(warnings, __VA_ARGS__)
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VKB VK
#define h_vkGetImageMemoryRequirements ref_vkGetImageMemoryRequirements
#define h_vkBindImageMemory ref_vkBindImageMemory
#define g_conv ref_conv
#define g_nconv ref_nconv
#define g_capconv ref_capconv
#define g_convmu ref_convmu
#define g_conv_tmp ref_tmp
#define g_conv_tcap ref_tcap
#define conv_add ref_add
#define conv_remove ref_remove
#define conv_sync ref_sync
#include "original.inc"
#undef conv_sync
#undef conv_remove
#undef conv_add
#undef g_conv_tcap
#undef g_conv_tmp
#undef g_convmu
#undef g_capconv
#undef g_nconv
#undef g_conv
#undef h_vkBindImageMemory
#undef h_vkGetImageMemoryRequirements
#undef VKB
#undef VK

#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name chk_##name __attribute__((unused)) = h_##name
#define VKB_RUST VK_RUST
#include "staged.inc"

static uint32_t seed = 0x5417d90b;
static uint32_t next(void) { seed = seed * 1664525u + 1013904223u; return seed; }
static unsigned cases, created, rejected, layouts, binds, batches, failures, uploads;
typedef struct { VkImage ref, rust; } Pair;

static void reset(void) {
    assert(!g_nconv && !ref_nconv);
    memset(&expected, 0, sizeof expected);
    memset(&actual, 0, sizeof actual);
    reject_texture = reject_memory = 0;
    ++cases;
}
static void compare(void) {
    if (memcmp(&expected, &actual, sizeof actual) || g_nconv != ref_nconv) {
        fprintf(stderr, "Image trial %u produced different Metal or lifecycle calls\n", cases);
        abort();
    }
}

static void verify(Pair pair) {
    VkImage a = pair.ref, b = pair.rust;
    assert(a && b && a->f->vk == b->f->vk && a->f->pf == b->f->pf);
    assert(a->type == b->type && a->fmt == b->fmt && a->usage == b->usage);
    assert(a->w == b->w && a->h == b->h && a->d == b->d && a->layers == b->layers);
    assert(a->mips == b->mips && a->samples == b->samples && a->size == b->size);
    assert(a->pitch == b->pitch && a->coff == b->coff && !!a->tex == !!b->tex);
    assert(a->cbuf == b->cbuf && !!a->shadow == !!b->shadow && a->conv_synced == b->conv_synced);
    if (a->shadow) assert(!memcmp(a->shadow, b->shadow, a->size));
    compare();
}

static void requirements(Pair pair) {
    VkMemoryRequirements a, b;
    memset(&a, 0xa5, sizeof a); memset(&b, 0xa5, sizeof b);
    ref_vkGetImageMemoryRequirements(NULL, pair.ref, &a);
    h_vkGetImageMemoryRequirements(NULL, pair.rust, &b);
    assert(!memcmp(&a, &b, sizeof a));

    VkMemoryDedicatedRequirements chain[3], copy[3];
    for (int i = 2; i >= 0; --i) {
        chain[i] = (VkMemoryDedicatedRequirements){
            i == 1 ? VK_STRUCTURE_TYPE_APPLICATION_INFO : VK_STRUCTURE_TYPE_MEMORY_DEDICATED_REQUIREMENTS,
            i == 2 ? NULL : &chain[i+1], 4, 9
        };
    }
    VkImageMemoryRequirementsInfo2 info = {VK_STRUCTURE_TYPE_IMAGE_MEMORY_REQUIREMENTS_INFO_2, NULL, pair.ref};
    VkMemoryRequirements2 x, y;
    memset(&x, 0xa5, sizeof x);
    x.sType = VK_STRUCTURE_TYPE_MEMORY_REQUIREMENTS_2;
    x.pNext = cases % 3 ? chain : NULL;
    memcpy(&y, &x, sizeof y);
    ref_vkGetImageMemoryRequirements2(NULL, &info, &x);
    memcpy(copy, chain, sizeof copy);
    for (int i = 0; i < 3; ++i) {
        chain[i].prefersDedicatedAllocation = 4;
        chain[i].requiresDedicatedAllocation = 9;
    }
    info.image = pair.rust;
    h_vkGetImageMemoryRequirements2(NULL, &info, &y);
    assert(!memcmp(&x, &y, sizeof x) && !memcmp(copy, chain, sizeof copy));
    for (uint32_t i = 0; i < pair.ref->mips + 1; ++i) {
        VkImageSubresource sub = {VK_IMAGE_ASPECT_COLOR_BIT, i, next() % pair.ref->layers};
        VkSubresourceLayout r, s;
        memset(&r, 0xa5, sizeof r); memset(&s, 0xa5, sizeof s);
        ref_vkGetImageSubresourceLayout(NULL, pair.ref, &sub, &r);
        h_vkGetImageSubresourceLayout(NULL, pair.rust, &sub, &s);
        assert(!memcmp(&r, &s, sizeof r));
        ++layouts;
    }
}

static int create(VkImageCreateInfo ci, Pair *pair) {
    static struct VkImage_T sentinel;
    pair->ref = pair->rust = &sentinel;
    trace = &expected;
    VkResult a = ref_vkCreateImage(NULL, &ci, NULL, &pair->ref);
    trace = &actual;
    VkResult b = h_vkCreateImage(NULL, &ci, NULL, &pair->rust);
    assert(a == b);
    compare();
    if (a != VK_SUCCESS) {
        assert(pair->ref == &sentinel && pair->rust == &sentinel);
        ++rejected;
        return 0;
    }
    ++created;
    verify(*pair);
    requirements(*pair);
    return 1;
}

static void destroy(Pair pair) {
    assert(CFDictionaryContainsKey(g_vk_live, pair.ref));
    assert(CFDictionaryContainsKey(g_vk_live, pair.rust));
    uintptr_t released = (uintptr_t)pair.rust;
    trace = &expected;
    ref_vkDestroyImage(NULL, pair.ref, NULL);
    trace = &actual;
    h_vkDestroyImage(NULL, pair.rust, NULL);
    assert(!CFDictionaryContainsKey(g_vk_live, (void *)released));
    // Rust must reject a repeated release without reading the freed image.
    h_vkDestroyImage(NULL, (VkImage)released, NULL);
    compare();
}

static void sync_images(void) {
    if (!ref_nconv) return;
    for (unsigned pass = 0; pass < 3; ++pass) {
        // First upload, unchanged storage, then a write to each source.
        if (pass == 2) {
            for (unsigned i = 0; i < ref_nconv; ++i)
                backing[ref_conv[i]->coff] ^= 0x0f;
        }
        trace = &expected;
        ref_sync();
        trace = &actual;
        conv_sync();
        compare();
        for (unsigned i = 0; i < ref_nconv; ++i) verify((Pair){ref_conv[i], g_conv[i]});
    }
    uploads += actual.uploads;
}

static void bind(Pair pair) {
    VkDeviceSize offset = 17 + next() % 33;
    trace = &expected;
    VkResult a = ref_vkBindImageMemory(NULL, pair.ref, memory, offset);
    trace = &actual;
    VkResult b = h_vkBindImageMemory(NULL, pair.rust, memory, offset);
    assert(a == b);
    ++binds;
    if (a) ++failures;
    verify(pair);
    sync_images();
}

static void test_formats(void) {
    for (unsigned n = 0; n < 187; ++n) {
        VkFormat vk = n < 185 ? n : VK_FORMAT_A4R4G4B4_UNORM_PACK16 + n - 185;
        for (unsigned i = 0; i < 16; ++i) {
            reset();
            VkFormat views[] = {VK_FORMAT_R8_UNORM, VK_FORMAT_R32G32B32_SFLOAT};
            VkImageFormatListCreateInfo list = {
                VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, NULL, 1 + (i == 15), views
            };
            VkImageCreateInfo ci = {
                .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                .pNext = i % 2 ? &list : NULL,
                .flags = (i & 1 ? VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT : 0) |
                         (i & 2 ? VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT : 0),
                .imageType = i < 2 ? VK_IMAGE_TYPE_2D : (i - 1) % 3,
                .format = vk, .extent = {next() % 16385, next() % 16385, next() % 2049},
                .mipLevels = i, .arrayLayers = i < 2 ? 1 : i == 2 ? 6 : i == 3 ? 12 : next() % 19,
                .samples = i <= 3 ? 1 : 1u << (i % 4),
                .tiling = i == 9 ? VK_IMAGE_TILING_LINEAR : VK_IMAGE_TILING_OPTIMAL,
                .usage = i == 5 ? VK_IMAGE_USAGE_TRANSFER_SRC_BIT : next() & 255
            };
            if (!i) ci.extent = (VkExtent3D){0};
            if (i == 11) reject_texture = 1;
            Pair p;
            if (create(ci, &p)) {
                bind(p);
                destroy(p);
            }
        }
    }
}

static VkImageCreateInfo linear(VkFormat vk) {
    return (VkImageCreateInfo){
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D,
        .format = vk, .extent = {next() % 32, next() % 32, next() % 5},
        .mipLevels = next() % 2, .arrayLayers = next() % 2, .samples = next() % 2,
        .tiling = VK_IMAGE_TILING_LINEAR, .usage = next() >> 24
    };
}

static void test_linear(void) {
    static const VkFormat formats[] = {
        VK_FORMAT_R8_UNORM, VK_FORMAT_R8G8B8A8_UINT, VK_FORMAT_R32G32B32A32_SFLOAT,
        VK_FORMAT_R4G4_UNORM_PACK8, VK_FORMAT_B4G4R4A4_UNORM_PACK16, VK_FORMAT_B5G6R5_UNORM_PACK16,
        VK_FORMAT_B5G5R5A1_UNORM_PACK16, VK_FORMAT_A4R4G4B4_UNORM_PACK16, VK_FORMAT_A4B4G4R4_UNORM_PACK16,
        VK_FORMAT_D32_SFLOAT_S8_UINT, VK_FORMAT_ASTC_10x8_SRGB_BLOCK, VK_FORMAT_S8_UINT
    };
    static const NSUInteger alignments[] = {0, 1, 2, 16, 48, 64, 128, 256};
    for (unsigned f = 0; f < sizeof formats / sizeof *formats; ++f) {
        for (unsigned i = 0; i < 256; ++i) {
            reset();
            alignment = alignments[i % 8];
            Pair p;
            if (create(linear(formats[f]), &p)) {
                if (i % 9 == 0) reject_memory = 1;
                if (i % 9 == 1) reject_texture = 1;
                bind(p);
                destroy(p);
            }
        }
    }
}

static void test_batches(void) {
    for (unsigned i = 0; i < 512; ++i) {
        reset();
        Pair pairs[3];
        VkBindImageMemoryInfo a[3], b[3];
        alignment = 64;
        for (unsigned j = 0; j < 3; ++j) {
            VkImageCreateInfo ci = linear((i + j) % 2 ? VK_FORMAT_R8_UNORM : VK_FORMAT_A4B4G4R4_UNORM_PACK16);
            ci.extent.width += !ci.extent.width;
            assert(create(ci, &pairs[j]));
            a[j] = (VkBindImageMemoryInfo){
                VK_STRUCTURE_TYPE_BIND_IMAGE_MEMORY_INFO, NULL, pairs[j].ref, &memory[j], 16 + j * 64
            };
            b[j] = a[j];
            b[j].image = pairs[j].rust;
        }
        if (i % 2) reject_memory = (i / 2) % 4;
        else reject_texture = (i / 2) % 4;
        unsigned count = i % 17 ? 3 : 0;
        trace = &expected;
        VkResult x = ref_vkBindImageMemory2(NULL, count, count ? a : NULL);
        trace = &actual;
        VkResult y = h_vkBindImageMemory2(NULL, count, count ? b : NULL);
        assert(x == y);
        ++batches;
        if (x) ++failures;
        for (unsigned j = 0; j < 3; ++j) verify(pairs[j]);
        sync_images();
        for (unsigned j = 0; j < 3; ++j) destroy(pairs[j]);
    }
}

static void test_lifetime(void) {
    // Swapchain images are registered through the swapchain, never as
    // individual images. Destroy must leave their storage with the owner.
    struct VkImage_T swap = {.swap = 1};
    h_vkDestroyImage(NULL, &swap, NULL);
    assert(swap.swap == 1);
    for (unsigned i = 0; i < 256; ++i) {
        assert(!g_nconv);
        trace = &actual;
        memset(trace, 0, sizeof *trace);
        reject_texture = reject_memory = 0;
        VkImage image;
        __weak MockDevice *held;
        @autoreleasepool {
            buffer = [MockDevice new];
            held = buffer;
            VkImageCreateInfo ci = linear(VK_FORMAT_R4G4_UNORM_PACK8);
            ci.extent.width = 1 + i % 29;
            assert(h_vkCreateImage(NULL, &ci, NULL, &image) == VK_SUCCESS);
            assert(h_vkBindImageMemory(NULL, image, memory, i) == VK_SUCCESS);
            buffer = nil;
        }
        @autoreleasepool { assert(held != nil && g_nconv == 1); }
        if (i % 2) {
            // Device teardown invokes the registered destructor, then
            // drains conversion storage separately under its own lock.
            void (*release)(void *) = (void (*)(void *))(uintptr_t)CFDictionaryGetValue(g_vk_live, image);
            assert(release && vk_live_del(image));
            release(image);
            assert(g_nconv == 1);
            free(g_conv);
            g_conv = NULL;
            g_nconv = g_capconv = 0;
        } else {
            h_vkDestroyImage(NULL, image, NULL);
            assert(!g_nconv);
        }
        assert(held == nil);
    }
}

// Invalid binding cases exercise the Rust guards independently. The pin
// assumes valid backing storage and cannot safely run these cases.
static void test_invalid_binds(void) {
    alignment = 16;
    for (unsigned i = 0; i < 256; ++i) {
        trace = &actual;
        memset(trace, 0, sizeof *trace);
        reject_texture = reject_memory = 0;
        VkImage image;
        VkImageCreateInfo ci = linear(i % 2 ? VK_FORMAT_R4G4_UNORM_PACK8 : VK_FORMAT_B5G6R5_UNORM_PACK16);
        ci.extent.width = i % 31 + 1;
        assert(h_vkCreateImage(NULL, &ci, NULL, &image) == VK_SUCCESS);
        VkDeviceSize off = 1 + i;
        buffer_length = off + image->size - 1;
        assert(h_vkBindImageMemory(NULL, image, memory, off) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert(h_vkBindImageMemory(NULL, image, memory, UINT64_MAX) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
        ++buffer_length;
        no_contents = 1;
        assert(h_vkBindImageMemory(NULL, image, memory, off) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert(!g_nconv && !image->shadow && !image->cbuf);
        no_contents = 0;
        assert(h_vkBindImageMemory(NULL, image, memory, off) == VK_SUCCESS);
        uint8_t *shadow = image->shadow;
        assert(h_vkBindImageMemory(NULL, image, memory, 0) == VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert(g_nconv == 1 && image->coff == off && image->shadow == shadow);
        no_contents = 1;
        conv_sync();
        no_contents = 0;
        --buffer_length;
        conv_sync();
        assert(!image->conv_synced && !trace->uploads);
        ++buffer_length;
        conv_sync();
        assert(image->conv_synced && trace->uploads == 1);
        h_vkDestroyImage(NULL, image, NULL);
        assert(!g_nconv);
    }
    buffer_length = sizeof backing;
}

static void test_registry(void) {
    // Grow twice and remove in a permuted order. The last slot is never
    // inserted and its removal must leave the entire registry unchanged.
    struct VkImage_T *slots = calloc(514, sizeof *slots);
    assert(slots && !ref_nconv && !g_nconv);
    for (unsigned i = 0; i < 513; ++i) {
        ref_add(&slots[i]);
        conv_update(&slots[i], 1);
        assert(g_nconv == ref_nconv && g_capconv == ref_capconv);
    }
    ref_remove(&slots[513]);
    conv_update(&slots[513], 0);
    for (unsigned i = 0; i < 513; ++i) {
        assert(g_nconv == ref_nconv && !memcmp(g_conv, ref_conv, ref_nconv * sizeof *g_conv));
        VkImage entry = &slots[(i * 23) % 513];
        ref_remove(entry);
        conv_update(entry, 0);
    }
    assert(!g_nconv && !ref_nconv);
    free(slots);
}

int main(void) {
    @autoreleasepool {
        g_dev = [MockDevice new];
        for (unsigned i = 0; i < sizeof backing; ++i) backing[i] = next() >> 24;
        test_registry();
        test_formats();
        test_linear();
        test_batches();
        test_lifetime();
        test_invalid_binds();
        ref_vkDestroyImage(NULL, NULL, NULL);
        h_vkDestroyImage(NULL, NULL, NULL);
        assert(!g_nconv && !ref_nconv && uploads > 200 && failures > 200);
        free(ref_conv); free(g_conv); free(ref_tmp); free(g_conv_tmp);
        assert(CFDictionaryGetCount(g_vk_live) == 0);
        CFRelease(g_vk_live);
        g_dev = nil;
    }
    printf("Vulkan images matched %u trials, %u creates, %u rejections, %u layouts, "
           "%u binds, %u batches, %u bind failures and %u converted uploads, "
           "plus 256 lifecycle and 256 invalid-bind checks\n",
           cases, created, rejected, layouts, binds, batches, failures, uploads);
}
