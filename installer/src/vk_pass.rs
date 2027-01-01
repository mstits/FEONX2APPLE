// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The replay state belongs to the Metal host. Rust reads its non-owning
//! handles and plans attachments for both render passes and dynamic rendering.
use anyhow::{Context, Result};

const ABI: &str = r#"// Vulkan pass planning. ARC fields are assigned only in this host.
#define PASS_AT(t, f, n) (__builtin_offsetof(t, f) == (n))
_Static_assert(PASS_AT(rs_t, re, 8) && PASS_AT(rs_t, rt_w, 120) && PASS_AT(rs_t, set, 144) &&
    sizeof(replay_set) == 80 && PASS_AT(rs_t, rpd, 4264) && PASS_AT(rs_t, rt_color, 4272) &&
    PASS_AT(rs_t, st_col, 4336) && PASS_AT(rs_t, st_s, 4408) && PASS_AT(rs_t, rp_area, 4420) &&
    PASS_AT(rs_t, rp_res, 4440) && PASS_AT(rs_t, held, 4504) && PASS_AT(rs_t, rt_root, 4520) &&
    PASS_AT(rs_t, nroot, 4600) && PASS_AT(rs_t, aq, 4608), "Vulkan pass replay state");
_Static_assert(PASS_AT(struct VkPipeline_T, vs, 16) && PASS_AT(struct VkPipeline_T, tc, 184) &&
    PASS_AT(struct VkPipeline_T, nset, 220) && PASS_AT(struct VkPipeline_T, set, 224) &&
    PASS_AT(struct VkPipeline_T, compat, 288) && PASS_AT(struct VkPipeline_T, stores, 480) &&
    PASS_AT(shinfo, nres, 96) && PASS_AT(shinfo, res, 112) && sizeof(shres) == 10,
    "Vulkan pass shader metadata");
_Static_assert(sizeof(query_write) == 24 && PASS_AT(subq_t, nwrites, 44) && PASS_AT(subq_t, writes, 56) &&
    sizeof(rend_att) == 48 && PASS_AT(rend_att, clear, 28) && sizeof(VkClearAttachment) == 24 &&
    sizeof(MTLScissorRect) == 32 && C_PUSH == 14 && C_STENCIL == 22 && C_DYN == 24, "Vulkan pass records");
_Static_assert(MTLStoreActionDontCare == 0 && MTLStoreActionStore == 1 && MTLStoreActionMultisampleResolve == 2 &&
    MTLStoreActionStoreAndMultisampleResolve == 3 && MTLMultisampleDepthResolveFilterSample0 == 0 &&
    MTLMultisampleDepthResolveFilterMin == 1 && MTLMultisampleDepthResolveFilterMax == 2, "Metal pass actions");
#undef PASS_AT
extern int feo_vk_pass_clip(VkRect2D, uint32_t, uint32_t, MTLScissorRect *);
#define clip_rect feo_vk_pass_clip
extern MTLStoreAction feo_vk_pass_keep(MTLStoreAction);
"#;

const QUERY: &str = r#"extern void feo_vk_pass_query(subq_t *, VkQueryPool, uint32_t, uint32_t, uint8_t);
#define query_record feo_vk_pass_query
_Noreturn void feo_vk_pass_oom(void) { die("[vk] out of memory for query writes"); }
"#;

const BRIDGE: &str = r#"extern int feo_vk_pass_pipe_stores(VkPipeline);
extern int feo_vk_pass_samples_target(rs_t *, VkPipeline);
extern int feo_vk_pass_sets_state(uint32_t);
extern int feo_vk_pass_hold(rs_t *);
extern int feo_vk_pass_join(rs_t *, const c_brp *);
#define pipe_stores feo_vk_pass_pipe_stores
#define samples_target feo_vk_pass_samples_target
#define sets_state feo_vk_pass_sets_state
#define hold_rp feo_vk_pass_hold

VkExtent2D feo_vk_pass_extent(void *texture) {
    id<MTLTexture> t = (__bridge id<MTLTexture>)texture;
    return (VkExtent2D){(uint32_t)t.width, (uint32_t)t.height};
}
int feo_vk_pass_stencil_view(void *t) { return ((__bridge id<MTLTexture>)t).pixelFormat == MTLPixelFormatX32_Stencil8; }
void *feo_vk_pass_root(void *t) { return (__bridge void *)tex_root((__bridge id<MTLTexture>)t); }
int feo_vk_pass_linear(void *t) { return ((__bridge id<MTLTexture>)t).buffer != nil; }
int feo_vk_pass_same(void *a, void *b) { return same_target((__bridge id<MTLTexture>)a, (__bridge id<MTLTexture>)b); }
static MTLRenderPassAttachmentDescriptor *pass_attachment(MTLRenderPassDescriptor *d, unsigned slot) {
    if (slot < 8) return d.colorAttachments[slot];
    if (slot == 8) return d.depthAttachment;
    return d.stencilAttachment;
}
void *feo_vk_pass_texture(rs_t *s, unsigned slot) { return (__bridge void *)pass_attachment(s->rpd, slot).texture; }
int feo_vk_pass_resolving(rs_t *s, unsigned slot) { return pass_attachment(s->rpd, slot).resolveTexture != nil; }
static void finish_rp(rs_t *s) { end_rp(s, 1); s->cut = 0; s->rpd = nil; s->held = 0; }

typedef struct {
    void *texture, *resolve;
    const VkClearValue *clear;
    uint32_t filter, deferred;
} feo_pass_attachment;
typedef struct {
    feo_pass_attachment slots[10];
    uint32_t mask, sizeless, array_length, unsupported, nclear;
    VkClearAttachment clears[10];
} feo_pass_plan;
_Static_assert(sizeof(feo_pass_attachment) == 32 && sizeof(feo_pass_plan) == 584, "Vulkan attachment plan");
extern void feo_vk_pass_plan(rs_t *, const void *, int, feo_pass_plan *);

static void begin_pass(rs_t *s, const void *cmd, int dynamic) {
    end_blit(s); end_comp(s); end_rp(s, 1);
    for (int i = 0; i < 8; i++) s->rp_res[i] = nil;
    feo_pass_plan plan = {0};
    feo_vk_pass_plan(s, cmd, dynamic, &plan);
    MTLRenderPassDescriptor *d = [MTLRenderPassDescriptor renderPassDescriptor];
    for (uint32_t mask = plan.mask; mask; mask &= mask - 1) {
        unsigned i = __builtin_ctz(mask);
        const feo_pass_attachment *a = &plan.slots[i];
        MTLRenderPassAttachmentDescriptor *at = pass_attachment(d, i);
        at.texture = (__bridge id<MTLTexture>)a->texture;
        at.loadAction = a->clear ? MTLLoadActionClear : MTLLoadActionLoad;
        at.storeAction = MTLStoreActionUnknown;
        if (a->clear) {
            if (i < 8) d.colorAttachments[i].clearColor = feo_vk_fmt_clear_color(s->rt_color[i], &a->clear->color);
            else if (i == 8) d.depthAttachment.clearDepth = a->clear->depthStencil.depth;
            else d.stencilAttachment.clearStencil = a->clear->depthStencil.stencil;
        }
        if (a->deferred) s->rp_res[i] = (__bridge id<MTLTexture>)a->resolve;
        else if (a->resolve) {
            at.resolveTexture = (__bridge id<MTLTexture>)a->resolve;
            if (i == 8) d.depthAttachment.depthResolveFilter = a->filter;
        }
    }
    if (plan.unsupported & 1) RED1("partial dynamic rendering depth resolve not implemented");
    if (plan.unsupported & 2) RED1("dynamic rendering stencil resolve not implemented");
    if (plan.sizeless) { d.renderTargetWidth = s->rt_w; d.renderTargetHeight = s->rt_h; d.defaultRasterSampleCount = 1; }
    if (plan.array_length) d.renderTargetArrayLength = plan.array_length;
    if (s->sq->vis) {
        d.visibilityResultBuffer = s->sq->vis;
        d.visibilityResultType = MTLVisibilityResultTypeAccumulate;
    }
    s->rpd = d;
    VkClearRect rect = {s->rp_area, 0, s->rt_layers};
    for (uint32_t i = 0; i < plan.nclear; i++) clear_attachment_rects(s, &plan.clears[i], &rect, 1);
    fan_prepare(s, (const chdr *)((const uint8_t *)s->cmd + s->cmd->size));
    s->re = [s->cb renderCommandEncoderWithDescriptor:d]; s->enc_id = ++g_enc_id;
    re_state_reset(s);
    g_n_pass++;
    occ_start(s);
}
static void begin_rp(rs_t *s, const c_brp *c) {
    if (s->held) {
        s->held = 0;
        if (feo_vk_pass_join(s, c)) { g_n_join++; return; }
    }
    begin_pass(s, c, 0);
}
static void begin_rend(rs_t *s, const c_brend *c) { begin_pass(s, c, 1); }
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, after, replacement) in [
        (
            "static MTLStoreAction keep(",
            "// final: the pass's own store actions",
            ABI,
        ),
        ("static void query_record(", "static void occ_start(", QUERY),
        (
            "static MTLStoreAction store_a(",
            "static id<MTLTexture> tex_root(",
            "",
        ),
        (
            "static int pipe_stores(",
            "// Bind the resources a shader's table row",
            BRIDGE,
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing Vulkan pass start {start}"))?;
        let to = from
            + text[from..]
                .find(after)
                .with_context(|| format!("Missing Vulkan pass end {after}"))?;
        text.replace_range(from..to, replacement);
    }
    *text = text.replace(" : keep(s->st_", " : feo_vk_pass_keep(s->st_");
    Ok(())
}
