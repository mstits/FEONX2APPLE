//! Keep the driver's ARC slots, command recording and error reporting at the
//! framework boundary. The Rust replay module owns texture command semantics.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static unsigned mtl_pf_chmask(MTLPixelFormat pf) {",
        "// Context description of one submit",
        r#"_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, d) == 4 && offsetof(tex_t, mem) == 88 &&
    offsetof(tex_t, pool) == 96 && offsetof(tex_t, serial) == 120 && offsetof(pool_t, magic) == 0 &&
    sizeof(view_t) == 16 && offsetof(view_t, base_level) == 2 && offsetof(view_t, min_layer) == 6 &&
    sizeof(p_copy_t2t) == 104 && offsetof(p_copy_t2t, sr) == 52 && sizeof(p_clear_tex) == 72 &&
    offsetof(p_clear_tex, c) == 56 && OP_COPY_T2T == 36 && OP_CLEAR_TEX == 38 &&
    NVN_COPY_FLAGS_LINEAR_FILTER_BIT == 1 && NVN_COPY_FLAGS_ENGINE_2D_BIT == 2 &&
    MTLTextureUsagePixelFormatView == 16 && MTLTextureUsageRenderTarget == 4 &&
    MTLTextureType2D == 2 && MTLTextureType3D == 7 && MTLStorageModePrivate == 2 &&
    MTLLoadActionLoad == 1 && MTLLoadActionClear == 2 && MTLStoreActionStore == 1, "Texture clear ABI");
extern unsigned feo_m7_clear_chmask(MTLPixelFormat);
extern void feo_m7_clear_texture(const p_clear_tex *);
extern const uint8_t *feo_m7_clear_mip_batch(const uint8_t *), *feo_m7_clear_batch(const uint8_t *);
static unsigned mtl_pf_chmask(MTLPixelFormat pf) { return feo_m7_clear_chmask(pf); }
static void clear_tex(const p_clear_tex *c) { feo_m7_clear_texture(c); }
static const uint8_t *clear_tex_batch(const uint8_t *p) { return feo_m7_clear_batch(p); }
static const uint8_t *copy_t2t_mip_batch(const uint8_t *p) { return feo_m7_clear_mip_batch(p); }

static id<MTLTexture> clear_begin(const p_clear_tex *c, tex_t *pair, int *paired) {
    rp_flush();
    sub_haz_tex(c->tex, SUB_HAZ_RTMD_TEX);
    id<MTLTexture> t = tex_mtl_all(c->tex);
    sparse_gpu_wrote(c->tex); tu_wrote(t);
    if (c->tex) fb_snap_invalidate(c->tex->serial);
    *paired = t && bcp_before(c->tex, t, pair);
    PD("X ser=%llu view format %#x region %d,%d,%d %dx%dx%d mask %#x %s %g,%g,%g,%g", c->tex ? c->tex->serial : 0ull, c->has_view && c->view.set_format ? c->view.format : -1, c->r.xoffset, c->r.yoffset, c->r.zoffset, c->r.width, c->r.height, c->r.depth, c->mask,
       c->is_uint ? "ui" : "f", c->is_uint ? (double)c->c.u[0] : c->c.f[0], c->is_uint ? (double)c->c.u[1] : c->c.f[1], c->is_uint ? (double)c->c.u[2] : c->c.f[2], c->is_uint ? (double)c->c.u[3] : c->c.f[3]);
    return t;
}
static void clear_error(const p_clear_tex *c, int reason, NSUInteger a, NSUInteger b, int rt) {
    if (reason == 42) RED_ONCE(42, "texture clear view format %#x has no equivalent", c->view.format);
    else if (reason == 43) RED_ONCE(43, "texture clear: cannot create the view: format %lu → %u", a, (unsigned)b);
    else RED_ONCE(44, "texture clear case not implemented: region %d,%d %dx%d (level size %lux%lu) mask %#x render-target capable %d (format %#x flags %#x)", c->r.xoffset, c->r.yoffset, c->r.width, c->r.height,
                  a, b, c->mask, rt, c->tex->d.format, c->tex->d.flags);
}
static void clear_end(void) { rp_end(); }
static void clear_flush(void) { rp_flush(); }
static void clear_copy_zero(id<MTLBuffer> b, id<MTLTexture> t, NSUInteger lv, NSUInteger sl, NSUInteger row, MTLScissorRect r) {
    enc_b_copy_buffer_texture(blit(), b, 0, row, row * r.height, MTLSizeMake(r.width, r.height, 1), t, sl, lv, MTLOriginMake(r.x, r.y, 0));
}
static id<MTLTexture> clear_batch_get(const tex_t *t) {
    tex_t other;
    if (gsb_target(t) || tex_from_storage(t) || mtl_tex_movie_active(t) || bcp_find(t, &other)) return nil;
    id mt = tex_get(t->serial);
    return obj_is_tex(mt) ? mt : nil;
}
static void clear_batch_wrote(const tex_t *t, id<MTLTexture> mt, int zero) {
    sparse_gpu_wrote(t); tu_wrote(mt); fam_mark_valid(mt);
    fb_snap_invalidate(t->serial); ua_note_write(t, mt, 1, zero);
}
static void clear_batch_log(int n) { PD("X batched %d full colour clears", n); }
static int mip_batch_ok(const tex_t *t) { tex_t pair; return !gsb_target(t) && !bcp_find(t, &pair); }
static id<MTLTexture> mip_batch_begin(const tex_t *t) {
    rp_defer_clears_or_flush();
    sub_haz_tex(t, SUB_HAZ_LC | SUB_HAZ_RTMD_TEX | SUB_HAZ_RTMD_ALIAS);
    return tex_mtl_all(t);
}
static int mip_float_filter(void) { return g_dev.supports32BitFloatFiltering; }
static void mip_generate(const tex_t *t, id<MTLTexture> mt, id<MTLTexture> view, unsigned lv, unsigned slice, unsigned n) {
    sparse_gpu_wrote(t); tu_wrote(mt);
    enc_b_gen_mips(blit(), view);
    fam_mark_valid(mt); fb_snap_invalidate(t->serial);
    PD("T mip_batch ser=%llu lv%u..%u sl%u (%d steps)", t->serial, lv, lv+n, slice, n);
}

"#,
    )?;
    splice(
        src,
        "static void clear_tex_tri(id<MTLTexture> t, unsigned lv, unsigned l0, const p_clear_tex *c) {",
        "static void clr_note(",
        r#"_Static_assert(sizeof(g_pass) == 152 && offsetof(typeof(g_pass), tw) == 64 && offsetof(typeof(g_pass), dup_omit) == 144 &&
    FB_DS_DEPTH == 1 && FB_DS_STENCIL == 2 && MTLCompareFunctionAlways == 7 && MTLStencilOperationReplace == 2, "Triangle pipeline ABI");
#define FEO_M7_FN(f) __typeof__(&f) f
const struct {
    FEO_M7_FN(clear_begin); FEO_M7_FN(clear_error); FEO_M7_FN(tex_upgrade); FEO_M7_FN(defer_obj_unref);
    FEO_M7_FN(fam_is_valid); FEO_M7_FN(zero_buf); FEO_M7_FN(clear_end); FEO_M7_FN(ua_before_read);
    FEO_M7_FN(clear_copy_zero); FEO_M7_FN(enc_close_blit); FEO_M7_FN(enc_r_begin); FEO_M7_FN(enc_r_end);
    FEO_M7_FN(fam_mark_valid); FEO_M7_FN(fam_prepare_write); FEO_M7_FN(host_lib); FEO_M7_FN(dev_rps);
    FEO_M7_FN(clr_tri); FEO_M7_FN(gsb_store); FEO_M7_FN(bcp_after_to); FEO_M7_FN(ua_note_write);
    FEO_M7_FN(clear_batch_get); FEO_M7_FN(clear_flush); FEO_M7_FN(clear_batch_wrote); FEO_M7_FN(clear_batch_log);
    FEO_M7_FN(mip_batch_ok); FEO_M7_FN(mip_batch_begin); FEO_M7_FN(mip_float_filter); FEO_M7_FN(mip_generate);
} feo_m7_clear_api = {
    clear_begin, clear_error, tex_upgrade, defer_obj_unref, fam_is_valid, zero_buf, clear_end, ua_before_read,
    clear_copy_zero, enc_close_blit, enc_r_begin, enc_r_end, fam_mark_valid, fam_prepare_write, host_lib, dev_rps,
    clr_tri, gsb_store, bcp_after_to, ua_note_write, clear_batch_get, clear_flush, clear_batch_wrote,
    clear_batch_log, mip_batch_ok, mip_batch_begin, mip_float_filter, mip_generate
};
#undef FEO_M7_FN
"#,
    )?;
    splice(
        src,
        "static void dlss_scaler_drop(",
        "static pthread_mutex_t g_dlss_retire_mu",
        "",
    )?;
    splice(
        src,
        "void mtl_dlss_forget(uint64_t serial) {",
        "// MetalFX's Metal 4 scalers open encoders",
        r#"extern void mtl_dlss_forget(uint64_t);
extern void dlss_retire_drain(void);
extern dlss_scaler *feo_m7_clear_scaler(const p_dlss *, id, id, id, id, id, NSUInteger, NSUInteger);
static __attribute__((unused)) dlss_scaler *dlss_scaler_for(const p_dlss *c, id<MTLTexture> col, id<MTLTexture> dep, id<MTLTexture> mot, id<MTLTexture> out, id<MTLTexture> bias, NSUInteger iw, NSUInteger ih) {
    return feo_m7_clear_scaler(c, col, dep, mot, out, bias, iw, ih);
}
"#,
    )?;
    splice(
        src,
        "// Pre-27 fallback for output-size motion vectors",
        "// The colour channels a Metal format has",
        r#"_Static_assert(DLSS_KEEP == 12 && DLSS_TEXTURES == 6 && DLSS_BIAS == 4 && DLSS_OUTPUT == 3 &&
    sizeof(p_dlss) == 152 && offsetof(p_dlss, base) == 72 && offsetof(p_dlss, flags) == 140 &&
    sizeof(dlss_scaler) == 208 && offsetof(dlss_scaler, key) == 88 && offsetof(dlss_scaler, out_mv) == 200 &&
    COPY_T2T_CLAMP == (1 << 28) && MTLStageAll == INT64_MAX && MTLStageBlit == (1 << 28) &&
    MTLRenderStageFragment == 2 && MTLPrimitiveTypeTriangle == 3, "MetalFX ABI");
typedef struct {
    p_dlss cmd;
    id<MTLTexture> tex[DLSS_TEXTURES];
    id<MTL4FXTemporalScaler> scaler;
    id<MTLTexture> staged;
    id<MTLRenderPipelineState> alpha;
    id<MTLBuffer> params;
    NSUInteger offset, iw, ih, ow, oh;
    int reset, recent;
} feo_m7_clear_evaluation;
_Static_assert(sizeof(feo_m7_clear_evaluation) == 280 && offsetof(feo_m7_clear_evaluation, offset) == 232, "MetalFX recording ABI");
extern void feo_m7_clear_evaluate(const p_dlss *);
extern void feo_m7_clear_encode(const feo_m7_clear_evaluation *, id<MTL4CommandBuffer>);
static void dlss_eval(const p_dlss *c) { feo_m7_clear_evaluate(c); }
static id<MTLDevice> dlss_device(void) { return g_dev; }
static int dlss_recent(void) { if (@available(macOS 27.0, iOS 27.0, *)) return 1; return 0; }
static void dlss_resident(id<MTLTexture> t) { res_add(t); }
static void dlss_copy(id<MTLTexture> t, id<MTLTexture> dst, MTLScissorRect r) {
    enc_b_copy_texture(blit(), t, 0, 0, MTLOriginMake(r.x, r.y, 0), MTLSizeMake(r.width, r.height, 1), dst, 0, 0, MTLOriginMake(0, 0, 0));
}
static int dlss_bilinear(void) {
    static int mode = -1;
    if (mode < 0) {
        const char *e = getenv("DM_NVN_DLSS_BILINEAR");
        mode = e && atoi(e);
        if (mode) MLOG("DM_NVN_DLSS_BILINEAR: DLSS drawn bilinear (diagnostic)");
    }
    return mode;
}
static void dlss_record(const feo_m7_clear_evaluation *evaluation) {
    // Capture the scaler and all its textures under ARC. The real encoder
    // may be on a separate thread and run long after replay has returned.
    const feo_m7_clear_evaluation held = *evaluation;
    void (^encode)(id<MTL4CommandBuffer>) = ^(id<MTL4CommandBuffer> cb) { feo_m7_clear_encode(&held, cb); };
    if (!dlss_queue_encode(encode)) {
        mfx_order(g_cb, nil, MTLOriginMake(0, 0, 0), MTLSizeMake(0, 0, 0), nil);
        rec_cb_block(g_cb, encode);
    }
}
#define FEO_M7_FN(f) __typeof__(&f) f
const struct {
    dlss_scaler *cache;
    uint64_t *clock;
    __strong id<MTL4Compiler> *compiler;
    int *no_out_mv, *no_subout;
    pthread_mutex_t *lock;
    uint64_t **data;
    size_t *count, *capacity;
    _Atomic size_t *pending;
    FEO_M7_FN(dlss_device); FEO_M7_FN(dlss_recent); FEO_M7_FN(defer_obj_release);
    FEO_M7_FN(dlss_resident); FEO_M7_FN(res_commit); FEO_M7_FN(dlss_copy); FEO_M7_FN(copy_t2t_draw);
    FEO_M7_FN(tex_mtl_replay_ref); FEO_M7_FN(dlss_bilinear); FEO_M7_FN(dlss_alpha_pso);
    FEO_M7_FN(ubd_land_compute); FEO_M7_FN(col_cc_inv); FEO_M7_FN(dlss_record);
    FEO_M7_FN(arena_alloc); FEO_M7_FN(resource_vis); FEO_M7_FN(m4_end_local);
    __strong id<MTL4ArgumentTable> *table;
    __strong id<MTLSamplerState> *sampler;
} feo_m7_clear_scale_api = {
    g_dlss, &g_dlss_use, &g_dlss_comp, &g_dlss_no_native_out_mv, &g_dlss_no_native_subout,
    &g_dlss_retire_mu, &g_dlss_retire, &g_dlss_retire_n, &g_dlss_retire_cap, &g_dlss_retire_pending,
    dlss_device, dlss_recent, defer_obj_release, dlss_resident, res_commit, dlss_copy, copy_t2t_draw,
    tex_mtl_replay_ref, dlss_bilinear, dlss_alpha_pso, ubd_land_compute, col_cc_inv, dlss_record,
    arena_alloc, resource_vis, m4_end_local, &g_dlss_alpha_at, &g_dlss_alpha_samp
};
_Static_assert(sizeof(feo_m7_clear_scale_api) == 28 * sizeof(void *), "MetalFX resources ABI");
#undef FEO_M7_FN

"#,
    )?;
    splice(
        src,
        "static int pass_split_enough_left(",
        "    rp_end();\n    sub_cut(); g_split_resume",
        r#"_Static_assert(sizeof(p_set_rt) == 240 && offsetof(p_set_rt, depth) == 208 &&
    OP_SET_RT == 8 && OP_CLEAR_COLOR == 9 && OP_CLEAR_DS == 10 && OP_COPY_B2T == 31 &&
    OP_DRAW_TEX == 51 && OP_DLSS == 54, "Split lookahead ABI");
static int split_target(const p_set_rt *r) {
    const p_set_rt *cur = g_rp.rt_sub ? &g_rp.rt_super : &R.rt;
    return rt_same(cur, r) || ((rtsub_on() || rt_sub_depth_on()) && rt_prefix(cur, r));
}
static int split_ready(int lim) {
    return !rx_work_pending() && (lim <= 0 || rx_inflight() < (uint64_t)lim) && sub_cut_ready();
}
const struct {
    uint64_t *pass, *skip; int *count;
    int (*ready)(int), (*max)(void), (*matches)(const p_set_rt *);
    const uint8_t **next, **returns; int *depth;
    const uint64_t **rest; int *remaining;
} feo_m7_clear_split_api = {
    &g_split_pass, &g_split_skip_pass, &g_split_n, split_ready, pass_split_max, split_target,
    &g_exec_next, g_ret, &g_ret_n, &g_rest, &g_nrest
};
extern int feo_m7_clear_split(int, uint64_t, uint64_t, uint64_t, int, int);
static void pass_split_try(void) {
    int n = pass_split_draws();
    if (n <= 0 || !g_enc) return;
    int eff_n = feo_m7_clear_split(n, g_pass.att_bytes, g_stat_draw - g_cut_draw0, g_setrt_n, g_rp.sm_pass, cut_busy_limit());
    if (!eff_n) return;
"#,
    )?;
    splice(
        src,
        "static id<MTLLibrary> clr_lib(void) {",
        "static void clr_tri(id<MTL4RenderCommandEncoder> en",
        "",
    )?;
    splice(
        src,
        "static void clear_color_tri(const p_clear_color *c) {",
        "    if (!g_clr_tri[0]++)",
        r#"extern void feo_m7_clear_color_triangle(const p_clear_color *);
extern void feo_m7_clear_depth_triangle(const p_clear_ds *);
static void clear_color_tri(const p_clear_color *c) { feo_m7_clear_color_triangle(c); }
static void clear_ds_tri(const p_clear_ds *c) { feo_m7_clear_depth_triangle(c); }
static void clear_depth_log(const p_clear_ds *, float, int, unsigned, MTLScissorRect);
static void clear_color_log(const p_clear_color *, int, MTLScissorRect);
#define FEO_M7_FN(f) __typeof__(&f) f
const struct {
    const typeof(g_pass) *pass;
    const p_set_rt *targets;
    const int *mode, *dual, *has_sc;
    const p_scissor *sc;
    __strong id<MTL4RenderCommandEncoder> *encoder;
    FEO_M7_FN(rp_begin); FEO_M7_FN(rt_slot_same); FEO_M7_FN(fb_pass_sync); FEO_M7_FN(fb_ds_before_write);
    FEO_M7_FN(clr_note); FEO_M7_FN(fbd_add); FEO_M7_FN(fb_snap_invalidate); FEO_M7_FN(fb_ds_note_write);
    uint64_t *barrier, *alias;
    uint32_t *mask;
    FEO_M7_FN(clear_color_log); FEO_M7_FN(clear_depth_log);
} feo_m7_clear_pass_api = {
    &g_pass, &R.rt, &g_rp.mode, &g_rp.dual_c0, &R.has_sc, &R.sc, &g_enc,
    rp_begin, rt_slot_same, fb_pass_sync, fb_ds_before_write, clr_note, fbd_add, fb_snap_invalidate, fb_ds_note_write,
    &g_fb_bar, &g_ua_rp_bar, &g_fb_wmask, clear_color_log, clear_depth_log
};
#undef FEO_M7_FN
static void clear_color_log(const p_clear_color *c, int at, MTLScissorRect sc) {
    if (at == -1) { PD("c %llu color-clear triangle skipped: slot %d is not in this pass", g_stat_pass, c->index); return; }
    if (at == -2) { PD("c %llu color-clear triangle skipped: empty scissor slot %d", g_stat_pass, c->index); return; }
    int mask = c->mask & 0xf;
"#,
    )?;
    splice(
        src,
        "static void clear_ds_tri(const p_clear_ds *c) {\n    unsigned want_s",
        "    if (!g_clr_tri[1]++)",
        r#"static void clear_depth_log(const p_clear_ds *c, float z, int dw, unsigned sm, MTLScissorRect sc) {
    if (dw < 0) { PD("c %llu depth-stencil clear triangle skipped: empty scissor", g_stat_pass); return; }
"#,
    )?;
    Ok(())
}
