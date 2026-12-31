// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>

#define die(...) do { dm_log(__VA_ARGS__); abort(); } while (0)
#define LOG(...) dm_log(__VA_ARGS__)
#define RED1(...) dm_log(__VA_ARGS__)
#define VK(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(PFN_##name, __typeof__(&h_##name)), #name)
enum { MAX_VIEWPORTS = 16 };
static _Atomic uint32_t g_fan_pipes;
static uint32_t umin(uint32_t x, uint32_t y) { return x < y ? x : y; }
static uint32_t umax(uint32_t x, uint32_t y) { return x > y ? x : y; }

// The fixture only uses sampler-free buffer descriptors. Stand in for the
// resource accessors and registry outside the selected compilation units.
typedef void fmt_t;
@class VkSamplerMetal;
void dm_log(const char *fmt, ...) { (void)fmt; }
static void dtor_dsl(void *p) { (void)p; abort(); }
static void vk_live_add(void *p, void (*dtor)(void *)) { assert(p && dtor == dtor_dsl); }
static int vk_live_del(void *p) { return p != NULL; }
static id<MTLBuffer> mem_buf(VkDeviceMemory mem);
static id<MTLTexture> bview_tex(VkBufferView view) { (void)view; abort(); }
#include "record.inc"
static id<MTLBuffer> mem_buf(VkDeviceMemory mem) { return mem->buf; }

static int live;
@interface Token : NSObject
@property unsigned tag;
@end
@implementation Token
- (void)dealloc { --live; }
@end

static void bytes(const void *p, size_t n) { if (n) assert(fwrite(p, 1, n, stdout) == n); }
static void word(uint64_t v) { bytes(&v, sizeof v); }
static uint32_t seed;
static uint32_t rnd(void) {
    seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; return seed;
}
static void fill(void *p, size_t n) {
    for (size_t i = 0; i < n; ++i) ((uint8_t *)p)[i] = (uint8_t)rnd();
}
#define HANDLE(T) ((T)(uintptr_t)(rnd() | 1u))

static void passes(uint32_t round) {
    VkAttachmentDescription attachments[16];
    VkAttachmentReference colors[8], resolves[8], depth = { rnd() % 16, 0 };
    VkImageView views[16];
    fill(attachments, sizeof attachments);
    for (unsigned i = 0; i < 16; ++i) views[i] = HANDLE(VkImageView);
    for (unsigned i = 0; i < 8; ++i) {
        colors[i] = (VkAttachmentReference){ rnd() & 1 ? rnd() % 16 : VK_ATTACHMENT_UNUSED, 0 };
        resolves[i] = (VkAttachmentReference){ rnd() & 1 ? rnd() % 16 : VK_ATTACHMENT_UNUSED, 0 };
    }
    VkSubpassDescription sp = { .inputAttachmentCount = round & 1, .colorAttachmentCount = round % 11,
        .pColorAttachments = colors, .pResolveAttachments = round & 2 ? resolves : NULL,
        .pDepthStencilAttachment = round & 4 ? &depth : NULL };
    VkRenderPassCreateInfo rp = { .attachmentCount = round % 19, .pAttachments = attachments,
        .subpassCount = round % 4, .pSubpasses = &sp };
    VkRenderPass render = NULL;
    word(h_vkCreateRenderPass(NULL, &rp, NULL, &render));
    if (render) bytes(render, sizeof *render);
    h_vkDestroyRenderPass(NULL, render, NULL);

    VkFramebufferCreateInfo fb = { .attachmentCount = round % 19, .pAttachments = views,
        .width = rnd(), .height = rnd(), .layers = rnd() };
    VkFramebuffer frame = NULL;
    word(h_vkCreateFramebuffer(NULL, &fb, NULL, &frame));
    if (frame) bytes(frame, sizeof *frame);
    h_vkDestroyFramebuffer(NULL, frame, NULL);
}

static void render(VkCommandBuffer cb, unsigned round) {
    VkClearValue clear[16]; fill(clear, sizeof clear);
    VkRenderPassBeginInfo bi = { .renderPass = HANDLE(VkRenderPass), .framebuffer = HANDLE(VkFramebuffer),
        .clearValueCount = round % 20, .pClearValues = clear };
    fill(&bi.renderArea, sizeof bi.renderArea);
    h_vkCmdBeginRenderPass(cb, &bi, VK_SUBPASS_CONTENTS_INLINE);
    h_vkCmdBindPipeline(cb, round % 3, HANDLE(VkPipeline));
    h_vkCmdEndRenderPass(cb);

    VkRenderingAttachmentInfo a[10] = {0};
    for (unsigned i = 0; i < 10; ++i) {
        a[i].imageView = rnd() % 3 ? HANDLE(VkImageView) : NULL;
        a[i].resolveImageView = rnd() & 1 ? HANDLE(VkImageView) : NULL;
        a[i].resolveMode = 1u << (rnd() % 4);
        a[i].loadOp = rnd() % 3; a[i].storeOp = rnd() % 2; a[i].clearValue = clear[i];
    }
    VkRenderingInfo ri = { .flags = rnd(), .renderArea = bi.renderArea, .layerCount = round % 5,
        .viewMask = round % 7 ? 0 : rnd(), .colorAttachmentCount = round % 10,
        .pColorAttachments = round & 1 ? a : NULL,
        .pDepthAttachment = round & 2 ? a + 8 : NULL, .pStencilAttachment = round & 4 ? a + 9 : NULL };
    h_vkCmdBeginRendering(cb, &ri);
    h_vkCmdEndRendering(cb);
}

static void state(VkCommandBuffer cb, unsigned round) {
    VkBuffer b[14]; VkDeviceSize offsets[14], strides[14];
    VkViewport v[16]; VkRect2D s[16];
    for (unsigned i = 0; i < 14; ++i) b[i] = HANDLE(VkBuffer);
    fill(offsets, sizeof offsets); fill(strides, sizeof strides); fill(v, sizeof v); fill(s, sizeof s);
    unsigned first = round % 17, n = rnd() % 20;
    h_vkCmdBindVertexBuffers(cb, first, n, b, offsets);
    h_vkCmdBindVertexBuffers2EXT(cb, first, n, b, offsets, NULL, round & 1 ? strides : NULL);
    h_vkCmdBindIndexBuffer(cb, b[0], offsets[0], round % 3);
    h_vkCmdSetViewport(cb, first, n, v);
    h_vkCmdSetScissor(cb, first, n, s);
    h_vkCmdSetViewportWithCountEXT(cb, n, round % 7 ? v : NULL);
    h_vkCmdSetScissorWithCountEXT(cb, n, round % 9 ? s : NULL);
    h_vkCmdSetCullModeEXT(cb, rnd() & 3);
    h_vkCmdSetFrontFaceEXT(cb, rnd() & 1);
    h_vkCmdSetPrimitiveTopologyEXT(cb, round % 11);
    h_vkCmdSetDepthTestEnableEXT(cb, round & 2);
    h_vkCmdSetDepthWriteEnableEXT(cb, round & 4);
    h_vkCmdSetDepthCompareOpEXT(cb, rnd() & 7);
    h_vkCmdSetDepthBoundsTestEnableEXT(cb, round & 8);
    h_vkCmdSetStencilTestEnableEXT(cb, round & 16);
    h_vkCmdSetStencilOpEXT(cb, round & 3, round % 8, (round + 1) % 8, (round + 3) % 8, (round + 5) % 8);
}

static void push(VkCommandBuffer cb, unsigned round) {
    VkDescriptorSetLayoutBinding binding = { .binding = 2, .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
        .descriptorCount = 2 + rnd() % 10, .stageFlags = VK_SHADER_STAGE_VERTEX_BIT };
    VkDescriptorSetLayoutCreateInfo ci = { .flags = VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR,
        .bindingCount = 1, .pBindings = &binding };
    VkDescriptorSetLayout layout;
    assert(h_vkCreateDescriptorSetLayout(NULL, &ci, NULL, &layout) == VK_SUCCESS);
    const unsigned point = round & 1, index = (round >> 1) % 8;
    struct VkPipelineLayout_T pipeline = { .nset = 8 };
    fill(pipeline.compat, sizeof pipeline.compat);
    pipeline.set[index] = layout;

    struct VkDeviceMemory_T mem = {0};
    struct VkBuffer_T buffer = { .mem = &mem, .off = rnd() };
    VkDescriptorBufferInfo buf = { .buffer = &buffer, .offset = rnd() };
    VkWriteDescriptorSet update[2] = {
        { .descriptorCount = 1, .dstBinding = 2, .descriptorType = binding.descriptorType, .pBufferInfo = &buf },
        { .descriptorCount = 1, .dstBinding = 2, .dstArrayElement = 1, .descriptorType = binding.descriptorType, .pBufferInfo = &buf }
    };
    @autoreleasepool {
        Token *t = [Token new]; ++live; t.tag = rnd();
        mem.buf = (id)t;
        h_vkCmdPushDescriptorSetKHR(cb, point, &pipeline, index, 2, update);
        mem.buf = nil;
    }
    assert(live == 1);
    h_vkCmdPushDescriptorSetKHR(cb, point, &pipeline, index, 0, NULL);
    assert(cb->pushes && cb->pushes->set.d[0].buf == cb->pushes->next->set.d[0].buf);
    if (round & 8) pipeline.compat[index] ^= 1;
    VkDescriptorUpdateTemplateEntry entry = { .dstBinding = 2, .dstArrayElement = 1, .descriptorCount = 1,
        .descriptorType = binding.descriptorType };
    VkDescriptorUpdateTemplateCreateInfo ti = { .templateType = VK_DESCRIPTOR_UPDATE_TEMPLATE_TYPE_PUSH_DESCRIPTORS_KHR,
        .pipelineBindPoint = point, .descriptorUpdateEntryCount = 1, .pDescriptorUpdateEntries = &entry };
    VkDescriptorUpdateTemplate templ;
    assert(h_vkCreateDescriptorUpdateTemplate(NULL, &ti, NULL, &templ) == VK_SUCCESS);
    buf.offset = rnd();
    h_vkCmdPushDescriptorSetWithTemplateKHR(cb, templ, &pipeline, index, &buf);
    h_vkDestroyDescriptorUpdateTemplate(NULL, templ, NULL);
    assert((cb->pushes->set.d[0].buf != nil) == !(round & 8));

    VkDescriptorSet sets[8] = {0}; uint32_t dyn[17]; fill(dyn, sizeof dyn);
    unsigned first = rnd() % 10;
    h_vkCmdBindDescriptorSets(cb, point, round & 16 ? NULL : &pipeline, first, rnd() % 10, sets, round % 18, dyn);
    h_vkCmdPushDescriptorSetKHR(cb, point ^ 1, &pipeline, index, 1, update);
    h_vkCmdPushDescriptorSetKHR(cb, 2, &pipeline, index, 0, NULL);
    h_vkCmdPushDescriptorSetKHR(cb, point, &pipeline, 8, 0, NULL);
    h_vkCmdPushDescriptorSetKHR(cb, point, &pipeline, index ^ 1, 0, NULL);
    for (push_set *p = cb->pushes; p; p = p->next) {
        word(p->set.gen);
        for (unsigned j = 0; j < layout->total; ++j) {
            word(p->set.d[j].off);
            word([(Token *)(id)p->set.d[j].buf tag]);
        }
    }
    word(atomic_load(&layout->refs));
    h_vkDestroyDescriptorSetLayout(NULL, layout, NULL);
}

static void compare_stream(VkCommandBuffer cb) {
    word(cb->cap); word(cb->n); word(atomic_load(&g_fan_pipes));
    for (unsigned point = 0; point < 2; ++point) {
        for (unsigned i = 0; i < 8; ++i) {
            recorded_set s = cb->sets[point][i];
            word(s.compat); word(s.pushed ? s.pushed->gen : 0);
        }
    }
    for (size_t pos = 0; pos < cb->n;) {
        chdr *h = (void *)(cb->buf + pos);
        assert(h->size >= sizeof *h && !(h->size & 7) && h->size <= cb->n - pos);
        if (h->op == C_SETS) {
            // Heap addresses differ across runs. Compare snapshot generations.
            c_sets *c = (void *)(h + 1);
            for (unsigned j = 0; j < c->n; ++j)
                if (c->s[j]) c->s[j] = (VkDescriptorSet)(uintptr_t)c->s[j]->gen;
        }
        bytes(h, h->size);
        pos += h->size;
    }
}

static void exercise(unsigned round) {
    seed = 0x4fa398beu + round;
    passes(round);
    VkCommandPool pool = NULL;
    assert(h_vkCreateCommandPool(NULL, NULL, NULL, &pool) == VK_SUCCESS);
    VkCommandBuffer buffers[5];
    VkCommandBufferAllocateInfo ai = { .commandPool = pool, .level = round & 1, .commandBufferCount = 5 };
    assert(h_vkAllocateCommandBuffers(NULL, &ai, buffers) == VK_SUCCESS);
    VkCommandBuffer released[] = { buffers[4], NULL, buffers[2], buffers[0] };
    h_vkFreeCommandBuffers(NULL, pool, 4, released);
    VkCommandBuffer cb = buffers[1], growth = buffers[3];
    assert(pool->cbs == growth && !growth->prev && growth->next == cb && cb->prev == growth && !cb->next);
    assert(h_vkBeginCommandBuffer(cb, NULL) == VK_SUCCESS);
    // Seed unused slots and padding identically before comparing whole commands.
    cb->cap = 8192; cb->buf = zalloc(cb->cap);
    render(cb, round);
    state(cb, round);
    push(cb, round);
    assert(h_vkEndCommandBuffer(cb) == VK_SUCCESS);
    compare_stream(cb);

    // Start the second buffer empty and grow it repeatedly. Viewport
    // records fill every byte of their payload, with no allocator padding.
    VkViewport vp[16]; fill(vp, sizeof vp);
    for (unsigned i = 0; i < 1 + round % 63; ++i)
        h_vkCmdSetViewportWithCountEXT(growth, 16, vp);
    word(growth->cap); word(growth->n); bytes(growth->buf, growth->n);
    switch (round % 4) {
        case 0: assert(h_vkResetCommandBuffer(cb, 0) == VK_SUCCESS); break;
        case 1: assert(h_vkBeginCommandBuffer(cb, NULL) == VK_SUCCESS); break;
        case 2: assert(h_vkResetCommandPool(NULL, pool, 0) == VK_SUCCESS); break;
        default: h_vkFreeCommandBuffers(NULL, pool, 1, &cb); cb = NULL; break;
    }
    assert(!live);
    if (cb) { assert(!cb->n && !cb->pushes); compare_stream(cb); }
    h_vkDestroyCommandPool(NULL, pool, NULL);
    h_vkDestroyCommandPool(NULL, NULL, NULL);
}

int main(void) {
    for (unsigned i = 0; i < 320; ++i) @autoreleasepool { exercise(i); }
    return 0;
}
