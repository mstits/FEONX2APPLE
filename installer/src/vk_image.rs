//! Preserve the renderer's strong references and converted-image registry.
//! Rust selects texture and memory layouts before the Metal calls.
use anyhow::{Context, Result};

const IMAGES: &str = r#"// The teardown path also owns these allocations. Serialize changes and
// uploads with the same mutex it holds while draining the registry.
static VkImage *g_conv; static size_t g_nconv, g_capconv; static pthread_mutex_t g_convmu = PTHREAD_MUTEX_INITIALIZER;
static uint8_t *g_conv_tmp; static size_t g_conv_tcap;
extern void feo_vk_image_slots(VkImage, int, VkImage **, size_t *, size_t *);
extern NSUInteger feo_vk_image_stage(VkImage, const uint8_t *, NSUInteger, uint8_t **, size_t *);
void *feo_vk_image_resize(void *ptr, size_t n) {
    void *p = realloc(ptr, n);
    if (!p) die("[vk] out of memory %zu", n);
    return p;
}
static void conv_update(VkImage im, int add) {
    pthread_mutex_lock(&g_convmu);
    feo_vk_image_slots(im, add, &g_conv, &g_nconv, &g_capconv);
    pthread_mutex_unlock(&g_convmu);
}
static void conv_sync(void) {
    pthread_mutex_lock(&g_convmu);
    for (size_t i = 0; i < g_nconv; i++) {
        VkImage im = g_conv[i]; id<MTLBuffer> b = im->cbuf;
        if (!b || !im->tex) continue;
        NSUInteger row = feo_vk_image_stage(im, b.contents, b.length, &g_conv_tmp, &g_conv_tcap);
        if (!row) continue;
        feo_vk_conv_unpack(im->f->conv, im->shadow, g_conv_tmp, im->w, im->h, im->pitch);
        [im->tex replaceRegion:MTLRegionMake2D(0, 0, im->w, im->h) mipmapLevel:0 withBytes:g_conv_tmp bytesPerRow:row];
        im->conv_synced = 1;
    }
    pthread_mutex_unlock(&g_convmu);
}

// Rust image creation, layout and memory binding.
typedef struct {
    uint32_t width, height, depth, mips, layers, samples;
    MTLTextureType type;
    NSUInteger length;
    MTLTextureUsage usage;
} feo_vk_image_plan;
_Static_assert(sizeof(feo_vk_image_plan) == 48 && __builtin_offsetof(feo_vk_image_plan, type) == 24 &&
               __builtin_offsetof(VkImageCreateInfo, usage) == 56 &&
               sizeof(struct VkImage_T) == 104 && __builtin_offsetof(struct VkImage_T, f) == 8 &&
               __builtin_offsetof(struct VkImage_T, size) == 48 && __builtin_offsetof(struct VkImage_T, pitch) == 68 &&
               __builtin_offsetof(struct VkImage_T, coff) == 80 && __builtin_offsetof(struct VkImage_T, swap) == 100 &&
               sizeof(VkBindImageMemoryInfo) == 40 && sizeof(VkMemoryRequirements) == 24 &&
               __builtin_offsetof(VkMemoryRequirements2, memoryRequirements) == 16 &&
               sizeof(VkImageSubresource) == 12 && sizeof(VkSubresourceLayout) == 40, "Vulkan image ABI");

void feo_vk_image_init(void) { dev_init(); }
NSUInteger feo_vk_image_alignment(MTLPixelFormat pf) { return [g_dev minimumLinearTextureAlignmentForPixelFormat:pf]; }
void feo_vk_image_unmapped(VkFormat format) { LOG("[vk] [RED] image format %d not mapped", format); }
VkImage feo_vk_image_create(const VkImageCreateInfo *ci, const fmt_t *f, feo_vk_image_plan *p) {
    if (!p) return zalloc(sizeof(struct VkImage_T)); // Buffer-backed storage is allocated on bind.
    if (ci->tiling == VK_IMAGE_TILING_LINEAR) RED1("linear image %ux%u format %d levels %u layers %u: content does not follow the bound memory", ci->extent.width, ci->extent.height, ci->format, ci->mipLevels, ci->arrayLayers);
    @autoreleasepool {
        MTLTextureDescriptor *td = [MTLTextureDescriptor new];
        td.pixelFormat = f->pf; td.width = p->width; td.height = p->height; td.depth = p->depth;
        td.mipmapLevelCount = p->mips; td.sampleCount = p->samples;
        td.textureType = p->type; td.arrayLength = p->length; td.usage = p->usage; td.storageMode = MTLStorageModePrivate;
        id<MTLTexture> tex = [g_dev newTextureWithDescriptor:td];
        if (!tex) {
            LOG("[vk] [RED] cannot create image %ux%ux%u format %d levels %u layers %u", ci->extent.width, ci->extent.height, ci->extent.depth, ci->format, ci->mipLevels, p->layers);
            return NULL;
        }
        p->width = (uint32_t)td.width; p->height = (uint32_t)td.height; p->depth = (uint32_t)td.depth;
        p->mips = (uint32_t)td.mipmapLevelCount;
        VkImage im = zalloc(sizeof *im);
        im->tex = tex;
        return im;
    }
}
// The converted image owns the buffer even after guest memory is freed.
// Clear this strong field on both explicit destruction and device teardown.
static void feo_vk_image_dtor(void *p) {
    VkImage im = p;
    im->cbuf = nil;
    dtor_img(p);
}
void feo_vk_image_publish(VkImage im, int linear) {
    vk_live_add(im, feo_vk_image_dtor);
    if (linear) OLOG("CreateImage %p %ux%u format %d linear (pitch %u) usage %#x", (void *)im, im->w, im->h, im->fmt, im->pitch, im->usage);
    else OLOG("CreateImage %p %ux%ux%u format %d levels %u layers %u usage %#x", (void *)im, im->w, im->h, im->d, im->fmt, im->mips, im->layers, im->usage);
}
int feo_vk_image_detach(VkImage im) { return vk_live_del(im); }
void feo_vk_image_dispose(VkImage im) {
    if (im->shadow) conv_update(im, 0);
    feo_vk_image_dtor(im);
}
int feo_vk_image_bind(VkImage im, VkDeviceMemory m, VkDeviceSize off, MTLTextureUsage usage, int converted) {
    id<MTLBuffer> b = mem_buf(m);
    if (!b) return 0;
    @autoreleasepool {
        if (converted && (off > b.length || im->size > b.length - off || !b.contents)) return 0;
        MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:im->f->pf width:im->w height:im->h mipmapped:NO];
        td.storageMode = MTLStorageModeShared;
        if (!converted) td.resourceOptions = MTLResourceStorageModeShared;
        td.usage = usage;
        im->tex = converted ? [g_dev newTextureWithDescriptor:td] :
                              [b newTextureWithDescriptor:td offset:off bytesPerRow:im->pitch];
    }
    if (!im->tex) {
        if (!converted) LOG("[vk] [RED] cannot create linear image %ux%u format %d (offset %llu pitch %u)", im->w, im->h, im->fmt, (unsigned long long)off, im->pitch);
        return 0;
    }
    if (converted) im->cbuf = b;
    return 1;
}
void feo_vk_image_track(VkImage im) {
    im->shadow = zalloc(im->size);
    conv_update(im, 1);
}

VKB_RUST(vkCreateImage, VkResult, VkDevice d, const VkImageCreateInfo *ci, const VkAllocationCallbacks *a, VkImage *out);
VKB_RUST(vkDestroyImage, void, VkDevice d, VkImage im, const VkAllocationCallbacks *a);
VK_RUST(vkGetImageMemoryRequirements, void, VkDevice d, VkImage im, VkMemoryRequirements *r);
VK_RUST(vkGetImageMemoryRequirements2, void, VkDevice d, const VkImageMemoryRequirementsInfo2 *i, VkMemoryRequirements2 *r);
VK_RUST(vkGetImageSubresourceLayout, void, VkDevice d, VkImage im, const VkImageSubresource *sr, VkSubresourceLayout *l);
VKB_RUST(vkBindImageMemory, VkResult, VkDevice d, VkImage im, VkDeviceMemory m, VkDeviceSize off);
VKB_RUST(vkBindImageMemory2, VkResult, VkDevice d, uint32_t n, const VkBindImageMemoryInfo *bi);

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static VkImage *g_conv;")
        .context("Missing Vulkan converted-image registry")?;
    let end = text
        .find("static MTLTextureSwizzle swz(")
        .context("Missing Vulkan image views")?;
    text.replace_range(start..end, IMAGES);
    Ok(())
}
