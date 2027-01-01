// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay draws in Rust. Keep the encoder, per-submission arenas, shader
//! lifetimes and diagnostics attached to the driver's existing owners.
use super::splice;
use anyhow::Result;

const BIND: &str = r#"static int draw_retries, draw_promotions;
const struct {
    int *forced, *flip, *keep; const int *left; int *watch; const uint64_t *tess, *info;
    const void *current; int *misses[4], *again, *promoted;
    typeof(&kd_draw) dump; typeof(&sb_fits_elig3) eligible; typeof(&encode_args) encode; typeof(&enc_r_vbuf) vbuf;
    typeof(&ks_begin_draw) snapshot; typeof(&ks_clear_draw) clear; typeof(&geo_mesh_bind) mesh;
    typeof(&draw_) retry; typeof(&ad_draw) hazards; typeof(&ks_check_match) check;
    typeof(&bc_bind) bias_clamp, alpha; typeof(&bz_bind) blend; typeof(&lo_bind) logic;
} feo_draw_args_api = {
    &g_kd_force, &g_sb_flip, &g_args_sblen_keep, &g_ks_left, &g_ks_watch, &g_tess_buf, &g_tess_info,
    &g_draw_cur_pr, {&g_mtk.miss, &g_geo_mesh.miss, &g_pvm.miss, &g_wl.miss}, &draw_retries, &draw_promotions,
    kd_draw, sb_fits_elig3, encode_args, enc_r_vbuf, ks_begin_draw, ks_clear_draw, geo_mesh_bind,
    draw_, ad_draw, ks_check_match, bc_bind, at_bind, bz_bind, lo_bind
};
_Static_assert(sizeof(feo_draw_args_api) == 28 * 8, "Draw argument ABI");
int feo_draw_live(__unsafe_unretained NvShader *sh) { return atomic_load_explicit(&sh->sb_live, memory_order_relaxed) != 0; }
int feo_draw_skipped(__unsafe_unretained NvShader *sh) { return sh->ab_sblen_skipped; }
void *feo_draw_reload(__unsafe_unretained id en, __unsafe_unretained NvProg *pr, int mode) {
    id<MTLRenderPipelineState> ps = mode == 0 ? mtk_pso(pr) : mode == 1 ? geo_mesh_pso(pr) : mode == 2 ? pv_mesh_pso(pr) : wl_pso(pr);
    if (!ps) return NULL;
    g_draw_cur_ps = ps;
    if (ps != g_enc_pso) { enc_r_pso(en, ps); g_enc_pso = ps; }
    return (__bridge void *)ps;
}
void feo_draw_retry(int promoted, int exhausted) {
    if (promoted) PSO_DIRTY();
    else if (exhausted) RED_ONCE(130, "binding a draw's arguments ended its render pass too many times; draw skipped");
    else PD("M %llu binding the draw's arguments ended the render pass (texture upgrade); encoded again", g_stat_pass);
}
int feo_draw_fragment(__unsafe_unretained NvShader *fs) {
    return ((fs->has_alpha || fs->u_alpha) && atest_on()) | (!!fs->has_bz << 1) | (((fs->has_logic || fs->u_logic) && lop_on()) << 2);
}
extern void *feo_draw_bind(__unsafe_unretained id, __unsafe_unretained NvProg *, const feo_draw_stages *,
    const p_draw *, const p_draw_idx *, void *, uint8_t, uint8_t, const uint8_t *, int);
"#;

const BIND_CALL: &str = r#"    feo_draw_stages stages = draw_stages(pr);
    ps = (__bridge id<MTLRenderPipelineState>)feo_draw_bind(en, pr, &stages, dw, di, (__bridge void *)ps,
        sb_checked, bc, draw_lmap, pr->sh[0] && pr->sh[0]->stage == 4 ? 4 : 0);
    if (!ps) return;
"#;

const BEGIN: &str = r#"typedef struct { void *vertex; uint8_t patch, geometry, check, feedback, discard, image; } feo_draw_features_t;
feo_draw_features_t feo_draw_features(__unsafe_unretained NvProg *pr) {
    if (!pr) return (feo_draw_features_t){0};
    __unsafe_unretained NvShader *vs = pr->sh[0];
    return (feo_draw_features_t){(__bridge void *)vs, pr->sh[3] && pr->sh[4], pr->sh[2] && pr->sh[2]->geo_vertices,
        pr->gs_miss[0] || pr->sh[2], vs && vs->tf_fn, vs && vs->discard_fn, pr->c_img != 1};
}
void feo_draw_large(__unsafe_unretained NvProg *pr, const p_draw_idx *di) {
    if (atomic_load_explicit(&g_big_chunked_n, memory_order_relaxed)) big_prepare_draw(pr, di);
}
void feo_draw_skip(int why, int arg, __unsafe_unretained NvProg *pr) {
    switch (why) {
    case 0: RED_ONCE(205, "invalid quad strip index type %d", arg); break;
    case 1: RED_ONCE(206, "quad strip too large (%d vertices)", arg); break;
    case 2: RED_ONCE(18, "no program bound before the draw"); PD("Z %llu draw skipped: no program bound", g_stat_pass + !g_enc); break;
    case 3: PD("Z %llu draw skipped: rasterizer discard with no vertex storage or image writes vs=%s", g_stat_pass + !g_enc, pr && pr->sh[0] ? pr->sh[0]->key : "-"); break;
    case 4: PD("Z %llu draw skipped (before the pass begins): no vertex shader (fragment %s)", g_stat_pass + !g_enc, pr && pr->sh[1] ? pr->sh[1]->key : "-"); break;
    }
}
static void draw_pass_end(void) { rp_end(); }
const struct {
    const void *encoder, *geometry, *icb; const prog_t *const *bound;
    const int *wide, *pv_mesh, *geo_mesh, *mesh, *omit, *no_color, *faces, *feedback, *discard, *updates, *mirrors, *dump;
    int *pending; uint32_t *base; uint64_t *conflicts; const uint64_t *landed; const uint8_t *const *next; const p_prim_restart *restart;
    typeof(&sub_haz_span) span; typeof(&geo_indirect_args) args; typeof(&big_ind_resolve) resolve; typeof(&prog_get_v) program;
    typeof(&wl_wanted) wants_line, line, wants_mesh, pv; typeof(&mdi_live) live;
    typeof(&ua_prepare_prog) alias, image; typeof(&tess_draw) tessellate; typeof(&geo_draw) geometry_draw;
    void (*mesh_flush)(void), (*end)(void), (*split)(void); typeof(&mdx_next) next_masked;
    typeof(&draw_gs_check) check_geometry; typeof(&tf_draw) capture; typeof(&ubd_lazy) lazy;
    typeof(&ubd_conflict) update_conflicts, mirror_conflicts; void (*mirror_drain)(void); typeof(&vertex_dump) dump_vertex;
    typeof(&lc_take) take, resolve_clears; typeof(&ixc_run) convert; typeof(&mdx_find_sib) find;
    typeof(&mdx_run) mask; void (*prescan)(void); typeof(&wide_run) widen;
} feo_draw_begin_api = {
    &g_enc, &g_geo_program, &g_mdx_icb, &S.prog, &g_wl.on, &g_pvm.on, &g_geo_mesh.on, &g_mtk.on,
    &g_geo_omit_colors, &g_rp.geo_nocolor, &g_rp.fsp_pass, &S.tf_on, &S.rast_discard, &g_nubd, &g_nrtmd, &g_vsdump_on,
    &g_nua_pend, &g_draw_binst, &g_ubd_conflicts, &g_lc_landed, &g_exec_next, &S.restart,
    sub_haz_span, geo_indirect_args, big_ind_resolve, prog_get_v, wl_wanted, wl_draw, pv_mesh_wanted, pv_mesh_draw,
    mdi_live, ua_prepare_prog, image_prepare, tess_draw, geo_draw, geo_mesh_flush_draw, draw_pass_end, pass_split_try,
    mdx_next, draw_gs_check, tf_draw, ubd_lazy, ubd_conflict, rtmd_conflict_prog, rt_mirror_drain, vertex_dump,
    lc_take, lc_resolve_prog, ixc_run, mdx_find_sib, mdx_run, mdx_prescan, wide_run
};
_Static_assert(sizeof(feo_draw_begin_api) == 53 * 8 && (SUB_HAZ_BUF_READ | SUB_HAZ_SPARSE) == 15, "Draw routing ABI");
extern void feo_draw_begin(const p_draw *, const p_draw_idx *);
"#;

const RENDER: &str = r#"    feo_draw_begin(dw, di);
}
void feo_draw_render(const p_draw *dw, const p_draw_idx *di, __unsafe_unretained NvProg *pr, feo_masked range) {
    uint64_t mdx = range.out, sib_ig = range.gpu, sib_il = range.bytes;
"#;

const DYNAMIC: &str = r#"typedef struct {
    NSUInteger width, height, area_width, area_height;
    unsigned need; int origin, queue_origin, far;
    uint8_t clamp, wide, discard, depth_clamp, cull, front, mode, offset;
} feo_draw_raster;
_Static_assert(sizeof(feo_draw_raster) == 56 && sizeof(g_ed) == 168 && offsetof(typeof(g_ed), bias) == 128 &&
    offsetof(typeof(g_ed), vp) == 16 && offsetof(typeof(g_ed), sc) == 64 && ED_ALL_DYN == 1023 &&
    NVN_FACE_FRONT == 1 && MTLCullModeFront == 1 && NVN_FACE_BACK == 2 && MTLCullModeBack == 2 && NVN_FACE_FRONT_AND_BACK == 3 &&
    NVN_FRONT_FACE_CCW == 1 && MTLWindingCounterClockwise == 1 && MTLTriangleFillModeLines == 1 &&
    NVN_POLYGON_MODE_LINE == 1 && NVN_POLYGON_OFFSET_ENABLE_LINE == 2 && NVN_POLYGON_OFFSET_ENABLE_FILL == 4, "Dynamic draw state ABI");
static int draw_bounds(__unsafe_unretained id en) {
    int dbk = DBND_OFF; float dbb[2] = {0, 1};
    if (S.dbnd.on && g_pass.hd && R.rt.depth && dbnd_on()) dbk = dbnd_resolve(1, S.dbnd.lo, S.dbnd.hi, dbb);
    if (dbk == DBND_EMPTY && !S.rast_discard && dbnd_hw()) {
        g_dbnd_empty++; static int once; if (!once++) MLOG("depth bounds %g..%g: no stored depth passes, so draws with such bounds are skipped", S.dbnd.lo, S.dbnd.hi);
        PD("Z %llu draw skipped: depth bounds %g..%g pass nothing", g_stat_pass, S.dbnd.lo, S.dbnd.hi); return 0;
    }
    if (dbk == DBND_TEST ? dbnd_hw() : g_dbnd_hw > 0) { if (dbk == DBND_TEST) g_dbnd_draws++; enc_dbnd(en, dbb); }
    else g_ed.ok |= ED_DBND;
    return 1;
}
static void draw_swizzle_error(void) {
    RED_ONCE(108, "viewport swizzle %d,%d,%d,%d not implemented (drawn unswizzled)", S.vp_sw[0][0], S.vp_sw[0][1] ^ 2, S.vp_sw[0][2] ^ 4, S.vp_sw[0][3] ^ 6);
}
static const struct {
    const uint32_t *refs; const float *viewport, *depth; const uint8_t *swizzle; const int *has_viewport;
    const p_scissor *scissor; const int *has_scissor; const p_poly_offset *bias; const float *blend;
    typeof(&enc_r_stencil_ref) stencil; typeof(&enc_r_viewport) vp; typeof(&enc_r_scissor) sc;
    typeof(&enc_r_cull) cull; typeof(&enc_r_winding) wind; typeof(&enc_r_fill) fill;
    typeof(&enc_r_depth_bias) set_bias; typeof(&enc_r_depth_clip) clip; typeof(&enc_r_blend_color) set_blend;
    typeof(&draw_bounds) bounds; typeof(&draw_swizzle_error) error;
} draw_dynamic_api = {
    S.st_ref, S.vp[0], S.dr, S.vp_sw[0], &S.has_vp, &R.sc, &R.has_sc, &S.po, S.blend_color,
    enc_r_stencil_ref, enc_r_viewport, enc_r_scissor, enc_r_cull, enc_r_winding, enc_r_fill,
    enc_r_depth_bias, enc_r_depth_clip, enc_r_blend_color, draw_bounds, draw_swizzle_error
};
extern int feo_draw_dynamic(__unsafe_unretained id, const feo_draw_raster *, typeof(g_ed) *, const void *);
"#;

const ENCODE_STATE: &str = r#"            feo_draw_raster raster = {tw, th, g_rp_aw, g_rp_ah, ed_need, vp_oll, g_queue_origin_ll,
                pos_far, bc, !!g_wl.on, !!S.rast_discard, !!S.depth_clamp, S.poly.cull, S.poly.front, S.poly.mode, S.poly.offset_en};
            int skip = feo_draw_dynamic(en, &raster, &g_ed, &draw_dynamic_api);
            if (skip) {
                if (skip == 1) PD("Z %llu draw skipped: empty scissor (%d,%d %dx%d, target %lux%lu)", g_stat_pass, R.sc.x, R.sc.y, R.sc.w, R.sc.h, (unsigned long)(g_rp_aw ?: tw), (unsigned long)(g_rp_ah ?: th));
                if (skip == 2) PD("Z %llu draw skipped: both faces culled", g_stat_pass);
                return;
            }
"#;

const HOIST: &str = r#"static csh_rng g_draw_rd[CSH_RN], g_draw_wr[CSH_RN];
_Static_assert(CSH_MAX == 64 && OP_TF_STATE == 44, "Dispatch scan ABI");
const struct {
    const uint8_t **ops; int *count; uint64_t *moved, *depth, *stops;
    csh_rng *reads, *writes; int *barrier; uint32_t allowed;
    typeof(&state_op) state; typeof(&dispatch) run;
} feo_draw_scan = {g_csh_op, &g_csh_n, &g_csh_moved, &g_csh_depth, g_csh_stop,
    g_draw_rd, g_draw_wr, &g_dsp_game_bar, CSH_BAR, state_op, dispatch};
int feo_draw_reads(uint32_t op, uint32_t size, const void *a, int *count) {
    p_draw dw; p_draw_idx di;
    const p_draw *d = op == OP_DRAW ? draw_rec(a, size, &dw) : NULL;
    const p_draw_idx *x = op == OP_DRAW_IDX ? draw_idx_rec(a, size, &di) : NULL;
    prog_resolve();
    if (!csh_draw_reads(S.prog ? prog_get(S.prog) : nil, d, x, g_draw_rd, count)) return -1;
    return R.rt.depth && (S.ds.dw || S.ds.st);
}
void *feo_draw_writes(const p_dispatch *dp, int *count, int *depth) {
    __unsafe_unretained NvShader *cs = S.cprog && prog_get(S.cprog) ? prog_get(S.cprog)->sh[5] : nil;
    return csh_cs(cs, dp, g_draw_wr, count, depth) ? (__bridge void *)cs : NULL;
}
int feo_draw_conflict(__unsafe_unretained NvShader *cs) { return g_nlc && lc_stage_conflicts(cs, 5); }
void feo_draw_moving(__unsafe_unretained NvShader *cs, int depth) {
    PD("H %llu dispatch %s moved ahead of the pass%s", g_stat_pass + 1, cs->key, depth ? " (samples the pass's depth, which no draw before it wrote)" : "");
}
extern int feo_draw_hoist(op_cursor *, const uint64_t *, int, int, int);
"#;

const COLORS: &str = r#"extern uint32_t feo_draw_colors(uint32_t, uint32_t, const uint8_t *);
static uint32_t draw_color_writes(__unsafe_unretained NvProg *pr) {
    __unsafe_unretained NvShader *fs = pr ? pr->sh[1] : nil;
    return !fs || S.rast_discard ? 0 : feo_draw_colors(S.chmask.mask,
        g_pso_fsfn || !fs->rf.color_known ? UINT32_MAX : fs->rf.color_mask, g_pso_lmap);
}
"#;

const ACCESS: &str = r#"typedef struct { const nvn_rbind *b; uint8_t *cache; int n, stage; uint32_t ro; } feo_draw_reflection;
typedef struct { uint8_t writes, unnamed; uint16_t slots; } feo_draw_mask;
typedef struct { const void *program; void *extra[3]; } feo_draw_stages;
typedef struct { uint64_t *pass; uint32_t *ids; int *count; } feo_draw_seen;
_Static_assert(sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, reg) == 4 && NTEX == 256 &&
    NVN_RB_TEX == 3 && NVN_RB_IMG == 4 && NVN_RB_TBUF == 5 && NVN_RB_SBUFP == 6 && NVN_RB_TEXU == 13 &&
    NVN_RB_SBUFU == 16 && NVN_RB_TEXD == 17 && NVN_RB_TEXA == 19 && NVN_RB_TEXP == 22 && NVN_RB_TEXH == 24 &&
    NVN_RB_GMEM == 28 && NVN_RB_IMGU == 30 && NVN_RB_TBUFU == 31 && NVN_RB_SBUFQ == 33 &&
    NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 && sizeof(feo_draw_reflection) == 32, "Draw reflection ABI");
static uint64_t g_ad_seen_pass; static uint32_t g_ad_seen[256]; static int g_ad_nseen;
const struct {
    feo_draw_seen alias, primitive; const uint64_t *pass;
    const int *owners; int *all; uint64_t *writes[3];
    const int *prior, *prior_all; int *pending, *wrote; const int *relaxed, *flushed;
} feo_draw_hazards = {
    {&g_ad_seen_pass, g_ad_seen, &g_ad_nseen}, {&g_rpw_seen_pass, g_rpw_seen, &g_rpw_nseen},
    &g_stat_pass, &g_ad_n, &g_ad_all, {&g_ad_imgw, &g_ad_sbufw, &g_ad_gmemw},
    &g_rpw_n, &g_rpw_all, &g_prim_pend, &g_rp_wrote_buf, &g_rp.ad_relaxed, &g_rp.ad_flushed
};
feo_draw_reflection feo_draw_reflect(__unsafe_unretained NvShader *sh) {
    return (feo_draw_reflection){sh->rf.b, &sh->ad_sh_flags, sh->rf.nb, sh->stage, sh->sb_ro};
}
static feo_draw_stages draw_stages(__unsafe_unretained NvProg *pr) {
    return (feo_draw_stages){pr->sh, {g_mtk.on ? (__bridge void *)g_mtk.ts : NULL,
        g_mtk.on ? (__bridge void *)g_mtk.ms : NULL, g_geo_mesh.on ? (__bridge void *)g_geo_mesh.lean : NULL}};
}
extern feo_draw_mask feo_draw_access(const void *);
static __attribute__((noinline)) void ad_prog_build(__unsafe_unretained NvProg *pr) {
    feo_draw_mask mask = feo_draw_access(pr->sh);
    pr->ad_lw = mask.writes; pr->ad_lbl = mask.unnamed; pr->ad_ltex = mask.slots; pr->ad_built = 1;
}
int feo_draw_tid(int st, int reg) { return bound_tex_id(bound_tex(st, reg)); }
int feo_draw_check(int tid, int primitive, int full) {
    os_unfair_lock_lock(&g_rmu);
    id<MTLTexture> t = tid < g_ntreg && g_treg[tid].ok ? (__bridge id<MTLTexture>)(void *)g_treg[tid].view : nil;
    os_unfair_lock_unlock(&g_rmu);
    if (!t) return -1;
    if (primitive) {
        while (t.parentTexture) t = t.parentTexture;
        return rpw_has((__bridge void *)t);
    }
    if (full) return 2;
    void *base = NULL, *o = ad_owner(t, &base);
    for (int j = 0; o && j < g_ad_n; j++) if (g_ad[j].owner == o && g_ad[j].tex != base) return 1;
    return 0;
}
"#;

const FEEDBACK: &str = r#"typedef struct { const tex_t *texture; uint64_t serial, location; } feo_draw_target;
feo_draw_target feo_draw_attachment(int k) {
    const tex_t *t = k == 8 ? R.rt.depth : R.rt.color[k];
    return (feo_draw_target){t, t ? t->serial : 0, tex_loc_tag(t)};
}
uint64_t feo_draw_location(int tid, uint64_t *loc) {
    uint64_t serial = tid_ser(tid); if (serial) *loc = tid_loc(tid); return serial;
}
int feo_draw_alias(int tid, const tex_t *t, const void **root) { return fb_tid_aliases_rt(tid, t, root); }
int feo_draw_view(int k, int tid) { return vtx_view_hits(k, tid); }
void feo_draw_split(__unsafe_unretained NvShader *sh, int st, uint64_t ser) {
    static int once; if (!once++) MLOG("a pre-fragment stage samples an attachment its own pass clears or wrote: the pass ends before the draw (first case pass %llu, shader %s)", (unsigned long long)(g_stat_pass + !g_enc), sh->key);
    PD("M %llu stage %d samples ser=%llu, which the pass %s; split here", (unsigned long long)(g_stat_pass + !g_enc), st, (unsigned long long)ser, g_enc ? "wrote" : "would clear");
    g_vtx_split++; if (!g_enc) rp_begin_ex(1);
    rp_end();
}
extern void feo_draw_feedback(const feo_draw_stages *, uint16_t, uint32_t, uint32_t, int);
"#;

const BARRIERS: &str = r#"    feo_draw_stages stages = draw_stages(pr);
    feo_draw_feedback(&stages, pr->ad_ltex, color, ds, R.rt.n);
}
void feo_draw_flush(int why, __unsafe_unretained NvShader *sh) { ad_flush_mid(why, sh); }
void feo_draw_primitive_barrier(int hit) {
    if (hit) { g_prim_pend = 1; g_rpw_bar++; PD("A %llu a pre-fragment stage samples an earlier pass's target: barrier before the draw", (unsigned long long)g_stat_pass); }
    [g_enc barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageVertex | MTLStageObject | MTLStageMesh visibilityOptions:MTL4VisibilityOptionDevice];
    g_prim_pend = 0; g_prim_mid++; rpw_clear();
}
extern void feo_draw_before(const feo_draw_stages *, feo_draw_mask, int, int, int);
static void ad_draw(__unsafe_unretained NvProg *pr) {
    if (!pr || !barrier_game()) return;
    ad_sync_ext();
    if (__builtin_expect(!pr->ad_built, 0)) ad_prog_build(pr);
    feo_draw_stages stages = draw_stages(pr);
    feo_draw_before(&stages, (feo_draw_mask){pr->ad_lw, pr->ad_lbl, pr->ad_ltex}, !!g_enc, S.rast_discard, S.tf_on);
}
"#;

const MULTI: &str = r#"typedef struct { uint64_t out, gpu, bytes; } feo_masked;
typedef struct { feo_masked range; void *commands; uint64_t command_range; } feo_prepared;
typedef struct { void *encoder; MTLPrimitiveType primitive; MTLIndexType ty; uint64_t gpu, bytes; } feo_draw_chain;
_Static_assert(sizeof(p_multi_draw) == 48 && offsetof(p_multi_draw, itype) == 40 && MDX_SLOTS == 65536 &&
    sizeof(feo_draw_chain) == 40 && sizeof(feo_prepared) == 40, "Multi-draw ABI");
const struct {
    typeof(&ubd_land) updates; const int *clears;
    typeof(&mdx_wanted) wanted; typeof(&ib_is_sparse) sparse; typeof(&mdx_run_multi_ex) run;
    typeof(&mdi_count) count; typeof(&draw) replay; typeof(&pv_mdx_draw_range) mesh;
    const p_multi_draw **current; uint64_t *out; uint32_t *words; uint64_t *gpu, *len; int *reject;
    const uint8_t **next, **next_mesh;
    uint64_t *masked_calls, *masked, *counted_calls, *counted, *icb_calls, *icb_max, *draws, *fast, *pass_bar, *barrier;
} feo_multi_api = {
    ubd_land, &g_nlc, mdx_wanted, ib_is_sparse, mdx_run_multi_ex, mdi_count, draw, pv_mdx_draw_range,
    &g_mdx_range, &g_mdx_range_out, &g_mdx_range_words, &g_mdx_range_ib_gpu, &g_mdx_range_ib_len,
    &g_mdx_icb_reject, &g_mdxc.next, &g_pvm_mdxc.next, &g_md_masked_calls, &g_md_masked,
    &g_md_counted_calls, &g_md_counted, &g_mdx_icb_calls, &g_mdx_icb_max, &g_stat_draw, &g_mdx_fast, &g_ua_rp_bar, &g_fb_bar
};
uint32_t feo_multi_extra(const p_draw *dw, const p_draw_idx *di) { return pv_hw() ? 0 : pv_mdx_extra_bst(S.bst, dw, di); }
int feo_multi_icb_ok(const p_multi_draw *m, uint32_t words) {
    return mdx_icb_ok_m(m, words) && !g_vsdump_on && !g_ks_left && !S.tf_on && !S.rast_discard &&
        !g_geo_program && !g_pvm.on && !g_mtk.on && !g_geo_mesh.on && !g_wl.on && !g_rp.fsp_pass;
}
void feo_multi_icb(void *commands, uint64_t range) {
    g_mdx_icb = (__bridge id<MTLIndirectCommandBuffer>)commands; g_mdx_icb_range_gpu = range;
}
int feo_multi_find(const p_multi_draw *m, uint32_t words, uint64_t buffer, uint8_t ty, int icb, feo_prepared *p) {
    return mdxr_find_icb(m->ind, m->cnt, m->stride, (uint32_t)m->max, words, buffer, ty, icb ? (uint8_t)m->prim : 0,
        icb, &p->range.out, &p->range.gpu, &p->range.bytes, &p->commands, &p->command_range);
}
int feo_multi_chain(uint64_t count, feo_draw_chain *c) {
    void *enc = (__bridge void *)g_enc;
    if (!enc || !g_exec_cur) return 0;
    if (g_mdxc.next == g_exec_cur && g_mdxc.enc == enc && g_mdxc.pass == g_stat_pass && g_mdxc.cnt == count && !g_mdxc.i && !passdump()) {
        *c = (feo_draw_chain){enc, g_mdxc.mp, g_mdxc.it, g_mdxc.ig, g_mdxc.il};
        return 1;
    }
    return g_pvm_mdxc.next == g_exec_cur && g_pvm_mdxc.enc == enc && g_pvm_mdxc.pass == g_stat_pass &&
        g_pvm_mdxc.cnt == count && !g_pvm_mdxc.i && !passdump() ? 2 : 0;
}
extern void feo_draw_multi(const p_multi_draw *);
static void draw_multi(const p_multi_draw *m) { feo_draw_multi(m); }
"#;

const ISSUE: &str = r#"_Static_assert(sizeof(p_draw) == 48 && sizeof(p_draw_idx) == 56 && sizeof(arena_at) == 24 &&
    sizeof(trst_ent) == 72 && offsetof(trst_ent, gpu) == 56 && sizeof(ixc_ent) == 48 && sizeof(wide_ent) == 24 &&
    MTLIndexTypeUInt16 == 0 && MTLIndexTypeUInt32 == 1 && MTL_LEN_UNKNOWN == UINT64_MAX, "Draw encoder ABI");
const struct {
    typeof(&enc_r_draw) arrays; typeof(&enc_r_draw_instanced) instanced; typeof(&enc_r_draw_indirect) indirect;
    typeof(&enc_r_draw_indexed) indexed; typeof(&enc_r_draw_indexed_indirect) indexed_indirect;
    typeof(&mdx_chain) chain; typeof(&ixc_find) converted; typeof(&quad_strip_cpu) strip;
    typeof(&trst_prepared) prepared; typeof(&index_cpu_view_) source; typeof(&tri_restart_present) has_marker;
    typeof(&wide_find) wide; typeof(&ib_gpu_addr_why) gpu;
} feo_draw_api = {
    enc_r_draw, enc_r_draw_instanced, enc_r_draw_indirect, enc_r_draw_indexed, enc_r_draw_indexed_indirect,
    mdx_chain, ixc_find, quad_strip_cpu, trst_prepared, index_cpu_view_, tri_restart_present, wide_find, ib_gpu_addr_why
};
uint64_t feo_draw_shared(int prim, size_t *bytes) {
    if (prim == 7) { quad_ib_make(); *bytes = g_quad_ib.length; return g_quad_gpu; }
    fan_ib_make(); *bytes = g_fan_ib.length; return g_fan_gpu;
}
const uint8_t *feo_draw_source(uint64_t addr, uint64_t n) {
    void *mb; uint64_t mo;
    if (!mtl_addr(addr, n, &mb, &mo)) return NULL;
    const uint8_t *base = [(__bridge id<MTLBuffer>)mb contents];
    return base ? base + mo : NULL;
}
void feo_draw_note(int code, int arg, uint64_t addr) {
    switch (code) {
    case 0: RED_ONCE(22, "index buffer is in no memory pool"); break;
    case 1: RED_ONCE(88, "indirect draw skipped: the arguments for primitive %d were not converted (argument address %#llx is in no memory pool, or the conversion pipeline was not created)", arg, (unsigned long long)addr); break;
    case 2: RED_ONCE(88, "indirect draw skipped: argument address %#llx is in no memory pool", (unsigned long long)addr); break;
    case 3: {
        void nvn_vpool_note(uint64_t, char *, size_t); char nb[256] = ""; nvn_vpool_note(addr, nb, sizeof nb);
        RED_ONCE(22, "indirect indexed draw skipped: index buffer %#llx is in no memory pool (pass %llu)%s", (unsigned long long)addr, (unsigned long long)g_stat_pass, nb); break;
    }
    case 4: RED_ONCE(73, "triangle fan / quad index buffer has GPU-side writes in this submission: expanded from the current content"); break;
    case 5: RED_ONCE(189, "triangle-list primitive restart: GPU compaction unavailable for %#llx (%d indices); drawing indices as-is", (unsigned long long)addr, arg); break;
    case 6: { static int once; if (!once++) MLOG("8-bit indices in a strip (primitive %d, first case pass %llu): a primitive restart index 0xff stays 0x00ff when widened, which Metal does not restart on", arg, g_stat_pass); break; }
    case 7: RED_ONCE(48, "8-bit index buffer has GPU-side writes in this submission and the GPU expansion failed: expanded from the current content"); break;
    }
}
extern void feo_draw_issue(__unsafe_unretained id, MTLPrimitiveType, int, const p_draw *, const p_draw_idx *,
    const trst_ent *, feo_masked, int, p_prim_restart);
static void draw_issue(__unsafe_unretained id en, MTLPrimitiveType mp, int prim, const p_draw *dw, const p_draw_idx *di,
                       const trst_ent *tr, uint64_t mdx, uint64_t sib_ig, uint64_t sib_il, int chain) {
    if (!dw && !di) return;
    if (g_mdx_icb) enc_r_exec_icb(en, g_mdx_icb, g_mdx_icb_range_gpu);
    else feo_draw_issue(en, mp, prim, dw, di, tr, (feo_masked){mdx, sib_ig, sib_il}, chain, S.restart);
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// ---------- Compute dispatches moved ahead",
        "enum { CSH_BAR =",
        "// DM_NVN_CS_HOIST orders compute dispatches before a pass unless a barrier, clear or resource hazard prevents it.\n",
    )?;
    splice(
        src,
        "// Whether a dispatch comes before the first op that would stop cs_hoist_try",
        "static int csh_dispatch_ahead(",
        HOIST,
    )?;
    splice(
        src,
        "    static csh_rng rd[CSH_RN];",
        "    op_cursor cur =",
        "    int nrd = 0;\n    if (!csh_draw_reads(pr0, dw0, di0, g_draw_rd, &nrd)) { g_csh_stop[0]++; return 0; }\n",
    )?;
    splice(
        src,
        "    int dwrote = R.rt.depth &&",
        "    memcpy(&S, &Ssave,",
        "    moved = feo_draw_hoist(&cur, g_rest, g_nrest, nrd, R.rt.depth && (S.ds.dw || S.ds.st));\n",
    )?;
    splice(
        src,
        "static uint32_t draw_color_writes(",
        "// Large calls take one record",
        COLORS,
    )?;
    splice(
        src,
        "// ad_sh_flags bits:",
        "static void ad_flush_mid(",
        ACCESS,
    )?;
    splice(
        src,
        "static int vtx_split_stage(",
        "static __attribute__((noinline)) void vtx_feedback_split(",
        FEEDBACK,
    )?;
    splice(
        src,
        "    for (uint16_t m = pr->ad_ltex & 0x1du;",
        "static void draw_(const p_draw *dw, const p_draw_idx *di) {",
        BARRIERS,
    )?;
    splice(
        src,
        "// Large calls take one record regardless of the declared maximum.",
        "static void draw_(const p_draw *dw, const p_draw_idx *di);",
        MULTI,
    )?;
    splice(
        src,
        "static void draw_issue(__unsafe_unretained id en,",
        "// Read marks in a probe frame",
        ISSUE,
    )?;
    let draw = "static void draw_body(const p_draw *dw, const p_draw_idx *di) {";
    splice(src, draw, draw, BIND)?;
    splice(
        src,
        "    g_kd_force = kd_draw(pr, dw, di);",
        "    int prim = dw ? dw->prim : di->prim;",
        BIND_CALL,
    )?;
    splice(src, draw, draw, BEGIN)?;
    splice(src, draw, draw, DYNAMIC)?;
    splice(
        src,
        "    p_draw arr_direct;\n    p_draw_idx ind_direct;",
        "    // Draws that cannot draw anything",
        RENDER,
    )?;
    splice(
        src,
        "            // Each face has its own reference value (SetStencilRef",
        "            if (!g_wl.on && !S.dbnd.on && pc_tp()",
        ENCODE_STATE,
    )?;
    Ok(())
}
