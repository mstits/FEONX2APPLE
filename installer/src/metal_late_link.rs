//! Rust owns wait policy. Keep the original queue, condition variables and
//! display-link callbacks in their owning translation unit.
use super::splice;
use anyhow::Result;

const WAIT: &str = r#"static uint64_t g_link_started_tick;
_Static_assert(LINK_DRAIN_LATCH == 0x100 && STALL_NS == 100000000ull &&
    STALL_RED_NS == 2000000000ull && LINK_RESCUE_NS == 500000000ull &&
    sizeof(struct timespec) == 16, "Display-link timing ABI");
const struct {
    pthread_mutex_t *queue, *link;
    _Atomic int *discard, *drain_req, *rescue_mode;
    _Atomic uint64_t *seen, *recorded, *shown, *screen_n, *screen_ns, *screen_timeouts;
    _Atomic uint64_t *blocked, *drain_ns, *drained, *frame;
    int *silent, *depth, *waiter_end, *owns_layer, *inflight, *stall_red, *stall_logged;
    int *request, *probe_pending;
    uint64_t *silent_seen, *input, *read, *done, *tick, *started, *waiter, *tick_ns;
    uint64_t *probe_at, *probe_fail, *dropped, *stall_start, *stall_count, *stall_drop;
    uint64_t *rescue_count, *back_at, *back_ns;
} feo_late_wait_state = {
    &g_pq_mu, &g_link_mu, &g_present_discard, &g_link_drain_req, &g_rescue_mode,
    &g_pres_seen, &g_rec_frame, &g_seen_frame, &g_sdw_n, &g_sdw_ns, &g_sdw_to,
    &g_link_blocked_ns, &g_link_drain_ns, &g_link_drained, &g_cur_frame,
    &g_sdw_silent, &g_sdw_depth, &g_link_waiter_end, &g_link_owns_layer, &g_pq_inflight,
    &g_stall_red, &g_stall_logged, &g_dm_present_link, &g_link_probe_pending,
    &g_sdw_silent_seen, &g_pq_in, &g_pq_read, &g_pq_done, &g_link_tick_n,
    &g_link_started_tick, &g_link_waiter, &g_link_tick_ns, &g_link_probe_at,
    &g_link_probe_fail, &g_link_dropped, &g_stall_t0, &g_stall_n, &g_stall_drop,
    &g_rescue_n, &g_rescue_back_at, &g_rescue_back_ns
};
int feo_late_screen_on(int ready, double period) {
    present_screen_init();
    return sw_on(g_sdw_mode) && !link_on() &&
        !(ready ? link_screen_slow(mtl_fps_target()) : period_screen_slow(period)) &&
        !atomic_load(&g_covered) && !front_window_covered() && !g_classic &&
        !mtl_snap_on() && !atomic_load(&g_present_discard);
}
void feo_late_queue_wait(uint64_t ns) {
    if (ns == UINT64_MAX) pthread_cond_wait(&g_pq_cv, &g_pq_mu);
    else {
        struct timespec rel = {(time_t)(ns / 1000000000ull), (long)(ns % 1000000000ull)};
        pthread_cond_timedwait_relative_np(&g_pq_cv, &g_pq_mu, &rel);
    }
}
struct timespec feo_late_deadline(uint64_t ns) { return link_deadline(ns); }
int feo_late_expired(int link, struct timespec ts) {
    return pthread_cond_timedwait(link ? &g_link_cv : &g_pq_cv, link ? &g_link_mu : &g_pq_mu, &ts) == ETIMEDOUT;
}
int feo_late_slow(int hz) { return link_screen_slow(hz); }
int feo_late_watchdog(void) { return link_watchdog_active(); }
uint64_t feo_late_probe_ns(void) { return link_probe_ns(); }
double feo_late_tick_period(void) {
    return nvn_link_tick_period(mtl_link_rate(), g_link_vperiod, front_screen_max_fps(), front_screen_variable_refresh());
}
int feo_late_ticket_stalled(uint64_t tk) {
    double t = g_pq[(tk - 1) % PQ].t_in;
    return t > 0 && CACurrentMediaTime() - t >= STALL_NS / 1e9;
}
void feo_late_drop(uint64_t tk) {
    nvn_present_history_put(&g_present_history, tk, -1);
    pq_drop_item(&g_pq[(tk - 1) % PQ]);
}
void feo_late_clear_owe(void) { fg_owe_clear_locked(); }
void feo_late_queue_wake(void) { pthread_cond_broadcast(&g_pq_cv); }
"#;

const TICKET: &str = r#"extern int feo_late_wait_ticket(uint64_t, uint64_t, int);
static int present_wait_timeout(uint64_t tk, uint64_t ns, int taken) {
    return feo_late_wait_ticket(tk, ns, taken);
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "int mtl_present_screen_ready(void) {",
        "void mtl_present_wait_texture(",
        WAIT,
    )?;
    splice(
        src,
        "static int present_wait_timeout(uint64_t tk, uint64_t timeout_ns, int taken) {",
        "// Wait until all queued presents",
        TICKET,
    )?;
    splice(
        src,
        "int mtl_link_wait_tick(int vsyncs, uint64_t timeout_ns) {",
        "// The display link's rate:",
        "",
    )?;
    splice(
        src,
        "static uint64_t g_link_started_tick;   // Display-link",
        "static id<CAMetalDrawable> g_prefetched_drawable;",
        "",
    )
}
