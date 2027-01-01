//! Give Rust the addresses of the ARC cache slots so invalidation and
//! renderer teardown keep working on the same resources.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "int feo_m7_dispatch_copy_init(void) {",
        "static int copy_t2t_draw(id<MTLTexture> s, id<MTLTexture> d, unsigned sl, unsigned ss, unsigned dl, unsigned ds, const NVNcopyRegion *sr, const NVNcopyRegion *dr, int linear, int flags) {",
        r#"extern int feo_more_draw_texture_init(void);
extern void feo_more_draw_texture(const p_draw_tex *, id, id, const p_set_rt *, const p_scissor *, uint32_t);
"#,
    )?;
    splice(
        src,
        "    if (!g_draw_tex_pso) {",
        "    os_unfair_lock_lock(&g_rmu);",
        "    if (!feo_more_draw_texture_init()) return;\n",
    )?;
    splice(
        src,
        "    if (has_src_t) ua_before_read(&src_t, t);",
        "        PD(\"T %llu draw texture id",
        r#"    if (has_src_t) ua_before_read(&src_t, t);
    feo_more_draw_texture(c, t, ss, &R.rt, R.has_sc ? &R.sc : NULL, S.chmask.mask);
}
static void more_target_error(int k, NSUInteger pf) {
    RED_ONCE(125, "DrawTexture: target %d (format %lu) not drawn", k, (unsigned long)pf);
}
static void more_target_trace(const feo_m7_dispatch_draw_job *layer, int k) {
    const p_draw_tex *c = layer->command;
    const tex_t *rt = layer->rt;
    id<MTLTexture> t = layer->source, d = layer->target;
    unsigned lv = layer->level;
    float dw = c->d.x1 - c->d.x0, dh = c->d.y1 - c->d.y0;
"#,
    )?;
    splice(
        src,
        "    }\n    args_dirty_all(); g_dss_dirty = 1; PSO_DIRTY();\n}\n// ---------- Compressed-alias pairs:",
        "// ---------- Compressed-alias pairs:",
        TARGETS,
    )?;
    splice(
        src,
        "static id<MTLRenderPipelineState> dlss_alpha_pso(MTLPixelFormat pf) {",
        "// One scaler per network and input box",
        PIPELINES,
    )?;
    splice(
        src,
        "static void mfx_order(id<MTL4CommandBuffer> cb,",
        "// MetalFX's internal work can sit idle",
        ORDER,
    )?;
    Ok(())
}

const TARGETS: &str = r#"}
const struct {
    typeof(&tex_mtl_replay_ref) get; typeof(&rt_sub) sub;
    typeof(&fmt_int_or_ds) integer; typeof(&mtl_fmt_block) block; typeof(&more_target_error) error;
    typeof(&sparse_gpu_wrote) sparse; typeof(&tu_wrote) wrote; typeof(&fb_snap_invalidate) invalidate;
    typeof(&bcp_before) before; typeof(&mtl_pf_chmask) channels; typeof(&feo_m7_dispatch_draw_layer) encode;
    typeof(&fam_mark_valid) valid; typeof(&gsb_store) store; typeof(&bcp_after_to) after;
    typeof(&ua_note_write) note; typeof(&more_target_trace) trace; typeof(&feo_m7_dispatch_pass_done) done;
} feo_more_targets = {
    tex_mtl_replay_ref, rt_sub, fmt_int_or_ds, mtl_fmt_block, more_target_error,
    sparse_gpu_wrote, tu_wrote, fb_snap_invalidate, bcp_before, mtl_pf_chmask, feo_m7_dispatch_draw_layer,
    fam_mark_valid, gsb_store, bcp_after_to, ua_note_write, more_target_trace, feo_m7_dispatch_pass_done
};
_Static_assert(sizeof(feo_more_targets) == 136 && MTLTextureUsageRenderTarget == 4, "DrawTexture target ABI");
"#;

const PIPELINES: &str = r#"extern id<MTLRenderPipelineState> dlss_alpha_pso(MTLPixelFormat);
static id more_record(id t) { return rec_table(t); }
static void more_error(int kind, int build, NSUInteger pf, NSError *e) {
    const char *why = e.localizedDescription.UTF8String;
    if (!build) {
        if (!kind) MLOG("[RED] cannot create the pipelines for format-converting / scaling texture copies: %s", why);
        else if (kind == 1) MLOG("[RED] cannot create the pipeline for nvnCommandBufferDrawTexture: %s", why);
        else MLOG("[RED] DLSS: cannot create the alpha-preserving pass: %s; scaling bilinearly", why);
    } else if (!kind) RED_ONCE(83, "format-converting / scaling texture copy: cannot create the pipeline for destination format %lu: %s", (unsigned long)pf, why);
    else if (kind == 1) RED_ONCE(126, "DrawTexture: cannot create the pipeline for target format %lu: %s", (unsigned long)pf, why);
    else MLOG("[RED] DLSS: cannot create the alpha-only pipeline for output format %lu: %s; scaling bilinearly", (unsigned long)pf, why);
}
const struct {
    void *device;
    typeof(&host_lib) library; typeof(&dev_rps) compile; typeof(&more_record) record;
    typeof(&mtl_color_write_mask) mask; typeof(&more_error) error;
    struct { void *cache, *fn[5], *table, *samp, *depth[2]; int *failed; } sets[3];
} feo_more_pipelines = {
    &g_dev, host_lib, dev_rps, more_record, mtl_color_write_mask, more_error, {
        {&g_copy_t2t_pso, {&g_copy_t2t_vf, &g_copy_t2t_ff, &g_copy_t2t_fq, &g_copy_t2t_fd, &g_copy_t2t_fds},
         &g_copy_t2t_at, g_copy_t2t_samp, {&g_copy_t2t_dss, &g_copy_t2t_dss_s}, &g_copy_t2t_failed},
        {&g_draw_tex_pso, {&g_draw_tex_vf, &g_draw_tex_ff}, &g_draw_tex_at, NULL, {NULL}, &g_draw_tex_failed},
        {&g_dlss_alpha_cache, {&g_dlss_alpha_vf, &g_dlss_alpha_ff}, &g_dlss_alpha_at, &g_dlss_alpha_samp, {NULL}, &g_dlss_alpha_failed}
    }
};
_Static_assert(sizeof(feo_more_pipelines) == 312 && MTLColorWriteMaskAlpha == 1 &&
    MTLSamplerAddressModeClampToEdge == 0 && MTLSamplerMinMagFilterLinear == 1 &&
    MTLCompareFunctionAlways == 7 && MTLStencilOperationReplace == 2, "Texture pipeline ABI");

"#;

const ORDER: &str = r#"extern void mfx_order(id, id, MTLOrigin, MTLSize, id);
const struct {
    os_unfair_lock *lock; void *words, *present, *replay, *feedback; int *relaxed;
    typeof(&m7_alias_res) resident; typeof(&res_commit) commit; typeof(&tf_pass_end) close;
    typeof(&resource_vis) visibility; typeof(&fbd_written) written; typeof(&col_cc_inv) invalidate;
} feo_more_order = {
    &g_mfx_word_lock, &g_mfx_word, g_present_cb, &g_cb, &g_tf_enc, &g_last_end_relaxed,
    m7_alias_res, res_commit, tf_pass_end, resource_vis, fbd_written, col_cc_inv
};
_Static_assert(sizeof(feo_more_order) == 96 && MTLResourceStorageModePrivate == 32 &&
    sizeof(MTLSize) == 24 && sizeof(MTLOrigin) == 24, "MetalFX queue ordering ABI");
"#;
