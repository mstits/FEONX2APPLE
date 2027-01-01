// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal 4 render-pass setup. Keep the profiling wrapper and the driver's
//! strong references to the open encoder and its backing allocations.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// ---------- In-process A/B phases",
        "static uint64_t g_sd_dead_bytes,",
        r#"extern long feo_m2_ab_len(void);
extern void feo_m2_ab_frame(uint64_t, uint64_t, uint64_t, uint64_t);
extern int mtl_sw_mode(const char *, int), mtl_sw_on(int);
static long ab_len(void) { return feo_m2_ab_len(); }
static void ab_frame(uint64_t f) { feo_m2_ab_frame(f, g_bw_load, g_bw_store, g_stat_pass); }
static int sw_mode(const char *name, int dflt) { return mtl_sw_mode(name, dflt); }
static inline int sw_on(int mode) { return mode < 2 ? mode : mtl_sw_on(mode); }
"#,
    )?;
    splice(
        src,
        "static uint64_t att_bytes_area(",
        "void ts_after(void);",
        r#"extern uint64_t att_bytes(id<MTLTexture>, NSUInteger);
extern NSUInteger mip_extent(NSUInteger, NSUInteger);
"#,
    )?;
    splice(
        src,
        "static inline int ds_cc_elig(",
        "static ds_cc_ent *ds_cc_find(",
        r#"extern int ds_cc_elig(id<MTLTexture>);
int feo_m2_rp_no_alias(id<MTLTexture> t) { void *base = NULL; return !ad_owner(t, &base); }
"#,
    )?;
    splice(
        src,
        "static inline int col_cc_eq(",
        "static col_cc_ent g_col_cc[",
        "",
    )?;
    splice(
        src,
        "static int mtl_fmt_depth(MTLPixelFormat f);\nstatic inline int col_cc_elig(",
        "static col_cc_ent *col_cc_find(",
        r#"extern int col_cc_elig(id<MTLTexture>);
"#,
    )?;
    splice(
        src,
        "static int mtl_fmt_depth(MTLPixelFormat f); static size_t mtl_pf_block_bytes(",
        "static id<MTL4ComputeCommandEncoder> dispatch_enc(void); static int rb_copy_shift(",
        r#"extern int mtl_fmt_depth(MTLPixelFormat), mtl_fmt_block(MTLPixelFormat);
static size_t mtl_pf_block_bytes(MTLPixelFormat pf);
"#,
    )?;
    splice(
        src,
        "// The format an attachment is actually attached with:",
        "typedef struct { id<MTLTexture> base, shadow; id<MTLBuffer> buf;",
        r#"extern int nvn_fmt_bc(uint32_t), bc_block_bytes(MTLPixelFormat);
extern MTLPixelFormat rt_view_fmt_predict(const tex_t *, id<MTLTexture>, const view_t *, int);
extern void feo_m2_rp_attach(MTLRenderPassAttachmentDescriptor *, const tex_t *, const view_t *, int, int);
static void attach(MTLRenderPassAttachmentDescriptor *a, const tex_t *t, const view_t *v, int active, int color) {
    feo_m2_rp_attach(a, t, v, active, color);
}
typedef struct { NSUInteger lv, sl, z, w, h, bw, bh, bpb, spf, side; } feo_shadow_plan;
extern int feo_m2_rp_shadow_plan(MTLRenderPassAttachmentDescriptor *, id<MTLTexture>, const view_t *, feo_shadow_plan *);
"#,
    )?;
    splice(
        src,
        "static int bcrt_attach(MTLRenderPassAttachmentDescriptor *a,",
        "    NSUInteger row = bw * bpb, img = row * bh;",
        r#"int feo_m2_rp_attach_shadow(MTLRenderPassAttachmentDescriptor *a, id<MTLTexture> base, const view_t *v, int active) {
    int k = g_nbcrt;
    feo_shadow_plan p;
    if (k >= 8 || !active || !v || !feo_m2_rp_shadow_plan(a, base, v, &p)) return 0;
    NSUInteger lv = p.lv, sl = p.sl, z = p.z, w = p.w, h = p.h;
    NSUInteger bw = p.bw, bh = p.bh, bpb = p.bpb, spf = p.spf, side = p.side;
"#,
    )?;
    splice(
        src,
        "static MTLPixelFormat rt_view_fmt(id<MTLTexture> base,",
        "_Static_assert(sizeof(p_set_rt) == 240",
        r#"int feo_m2_rp_shadow(id<MTLTexture> t) { return bcrt_is(t); }
int feo_m2_rp_valid(id<MTLTexture> t) { return fam_is_valid(t); }
void feo_m2_rp_close_blit(void) { enc_close_blit(); }
id<MTLTexture> feo_m2_rp_target(const tex_t *t) { return tex_mtl_replay(t); }
id<MTLTexture> feo_m2_rp_upgrade(const tex_t *t, id<MTLTexture> base, MTLPixelFormat view) {
    return view ? tex_upgrade_pfv(t, base, view) : tex_upgrade(t, base, MTLTextureUsageRenderTarget, base.pixelFormat);
}
void feo_m2_rp_begin_target(const tex_t *t, id<MTLTexture> base, unsigned level) {
    sparse_gpu_wrote(t); tu_wrote(base); bcp_wrote(t, base, level);
}
void feo_m2_rp_unref(id t) { defer_obj_unref(t); }
void feo_m2_rp_target_error(int code, id<MTLTexture> base, const view_t *v) {
    switch (code) {
        case 67: RED_ONCE(67, "cannot create the render target view: format %#x (base texture Metal format %lu)", v->format, (unsigned long)base.pixelFormat); break;
        case 68: RED_ONCE(68, "render target view format %#x cannot be attached (base texture Metal format %lu was created without the format-view usage): drawing in the base format", v->format, (unsigned long)base.pixelFormat); break;
        case 78: RED_ONCE(78, "render target is a compressed-format texture (Metal format %lu %lux%lu layers %lu, view format change %d → NVN %#x): not attached; draws to this attachment are lost",
            (unsigned long)base.pixelFormat, (unsigned long)base.width, (unsigned long)base.height, (unsigned long)base.arrayLength, v->set_format, v->format); break;
        case 182: RED_ONCE(182, "color render target is a depth/stencil texture (Metal format %lu %lux%lu layers %lu, view format change %d -> NVN %#x): not attached; draws to this attachment are lost",
            (unsigned long)base.pixelFormat, (unsigned long)base.width, (unsigned long)base.height, (unsigned long)base.arrayLength, v->set_format, v->format); break;
    }
}
"#,
    )?;
    splice(
        src,
        "static void rt_dup_clear_transfer(",
        "static void *rp_begin_ex_ref(int clear_only);",
        r#"uint8_t feo_m2_rp_duplicates(uint8_t prefer) {
    uint8_t omit = rt_dup_omit(&R.rt, prefer);
    if (omit) feo_rt_clears(&R.rt, omit, R.clear_c, R.cc, R.clear_c_bar);
    return omit;
}
"#,
    )?;
    splice(
        src,
        "typedef int (*feo_area_scan)(",
        "    if (__builtin_expect(g_nrtmd != 0, 0)) {\n        int alias = g_fsm_drain",
        r#"
typedef struct {
    typeof(R) *replay;
    nvn_rp_state_t *render;
    typeof(g_pass) *pass;
    sd_att *stores;
    int *count;
    uint32_t *pending;
    uint8_t *duplicate;
    NSUInteger *aw, *ah;
    const int *mirrors;
    const unsigned *zero_count;
    uint64_t *load, *store, *full_rw;
    const uint64_t *barrier;
    uint64_t number;
    int layered, whole, merge, lo, hi, split, faces;
    uint32_t format;
} feo_open_pass;
_Static_assert(sizeof(feo_open_pass) == 160 && offsetof(feo_open_pass, number) == 120 &&
    sizeof(R) == 624 && offsetof(typeof(R), cc) == 256 &&
    sizeof(g_rp) == 664 && offsetof(nvn_rp_state_t, att_wrote) == 360 && offsetof(nvn_rp_state_t, col_cc_cl) == 656 &&
    sizeof(g_pass) == 152 && offsetof(typeof(g_pass), dsrc) == 96 && offsetof(typeof(g_pass), att_bytes) == 136 &&
    sizeof(sd_att) == 64 && offsetof(sd_att, fam_tex) == 56 && SD_ATT_MAX == 10, "Render pass state ABI");
_Static_assert(AD_MASK_DEPTH == (1u << 16) && AD_MASK_STENCIL == (1u << 17) && FB_DS_DEPTH == 1 && FB_DS_STENCIL == 2 &&
    MTLLoadActionLoad == 1 && MTLLoadActionClear == 2 && MTLStoreActionStore == 1 && MTLStoreActionUnknown == 4 &&
    MTLTextureType3D == 7 && MTLTextureUsagePixelFormatView == 16 && MTLTextureUsageRenderTarget == 4 &&
    MTLPixelFormatDepth16Unorm == 250 && MTLPixelFormatDepth32Float == 252 && MTLPixelFormatStencil8 == 253 &&
    MTLPixelFormatDepth32Float_Stencil8 == 260 && MTLPixelFormatX32_Stencil8 == 261, "Metal attachment ABI");
extern void *feo_m2_rp_open(const feo_open_pass *);
static void *rp_begin_ex_(int clear_only) {
    if (g_enc) return (__bridge void *)g_enc;
    bcp_img_seen_scan();
    if (g_nlc && !g_lc_landing) lc_take_rt(0xff);
    rp_state_reset();
    g_pass_swrite = g_pass_swst = 0;
    if (!R.has_rt) { RED_ONCE(3, "no render target set before the draw"); return NULL; }
    g_rp.mode = clear_only; g_rp.geo_nocolor = g_geo_omit_colors; g_rp.dual_c0 = g_dual_c0;
    const feo_open_pass c = {
        &R, &g_rp, &g_pass, g_sd, &g_nsd, &g_sd_pend, &g_sd_dup_mask, &g_rp_aw, &g_rp_ah,
        &g_nrtm, &g_zp_n, &g_bw_load, &g_bw_store, &g_pass_full_rw, &g_fb_bar, g_stat_pass + 1,
        g_rp_layered, g_rp_whole, g_sm_plan.on, g_sm_plan.lo, g_sm_plan.hi,
        g_fsp_plan.on, g_fsp_plan.n, g_fsp_plan.fmt
    };
    return feo_m2_rp_open(&c);
}
int feo_m2_rp_dump(void) { return passdump(); }
void feo_m2_rp_trace(const char *text) { PD("%s", text); }
int feo_m2_rp_preattach(p_set_rt *extra) { return rt_depth_preattach_try(extra); }
void feo_m2_rp_prepare(void) {
"#,
    )?;
    splice(
        src,
        "    rt_view_upgrade_all(clear_only, dup_omit);",
        "        NSUInteger bw, bh; bare_dims(&bw, &bh);",
        r#"}
int feo_m2_rp_zero(id<MTLTexture> t) { return zp_take(t) != nil; }
void feo_m2_rp_zero_note(int game, int i, id<MTLTexture> t) {
    if (game) { g_zp_game++; return; }
    if (g_zp_cleared++) return;
    if (i < 0) MLOG("new render targets: zeroed by the clear of the pass that first attaches them (first: depth / stencil %lux%lu, pass %llu)", (unsigned long)t.width, (unsigned long)t.height, g_stat_pass + 1);
    else MLOG("new render targets: zeroed by the clear of the pass that first attaches them (first: colour %d, %lux%lu, pass %llu)", i, (unsigned long)t.width, (unsigned long)t.height, g_stat_pass + 1);
}
void feo_m2_rp_close_zero(void) { zp_close(); }
void feo_m2_rp_mirror(const tex_t *t, id<MTLTexture> mt, NSUInteger lv, NSUInteger sl, int i) { rt_mirror_add(t, mt, lv, sl, i); }
void feo_m2_rp_mirror_shadow(const tex_t *t, id<MTLTexture> mt, int i) {
    for (int k = 0; k < g_nbcrt; k++) if (g_bcrt[k].shadow == mt) {
        const bcrt_t *s = &g_bcrt[k];
        if (!mtl_fmt_depth(s->base.pixelFormat)) rt_mirror_add(t, s->base, s->level, s->base.textureType == MTLTextureType3D ? s->z : s->slice, i);
        break;
    }
}
void feo_m2_rp_alias(const tex_t *t, id<MTLTexture> mt, int clear, int zero, uint64_t barrier) {
    if (!clear && fam_is_valid(mt)) ua_before_read(t, mt);
    ua_pend_add(t, mt, 1, clear, zero, barrier);
}
void feo_m2_rp_split(int n, NSUInteger lo, NSUInteger hi) {
    if (g_nrtm > 0) {
        for (int i = 1; i < g_nrtm; i++) CFBridgingRelease(g_rtm[i].tex);
        g_rtm[0].att = 0; g_rtm[0].slice = (unsigned)lo; g_rtm[0].n = (unsigned)(hi - lo + 1);
        g_nrtm = 1;
    }
    if (!g_fsp_npass++) MLOG("face-split draw: a draw into %d layers of one texture level draws once per layer, one colour output each (first case pass %llu; DM_NVN_FACE_SPLIT)", n, g_stat_pass + 1);
    PD("L %llu face-split pass: targets 0-%d are layers %lu-%lu of one attachment", g_stat_pass + 1, n - 1, (unsigned long)lo, (unsigned long)hi);
}
void feo_m2_rp_merged(void) {
    if (!g_sm_npass++) MLOG("slice-merged pass: draws into layers %d-%d of one texture level run as one layered pass (first case pass %llu; DM_NVN_SLICE_MERGE)", g_rp.sm_lo, g_rp.sm_hi, g_stat_pass + 1);
    PD("L %llu slice-merged pass: layers %d-%d, first draw into layer %d", g_stat_pass + 1, g_rp.sm_lo, g_rp.sm_hi, g_rp.sm_cur);
}
void feo_m2_rp_bare(MTL4RenderPassDescriptor *pd) {
"#,
    )?;
    splice(
        src,
        "        any = 1;\n    }\n    if (!any) {\n        if (pre_depth) R.rt = orig_rt;",
        "        g_nua_pend = 0;\n        RED_ONCE(4,",
        r#"}
ds_cc_ent *feo_m2_rp_depth_cache(id<MTLTexture> t, int create) { return ds_cc_find(t, create); }
col_cc_ent *feo_m2_rp_color_cache(id<MTLTexture> t, int create) { return col_cc_find(t, create); }
void feo_m2_rp_clear(MTL4RenderPassDescriptor *pd, id<MTLTexture> t, int i, NSUInteger n) {
    enc_close_blit();
    id<MTL4RenderCommandEncoder> e = enc_r_begin(pd);
    enc_r_end(e);
    fam_mark_valid(t);
    if (i < 0) { fb_pool_note_depth_write(t); ds_cc_inv(t); return; }
    col_cc_inv(t);
    if (e && n > 1) for (int k = 0; k < g_nrtm; k++)
        if (g_rtm[k].att == i) { g_rtm[k].n = MAX(g_rtm[k].n, (unsigned)n); break; }
}
int feo_m2_rp_scan(NSUInteger w, NSUInteger h, NSUInteger *pw, NSUInteger *ph) { return rpa_scan(w, h, pw, ph); }
uint32_t feo_m2_rp_unused(uint32_t mask) { return pass_unused_load_mask(mask); }
uint32_t feo_m2_rp_cover(MTL4RenderPassDescriptor *pd, uint32_t mask) { return pass_first_draw_cover_mask(pd, mask); }
void feo_m2_rp_cancel(int empty) {
    if (empty) {
        int clear_only = g_rp.mode;
"#,
    )?;
    splice(
        src,
        "            char b[256]; size_t o = 0;\n            for (int i = 0; i < R.rt.n",
        "            for (int i = 0; i < R.rt.n",
        "            char b[512] = {0}; size_t o = 0;\n",
    )?;
    splice(
        src,
        "        rp_state_reset();\n        return NULL;\n    }\n    // A compressed resolution-family attachment",
        "        g_enc_pso = nil; g_enc_dss = nil; g_ed.ok = ED_DBND;",
        r#"    } else {
        if (g_nbcrt) { bcrt_flush(); if (g_blit && !g_nbcp) { enc_b_end(g_blit); g_blit = nil; } }
        if (g_nrtm) rt_mirror_defer();
        if (g_nbcp) { bcp_flush(); enc_close_blit(); }
        if (g_nua_pend) { g_ua_rp_draws = g_stat_draw; g_ua_rp_bar = g_fb_bar; ua_flush(1); }
    }
    rp_state_reset();
}
void feo_m2_rp_reset_encoder(MTL4RenderPassDescriptor *pd) {
    {
"#,
    )?;
    splice(
        src,
        "    // Layered rendering: a vertex shader that writes the layer",
        "    g_fsm_na = 0;\n    if (g_fsm_np)",
        r#"    g_pass.layered = g_rp_layered;
}
void *feo_m2_rp_commit(MTL4RenderPassDescriptor *pd, uint32_t att_mask, uint32_t ds_clear, const p_set_rt *orig, const p_set_rt *extra) {
    int clear_only = g_rp.mode;
"#,
    )?;
    splice(
        src,
        "    if (pre_depth) {\n        R.rt = orig_rt;",
        "            g_rp.rt_super = pre_super;",
        r#"    if (extra) {
        R.rt = *orig;
        if (g_enc && (g_pass.hd || g_pass.hs)) {
            p_set_rt pre_super = *extra;
"#,
    )?;
    splice(
        src,
        "static void rt_dims(NSUInteger *tw, NSUInteger *th) {",
        "// There are pending clears but no draw in the pass",
        r#"extern void feo_m2_rp_dims(const p_set_rt *, NSUInteger *, NSUInteger *);
static void rt_dims(NSUInteger *tw, NSUInteger *th) { feo_m2_rp_dims(&R.rt, tw, th); }
"#,
    )?;
    splice(
        src,
        "static int scissor_full(const tex_t *t, const view_t *v, int has_v) {",
        "// ================= Shaders / descriptor pool",
        r#"extern int feo_m2_rp_scissor(const typeof(R) *, const tex_t *, const view_t *, int);
static int scissor_full(const tex_t *t, const view_t *v, int has_v) { return feo_m2_rp_scissor(&R, t, v, has_v); }
static void fb_snap_invalidate(uint64_t ser);
typedef struct { NSUInteger x, y, w, h, level, slice, row; int whole; } feo_copy_rect;
extern int feo_m2_rp_rect(const typeof(R) *, int);
static int clear_rect_zero(int i) { return feo_m2_rp_rect(&R, i); }
id<MTLBuffer> feo_m2_rp_zero_buffer(size_t row) { return zero_buf(row); }
int feo_m2_rp_rect_begin(const tex_t *t, id<MTLTexture> mt, tex_t *pair, const feo_copy_rect *r) {
    sub_haz_tex(t, SUB_HAZ_LC); rp_flush();
    sub_haz_tex(t, SUB_HAZ_RTMD_TEX);
    if (!fam_is_valid(mt)) return -1;
    sparse_gpu_wrote(t); tu_wrote(mt);
    int paired = bcp_before(t, mt, pair);
    if (!r->level && !r->whole) ua_before_read(t, mt);
    return paired;
}
void feo_m2_rp_rect_copy(id<MTLBuffer> buffer, id<MTLTexture> mt, const feo_copy_rect *r, NSUInteger y, NSUInteger n) {
    enc_b_copy_buffer_texture(blit(), buffer, 0, r->row, r->row * n, MTLSizeMake(r->w, n, 1), mt, r->slice, r->level, MTLOriginMake(r->x, y, 0));
}
void feo_m2_rp_rect_end(const tex_t *t, id<MTLTexture> mt, id<MTLTexture> root, const tex_t *pair, const feo_copy_rect *r) {
    NVNcopyRegion rr = {(int)r->x, (int)r->y, 0, (int)r->w, (int)r->h, 1};
    gsb_store(t, root, (unsigned)r->level, (unsigned)r->slice, 1, &rr);
    if (pair) bcp_after_to(t, pair, (unsigned)r->level, (unsigned)r->slice, &rr);
    if (!r->level) ua_note_write(t, mt, r->whole, r->whole);
    fb_snap_invalidate(t->serial);
    static uint64_t n;
    if (!n++) MLOG("scissored clear: first case %ldx%ld @%ld,%ld (target %lux%lu level %lu)", (long)r->w, (long)r->h, (long)r->x, (long)r->y, (unsigned long)mt.width, (unsigned long)mt.height, (unsigned long)r->level);
}

"#,
    )?;
    splice(
        src,
        "static void gsb_swz(const tex_t *t,",
        "static void gsb_missed(const tex_t *t, unsigned level, const char *why) {",
        "",
    )?;
    splice(
        src,
        "static void gsb_store(const tex_t *t,",
        "enum { RTMD_MAX = 256,",
        r#"extern void gsb_store(const tex_t *, id<MTLTexture>, unsigned, unsigned, unsigned, const NVNcopyRegion *);
extern void gsb_store_buf(const tex_t *, unsigned, unsigned, unsigned, const NVNcopyRegion *, uint64_t, size_t, size_t);
extern void rt_mirror_add(const tex_t *, id<MTLTexture>, NSUInteger, NSUInteger, int);
extern void rt_mirror_layers(MTL4RenderPassDescriptor *), rt_mirror_defer(void);
static int bcrt_is(id<MTLTexture> t);
"#,
    )?;
    splice(
        src,
        "static void rtmd_release(void *obj)",
        "static int g_nbcp; static int bcp_on(void);",
        r#"_Static_assert(sizeof g_rtm[0] == 152 && offsetof(typeof(g_rtm[0]), att) == 148, "Active mirror ABI");
const struct {
    typeof(g_rtm[0]) *active;
    int *nactive;
    rtmd_ent *entries;
    int *count, *flushing;
    uint64_t *lo, *hi;
} feo_m2_queue = { g_rtm, &g_nrtm, g_rtmd, &g_nrtmd, &g_rtmd_flushing, &g_rtmd_env_lo, &g_rtmd_env_hi };
extern void feo_m2_st_drain(void);
static void rt_mirror_drain(void) { feo_m2_st_drain(); }
int feo_m2_st_target(const tex_t *t) { return gsb_target(t); }
int feo_m2_st_host(const tex_t *t, id<MTLTexture> mt) { return gsb_host_ok(t, mt); }
void feo_m2_st_missed(const tex_t *t, unsigned level, const char *why) { gsb_missed(t, level, why); }
void feo_m2_st_hazard(const tex_t *t) { sub_haz_tex(t, SUB_HAZ_RTMD_TEX); }
id<MTLComputePipelineState> feo_m2_st_pso(void) { return gsb_swz_pso(); }
id<MTLBuffer> feo_m2_st_buffer(size_t bytes) { return gsb_st_ensure(bytes) ? g_gsb_st : nil; }
id<MTL4ComputeCommandEncoder> feo_m2_st_blit(void) { return blit(); }
void feo_m2_st_copy(id<MTL4ComputeCommandEncoder> e, id<MTLTexture> mt, unsigned level, unsigned slice,
                    const gsb_geo *g, size_t off, size_t pitch, size_t img) {
    enc_b_copy_texture_buffer(e, mt, g->d3 ? 0 : slice, level, MTLOriginMake(g->tx, g->ty, g->d3 ? slice : 0),
        MTLSizeMake(g->tw, g->tth, 1), g_gsb_st, off, pitch, img);
}
int feo_m2_st_shift(const tex_t *t, id<MTLTexture> mt) { return rb_copy_shift(t, mt); }
int feo_m2_st_swap(uint64_t addr, size_t pitch, size_t img, size_t width, unsigned rows, unsigned count, int shift) {
    return rb_swap_gpu(addr, pitch, img, addr, pitch, img, width, rows, count, shift);
}
id<MTL4ComputeCommandEncoder> feo_m2_st_swizzle(id<MTL4ComputeCommandEncoder> e, id<MTLComputePipelineState> ps,
        const tex_t *t, const gsb_geo *g, unsigned count, uint64_t addr, size_t pitch, size_t img, int noted) {
    id<MTL4ComputeCommandEncoder> encoder = e;
    gsb_swz_one(&encoder, ps, t, g, count, addr, pitch, img, noted);
    return encoder;
}
void feo_m2_st_overflow(void) { RED_ONCE(131, "more than %d render targets in storage the CPU can read in one pass: the rest are not stored into it", g_nrtm); }
void feo_m2_st_end_pass(void) { if (g_enc) rp_end(); }
void feo_m2_st_end_copy(void) { if (g_blit) { enc_b_end(g_blit); g_blit = nil; } }
void feo_m2_st_end_batch(void) { enc_close_blit(); }
int feo_m2_st_command(void) { return !!g_cb; }
void feo_m2_st_note(const tex_t *t) {
    gsb_hold(t->mem, t->L.size);
    g_wr_epoch++; g_mdx_epoch++; sbw_note((uintptr_t)t->mem, t->L.size, SBW_GPU);
}
"#,
    )?;
    Ok(())
}
