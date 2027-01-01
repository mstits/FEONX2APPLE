//! Rust validates command regions and selects the operation once per region.
//! Each Metal callback borrows its plan synchronously for all array layers.
use anyhow::{Context, Result};

const IMAGES: &str = r#"// Vulkan image transfer bridge
enum { TRANSFER_COPY = 6, TRANSFER_RESOLVE };
typedef struct {
    VkImageSubresourceLayers src, dst;
    VkOffset3D start, end, origin;
    VkExtent3D size;
    uint32_t temporaryWidth, temporaryHeight, op;
    VkFilter filter;
} feo_vk_transfer;
_Static_assert(sizeof(feo_vk_transfer) == 96 && BLIT_DEPTH == 5 && sizeof(VkImageResolve) == 68 &&
               sizeof(VkImageBlit) == 80 && __builtin_offsetof(c_resolve, r) == 20 &&
               __builtin_offsetof(c_blit, r) == 24, "Vulkan image transfer ABI");

extern void feo_vk_blit_image(rs_t *, const c_blit *);
extern void feo_vk_resolve_image(rs_t *, const c_resolve *);
#define blit_image feo_vk_blit_image
#define resolve_image feo_vk_resolve_image

void feo_vk_encode_image(rs_t *s, VkImage a, VkImage b, const feo_vk_transfer *p) {
    MTLOrigin src = MTLOriginMake(p->start.x, p->start.y, p->start.z);
    MTLOrigin dst = MTLOriginMake(p->origin.x, p->origin.y, p->origin.z);
    MTLSize size = MTLSizeMake(p->size.width, p->size.height, p->size.depth);
    for (uint32_t i = 0; i < p->src.layerCount; ++i) {
        uint32_t sl = p->src.baseArrayLayer + i, dl = p->dst.baseArrayLayer + i;
        if (p->op == TRANSFER_COPY) {
            [blit(s, C_BLIT) copyFromTexture:a->tex sourceSlice:sl sourceLevel:p->src.mipLevel sourceOrigin:src
                                  sourceSize:size toTexture:b->tex destinationSlice:dl destinationLevel:p->dst.mipLevel destinationOrigin:dst];
            g_n_copy++;
        } else if (p->op == TRANSFER_RESOLVE) {
            id<MTLTexture> target = b->tex;
            if (p->temporaryWidth) {
                MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:a->tex.pixelFormat
                    width:p->temporaryWidth height:p->temporaryHeight mipmapped:NO];
                td.storageMode = MTLStorageModePrivate;
                td.usage = MTLTextureUsageRenderTarget;
                target = [g_dev newTextureWithDescriptor:td];
                if (!target) { RED1("cannot allocate partial resolve texture"); continue; }
            }
            split_for_transfer(s);
            MTLRenderPassDescriptor *d = [MTLRenderPassDescriptor renderPassDescriptor];
            MTLRenderPassColorAttachmentDescriptor *color = d.colorAttachments[0];
            color.texture = a->tex; color.level = p->src.mipLevel; color.slice = sl;
            color.resolveTexture = target;
            color.resolveLevel = p->temporaryWidth ? 0 : p->dst.mipLevel;
            color.resolveSlice = p->temporaryWidth ? 0 : dl;
            color.loadAction = MTLLoadActionLoad;
            color.storeAction = MTLStoreActionStoreAndMultisampleResolve;
            [[s->cb renderCommandEncoderWithDescriptor:d] endEncoding];
            if (p->temporaryWidth)
                [blit(s, C_RESOLVE) copyFromTexture:target sourceSlice:0 sourceLevel:0 sourceOrigin:src sourceSize:size
                    toTexture:b->tex destinationSlice:dl destinationLevel:p->dst.mipLevel destinationOrigin:dst];
            g_n_copy++;
        } else {
            int ms = p->op == RESOLVE_UINT || p->op == RESOLVE_INT;
            id<MTLTexture> view = transfer_view(a->tex, p->src.mipLevel, sl, ms ? MTLTextureType2DMultisample : MTLTextureType2D);
            if (!view) {
                if (ms) RED1("integer vkCmdResolveImage source view unavailable");
                else RED1("vkCmdBlitImage source view unavailable");
                continue;
            }
            MTLViewport vp = {dst.x, dst.y, size.width, size.height, 0, 1};
            draw_transfer(s, view, b->tex, p->dst.mipLevel, dl, p->start, p->end, vp, p->op, p->filter);
        }
    }
}

"#;

const BUFFERS: &str = r#"// Vulkan buffer transfer bridge
typedef struct {
    conv_copy_params_t params;
    uint64_t staging, offset, row, stride, imagePitch;
    MTLOrigin origin;
    MTLSize size;
    MTLBlitOption options;
    uint32_t count, layer, level;
} feo_vk_buffer_region;
_Static_assert(sizeof(feo_vk_buffer_region) == 176 && sizeof(conv_copy_params_t) == 64 &&
               __builtin_offsetof(feo_vk_buffer_region, origin) == 104 && sizeof(VkBufferImageCopy) == 56,
               "Vulkan buffer transfer ABI");

extern void feo_vk_buffer_regions(rs_t *, VkImage, void *, int, uint64_t, uint64_t, uint64_t, uint32_t, const VkBufferImageCopy *);
static void transfer_buffer(rs_t *s, int op, const void *command) {
    int readback = op == C_COPYI2B;
    const c_copyi2b *read = command;
    const c_copyb2i *write = command;
    VkImage im = readback ? read->src : write->dst;
    VkBuffer b = readback ? read->dst : write->src;
    if (!b->mem || !im->tex) {
        if (readback) RED1("the readback buffer has no bound memory or the image was not created");
        else RED1("the upload buffer has no bound memory or the image was not created");
        return;
    }
    uint32_t n = readback ? read->n : write->n;
    __attribute__((objc_precise_lifetime)) id<MTLBuffer> buffer = mem_buf(b->mem);
    feo_vk_buffer_regions(s, im, (__bridge void *)buffer, readback, b->off,
                          im->f->conv ? buffer.length : 0, im->f->conv ? g_dev.maxBufferLength : 0,
                          n, readback ? read->r : write->r);
    g_n_copy += n;
}

void feo_vk_encode_buffer(rs_t *s, VkImage im, void *raw, int readback, const feo_vk_buffer_region *p) {
    id<MTLBuffer> buffer = (__bridge id<MTLBuffer>)raw, transfer = buffer;
    id<MTLComputePipelineState> pso = nil;
    if (p->staging) {
        pso = conv_copy_pso(readback);
        if (!pso) return;
        transfer = [g_dev newBufferWithLength:p->staging options:MTLResourceStorageModePrivate];
        if (!transfer) {
            if (readback) RED1("cannot allocate %llu-byte staging buffer for converted readback (format %d)", (unsigned long long)p->staging, (int)im->fmt);
            else RED1("cannot allocate %llu-byte staging buffer for converted upload (format %d)", (unsigned long long)p->staging, (int)im->fmt);
            return;
        }
        if (!readback) conv_copy_dispatch(s, pso, buffer, transfer, &p->params);
    }
    id<MTLBlitCommandEncoder> be = blit(s, readback ? C_COPYI2B : C_COPYB2I);
    for (uint32_t i = 0; i < p->count; ++i) {
        NSUInteger offset = p->offset + i * p->stride;
        if (readback)
            [be copyFromTexture:im->tex sourceSlice:p->layer + i sourceLevel:p->level sourceOrigin:p->origin sourceSize:p->size
                       toBuffer:transfer destinationOffset:offset destinationBytesPerRow:p->row destinationBytesPerImage:p->imagePitch options:p->options];
        else
            [be copyFromBuffer:transfer sourceOffset:offset sourceBytesPerRow:p->row sourceBytesPerImage:p->imagePitch sourceSize:p->size
                     toTexture:im->tex destinationSlice:p->layer + i destinationLevel:p->level destinationOrigin:p->origin options:p->options];
    }
    if (readback && p->staging) conv_copy_dispatch(s, pso, transfer, buffer, &p->params);
}

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("static uint32_t umax(", "// ---------- Formats", ""),
        (
            "static uint32_t mip_dim(",
            "static void split_for_transfer(",
            "",
        ),
        (
            "static void blit_image(",
            "static int clear_covers_attachment(",
            IMAGES,
        ),
        (
            "static int conv_copy_setup(",
            "static void conv_copy_dispatch(",
            "",
        ),
        (
            "static void conv_b2i(",
            "static void write_timestamp(",
            BUFFERS,
        ),
        (
            "case C_COPYB2I: {",
            "case C_DRAW: {",
            "case C_COPYB2I: transfer_buffer(s, C_COPYB2I, c); break;\n            ",
        ),
        (
            "case C_COPYI2B: {",
            "case C_QRESET:",
            "case C_COPYI2B: transfer_buffer(s, C_COPYI2B, c); break;\n            ",
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing transfer start {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing transfer end {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
