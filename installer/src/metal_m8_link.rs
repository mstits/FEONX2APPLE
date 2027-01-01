//! Display-link callback and presentation threads. Keep the queue and lock
//! addresses shared with enqueue, the existing wait ABI, and teardown.
use super::splice;
use anyhow::Result;

const BRIDGE: &str = r#"static void snap_commit_wait(uint64_t);
static pq_item g_pq[PQ], g_fg_owe;
static uint64_t g_pq_in, g_fg_owe_tk, g_fg_owe_tick, g_fg_late, g_fg_paused_late, g_fg_paused_behind;
static _Atomic double g_link_vperiod, g_link_vhalf;
static double g_fg_owe_at;
static int g_fg_owed, g_fg_steady, g_fg_starved;
#define STALL_NS 100000000ull
#define STALL_RED_NS 2000000000ull
#define LINK_RESCUE_NS 500000000ull
#define LINK_PROBE_NS 67000000ull
static uint64_t g_stall_t0, g_stall_drop, g_stall_n;
static int g_stall_red, g_stall_logged, g_link_probe_pending;
static uint64_t g_rescue_back_at, g_rescue_back_ns = 3000000000ull, g_rescue_n, g_link_probe_at, g_link_probe_fail;
static _Atomic int g_rescue_mode, g_covered, g_vrr_no_link, g_test_link_hold;
static _Atomic int g_fstep_fine, g_vrr_active_fps, g_present_cap_fps, g_present_discard;
static _Atomic int g_link_drain_on = -1, g_link_latch_on = -1, g_link_mode = 1;
static CAMetalDisplayLink *g_link;
static CFRunLoopRef g_link_rl;
static pthread_t g_link_th, g_present_th;
static int g_link_started, g_link_owns_layer, g_link_th_valid, g_present_started, g_present_stop;
static int g_link_applied, g_link_vrr_was, g_link_gvrr_was, g_link_hz_was, g_link_waited;

__attribute__((weak)) int dm_focus_now(void) { return 1; }
__attribute__((weak)) uint64_t dm_focus_in_since(void) { return 0; }
__attribute__((weak)) int front_window_covered(void) { return 0; }
__attribute__((weak)) int front_screen_settling(void) { return 0; }
__attribute__((weak)) int front_screen_max_fps(void) { return 0; }
__attribute__((weak)) int front_screen_capable_fps(void) { return front_screen_max_fps(); }
__attribute__((weak)) void front_screen_match(int fps) { (void)fps; }
__attribute__((weak)) void front_picture_shape(int w, int h) { (void)w; (void)h; }
__attribute__((weak)) int front_fullscreen(void) { return 0; }
__attribute__((weak)) int front_screen_variable_refresh(void) { return 0; }
__attribute__((weak)) int front_screen_builtin(void) { return 1; }

_Static_assert(sizeof(pq_item) == 224 && offsetof(pq_item, src) == 128 && offsetof(tex_t, serial) == 120 &&
    offsetof(pq_item, gen_src) == 208 && PQ == 8 && EXT_SERIAL == (1ULL << 62), "Present queue ABI");
_Static_assert(LINK_LATCH_GIVE_UP == 8 && LINK_DRAIN_LATCH == 256 && LINK_DRAIN_SECS == 2 &&
    sizeof(_Atomic double) == 8 && _Alignof(_Atomic double) == 8 && offsetof(nvn_link_drain, held) == 52 && sizeof(CAFrameRateRange) == 12, "Display-link ABI");
const struct {
    pthread_mutex_t *pq_mu, *link_mu;
    pthread_cond_t *pq_cv, *link_cv;
    pq_item *pq, *fg_owe;
    nvn_present_history *present_history;
    nvn_link_drain *link_drain;
    nvn_link_latch_health *link_latch_health;
    unsigned *link_latch_misses;
    _Atomic uint32_t *present_qos;
    _Atomic uint64_t *cur_frame, *link_latch_late_gpu, *link_blocked_ns;
    _Atomic int *rescue_mode, *covered, *vrr_no_link, *present_suspended, *gfx_teardown;
    _Atomic int *link_presenting, *link_drain_req, *present_link_env, *fstep_fine, *vrr_active_fps;
    _Atomic int *present_cap_fps, *test_link_hold, *present_discard;
    _Atomic double *link_vperiod, *link_vhalf;
    double *link_hold_until, *link_it_tin, *present_gpu_s, *fg_owe_at;
    uint64_t *link_tick_ns, *link_tick_n, *link_waiter, *link_hold_tick, *link_latched;
    uint64_t *link_latch_out, *link_latch_exits, *link_dropped, *link_empty, *link_held;
    uint64_t *link_probe_at, *pq_in, *pq_read, *pq_done, *stall_t0, *stall_drop, *stall_n;
    uint64_t *rescue_back_at, *fg_owe_tk, *fg_owe_tick, *fg_shown, *fg_late, *fg_paused_late;
    uint64_t *fg_paused_behind, *present_alloc_wait_ns;
    int *dm_present_link;
    _Atomic int *link_mode, *link_drain_on, *link_latch_on;
    int *link_owns_layer;
    int *link_waiter_end, *link_probe_pending, *link_applied, *link_vrr_was, *link_gvrr_was;
    int *link_hz_was, *link_waited, *link_started, *link_th_valid, *classic_busy, *pq_inflight;
    int *fg_owed, *fg_owing, *fg_starved, *fg_steady, *present_latency, *present_started;
    int *present_stop;
    pthread_t *link_th, *present_th;
    CFRunLoopRef *link_rl;
    __typeof__(present_now) *present;
    void (*catchup)(void), (*seen)(uint64_t, double), (*snap)(uint64_t), (*submit)(uint64_t);
    void (*free_ring)(void), (*keep_wake)(void);
    int (*framegen)(void);
} feo_m8_link = {
    &g_pq_mu, &g_link_mu,
    &g_pq_cv, &g_link_cv,
    g_pq, &g_fg_owe,
    &g_present_history,
    &g_link_drain,
    &g_link_latch_health,
    &g_link_latch_misses,
    &g_present_qos,
    &g_cur_frame, &g_link_latch_late_gpu, &g_link_blocked_ns,
    &g_rescue_mode, &g_covered, &g_vrr_no_link, &g_present_suspended, &g_gfx_teardown,
    &g_link_presenting, &g_link_drain_req, &g_present_link_env, &g_fstep_fine, &g_vrr_active_fps,
    &g_present_cap_fps, &g_test_link_hold, &g_present_discard,
    &g_link_vperiod, &g_link_vhalf, &g_link_hold_until, &g_link_it_tin, &g_present_gpu_s, &g_fg_owe_at,
    &g_link_tick_ns, &g_link_tick_n, &g_link_waiter, &g_link_hold_tick, &g_link_latched,
    &g_link_latch_out, &g_link_latch_exits, &g_link_dropped, &g_link_empty, &g_link_held,
    &g_link_probe_at, &g_pq_in, &g_pq_read, &g_pq_done, &g_stall_t0, &g_stall_drop, &g_stall_n,
    &g_rescue_back_at, &g_fg_owe_tk, &g_fg_owe_tick, &g_fg_shown, &g_fg_late, &g_fg_paused_late,
    &g_fg_paused_behind, &g_present_alloc_wait_ns,
    &g_dm_present_link, &g_link_mode, &g_link_drain_on, &g_link_latch_on, &g_link_owns_layer,
    &g_link_waiter_end, &g_link_probe_pending, &g_link_applied, &g_link_vrr_was, &g_link_gvrr_was,
    &g_link_hz_was, &g_link_waited, &g_link_started, &g_link_th_valid, &g_classic_busy, &g_pq_inflight,
    &g_fg_owed, &g_fg_owing, &g_fg_starved, &g_fg_steady, &g_present_latency, &g_present_started,
    &g_present_stop,
    &g_link_th, &g_present_th,
    &g_link_rl,
    present_now, pq_done_catchup_locked, pres_seen, snap_commit_wait, sub_commit_wait,
    present_ring_free, gpu_keep_wake, fg_on
};
_Static_assert(sizeof(feo_m8_link) == 736 && offsetof(__typeof__(feo_m8_link), pq_in) == 352 &&
    offsetof(__typeof__(feo_m8_link), link_mode) == 472 && offsetof(__typeof__(feo_m8_link), present) == 672,
    "Display-link callbacks");

extern void feo_m8_link_update(void *);
@interface NvMetalDisplayLinkDelegate : NSObject <CAMetalDisplayLinkDelegate>
@end
@implementation NvMetalDisplayLinkDelegate
- (void)metalDisplayLink:(CAMetalDisplayLink *)link needsUpdate:(CAMetalDisplayLinkUpdate *)update {
    (void)link;
    feo_m8_link_update((__bridge void *)update);
}
@end
const void *feo_m8_create_link(void *layer, const void **delegate) {
    *delegate = CFBridgingRetain([NvMetalDisplayLinkDelegate new]);
    return CFBridgingRetain([[CAMetalDisplayLink alloc] initWithMetalLayer:(__bridge CAMetalLayer *)layer]);
}
const void *feo_m8_retain_link(void) { return CFBridgingRetain(g_link); }
void feo_m8_set_link(void *link) { g_link = (__bridge CAMetalDisplayLink *)link; }
extern void feo_m8_return_layer(CFRunLoopRef, CAMetalDisplayLink *);
void feo_m8_invalidate_link(CFRunLoopRef loop, CAMetalDisplayLink *link) {
    CFRunLoopPerformBlock(loop, kCFRunLoopDefaultMode, ^{ feo_m8_return_layer(loop, link); });
}
void feo_m8_external_wait(uint64_t v) { if (v && g_ext_ev) [g_q4 waitForEvent:g_ext_ev value:v]; }
int feo_m8_has_present_queue(void) { return g_pq4 != nil; }
static int link_on(void) { return g_dm_present_link && !g_rescue_mode && !g_covered && !g_vrr_no_link && g_link; }
int link_watchdog_active(void);
uint64_t link_probe_ns(void);
extern void feo_m8_drop_for_suspend(void), feo_m8_suspend_wait(void);
static void present_drop_for_suspend(void) { feo_m8_drop_for_suspend(); }
static void present_suspend_wait(void) { feo_m8_suspend_wait(); }
extern void pq_drop_item(pq_item *), fg_owe_clear_locked(void), link_sync(void);
extern void slow_screen_note(int, int), present_start(void);
extern int mtl_vrr_fps(void), mtl_present_cap_fps(void), period_screen_slow(double);
extern int link_latency(void);
extern CAFrameRateRange link_range(int);
extern uint64_t drop_queued_presents_locked(void);
#define link_screen_slow mtl_link_screen_slow
void mtl_link_pause(int on);
static struct timespec link_deadline(uint64_t ns);
void mtl_present_discard(int on);
void mtl_set_present_suspended(int on);
void mtl_set_fstep_fine(int on);
void mtl_set_vrr_fps(int fps);
void mtl_set_present_cap_fps(int fps);
void mtl_drop_queued_presents(void);
int mtl_link_vrr_120_hz(int hz);
uint32_t mtl_present_qos(void);

"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void pq_drop_item(pq_item *it) {",
        "// ---------- GPU clock keeper (Mac)",
        BRIDGE,
    )
}
