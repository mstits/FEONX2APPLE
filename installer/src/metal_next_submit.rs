// SPDX-License-Identifier: MIT
//! Adapt the submit-thread frame and GPU capture path.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static NSString *gpu_capture_dir(void) {",
        "// GPU timing registration:",
        r#"static _Atomic int g_dlss_has_queue;
_Static_assert(MTLCaptureDestinationGPUTraceDocument == 2 && sizeof(struct tm) <= 64, "Capture ABI");
const struct {
    typeof(g_dev) *dev; typeof(g_q4) *queue; typeof(g_pq4) *present;
    _Atomic int *upscaling; _Atomic uint64_t *frame; int *groups;
    typeof(ab_len) *length; typeof(ab_frame) *advance;
} feo_submit_frame = {
    &g_dev, &g_q4, &g_pq4, &g_dlss_has_queue, &g_cur_frame, &g_ub_n, ab_len, ab_frame
};
extern void mtl_set_frame(uint64_t);
"#,
    )?;
    splice(
        src,
        "static int gpu_read_wait(int site);",
        "static int feo_m1_has_cb(",
        "extern int gpu_read_wait(int site);\n",
    )?;
    splice(
        src,
        "// A CPU read of GPU-written storage needs completion",
        "// ================= Render replay",
        r#"static void feo_submit_end_pass(void) { rp_end_at("gpu_read_wait", __LINE__); }
static id<MTLSharedEvent> feo_submit_event(void) {
    if (!g_read_ev) g_read_ev = [g_dev newSharedEvent];
    return g_read_ev;
}
static void feo_submit_restart(void) {
    g_cb = rec_cb_new(); [g_cb beginCommandBufferWithAllocator:g_alloc4[g_alloc_cur]];
}
_Static_assert(REC_CMT_NOW == 0 && CLOCK_UPTIME_RAW == 8, "Metal read synchronization");
const struct {
    void (*transform)(void), (*pass)(void); int *clears; void (*updates)(void);
    typeof(cb_commit) *commit; typeof(feo_submit_event) *event; _Atomic uint64_t *value;
    typeof(rec_signal) *signal; typeof(rec_drain) *drain; typeof(ws_on) *measure;
    typeof(feo_submit_restart) *restart; typeof(q_cb) *buffer; typeof(g_present_readbacks) *readbacks;
} feo_submit_commands = {
    feo_m1_transform_end, feo_submit_end_pass, &g_nlc, ubd_land, cb_commit,
    feo_submit_event, &g_read_v, rec_signal, rec_drain, ws_on,
    feo_submit_restart, q_cb, &g_present_readbacks
};
_Static_assert(sizeof(feo_submit_commands) == 13 * sizeof(void *), "Metal read callbacks");
void mtl_present_flush(void);
static void present_drop_for_suspend(void);
static void present_suspend_wait(void);
static void present_drain_inflight(void);
static void snap_drain(int strict);
"#,
    )
}
