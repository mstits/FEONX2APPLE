// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The original ring stays visible to renderer teardown. Metal object
//! lifetimes and shared-event messages stay behind narrow ARC callbacks.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void post(post_op o) {",
        "// A submission's visibility buffer",
        r#"extern void feo_m1_post(post_op **, size_t *, size_t *, post_op);
static void post(post_op o) { feo_m1_post(&g_post, &g_npost, &g_postcap, o); }
"#,
    )?;
    splice(
        src,
        "// A successful claim holds the lock until post_run",
        "// A submission's place on the GPU timeline",
        "",
    )?;
    splice(
        src,
        "// Publish a 16-byte NVNcounterData",
        "// Keep g_ev at least at g_done",
        r#"void feo_m1_release_logs(const void *logs, uint64_t fence) {
    gml_writeback(CFBridgingRelease(logs), fence);
}
uint64_t feo_m1_read_sample(void *buffer, uint32_t index) {
    uint64_t value = ((const uint64_t *)((__bridge id<MTLBuffer>)buffer).contents)[index];
    CFRelease(buffer);
    return value;
}
"#,
    )?;
    splice(
        src,
        "// Both GPU feedback and an early waiter complete records",
        "static uint64_t g_sub_ready;",
        r#"static uint64_t feo_m1_previous_end(const seg_clk *sc) {
    return sc && sc->ncm ? atomic_load(&sc->t[sc->cm[sc->ncm - 1]][1]) : 0;
}
_Static_assert(POST_RING == 512 && DMSH_MESH_SCRATCH_DONE == 3 &&
    sizeof(post_op) == 64 && offsetof(post_op, copy_end) == 56 &&
    sizeof(post_rec) == 72 && offsetof(post_rec, t_commit) == 56 &&
    sizeof(vis_slot) == 16 && offsetof(vis_list, s) == 8, "Metal post queue layout");
_Static_assert(POST_BUFFER_COPY == 4 && POST_SHADOW_WB == 5 && POST_LOOP_HIT == 6 &&
    VIS_REPORT == 0 && VIS_ZERO == 2 && WS_SYNC == 0 && WS_SYNC_NEWEST == 1 &&
    WS_SYNC_POLL == 2 && WS_ACQ == 3 && WS_ALLOC == 5 && WS_READTEX == 8, "Metal post and wait kinds");
const struct {
    post_rec *ring;
    pthread_mutex_t *post_mu, *done_mu;
    pthread_cond_t *cv;
    _Atomic uint64_t *done, *feedback, *submitted, *open, *forwarded;
    _Atomic(uint32_t *) *scratch;
    uint64_t *samples;
    void (**between)(void);
    typeof(&sub_place) place;
    typeof(&rep_ticks) report_ticks;
    uint64_t (*gpu_ticks)(void);
    int (*segment_times)(void);
    uint64_t (*previous_end)(const seg_clk *);
    void (*clock_release)(seg_clk *);
    typeof(&loop_hit_complete) loop_hit;
    void (*signal)(uint64_t), (*unblock)(uint64_t);
    uint64_t (*wait_start)(void);
    int (*ledger)(void);
    void (*record_wait)(int, uint64_t, int), (*record_wake)(uint64_t), (*stalled)(uint64_t);
} feo_m1_queue = {
    g_postr, &g_post_mu, &g_done_mu, &g_cv, &g_done, &g_fb_done, &g_fence, &g_sub_open,
    &g_rc_complete, &g_mesh_scr, &g_vis_acc, &g_active_fence_between, sub_place, rep_ticks,
    gpu_ticks, seg_ts, feo_m1_previous_end, seg_clk_put, loop_hit_complete, fence_ev_raise,
    rec_wake_for_fence, ws_t0, ws_on, ws_put, ws_wake, cbs_fly_report
};
_Static_assert(sizeof(feo_m1_queue) == 26 * sizeof(void *), "Metal queue callbacks");
extern void feo_m1_complete(uint64_t, uint64_t, uint64_t, int);
extern post_op *feo_m1_post_copy(const post_op *, size_t, _Atomic uint64_t *);
extern void feo_m1_register(uint64_t, size_t, post_op *, const void *, seg_clk *, uint32_t, uint64_t *);
"#,
    )?;
    splice(
        src,
        "    size_t n = g_npost; post_op *ops =",
        "    NSArray<dispatch_block_t> *commit_blocks",
        r#"    size_t n = g_npost;
    post_op *ops = feo_m1_post_copy(g_post, n, ws_on() ? g_ws_post : NULL);
"#,
    )?;
    splice(
        src,
        "    pthread_mutex_lock(&g_post_mu);\n    if (!atomic_load(&pr->claimed)",
        "    int lost_test = gpu_lost_test();",
        r#"    feo_m1_register(fence, n, ops, CFBridgingRetain(g_gml_writebacks), sc, seg_last, &g_sub_ready);
"#,
    )?;
    splice(
        src,
        "        post_complete(fence, c0, c1);",
        "        defer_drain(); defer_idle_commit();",
        "        feo_m1_complete(fence, c0, c1, 1);\n",
    )?;
    splice(
        src,
        "uint64_t mtl_completed_fence(void) {",
        "static int cb_write_pending(uint64_t lo, uint64_t len) {",
        "",
    )?;
    splice(
        src,
        "// A SyncWait woken by the GPU's signal:",
        "static void mtl_finish_gpu_at(int site) {",
        r#"int feo_m1_wait_event(uint64_t fence, uint64_t ms) {
    if (!fast_wake() || !g_ev || fence > g_fence) return -1;
    return [g_ev waitUntilSignaledValue:fence timeoutMS:ms] ? 1 : 0;
}
extern int feo_m1_wait_at(uint64_t, uint64_t, int);
static int mtl_wait_at(uint64_t fence, uint64_t timeout, int site) {
    return feo_m1_wait_at(fence, timeout, site);
}
"#,
    )
}
