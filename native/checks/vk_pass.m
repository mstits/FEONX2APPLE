// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Only descriptor construction and the pinned Objective-C replay need ARC.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#include <vulkan/vulkan_core.h>
#define MAX_VIEWPORTS 16
@class VkSamplerMetal;
typedef void fmt_t;
#include "types.inc"

static uint64_t *out;
static void word(uint64_t n) { *out++ = n; }
static void object(id obj) { word((uintptr_t)(__bridge void *)obj); }
static uint64_t g_n_pass, g_n_join, g_n_resume, g_enc_id;
static id<MTLDevice> g_dev;
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
static void end_blit(rs_t *s) { assert(!s->be); }
static void end_comp(rs_t *s) { assert(!s->ce); }
static void fan_prepare(rs_t *s, const chdr *h) { assert(h && s->cmd); }
#define die(...) abort()
#define OLOG(fmt, n) word(n)
#define RED1(msg) word(sizeof(msg))
extern const fmt_t *feo_vk_fmt_of(VkFormat);
extern int feo_vk_fmt_has_depth(const fmt_t *);
extern int feo_vk_fmt_has_stencil(const fmt_t *);
extern MTLClearColor feo_vk_fmt_clear_color(const fmt_t *, const VkClearColorValue *);

#ifdef PASS_original
#define Encoder OriginalEncoder
#endif
@interface Encoder : NSObject
@end
#ifdef PASS_original
#define fmt_of feo_vk_fmt_of
#define fmt_has_depth feo_vk_fmt_has_depth
#define fmt_has_stencil feo_vk_fmt_has_stencil
#define fmt_clear_color feo_vk_fmt_clear_color
#define exercise original_pass
#include "original.inc"
#else
#define exercise adapted_pass
#include "adapted.inc"
@interface Texture : NSObject
@property NSUInteger width, height, parentRelativeLevel, parentRelativeSlice, pixelFormat, textureType;
@property (strong) id parentTexture, buffer;
@end
@implementation Texture
@end
void *test_texture(uint32_t w, uint32_t h, void *parent, uint32_t flags) {
    Texture *t = [Texture new];
    t.width = w; t.height = h; t.parentTexture = (__bridge id)parent;
    t.pixelFormat = flags & 1 ? MTLPixelFormatX32_Stencil8 : MTLPixelFormatBGRA8Unorm;
    t.parentRelativeLevel = (flags >> 1) & 1; t.parentRelativeSlice = (flags >> 2) & 1;
    t.textureType = flags & 8 ? MTLTextureType2DArray : MTLTextureType2D;
    if (flags & 16) t.buffer = [NSObject new];
    return (__bridge_retained void *)t;
}
void free_texture(void *p) { CFRelease(p); }
#endif
@implementation Encoder
- (id)renderCommandEncoderWithDescriptor:(MTLRenderPassDescriptor *)d { assert(d); return self; }
- (void)setColorStoreAction:(MTLStoreAction)a atIndex:(NSUInteger)i { word(i); word(a); }
- (void)setDepthStoreAction:(MTLStoreAction)a { word(a); }
- (void)setStencilStoreAction:(MTLStoreAction)a { word(a); }
- (void)setVisibilityResultMode:(MTLVisibilityResultMode)m offset:(NSUInteger)i { word(m); word(i); }
- (void)endEncoding {}
@end

static void clear_attachment_rects(rs_t *s, const VkClearAttachment *a, const VkClearRect *r, uint32_t n) {
    assert(n == 1 && r->layerCount == s->rt_layers && !memcmp(&r->rect, &s->rp_area, sizeof r->rect));
    word(a->aspectMask); word(a->colorAttachment);
    for (int i = 0; i < (a->aspectMask == VK_IMAGE_ASPECT_COLOR_BIT ? 4 : 2); i++) word(a->clearValue.color.uint32[i]);
}
static void snapshot(rs_t *s) {
    MTLRenderPassDescriptor *d = s->rpd;
    word(s->rt_w); word(s->rt_h); word(s->rt_layers); word(s->cut); word(s->joined); word(s->join_chk);
    word(s->rp_area.offset.x); word(s->rp_area.offset.y); word(s->rp_area.extent.width); word(s->rp_area.extent.height);
    word(s->nroot); for (unsigned i = 0; i < s->nroot; ++i) object(s->rt_root[i]);
    word(d.renderTargetWidth); word(d.renderTargetHeight); word(d.defaultRasterSampleCount); word(d.renderTargetArrayLength);
    word(d.visibilityResultType); word(d.depthAttachment.depthResolveFilter);
    for (int i = 0; i < 10; i++) {
        MTLRenderPassAttachmentDescriptor *a;
        if (i < 8) {
            MTLRenderPassColorAttachmentDescriptor *color = d.colorAttachments[i];
            a = color; word((uintptr_t)s->rt_color[i]); object(s->rp_res[i]); word(s->st_col[i]);
            MTLClearColor value = color.clearColor; memcpy(out, &value, sizeof value); out += 4;
        } else if (i == 8) {
            a = d.depthAttachment; word(s->st_d);
            double z = d.depthAttachment.clearDepth; memcpy(out++, &z, sizeof z);
        } else {
            a = d.stencilAttachment; word(s->st_s); word(d.stencilAttachment.clearStencil);
        }
        object(a.texture); object(a.resolveTexture); word(a.loadAction); word(a.storeAction);
    }
}

uint32_t exercise(uint64_t *trace, const c_brp *first, const c_brp *second, const c_brend *dynamic,
              VkPipeline p, const replay_set *set, uint32_t flags) { @autoreleasepool {
    out = trace; g_n_pass = g_n_join = g_n_resume = g_enc_id = 0;
    subq_t q = {.cap = 8}; chdr cmd = {0};
    rs_t s = {0}; s.cb = (id<MTLCommandBuffer>)[Encoder new]; s.sq = &q; s.cmd = &cmd; s.set[0] = *set;
    if (flags & 1) s.aq = (VkQueryPool)(uintptr_t)1;
    if (flags & 2) q.vis = (id<MTLBuffer>)[NSObject new];
    begin_rp(&s, first); snapshot(&s);
    s.stored = !!(flags & 4);
    word(s.held = hold_rp(&s));
    if (s.held) { begin_rp(&s, second); snapshot(&s); }
    word(samples_target(&s, p)); word(pipe_stores(p)); word(p->stores); word(pipe_stores(p));
    end_rp(&s, 0); s.rpd = nil;
    begin_rend(&s, dynamic); snapshot(&s); word(hold_rp(&s));
    end_rp(&s, 0); resume_rp(&s); snapshot(&s); end_rp(&s, 0);
    word(g_n_pass); word(g_n_join); word(g_n_resume); word(q.nvis);
    MTLScissorRect clip = {0};
    word(clip_rect(second->area, first->fb->w, first->fb->h, &clip));
    word(clip.x); word(clip.y); word(clip.width); word(clip.height);
    for (unsigned i = 0; i < 40; i++) word(sets_state(i));
    for (uint32_t i = 0; i < flags % 97; i++) query_record(&q, s.aq, i, i * 3, i % 4);
    word(q.nwrites); word(q.write_cap);
    for (uint32_t i = 0; i < q.nwrites; i++) {
        query_write w = q.writes[i]; word((uintptr_t)w.q); word(w.idx); word(w.slot); word(w.kind);
    }
    free(q.writes);
    assert(out <= trace + 2048);
    return g_n_join;
} }
