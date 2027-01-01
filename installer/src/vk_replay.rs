// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Rust walks the recorded command lists and maintains rs_t in place.
//! Only encoding and ARC-owned attachments need the Metal translation unit.
use anyhow::{Context, Result, ensure};

const REPLAY: &str = r#"
#define REPLAY_AT(field, off) (__builtin_offsetof(rs_t, field) == off)
_Static_assert(sizeof(rs_t) == 4920 && REPLAY_AT(cmd, 32) && REPLAY_AT(pipe, 96) &&
    REPLAY_AT(set, 144) && REPLAY_AT(cset, 784) && REPLAY_AT(vb, 1424) && REPLAY_AT(ib, 1768) &&
    REPLAY_AT(vp, 1796) && REPLAY_AT(sc, 2180) && REPLAY_AT(pc, 2460) && REPLAY_AT(sq, 4256) &&
    REPLAY_AT(held, 4504) && REPLAY_AT(aq, 4608) && REPLAY_AT(sdyn, 4620) && REPLAY_AT(blend, 4660) &&
    REPLAY_AT(cull, 4724) && REPLAY_AT(sop, 4776) && REPLAY_AT(vb_dirty, 4888), "Vulkan replay layout");
#undef REPLAY_AT
_Static_assert(sizeof(replay_set) == 80 && __builtin_offsetof(c_sets, dyn) == 144 &&
    __builtin_offsetof(struct VkDescriptorSetLayout_T, ndyn) == 12 &&
    __builtin_offsetof(struct VkDescriptorSet_T, pool) == 8 && __builtin_offsetof(c_vb, smask) == 344 &&
    __builtin_offsetof(struct VkPipeline_T, input_points) == 208 &&
    __builtin_offsetof(struct VkPipeline_T, geom) == 212 &&
    MTLWindingClockwise == 0 && MTLWindingCounterClockwise == 1 && MTLIndexTypeUInt32 == 1 &&
    MTLIndexTypeUInt16 == 0 && ST_COUNT == 7 && MAX_VIEWPORTS == 16, "Vulkan replay fields");

extern void feo_vk_replay_ops(rs_t *, VkCommandBuffer);
extern void feo_vk_replay_clear_ranges(rs_t *, const c_cleari *);
static void replay_ops(rs_t *s, VkCommandBuffer cb) { feo_vk_replay_ops(s, cb); }
void feo_vk_replay_finish(rs_t *s) { finish_rp(s); }
void feo_vk_replay_clear(rs_t *s, const c_cleari *x, uint32_t level, uint32_t slice, uint32_t plane, uint32_t aspects) {
    VkImage im = x->im;
    MTLRenderPassDescriptor *d = [MTLRenderPassDescriptor renderPassDescriptor];
    if (aspects & VK_IMAGE_ASPECT_COLOR_BIT) {
        MTLRenderPassColorAttachmentDescriptor *a = d.colorAttachments[0];
        a.texture = im->tex; a.level = level; a.slice = slice; a.depthPlane = plane;
        a.loadAction = MTLLoadActionClear; a.storeAction = MTLStoreActionStore;
        a.clearColor = feo_vk_fmt_clear_color(im->f, &x->v.color);
    }
    if (aspects & VK_IMAGE_ASPECT_DEPTH_BIT) {
        MTLRenderPassDepthAttachmentDescriptor *a = d.depthAttachment;
        a.texture = im->tex; a.level = level; a.slice = slice; a.depthPlane = plane;
        a.loadAction = MTLLoadActionClear; a.storeAction = MTLStoreActionStore;
        a.clearDepth = x->v.depthStencil.depth;
    }
    if (aspects & VK_IMAGE_ASPECT_STENCIL_BIT) {
        MTLRenderPassStencilAttachmentDescriptor *a = d.stencilAttachment;
        a.texture = im->tex; a.level = level; a.slice = slice; a.depthPlane = plane;
        a.loadAction = MTLLoadActionClear; a.storeAction = MTLStoreActionStore;
        a.clearStencil = x->v.depthStencil.stencil;
    }
    [[s->cb renderCommandEncoderWithDescriptor:d] endEncoding];
}
void feo_vk_replay_draw(rs_t *s, const c_drawi *x, int indexed, uint32_t mode) {
    if (mode == 1) { tess_draw(s, x->count, x->inst, x->first, x->voff, x->first_inst, indexed); return; }
    if (mode == 2) { geom_draw(s, x->count, x->inst, x->first, x->voff, x->first_inst, indexed); return; }
    if (!pre_draw(s)) return;
    if (indexed && (!s->ib || !s->ib->mem)) { RED1("index buffer not bound"); return; }
    int fan = 0; MTLPrimitiveType prim = draw_prim(s, &fan);
    if (fan) {
        if (indexed) fan_indexed(s, x); else fan_arrays(s, (const void *)(s->cmd + 1));
    } else if (indexed) {
        [s->re drawIndexedPrimitives:prim indexCount:x->count indexType:s->it indexBuffer:mem_buf(s->ib->mem)
              indexBufferOffset:s->ib->off + s->ibo + (VkDeviceSize)x->first * s->isz instanceCount:x->inst baseVertex:x->voff baseInstance:x->first_inst];
    } else [s->re drawPrimitives:prim vertexStart:x->first vertexCount:x->count instanceCount:x->inst baseInstance:x->first_inst];
    g_n_draw++;
}
int feo_vk_replay_encode(rs_t *s, const chdr *h) {
    const void *c = h + 1;
    switch (h->op) {
"#;

const FINISH: &str = r#"        case C_CLEARI: {
            const c_cleari *x = c;
            if (!x->im || !x->im->tex) { RED1("a cleared image was not created"); break; }
            split_for_transfer(s);
            feo_vk_replay_clear_ranges(s, x);
            break;
        }
        case C_QEND:
            if (s->re) [s->re setVisibilityResultMode:MTLVisibilityResultModeDisabled offset:0];
            break;
        default: LOG("[vk] [RED] unknown command %u in the command buffer", h->op); return 0;
    }
    return 1;
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static void clear_replayed_pushes(")
        .context("Vulkan replay helpers")?;
    let end = text
        .find("static void replay(rs_t *s, VkCommandBuffer cb) {")
        .context("Vulkan replay end")?;
    let ops = text.get(start..end).context("Vulkan replay order")?;
    let mut out = String::from(REPLAY);
    // Preserve the installed Metal branches, including earlier transfer
    // adaptations. Keep the entire case body, including inner switches.
    let mut keep = false;
    let mut cases = 0;
    for line in ops.lines() {
        if let Some(case) = line.strip_prefix("            case ") {
            let op = case.split_once(':').context("Vulkan replay case")?.0;
            keep = matches!(
                op,
                "C_BRP"
                    | "C_BREND"
                    | "C_ERP"
                    | "C_DISPATCH"
                    | "C_DRAWIND"
                    | "C_FILL"
                    | "C_UPDATE"
                    | "C_RESOLVE"
                    | "C_BLIT"
                    | "C_CLEARA"
                    | "C_BARRIER"
                    | "C_QCOPY"
                    | "C_COPYB"
                    | "C_COPYB2I"
                    | "C_COPYI"
                    | "C_COPYI2B"
                    | "C_QTS"
                    | "C_QBEGIN"
            );
            cases += usize::from(keep);
        }
        if keep {
            out.push_str(line.strip_prefix("    ").unwrap_or(line));
            out.push('\n');
        }
    }
    ensure!(
        cases == 18,
        "Expected 18 Metal replay commands, found {cases}"
    );
    out.push_str(FINISH);
    text.replace_range(start..end, &out);
    Ok(())
}
