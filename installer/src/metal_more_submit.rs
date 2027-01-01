// SPDX-License-Identifier: MIT
//! Leave just the Metal event and commit blocks on the ARC side.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    anyhow::ensure!(src.matches("static int on_sub_thread(void);").count() == 1);
    *src = src.replacen(
        "static int on_sub_thread(void);",
        "extern int on_sub_thread(void);",
        1,
    );
    splice(
        src,
        "static pthread_t g_sub_thread;",
        "// Every command buffer",
        "static _Atomic int g_sub_thread_set;\nextern void up_owner_check(const char *);\nextern void feo_submit_enter(_Atomic int *);\n",
    )?;
    splice(
        src,
        "    if (!atomic_load(&g_sub_thread_set) || !pthread_equal",
        "    up_idle_release();",
        "    feo_submit_enter(&g_sub_thread_set);\n",
    )?;
    splice(
        src,
        "static void gp_periodic_finish(void) {",
        "static id<MTL4CounterHeap> g_ts_heap;",
        r#"typedef struct { int slot, heaps, count, dropped; gp_lab *labels; uint64_t frame; } feo_sample;
_Static_assert(sizeof(feo_sample) == 32 && offsetof(feo_sample, labels) == 16, "GPU profile ABI");
extern int feo_gp_finish(int periodic, feo_sample *out);
static void gp_periodic_finish(void) {
    feo_sample s;
    if (!feo_gp_finish(1, &s)) return;
    static MTLSharedEventListener *listener; if (!listener) listener = [MTLSharedEventListener new];
    [g_ev notifyListener:listener atValue:g_fence block:^(id<MTLSharedEvent> e, uint64_t v) {
        (void)e; (void)v;
        gp_report(s.slot, s.heaps, s.count, s.dropped, s.labels, s.frame);
    }];
}
"#,
    )?;
    splice(
        src,
        "    gp_periodic_finish();\n    if (!g_gp_every",
        "    cb_commit(o, REC_CMT_END);",
        r#"    if (g_gp_every) gp_periodic_finish();
    else {
        feo_sample s;
        if (feo_gp_finish(0, &s)) [o addFeedbackHandler:^(id<MTL4CommitFeedback> f) {
            (void)f;
            gp_report(s.slot, s.heaps, s.count, s.dropped, s.labels, s.frame);
        }];
    }
"#,
    )?;
    anyhow::ensure!(src.matches("static void vis_take(void);").count() == 1);
    *src = src.replacen(
        "static void vis_take(void);",
        "extern void vis_take(void);",
        1,
    );
    splice(
        src,
        "static void vis_take(void) {",
        "// Counter timestamps (NVN",
        r#"static void feo_vis_bind(vis_buf *slot) {
    if (!slot->buf) { slot->buf = [g_dev newBufferWithLength:VIS_SLOTS * 8 options:MTLResourceStorageModeShared]; res_add(slot->buf); }
    g_vis = slot->buf; g_vis_n = 0;
}
static void ts_clk(void);
_Static_assert(VIS_RING == 512 && sizeof(vis_buf) == 16 && offsetof(vis_buf, fence) == 8 &&
    NVN_COUNTER_TYPE_TIMESTAMP == 0 && NVN_COUNTER_TYPE_TIMESTAMP_TOP == 0x10 && SBW_REPORT == 2, "Submission ABI");
const struct {
    vis_buf *buffers; int *len, *pick; _Atomic uint64_t *done; typeof(feo_vis_bind) *bind;
    post_op **ops; size_t *count, *capacity; uint32_t *seg; int *work;
    typeof(sbw_note) *note; typeof(ts_clk) *clock; uint64_t *reports, *resets;
} feo_recording = {
    g_vis_ring, &g_vis_ring_n, &g_vis_ring_i, &g_done, feo_vis_bind,
    &g_post, &g_npost, &g_postcap, &g_seg, &g_seg_work, sbw_note, ts_clk, g_cnt_report, g_cnt_reset
};
_Static_assert(sizeof(feo_recording) == 14 * sizeof(void *), "Submission callbacks");

"#,
    )
}
