//! Final Metal queue and feedback adapters. The renderer still owns the
//! shared storage, including slots that teardown clears between sessions.
use super::splice;
use anyhow::Result;

const OFFSCREEN: &str = r#"void feo_next_picture_flags(int *vi, int *flipped) {
    *vi = t_present_vi;
    *flipped = t_present_origin_ll;
}
void feo_m8_resident(id out, id uvb) { res_add(out); res_add(uvb); res_commit(); }
void feo_m8_cb_end(id cb) { cb_end(cb, nil); }
"#;

const FEEDBACK: &str = r#"const struct {
    os_unfair_lock *mu;
    void *queue, *ring_event, *readbacks, *device;
    __typeof__(&q4_commit_elapsed) elapsed;
} feo_next_commands = {
    &g_res_commit_mu, &g_q4, &g_pring_ev, &g_present_readbacks, &g_dev, q4_commit_elapsed
};
_Static_assert(sizeof(feo_next_commands) == 48 && CLOCK_UPTIME_RAW == 8 &&
    sizeof(fx_state) == 104 && offsetof(fx_state, sc) == 0 &&
    offsetof(fx_state, in) == 8 && offsetof(fx_state, out) == 16 &&
    MTLCommandBufferStatusCompleted == 4 && PRESENT_FAILED == 0, "Present feedback ABI");
"#;

const SCREEN: &str = r#"static int g_sdw_mode = -1, g_sdw_silent;
static uint64_t g_sdw_silent_seen;
extern void present_screen_init(void);
"#;

const WAITS: &str = r#"int mtl_link_active(void) { return link_on(); }
extern int feo_late_wait_ticket(uint64_t, uint64_t, int);
static int present_wait_timeout(uint64_t tk, uint64_t ns, int taken) {
    return feo_late_wait_ticket(tk, ns, taken);
}
_Static_assert(sizeof(pq_item) == 224 && offsetof(pq_item, t_in) == 168 && PQ == 8 &&
    ETIMEDOUT == 60 && CLOCK_REALTIME == 0 && sizeof(g_red_once)/sizeof(*g_red_once) > 164,
    "Present wait ABI");
const struct {
    pthread_mutex_t *mu, *link_mu;
    pthread_cond_t *cv, *link_cv;
    void *snap_event, *history;
    pq_item *items;
    int *screen, *depth, *classic; _Atomic int *mode; int *requested;
    _Atomic int *covered, *discard, *red;
    uint64_t *input, *done, *stall, *tick;
    _Atomic double *period;
} feo_next_waits = {
    &g_pq_mu, &g_link_mu, &g_pq_cv, &g_link_cv, &g_snap_ev, &g_present_history, g_pq,
    &g_sdw_mode, &g_sdw_depth, &g_classic, &g_link_mode, &g_dm_present_link,
    &g_covered, &g_present_discard, g_red_once, &g_pq_in, &g_pq_done, &g_stall_t0, &g_link_tick_ns, &g_link_vperiod
};
_Static_assert(sizeof(feo_next_waits) == 160, "Presentation wait slots");
"#;

const STATS: &str = r#"const struct {
    uint64_t *passes, *draws, *enc, *reuse, *patch;
    uint64_t *resolve, *reused, *set, *skip, *copies, *bytes;
    uint64_t *load, *store, *full, *saved, *shares, *waits, *grown;
    int *allocs;
    _Atomic uint64_t *fence, *done, *feedback, *queued, *ubc_head, *ubc_done;
    _Atomic int *up_pending, *up_busy, *held, *drain, *suspended, *sub_thread;
    _Atomic uint32_t *sleeping, *waiting;
    uint64_t *alloc_fence, *read;
    unsigned *seq;
    void *up_cb, *cb, *head;
    int *started, *busy, *asleep, *inflight, *owns_layer;
    void (*report)(uint64_t);
} feo_next_stats = {
    &g_stat_pass, &g_stat_draw, &g_stat_args_enc, &g_stat_args_reuse, &g_stat_args_patch,
    &g_vbuf_resolve, &g_vbuf_reuse, &g_vbuf_set, &g_vbuf_skip, &g_vbuf_copies, &g_vbuf_copy_bytes,
    &g_bw_load, &g_bw_store, &g_pass_full_rw, &g_udc_saved_bytes, &g_alloc_shares, &g_alloc_waits, &g_alloc_grown, &g_alloc_n,
    &g_fence, &g_done, &g_fb_done, &g_rx_queued, &g_ubc_head, &g_ubc_done,
    &g_up_pending, g_up_alloc_busy, &g_rx_held, &g_rx_drain, &g_present_suspended, &g_sub_thread_set,
    &g_ubc_sleeping, &g_ubc_waiting, g_alloc_fence, &g_pq_read, &g_up_seq, &g_up_cb, &g_cb, &g_rb_head,
    &g_rb_started, &g_rb_busy, &g_rb_sleeping, &g_pq_inflight, &g_link_owns_layer, cbs_fly_report_trylock
};
_Static_assert(sizeof(feo_next_stats) == 360, "Presentation watchdog slots");
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    // The Rust capture and MetalFX passes call these helpers directly.
    // No renderer-side call sites or hidden callbacks still use the shims.
    for (from, until) in [
        (
            "static void present_shape(double *w, double *h);",
            "enum { PRESENT_FAILED",
        ),
        ("extern void feo_hdr_uniforms(", "static int present_route("),
        (
            "static void present_uniforms(",
            "// The present's pipelines,",
        ),
        (
            "extern MTLPixelFormat feo_present_raw_pf(",
            "extern int feo_m8_present(",
        ),
        (
            "extern MTLViewport feo_present_viewport(",
            "extern int feo_present_crop(",
        ),
        (
            "extern int feo_fx_mode(",
            "// A texture of the scaler's own",
        ),
        ("extern int feo_up_mfx_on(", "// The colour a variant"),
    ] {
        splice(src, from, until, "")?;
    }

    splice(
        src,
        "static int present_offscreen_m4_ex(id<MTLTexture> src, const int crop[4], id<MTLTexture> out, int use_fx, void (^done)(int));",
        "static void (^g_grab_cb)",
        "extern int present_offscreen_m4(id, const int *, id, void (^)(int));\nextern int present_offscreen_wait(id, const int *, id);\n",
    )?;
    splice(
        src,
        "void feo_window_image(void *image, void *ctx) {",
        "__attribute__((ns_returns_retained)) id feo_capture_cb",
        "",
    )?;
    splice(
        src,
        "int feo_capture_wait(id src, const int *crop, id out",
        "unsigned feo_capture_live",
        "",
    )?;
    splice(
        src,
        "extern int feo_m8_offscreen(id,",
        "static uint64_t g_fg_shown,",
        OFFSCREEN,
    )?;
    splice(
        src,
        "extern void feo_m8_display_luma(",
        "// ---------- Present thread",
        FEEDBACK,
    )?;
    splice(
        src,
        "static struct timespec link_deadline(uint64_t ns);",
        "void mtl_present_discard(int on);",
        "",
    )?;
    splice(
        src,
        "void feo_m8_feedback(MTL4CommitOptions *options",
        "void feo_m8_res_add(",
        "void feo_next_fg_gpu(double s, NSUInteger w, NSUInteger h) { fg_gpu_note(s, w, h); }\n",
    )?;
    splice(
        src,
        "// Do not wait during discard: the frame enqueued",
        "static uint64_t g_link_started_tick;",
        SCREEN,
    )?;
    splice(
        src,
        "int feo_late_screen_on(int ready, double period) {",
        "static id<CAMetalDrawable> g_prefetched_drawable;",
        WAITS,
    )?;
    splice(
        src,
        "// Called by the watchdog (no progress): writes the state",
        "// Memory census for restop,",
        STATS,
    )
}
