// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Share the renderer's existing replay state and pass closures. The
//! callbacks retain ARC ownership at the command-buffer boundary.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void sub_haz_range_(uint64_t lo, uint64_t hi, unsigned flags) {",
        "// A submission's CPU-side writes at its end",
        r#"extern void feo_m1_hazard_range(uint64_t, uint64_t, unsigned, int);
extern void feo_m1_hazard_tex(const tex_t *, unsigned);
static void sub_haz_range_(uint64_t lo, uint64_t hi, unsigned flags) {
    feo_m1_hazard_range(lo, hi, flags, __LINE__);
}
static void sub_haz_tex_(const tex_t *t, unsigned flags) { feo_m1_hazard_tex(t, flags); }
"#,
    )?;
    splice(
        src,
        "// Every commit of the submission's command buffer",
        "static void cb_commit(DmCommitFB *o, int end)",
        r#"static void b2b_flush(void);
static void feo_m1_transform_end(void) { if (g_tf_enc) tf_pass_end(); }
static void feo_m1_side_end(void) { if (g_side_enc) side_end(); }
_Static_assert(SUB_HAZ_LC == 1 && SUB_HAZ_RTMD == 2 && SUB_HAZ_UBD == 4 &&
    SUB_HAZ_RTMD_TEX == 16 && SUB_HAZ_RTMD_ALIAS == 32 && VIS_FOLD == 1 &&
    sizeof(vis_buf) == 16 && offsetof(vis_buf, fence) == 8, "Metal commit state");
const struct {
    int *lazy, *mirrors, *flushing, *deferred;
    uint64_t *conflicts;
    void (*land_range)(uint64_t, uint64_t), (*land_texture)(const tex_t *);
    int (*mirror_range)(uint64_t, uint64_t), (*mirror_texture)(const tex_t *), (*mirror_alias)(const tex_t *);
    void (*mirror_drain)(void);
    int (*overlaps)(uint64_t, uint64_t);
    void (*end_pass)(const char *, int), (*land_updates)(void);
    int *has_copy, *batch;
    void (*transform)(void), (*side)(void), (*close_blit)(void), (*flush_batch)(void);
    void (*flush_upload)(void), (*patch)(void), (*land_clears)(void), (*flush_pass)(const char *, int);
    int *timestamp, *cut_copy;
    void (*view_commit)(void), (*check_residency)(void), (*preserve_targets)(void), (*preserve_program)(void);
    void (*probe)(uint64_t);
    int *slots;
    void (*post_visibility)(uint32_t, uint64_t), (*writes)(uint64_t), (*reports)(uint64_t);
    int *ring_index;
    vis_buf *ring;
    void (*coalesce)(void);
} feo_m1_commit = {
    &g_nlc, &g_nrtmd, &g_rtmd_flushing, &g_nubd, &g_ubd_conflicts, lc_land_storage_range, lc_land_tex,
    rtmd_hits_range, rtmd_overlaps_tex, rtmd_overlaps_alias, rt_mirror_drain, ubd_overlaps_phys, rp_end_at,
    ubd_land, &g_ubd_has_copy, &g_b2b_n, feo_m1_transform_end, feo_m1_side_end, enc_close_blit, b2b_flush,
    up_flush, gmem_commit_patch, lc_land, rp_flush_at, &g_ts_pend, &g_cut_copy, vc_commit, treg_res_check,
    rt_preserve_bound, queue_program_preserve, pm_probe_commit, &g_nvs, vis_post, gw_commit, rc_commit,
    &g_vis_ring_i, g_vis_ring, post_shadow_coalesce
};
_Static_assert(sizeof(feo_m1_commit) == 38 * sizeof(void *), "Metal commit callbacks");
extern void sub_quiesce_encoders(int), sub_flush_passes_at(const char *, int), cb_seal(void);
#define sub_flush_passes() sub_flush_passes_at(__func__, __LINE__)
extern uint64_t feo_m1_prepare_commit(int);
"#,
    )?;
    splice(
        src,
        "extern void treg_ghost_touch_sub(void);\nuint64_t mtl_sub_commit(void) {",
        "    size_t n = g_npost;\n    post_op *ops = feo_m1_post_copy",
        r#"uint64_t mtl_sub_commit(void) {
    uint64_t fence = feo_m1_prepare_commit(__LINE__);
"#,
    )?;
    splice(
        src,
        "static int cb_write_pending(uint64_t lo, uint64_t len) {",
        "extern int feo_m1_fast_wake(void);",
        r#"static int gpu_read_wait(int site);
static int feo_m1_has_cb(void) { return g_cb != nil; }
_Static_assert(WS_FINISH == 4 && WS_DIAG == 10 && WS_UPALLOC == 13 &&
    sizeof(tex_t) == 128 && offsetof(tex_t, L.size) == 48 && offsetof(tex_t, mem) == 88 &&
    offsetof(tex_t, pool) == 96, "Metal read layout");
const struct {
    _Atomic uint64_t *submitted, *done;
    int (*on_thread)(void), (*has_cb)(void);
    uint64_t *generation, *copies_generation, *copies_hi;
    int *overflow;
    _Atomic int *error;
    int (*copy_hits)(uint64_t, uint64_t), (*drain_valid)(void), (*drain_hits)(uint64_t, uint64_t);
    int (*pending_hits)(uint64_t, uint64_t), (*storage_hits)(uint64_t, uint64_t);
    uint64_t (*since)(uint64_t, uint64_t, uint64_t);
    int (*live)(uint64_t, uint64_t), (*read_wait)(int);
    void (*publish)(void), (*upload_wait)(_Atomic int *, int);
    _Atomic int *upload_pending;
} feo_m1_reads = {
    &g_fence, &g_done, on_sub_thread, feo_m1_has_cb, &g_cbgen, &g_b2b_pending_gen, &g_b2b_pending_hi,
    &g_sbw_over, &g_last_commit_error, b2b_range_dep, drw_valid, drw_hits, pend_hits, sbw_hits,
    gw_fence_since, gw_live, gpu_read_wait, rec_publish, up_wait_zero, &g_up_pending
};
_Static_assert(sizeof(feo_m1_reads) == 20 * sizeof(void *), "Metal read callbacks");
extern int cb_write_pending(uint64_t, uint64_t);
extern uint64_t tex_gpu_write_fence(const tex_t *);
extern void mtl_finish_gpu_at(int), feo_m1_suspend_finish(void);
"#,
    )?;
    splice(
        src,
        "static void mtl_finish_gpu_at(int site) {",
        "#define mtl_finish_gpu()",
        "",
    )?;
    splice(
        src,
        "void mtl_gpu_write_wait_fence(uint64_t fence) {",
        "static void present_drop_for_suspend(void);",
        "void mtl_present_flush(void);\n",
    )?;
    splice(
        src,
        "        do { mtl_finish_gpu(); } while (mtl_completed_fence() < mtl_last_fence());",
        "\n    }\n}",
        "        feo_m1_suspend_finish();",
    )
}
