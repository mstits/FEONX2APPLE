// SPDX-License-Identifier: MIT
// Synthetic differential for Vulkan command encoding. No device or Metal queue.
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <assert.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static char diagnostics[2][192];
static unsigned side;
#define RED1(...) snprintf(diagnostics[side], sizeof diagnostics[side], __VA_ARGS__)
#define die(...) abort()
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VK_RUST(name, ret, ...)       \
    extern ret h_##name(__VA_ARGS__); \
    static const PFN_##name check_##name __attribute__((unused)) = h_##name
typedef struct push_set push_set;
typedef void fmt_t;
#include "reference.inc"
#include "adapted.inc"

void *feo_vk_record_alloc(size_t n) {
    return zalloc(n);
}
void *feo_vk_rec(VkCommandBuffer cb, uint32_t op, size_t n) {
    return rec(cb, op, n);
}

static uint32_t seed = 0x7be921f3;
static uint32_t sample(void) {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    return seed;
}
static uint64_t wide(void) {
    uint64_t high = sample();
    return (high << 32) | sample();
}
static void fill(void *bytes, size_t n) {
    for (size_t i = 0; i < n; ++i)
        ((uint8_t *)bytes)[i] = (uint8_t)sample();
}

// Remove only padding and the unused high half of VkClearValue.depthStencil.
// For flexible arrays compare through the last payload element using offsetof.
static void normalize(chdr *h) {
    unsigned char *p = (unsigned char *)(h + 1);
    size_t keep;
#define END(type, field) (offsetof(type, field) + sizeof(((type *)p)->field))
#define ARRAY(type, field) (offsetof(type, field) + ((type *)p)->n * sizeof(((type *)p)->field[0]))
    switch (h->op) {
    case C_DRAWI:
        keep = sizeof(c_drawi);
        break;
    case C_COPYB:
        memset(p + END(c_copyb, n), 0, 4);
        keep = ARRAY(c_copyb, r);
        break;
    case C_COPYB2I:
        memset(p + END(c_copyb2i, n), 0, 4);
        keep = ARRAY(c_copyb2i, r);
        break;
    case C_DRAW:
        keep = sizeof(c_draw);
        break;
    case C_PUSH:
        keep = offsetof(c_push, data) + ((c_push *)p)->size;
        break;
    case C_COPYI:
        keep = ARRAY(c_copyi, r);
        break;
    case C_COPYI2B:
        memset(p + END(c_copyi2b, n), 0, 4);
        keep = ARRAY(c_copyi2b, r);
        break;
    case C_QRESET:
    case C_QTS:
    case C_QBEGIN:
    case C_QEND:
        keep = END(c_query, stage);
        break;
    case C_CLEARI:
        if (((c_cleari *)p)->ds)
            memset(p + offsetof(c_cleari, v) + 8, 0, 8);
        keep = ARRAY(c_cleari, r);
        break;
    case C_STENCIL:
        keep = sizeof(c_stencil);
        break;
    case C_DISPATCH:
        memset(p + END(c_dispatch, z), 0, 4);
        keep = sizeof(c_dispatch);
        break;
    case C_DYN:
        keep = sizeof(c_dyn);
        break;
    case C_DRAWIND:
        keep = END(c_drawind, indexed);
        break;
    case C_FILL:
        keep = END(c_fill, data);
        break;
    case C_UPDATE:
        keep = offsetof(c_update, data) + ((c_update *)p)->size;
        break;
    case C_RESOLVE:
        keep = ARRAY(c_resolve, r);
        break;
    case C_BLIT:
        keep = ARRAY(c_blit, r);
        break;
    case C_EV:
        keep = END(c_ev, set);
        break;
    case C_EXEC:
        memset(p + END(c_exec, n), 0, 4);
        keep = ARRAY(c_exec, cb);
        break;
    case C_QCOPY:
        keep = END(c_qcopy, fl);
        break;
    case C_CLEARA:
        keep = ARRAY(c_cleara, attachments) + ((c_cleara *)p)->rects * sizeof(VkClearRect);
        break;
    case C_BARRIER:
        keep = 0;
        break;
    default:
        abort();
    }
#undef END
#undef ARRAY
    assert(keep <= h->size - sizeof *h);
    memset(p + keep, 0, h->size - sizeof *h - keep);
}

static struct VkCommandBuffer_T pair[2];
static unsigned round_id, comparisons, records, rejected;
static void compare(const char *name) {
    ++comparisons;
    if (strcmp(diagnostics[0], diagnostics[1]) || pair[0].n != pair[1].n ||
        memcmp(pair[0].sets, pair[1].sets, sizeof pair[0].sets)) {
        fprintf(stderr, "trial %u %s: %zu / %zu bytes, '%s' / '%s'\n", round_id, name, pair[0].n, pair[1].n,
                diagnostics[0], diagnostics[1]);
        abort();
    }
    rejected += diagnostics[0][0] != 0;
    if (pair[0].n) {
        ++records;
        for (unsigned i = 0; i < 2; ++i) {
            chdr *h = (chdr *)pair[i].buf;
            assert(h->size == pair[i].n);
            normalize(h);
        }
        if (memcmp(pair[0].buf, pair[1].buf, pair[0].n)) {
            fprintf(stderr, "trial %u %s: command differs\n", round_id, name);
            abort();
        }
    }
}

#define BOTH(fn, ...)                              \
    do {                                           \
        pair[0].n = pair[1].n = 0;                 \
        diagnostics[0][0] = diagnostics[1][0] = 0; \
        side = 0;                                  \
        ref_vk##fn(&pair[0], __VA_ARGS__);         \
        side = 1;                                  \
        h_vk##fn(&pair[1], __VA_ARGS__);           \
        compare("vk" #fn);                         \
    } while (0)

static void events(void) {
    VkEvent a, b;
    assert(ref_vkCreateEvent(NULL, NULL, NULL, &a) == h_vkCreateEvent(NULL, NULL, NULL, &b));
    assert(ref_vkGetEventStatus(NULL, a) == h_vkGetEventStatus(NULL, b));
    assert(ref_vkSetEvent(NULL, a) == h_vkSetEvent(NULL, b));
    assert(ref_vkGetEventStatus(NULL, a) == h_vkGetEventStatus(NULL, b));
    assert(ref_vkResetEvent(NULL, a) == h_vkResetEvent(NULL, b));
    assert(ref_vkGetEventStatus(NULL, a) == h_vkGetEventStatus(NULL, b));
    uint64_t ticket = wide() | 1;
    atomic_store(&a->val, ticket);
    atomic_store(&b->val, ticket);
    atomic_store(&g_done, ticket - 1);
    assert(ref_vkGetEventStatus(NULL, a) == h_vkGetEventStatus(NULL, b));
    atomic_store(&g_done, ticket);
    assert(ref_vkGetEventStatus(NULL, a) == h_vkGetEventStatus(NULL, b));
    atomic_store(&g_done, UINT64_MAX);
    assert(ref_vkGetEventStatus(NULL, a) == h_vkGetEventStatus(NULL, b));
    uint32_t stage = sample();
    uint64_t stage2 = wide();
    VkDependencyInfo di = {.memoryBarrierCount = round_id & 1,
                           .bufferMemoryBarrierCount = round_id & 2,
                           .imageMemoryBarrierCount = round_id & 4};
    BOTH(CmdSetEvent, a, stage);
    BOTH(CmdResetEvent, a, stage);
    BOTH(CmdSetEvent2, a, &di);
    BOTH(CmdResetEvent2, a, stage2);
    BOTH(CmdWaitEvents, 1, &a, stage, stage, 0, NULL, 0, NULL, 0, NULL);
    BOTH(CmdWaitEvents2, 1, &a, &di);
    BOTH(CmdPipelineBarrier, stage, stage, 0, 0, NULL, 0, NULL, 0, NULL);
    BOTH(CmdPipelineBarrier2, &di);
    ref_vkDestroyEvent(NULL, a, NULL);
    h_vkDestroyEvent(NULL, b, NULL);
}

static void draws(VkBuffer b) {
    uint32_t x = sample(), y = sample(), z = sample(), w = sample();
    int32_t bias = (int32_t)sample();
    uint64_t off = wide(), size = wide();
    float f[4];
    fill(f, sizeof f);
    BOTH(CmdDraw, x, y, z, w);
    BOTH(CmdDrawIndexed, x, y, z, bias, w);
    BOTH(CmdDrawIndirect, b, off, x, y);
    BOTH(CmdDrawIndexedIndirect, b, off, z, w);
    BOTH(CmdDispatch, x, y, z);
    BOTH(CmdDispatchIndirect, b, off);
    BOTH(CmdDispatchBase, round_id & 1, round_id & 2, round_id & 4, x, y, z);
    BOTH(CmdFillBuffer, b, off, size, x);
    BOTH(CmdSetBlendConstants, f);
    BOTH(CmdSetDepthBias, f[2], f[3], f[1]);
    BOTH(CmdSetDepthBounds, f[0], f[3]);
    BOTH(CmdSetLineWidth, f[1]);
    BOTH(CmdSetDeviceMask, round_id % 3);
    BOTH(CmdSetStencilCompareMask, x, y);
    BOTH(CmdSetStencilReference, x, z);
    BOTH(CmdSetStencilWriteMask, x, w);
    BOTH(CmdNextSubpass, x);
    VkCommandBuffer secondary[] = {&pair[1], &pair[0], NULL};
    memset(pair[0].sets, 0xa5, sizeof pair[0].sets);
    memset(pair[1].sets, 0xa5, sizeof pair[1].sets);
    BOTH(CmdExecuteCommands, x % 4, secondary);
}

static void ranges(VkBuffer b) {
    static uint8_t bytes[65536];
    fill(bytes, sizeof bytes);
    uint32_t flags = sample();
    uint64_t length = (sample() % 16384 + 1) * 4, offset = sample() & ~3u;
    b->size = offset + length;
    b->usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    BOTH(CmdUpdateBuffer, b, offset, length, bytes);
    BOTH(CmdUpdateBuffer, b, offset + 1, length, bytes);
    BOTH(CmdUpdateBuffer, b, offset, length + 4, bytes);
    BOTH(CmdUpdateBuffer, b, UINT64_MAX - 3, length, bytes);
    b->size = UINT64_MAX;
    BOTH(CmdUpdateBuffer, b, 0, 65536, bytes);
    BOTH(CmdUpdateBuffer, b, 0, 65540, bytes);
    BOTH(CmdUpdateBuffer, b, 0, 0, bytes);
    BOTH(CmdUpdateBuffer, b, 0, 3, bytes);
    b->usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    BOTH(CmdUpdateBuffer, b, 0, length, bytes);
    uint32_t start = sample() % 256;
    BOTH(CmdPushConstants, NULL, flags, start, 256 - start, bytes);
    BOTH(CmdPushConstants, NULL, flags, start, 257 - start, bytes);
    BOTH(CmdPushConstants, NULL, flags, 256, 0, bytes);
    BOTH(CmdPushConstants, NULL, flags, UINT32_MAX, UINT32_MAX, bytes);
    BOTH(CmdPushConstants, NULL, flags, start, 0, bytes);

    uint32_t first = sample() % 1000, count = sample() % 64 + 1;
    struct VkQueryPool_T pool = {.n = first + count};
    uint64_t stage = round_id % 3 == 2 ? wide() : round_id % 3;
    BOTH(CmdResetQueryPool, &pool, first, count);
    BOTH(CmdBeginQuery, &pool, first, flags);
    BOTH(CmdEndQuery, &pool, first);
    BOTH(CmdWriteTimestamp, flags, &pool, first);
    BOTH(CmdWriteTimestamp2, stage, &pool, first);
    uint64_t word = flags & 1 ? 8 : 4, row = flags & 4 ? 2 * word : word;
    uint64_t stride = row + word * (sample() % 8);
    offset &= ~7ull;
    b->size = offset + (count - 1) * stride + row;
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset, stride, flags);
    b->usage |= VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset, stride, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset + 1, stride, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset, stride - 1, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset, 0, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset, UINT64_MAX, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, first, 1, b, offset, UINT64_MAX, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, first, count + 1, b, offset, stride, flags);
    BOTH(CmdCopyQueryPoolResults, &pool, UINT32_MAX, count, b, offset, stride, flags);
    BOTH(CmdCopyQueryPoolResults, NULL, 0, 0, NULL, 0, 0, flags);
    b->size--;
    BOTH(CmdCopyQueryPoolResults, &pool, first, count, b, offset, stride, flags);
}

enum { LIMIT = 37 };
static void transfers(VkBuffer a, VkBuffer b) {
    unsigned n = round_id % (LIMIT + 1), nr = sample() % (LIMIT + 1);
    struct VkImage_T src = {
        .fmt = VK_FORMAT_R8G8B8A8_UNORM, .samples = 1, .usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
    struct VkImage_T dst = {.fmt = src.fmt, .samples = 1, .usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT};
    VkImageLayout sl = (VkImageLayout[]){VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                                         VK_IMAGE_LAYOUT_SHARED_PRESENT_KHR}[round_id % 3];
    VkImageLayout dl = (VkImageLayout[]){VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                                         VK_IMAGE_LAYOUT_SHARED_PRESENT_KHR}[(round_id / 3) % 3];
    VkFilter f = round_id & 1;
#define MAKE(type, name) \
    type name[LIMIT];    \
    fill(name, sizeof name)
    MAKE(VkBufferCopy, bc);
    MAKE(VkImageCopy, ic);
    MAKE(VkBufferImageCopy, bic);
    MAKE(VkImageBlit, blit);
    MAKE(VkImageResolve, resolve);
    MAKE(VkBufferCopy2, bc2);
    MAKE(VkImageCopy2, ic2);
    MAKE(VkBufferImageCopy2, bic2);
    MAKE(VkImageBlit2, blit2);
    MAKE(VkImageResolve2, resolve2);
    MAKE(VkClearAttachment, attachments);
    MAKE(VkClearRect, rects);
    MAKE(VkImageSubresourceRange, ranges);
#undef MAKE
    VkClearColorValue color;
    VkClearDepthStencilValue depth;
    fill(&color, sizeof color);
    memcpy(&depth, &color, sizeof depth);
    for (unsigned i = 0; i < n; ++i)
        ranges[i].aspectMask = (1 + round_id % 3) * VK_IMAGE_ASPECT_DEPTH_BIT;
    BOTH(CmdClearDepthStencilImage, &dst, dl, &depth, n, ranges);
    for (unsigned i = 0; i < n; ++i)
        ranges[i].aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    BOTH(CmdClearColorImage, &src, sl, &color, n, ranges);
    BOTH(CmdClearAttachments, n, attachments, nr, rects);
    BOTH(CmdCopyBuffer, a, b, n, bc);
    BOTH(CmdCopyImage, &src, sl, &dst, dl, n, ic);
    BOTH(CmdCopyImageToBuffer, &src, sl, b, n, bic);
    BOTH(CmdCopyBufferToImage, a, &dst, dl, n, bic);
    VkCopyBufferInfo2 cb = {.srcBuffer = a, .dstBuffer = b, .regionCount = n, .pRegions = bc2};
    VkCopyImageInfo2 ci = {.srcImage = &src,
                           .srcImageLayout = sl,
                           .dstImage = &dst,
                           .dstImageLayout = dl,
                           .regionCount = n,
                           .pRegions = ic2};
    VkCopyImageToBufferInfo2 ib = {
        .srcImage = &src, .srcImageLayout = sl, .dstBuffer = b, .regionCount = n, .pRegions = bic2};
    VkCopyBufferToImageInfo2 bi = {
        .srcBuffer = a, .dstImage = &dst, .dstImageLayout = dl, .regionCount = n, .pRegions = bic2};
    BOTH(CmdCopyBuffer2, &cb);
    BOTH(CmdCopyImage2, &ci);
    BOTH(CmdCopyImageToBuffer2, &ib);
    BOTH(CmdCopyBufferToImage2, &bi);
    VkBlitImageInfo2 bt = {.srcImage = &src,
                           .srcImageLayout = sl,
                           .dstImage = &dst,
                           .dstImageLayout = dl,
                           .regionCount = n,
                           .pRegions = blit2,
                           .filter = f};
    VkResolveImageInfo2 rs = {.srcImage = &src,
                              .srcImageLayout = sl,
                              .dstImage = &dst,
                              .dstImageLayout = dl,
                              .regionCount = n,
                              .pRegions = resolve2};
    BOTH(CmdBlitImage, &src, sl, &dst, dl, n, blit, f);
    BOTH(CmdBlitImage2, &bt);
    BOTH(CmdBlitImage, &src, sl, &dst, dl, n, blit, VK_FILTER_CUBIC_EXT);
    BOTH(CmdResolveImage, &src, sl, &dst, dl, n, resolve);
    src.samples = 2u << (round_id % 5);
    BOTH(CmdBlitImage, &src, sl, &dst, dl, n, blit, f);
    BOTH(CmdResolveImage, &src, sl, &dst, dl, n, resolve);
    BOTH(CmdResolveImage2, &rs);
    switch (round_id % 6) {
    case 0:
        src.usage = 0;
        break;
    case 1:
        dst.usage = 0;
        break;
    case 2:
        bt.srcImageLayout = rs.srcImageLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
        break;
    case 3:
        bt.dstImageLayout = rs.dstImageLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
        break;
    case 4:
        dst.samples = 2;
        break;
    case 5:
        dst.fmt = VK_FORMAT_R8_UINT;
        bt.filter = VK_FILTER_CUBIC_EXT;
        break;
    }
    BOTH(CmdResolveImage2, &rs);
    src.samples = 1;
    BOTH(CmdBlitImage2, &bt);
}

int main(void) {
    for (round_id = 0; round_id < 256; ++round_id) {
        struct VkBuffer_T src = {0}, dst = {0};
        events();
        draws(&src);
        ranges(&dst);
        transfers(&src, &dst);
    }
    free(pair[0].buf);
    free(pair[1].buf);
    printf("Vulkan recording: %u rounds, %u paired calls, %u records, %u diagnostics matched\n", round_id,
           comparisons, records, rejected);
}
