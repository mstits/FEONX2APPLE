// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The Rust draw path borrows Metal objects from the serial replay state.
//! The host still owns encoder transitions, strong slots and scratch lifetime.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"// Vulkan draw replay
_Static_assert(sizeof(rs_t) == 4920 && __builtin_offsetof(rs_t, pipe) == 96 &&
    __builtin_offsetof(rs_t, vb) == 1424 && __builtin_offsetof(rs_t, ib) == 1768 &&
    __builtin_offsetof(rs_t, vp) == 1796 && __builtin_offsetof(rs_t, vp_dirty) == 2452 &&
    __builtin_offsetof(rs_t, rpd) == 4264 && __builtin_offsetof(rs_t, joined) == 4508 &&
    __builtin_offsetof(rs_t, sdyn) == 4620 && __builtin_offsetof(rs_t, cull) == 4724 &&
    __builtin_offsetof(rs_t, sop) == 4776 && __builtin_offsetof(rs_t, vb_dirty) == 4888, "Vulkan draw state");
_Static_assert(sizeof(shinfo) == 352 && __builtin_offsetof(shinfo, tess_domain) == 120 &&
    __builtin_offsetof(shinfo, geom_vtx) == 216 && __builtin_offsetof(struct VkPipeline_T, tess_vertex) == 152 &&
    __builtin_offsetof(struct VkPipeline_T, input_points) == 208 && sizeof(MTLViewport) == 48 &&
    sizeof(MTLScissorRect) == 32 && sizeof(MTLRegion) == 48 && sizeof(MTLSize) == 24 &&
    sizeof(MTLTriangleTessellationFactorsHalf) == 8 && sizeof(MTLQuadTessellationFactorsHalf) == 12 &&
    MTLBarrierScopeBuffers == 1 && ST_GEOM == 6 && MAX_VIEWPORTS == 16, "Vulkan Metal draw ABI");

#define draw_prim feo_vk_draw_prim
#define pre_draw feo_vk_pre_draw
#define tess_draw feo_vk_tess_draw
#define geom_draw feo_vk_geom_draw
extern MTLPrimitiveType draw_prim(const rs_t *, int *);
extern int pre_draw(rs_t *);
extern void tess_draw(rs_t *, uint32_t, uint32_t, uint32_t, int32_t, uint32_t, int);
extern void geom_draw(rs_t *, uint32_t, uint32_t, uint32_t, int32_t, uint32_t, int);

void feo_vk_draw_resume(rs_t *s, int split) {
    if (split) { end_rp(s, 0); s->cut = 1; }
    resume_rp(s);
}
void feo_vk_draw_dss(rs_t *s, const dss_key_t *key) {
    id<MTLDepthStencilState> dss = key ? dss_get(key) : (s->pipe->dss ?: g_dss_off);
    if (s->cur_dss != dss) { [s->re setDepthStencilState:dss]; s->cur_dss = dss; }
}
void feo_vk_draw_count(int skipped) {
    if (skipped) g_n_skip++; else g_n_draw++;
}
void feo_vk_draw_capture(rs_t *s) {
    if (s->re) { end_rp(s, 0); s->cut = 1; }
    end_blit(s); end_comp(s);
    s->ce = [s->cb computeCommandEncoder]; s->enc_id = ++g_enc_id;
}
void feo_vk_draw_end_compute(rs_t *s) { end_comp(s); }
static id<MTLBuffer> g_tess_scratch;
NSUInteger feo_vk_draw_limit(void) { return g_dev.maxBufferLength; }
void *feo_vk_draw_scratch(NSUInteger total) {
    if (g_tess_scratch.length < total)
        g_tess_scratch = [g_dev newBufferWithLength:total options:MTLResourceStorageModePrivate];
    return (__bridge void *)g_tess_scratch;
}
// End Vulkan draw replay
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let start = text
        .find("static MTLScissorRect metal_scissor(")
        .context("Missing Vulkan draw replay")?;
    let end = text[start..]
        .find("// ---------- Triangle fans")
        .context("Missing Vulkan draw boundary")?
        + start;
    for marker in [
        "static int pre_draw(",
        "static void tess_draw(",
        "static void geom_draw(",
    ] {
        ensure!(
            text[start..end].contains(marker),
            "Missing Vulkan draw helper {marker}"
        );
    }
    text.replace_range(start..end, BRIDGE);
    Ok(())
}
