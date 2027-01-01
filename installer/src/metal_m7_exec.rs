//! Reach Metal objects and encoder-local state through typed, read-only
//! tables. The program table pins the shaders throughout a direct draw.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int draw_copy_overlap(",
        "static inline int rpa_tri_prim(int prim) {",
        r#"typedef struct { const nvn_refl *rf; const nvn_rbind *bindings; int count; } feo_m7_exec_stage;
extern int feo_m7_exec_defer(uint64_t, uint64_t, uint64_t, uint64_t, int);
extern int feo_m7_exec_copy_hit(uint64_t, uint64_t);
static int draw_copy_defer(uint64_t src, uint64_t dst, uint64_t n) {
    return !(g_pass_swrite || g_rp.rt_merged || g_rp.rt_sub_ever || g_rp.sm_pass || g_rp.fsp_pass ||
             g_unb || g_rp.mode) && feo_m7_exec_defer(src, dst, n, g_rp.draw_copy_ib, 0);
}
static int sub_copy_defer_ub(uint64_t src, uint64_t dst, uint64_t n) {
    return ubd_on() && feo_m7_exec_defer(src, dst, n, 0, 1);
}
static void feo_m7_exec_end(void) { rp_end(); }
static int feo_m7_exec_stages(feo_m7_exec_stage *st) {
    if (S.tf_on || S.rast_discard || !S.prog) return 0;
    __unsafe_unretained NvProg *pr = PROG_GET(S.prog);
    if (!pr || !pr->sh[0] || pr->sh[0]->stage || pr->sh[2] || pr->sh[3] || pr->sh[4]) return 0;
    for (int i = 0; i < 2; i++) if (pr->sh[i]) {
        const nvn_refl *r = &pr->sh[i]->rf;
        st[i] = (feo_m7_exec_stage){ r, r->b, r->nb };
    }
    return 1;
}
static int feo_m7_exec_texture(int st, int reg) {
    int tid = bound_tex_id(bound_tex(st, reg));
    os_unfair_lock_lock(&g_rmu);
    const tex_t *t = tid >= 0 && tid < g_ntreg && g_treg[tid].ok ? &g_treg[tid].t : NULL;
    int ok = t && !g_treg[tid].gone && t->d.target != NVN_TEXTURE_TARGET_BUFFER &&
             (!t->mem || (t->L.size && !feo_m7_exec_copy_hit((uintptr_t)t->mem, t->L.size)));
    os_unfair_lock_unlock(&g_rmu);
    return ok;
}
static const uint8_t *feo_m7_exec_snap(uint64_t a, uint64_t size, uint64_t n) {
    if (!g_ubq_cur_tab || mtl_ub_snap_mode() < 2 || size > UBQ_MAX) return NULL;
    ubq_slot *s = ubq_find_clean(a, n);
    return s ? s->cpu + n - 4 : NULL;
}
static const uint8_t *feo_m7_exec_contents(const void *p, int shared) {
    __unsafe_unretained id<MTLBuffer> b = (__bridge id<MTLBuffer>)p;
    return b && (!shared || b.storageMode == MTLStorageModeShared) ? b.contents : NULL;
}
static void feo_m7_exec_note_read(uint64_t lo, uint64_t hi) {
    if (!g_gml_on) return;
    pthread_mutex_lock(&g_gsr_mu);
    uint64_t i = g_gsr_n++ % GSR_N;
    g_gsr[i].fence = g_fence + 1; g_gsr[i].lo = lo; g_gsr[i].hi = hi;
    pthread_mutex_unlock(&g_gsr_mu);
}
static void feo_m7_exec_note_write(uint64_t a, uint64_t n) { nvn_buffer_write_ranges(a, n, buffer_copy_note); }
const struct {
    const draw_copy *copies; const int *count;
    const NVNbufferRange *vertices; const p_bind_buf *uniforms;
    const p_set_rt *targets, *super; const int *subset, *overflow, *nubd;
    int *has_copy; uint64_t *epoch; const uint64_t *pool_gen;
    const uint8_t **next; const uint64_t *pass; const void *encoder;
    typeof(sbw_hits) *storage, *hardware, *live;
    typeof(gsb_held) *held; typeof(ubd_hits) *hits, *covers; typeof(ubd_read) *read;
    typeof(pend_last) *pending; typeof(pend_read_at) *read_pending;
    typeof(feo_m7_exec_snap) *snapshot; typeof(feo_m7_exec_contents) *contents;
    typeof(feo_m7_exec_note_read) *note_read, *note_write;
    typeof(pool_gen_cur) *generation; typeof(feo_m7_exec_texture) *texture; typeof(feo_m7_exec_stages) *stages;
    typeof(vs_streams) *streams; typeof(vbuf_draw_bytes) *bytes; typeof(state_vbuf_range) *bind;
    typeof(draw_) *draw; typeof(feo_m7_exec_end) *end;
} feo_m7_exec_copy_api = {
    g_draw_copy, &g_ndraw_copy, S.vbuf, S.ubo[0], &R.rt, &g_rp.rt_super, &g_rp.rt_sub, &g_sbw_over, &g_nubd,
    &g_ubd_has_copy, &g_mdx_epoch, &g_draw_copy_pool_gen, &g_exec_next, &g_stat_pass, &g_enc,
    sbw_hits, hw_sub_hits, gw_live, gsb_held, ubd_hits, ubd_covers, ubd_read, pend_last, pend_read_at,
    feo_m7_exec_snap, feo_m7_exec_contents, feo_m7_exec_note_read, feo_m7_exec_note_write, pool_gen_cur,
    feo_m7_exec_texture, feo_m7_exec_stages, vs_streams, vbuf_draw_bytes, state_vbuf_range, draw_, feo_m7_exec_end
};
_Static_assert(sizeof(feo_m7_exec_copy_api) == 288 && sizeof(feo_m7_exec_stage) == 24 && sizeof(draw_copy) == 56 &&
    offsetof(draw_copy, size) == 16 && sizeof(g_draw_copy) == 32 * 56 && DRAW_COPY_BYTES == 65536 &&
    sizeof(p_bind_buf) == 24 && sizeof(NVNbufferRange) == 16 && sizeof(S.ubo[0]) == 16 * 24 &&
    sizeof(p_set_rt) == 240 && offsetof(nvn_rbind, atom) == 16 && UBD_MAX == 512 && NTEX == 256 &&
    MTLTextureTypeTextureBuffer == 9 && NVN_RB_CBSIZE == 32 && NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS == 1,
    "Metal deferred copy ABI");
"#,
    )?;
    splice(
        src,
        "static int fd_read_ubo_f32(",
        "typedef struct { feo_pass_extent size;",
        r#"extern int feo_m7_exec_uniform(int, uint16_t, float *);
extern int feo_m7_exec_decode(int, const uint8_t *, float *);
extern int feo_m7_exec_vertex_size(int);
extern const uint8_t *feo_m7_exec_vertices(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "index_cpu_view, pass_vertex_bytes,",
        "S.nattr, S.depth_clamp, vs->depth_zero,",
        "index_cpu_view, feo_m7_exec_vertex_size,\n        feo_m7_exec_vertices, feo_m7_exec_uniform, feo_m7_exec_decode, ",
    )?;
    splice(
        src,
        "// A run of copies ends. Stamp its pages",
        "// ---------- Present: draw the swapchain texture",
        r#"#include <stdarg.h>
void feo_m7_exec_pd(const char *fmt, ...) {
    va_list args; va_start(args, fmt);
    flockfile(stderr);
    fprintf(stderr, "[pass] F%llu ", (unsigned long long)atomic_load(&g_cur_frame));
    vfprintf(stderr, fmt, args);
    fputc('\n', stderr);
    funlockfile(stderr);
    va_end(args);
}
static void feo_m7_exec_program_log(const uint8_t *p, const p_bind_program *b) {
    NvProg *pr = S.prog ? prog_get(S.prog) : nil;
    PD("Y bind_program cmd=%p program=%p stages=%#x vs=%s fs=%s gs=%s", p, (void *)b->prog, b->stages,
       pr && pr->sh[0] ? pr->sh[0]->key : "-", pr && pr->sh[1] ? pr->sh[1]->key : "-",
       pr && pr->sh[2] ? pr->sh[2]->key : "-");
}
static uint64_t feo_m7_exec_allocated(int commands) {
    if (!commands) return g_dev.currentAllocatedSize;
    id<MTL4CommandAllocator> ca = g_alloc4[g_alloc_cur];
    return ca ? ca.allocatedSize : 0;
}
static void feo_m7_exec_flush(void) { rp_flush(); }
static void feo_m7_exec_reset(void) { post((post_op){3, NULL, VIS_ZERO, 0, 0, NVN_COUNTER_TYPE_SAMPLES_PASSED, NULL}); }
static void feo_m7_exec_invalid(int slot) { RED_ONCE(5, "color clear target %d invalid", slot); }
static void feo_m7_exec_layer(const tex_t *t, unsigned lv, NSUInteger sl) {
    void td_note_layer(id<MTLTexture>, uint64_t, NSUInteger, NSUInteger);
    td_note_layer(tex_mtl_replay(t), t->serial, lv, sl);
}
static void feo_m7_exec_barrier(void) {
    [g_enc barrierAfterEncoderStages:MTLStageVertex beforeEncoderStages:MTLStageVertex | MTLStageFragment visibilityOptions:resource_vis()];
}
static void feo_m7_exec_flush_passes(void) { sub_flush_passes(); }
extern void feo_m7_exec_flush_copies(void);
static void b2b_flush(void) { feo_m7_exec_flush_copies(); }
const struct {
    const uint8_t **current, **redirect, **returns;
    int *depth, *tess, *inited, *unbound, *lazy, *mesh, *stamps, *notes, *overflow, *skip, *tiled, *faces, *hoisted;
    uint64_t *lo, *hi, *runs, *cuts, *bytes, *bounds, *reports, *resets, *alloc, *op, *opn, *last;
    int *visible, *counting, *need;
    _Atomic uint64_t *fence, *frame;
    typeof(state_reset) *init, *flush, *land, *flush_mesh, *reset, *clear;
    typeof(passdump) *dump, *profile;
    typeof(feo_m7_exec_allocated) *allocated;
    typeof(lc_keeps) *keep_clear, *keep_mesh;
    typeof(fsm_take) *face, *hoist;
    typeof(state_op) *state;
    typeof(feo_m7_exec_program_log) *program_log;
    typeof(rc_note_val) *note; typeof(rc_value) *value;
    typeof(vis_post) *post; typeof(vis_need_scan) *scan; typeof(hw_note) *hardware;
    typeof(as_note_b2b) *as_note; typeof(sub_copy) *copy; typeof(mdx_note_update) *update;
    typeof(cp_begin) *begin; typeof(cp_end) *end; typeof(draw) *draw; typeof(draw_multi) *multi;
    typeof(tf_state_gpu) *feedback;
    typeof(copy_b2t) *b2t, *t2b; typeof(copy_t2t) *t2t; typeof(clear_tex) *clear_tex;
    typeof(copy_t2t_mip_batch) *mips, *clears;
    typeof(draw_tex) *draw_tex; typeof(dlss_eval) *scale;
    typeof(as_exec_build) *build; typeof(as_exec_copy) *as_copy; typeof(as_exec_bind) *bind;
    typeof(dispatch_rays) *rays; typeof(dispatch) *compute;
} feo_m7_exec_replay = {
    &g_exec_cur, &g_rg_redirect, g_ret, &g_ret_n, &g_tess_nrun, &g_state_inited, &g_unb, &g_nlc, &g_mrun.n,
    &g_b2b_n, &g_b2b_notes_pend, &g_b2b_over, &g_rc_skip, &g_fb_tiled_bar, &g_fsm_ntaken, &g_csh_n,
    g_b2b_lo, g_b2b_hi, &g_b2b_runs, &g_b2b_cuts, &g_b2b_bytes, &g_dbnd_ops, g_cnt_report, g_cnt_reset,
    g_ap_bytes, g_cm_op, g_cm_opn, &g_cm_last, &g_vis_on, &g_vis_counting, &g_vis_need, &g_fence, &g_cur_frame,
    state_reset, feo_m7_exec_flush, lc_land, geo_mesh_flush, feo_m7_exec_reset, vis_clear, passdump, allocprof_level,
    feo_m7_exec_allocated, lc_keeps, geo_mesh_keeps, fsm_take, csh_take, state_op, feo_m7_exec_program_log,
    rc_note_val, rc_value, vis_post, vis_need_scan, hw_note, as_note_b2b, sub_copy, mdx_note_update,
    cp_begin, cp_end, draw, draw_multi, tf_state_gpu, copy_b2t, copy_t2b, copy_t2t, clear_tex, copy_t2t_mip_batch,
    clear_tex_batch, draw_tex, dlss_eval, as_exec_build, as_exec_copy, as_exec_bind, dispatch_rays, dispatch
};
const struct {
    typeof(R) *live; nvn_rp_state_t *pass; p_set_rt *deferred;
    const void *cb, *feedback; const char **diff;
    int *resume, *dirty, *blocked, *writes, *stages, *tf_bar, *game, *dispatch;
    uint8_t *omit;
    uint64_t *targets, *unbinds, *merges, *subsets, *slices, *barrier, *texture, *vertex, *epoch;
    uint64_t *mdx, *indices, *wide, *restart, *multi, *multi_epoch;
    int *index_count, *wide_count, *restart_count;
    typeof(rtc_on) *cont, *unbind, *subset, *depth, *lazy, *vertex_barrier;
    typeof(rt_same) *same, *prefix;
    typeof(lc_push) *push, *cut, *bar;
    typeof(feo_m7_exec_layer) *layer; typeof(scissor_full) *full; typeof(clear_rect_zero) *zero;
    typeof(feo_m7_exec_invalid) *invalid; typeof(fb_snap_invalidate) *invalidate;
    typeof(clear_color_tri) *color; typeof(clear_ds_tri) *ds;
} feo_m7_exec_graphics = {
    &R, &g_rp, &g_unb_rt, &g_cb, &g_tf_enc, &g_rt_diff, &g_split_resume, &g_dss_dirty, &g_nbcrt,
    &g_pass_swrite, &g_pass_swst, &g_tf_bar, &g_game_barrier, &g_dsp_game_bar, &g_pass.dup_omit,
    &g_setrt_n, &g_unb_n, &g_rt_merge_n, &g_rt_sub_n, &g_sm_ncont, &g_fb_bar, &g_fb_tex_bar, &g_order_vbar,
    &g_vbuf_write_epoch, &g_mdx_wr, &g_ixc_wr, &g_wide_wr, &g_trst_wr, &g_mdi_wr, &g_mdi_epoch,
    &g_ixc_n, &g_wide_n, &g_trst_n, rtc_on, unb_on, rtsub_on, rt_sub_depth_on, lc_on, vbar_pass_on,
    rt_same, rt_prefix, lc_push, sub_cut, feo_m7_exec_barrier, feo_m7_exec_layer, scissor_full, clear_rect_zero,
    feo_m7_exec_invalid, fb_snap_invalidate, clear_color_tri, clear_ds_tri
};
const struct {
    uint32_t *dirty; int *package, *movie, *mirrors;
    _Atomic int *pending; _Atomic unsigned *retire; _Atomic uint64_t *generation;
    uint64_t *sparse, *runs, *shadow, *log, *uniform, *read;
    const uint8_t **stop; const void *side, *blit;
    int *operations, *nw, *nr, *dw, *dr;
    uint64_t *lo, *hi, *draw_lo, *draw_hi;
    typeof(side_end) *flush, *end, *drain, *preserve, *program;
} feo_m7_exec_submit = {
    &g_nua_bdirty, &g_pkg_kept, &g_nmovie_kept, &g_nrtmd, &g_wt_pending, &g_big_retire_n, &g_prun_gen,
    &g_sp_noted, &g_prun_noted, &g_sp_sh_noted, &g_sp_dlog_noted, &g_ubs_gen, &g_ubo_rc_gen,
    &g_mdx_stop, &g_side_enc, &g_blit, &g_blit_ops, &g_bw_n, &g_br_n, &g_dw_n, &g_dr_n,
    g_bw_lo, g_bw_hi, g_dw_lo, g_dw_hi, feo_m7_exec_flush_passes, side_end, rt_mirror_drain, rt_preserve_bound, queue_program_preserve
};
_Static_assert(offsetof(nvn_rp_state_t, rt_super) == 32 && offsetof(nvn_rp_state_t, sm_pass) == 272 &&
    offsetof(nvn_rp_state_t, has_vis) == 316 && offsetof(nvn_rp_state_t, draw_copy_ib) == 336 &&
    offsetof(nvn_rp_state_t, vdraws) == 356 && offsetof(typeof(R), sc) == 596 && sizeof(R) == 624 &&
    sizeof(feo_m7_exec_replay) == 592 && sizeof(feo_m7_exec_graphics) == 408 && sizeof(feo_m7_exec_submit) == 240 &&
    sizeof(cp_stamp) == 16 && sizeof(sync_t) == 16 && offsetof(sync_t, fence) == 8 &&
    GAME_BARRIER_FULL == 9 && NVN_BARRIER_INVALIDATE_SHADER_BIT == 32 &&
    OP_END == 0 && OP_DRAW == 25 && OP_DISPATCH == 27 && OP_CLEAR_BUF == 39 && OP_RT_DISPATCH == 63,
    "Metal replay ABI");

"#,
    )?;
    Ok(())
}
