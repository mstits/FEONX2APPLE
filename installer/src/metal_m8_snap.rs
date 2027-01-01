// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep ARC-owned slots shared with nvn_fg.inc, teardown and the renderer tests.
//! The worker, event waits, copy encoders and presentation queue run in Rust.
use super::splice;
use anyhow::Result;

const KEEP: &str = r#"// ---------- GPU clock keeper (Mac) ----------
extern void feo_m8_keep_init(void), feo_m8_keep_note(double), feo_m8_keep_wake(void), feo_m8_keep_drain(void), feo_m8_keep_quit(void);
static void gpu_keep_init(void) { feo_m8_keep_init(); }
static void gpu_keep_note(double period) { feo_m8_keep_note(period); }
static void gpu_keep_wake(void) { feo_m8_keep_wake(); }
static void gpu_keep_drain(void) { feo_m8_keep_drain(); }
static void gpu_keep_quit(void) { feo_m8_keep_quit(); }
extern void feo_m8_ext_retire(NSArray *);
static void ext_retire(NSArray *textures) { feo_m8_ext_retire(textures); }
extern uint64_t feo_m8_present_enqueue(const tex_t *, double, const int *, uint64_t, unsigned, uint64_t *);
#define present_enqueue feo_m8_present_enqueue
"#;

const SNAP: &str = r#"extern void feo_m8_snap_note(uint64_t, uint64_t), feo_m8_snap_drain(int);
static void snap_note_present(uint64_t v, uint64_t tk) { feo_m8_snap_note(v, tk); }
static void snap_drain(int strict) { feo_m8_snap_drain(strict); }
static void snap_commit_wait(uint64_t v) { if (v) rec_note_wait(&g_snap_cmt, v); }
#include "nvn_fg.inc"
static int present_wait_timeout(uint64_t, uint64_t, int);
_Static_assert(PQ == 8 && PRING == 1024 && SNAP_MAX == 4 && FGW_LEVELS == 5 &&
    sizeof(g_snap[0]) == 168 && offsetof(__typeof__(g_snap[0]), ticket) == 144 &&
    sizeof(tex_t) == 128 && offsetof(tex_t, serial) == 120 && sizeof(pq_item) == 224 &&
    offsetof(pq_item, t_in) == 168 && offsetof(pq_item, flags) == 216, "Rust snapshot ABI");
_Static_assert(EXT_SERIAL == (1ull << 62) && PRESENT_VI_HDR == 1 && PRESENT_ORIGIN_LL == 2 &&
    MTLStageAll == INT64_MAX && MTLStageBlit == (1ul << 28) && MTLStorageModePrivate == 2 &&
    MTLResourceStorageModePrivate == 32 && MTLTextureUsageShaderRead == 1 &&
    MTLTextureUsageRenderTarget == 4 && WS_SNAP == 11, "Metal snapshot constants");
// The encoder copies this block, retaining the producer event to the queue wait.
void feo_m8_event_wait(id<MTLSharedEvent> ev, uint64_t value, rec_blk *b) {
    void (^wait)(void) = ^{ os_unfair_lock_lock(&g_res_commit_mu); [g_q4 waitForEvent:ev value:value]; os_unfair_lock_unlock(&g_res_commit_mu); };
    if (b) rec_own_putn(b, RO_Q_BLOCK, 1, 1)[0] = rec_obj([wait copy]);
    else rec_queue_block(wait);
}
void feo_m8_feedback(MTL4CommitOptions *options, id<MTL4CounterHeap> heap, int slot, NSUInteger w, NSUInteger h) {
    [options addFeedbackHandler:^(id<MTL4CommitFeedback> f) {
        if (f.error) { MLOG("[RED] frame generation: %s", f.error.description.UTF8String); return; }
        NSData *r = [heap resolveCounterRange:NSMakeRange(2 * slot, 2)]; const uint64_t *ts = r.bytes;
        if (ts && ts[1] > ts[0]) fg_gpu_note((ts[1] - ts[0]) * (1.0 / (double)[g_dev queryTimestampFrequency]), w, h);
    }];
}
void feo_m8_res_add(id<MTLAllocation> t) { res_add(t); }
int feo_m8_default_snap(void) { return !!DM_GAME_PRESENT_SNAP; }
static id<MTLTexture> feo_m8_snap_raw(id<MTLTexture> texture) { return present_raw_src(texture); }
static id<MTLTexture> feo_m8_snap_made(const tex_t *t) { return tex_made(t); }
static id<MTLTexture> feo_m8_snap_resolve(const tex_t *t) { return tex_mtl(t); }
const struct {
    void *dev, *ev, *q4, *pres_ev, *ext_ev, *retire, *upload_cb, *snap_ev, *alloc, *cb, *heap;
    void *pq_mu, *pq_cv, *commit_mu;
    pq_item *items;
    __typeof__(g_snap[0]) *slots;
    uint64_t *input, *done, *read, *frame, *seq, *value;
    double *times;
    int *count, *inflight, *classic, *rec_started;
    _Atomic int *classic_ok, *discard, *suspended, *lost, *origin, *link_hold, *red;
    _Atomic uint64_t *current, *present_ns, *fence, *next, *committed;
    int (*vrr)(void), (*cap)(void), (*fg)(void), (*sub_thread)(void), (*ws)(void), (*rec)(void);
    uint64_t (*inflight_gpu)(void), (*drop)(void);
    void (*start)(void), (*sync)(void), (*flush)(void), (*commit)(void), (*catchup)(void), (*drain)(void), (*publish)(void);
    void (*note)(uint64_t), (*wait_commit)(uint64_t), (*slow)(int, int), (*wait_stats)(int, uint64_t, int), (*report)(uint64_t, uint64_t);
    int (*wait_ticket)(uint64_t, uint64_t, int);
    void (*lost_check)(NSError *, const char *);
    id<MTLTexture> (*made)(const tex_t *), (*resolve)(const tex_t *), (*raw)(id<MTLTexture>);
    void (*remove)(id<MTLAllocation>), (*snap_add)(id<MTLAllocation>), (*snap_remove)(NSArray<id<MTLAllocation>> *);
    __typeof__(&present_crop_rect) crop;
    __typeof__(&fg_shown_size) shown_size;
    __typeof__(&fg_scale) scale;
    __typeof__(&fg_snap_encode) generate;
    __typeof__(&resource_vis) vis;
    __typeof__(&cb_end) end;
    __typeof__(&q4_commit_elapsed) elapsed;
    __typeof__(&q4_commit_slow) warn;
    __typeof__(&rec_own_begin) begin;
    __typeof__(&rec_own_putn) put;
    __typeof__(&rec_own_push) push;
    uint32_t commit_op, signal_op, note_op;
} feo_m8_snap = {
    &g_dev, &g_ev, &g_q4, &g_pres_ev, &g_ext_ev, &g_ext_retire, &g_up_cb, &g_snap_ev, g_snap_alloc, g_snap_cb, &g_fg_heap,
    &g_pq_mu, &g_pq_cv, &g_res_commit_mu, g_pq, g_snap, &g_pq_in, &g_pq_done, &g_pq_read, g_pres_frm, &g_fg_seq, &g_snap_v,
    g_pres_tin, &g_snap_n, &g_pq_inflight, &g_classic, &g_rb_started,
    &g_classic_ok, &g_present_discard, &g_present_suspended, &g_gpu_lost, &g_origin_ll, &g_test_link_hold, g_red_once,
    &g_cur_frame, &dm_present_ns, &g_fence, &g_snap_next, &g_snap_cmt,
    mtl_vrr_fps, mtl_present_cap_fps, fg_on, on_sub_thread, ws_on, rec_on, rx_inflight, drop_queued_presents_locked,
    present_start, link_sync, up_flush, res_commit, pq_done_catchup_locked, fgw_retire_drain, rec_publish,
    pres_seen_frame, snap_commit_wait, slow_screen_note, ws_put, ws_report, present_wait_timeout, gpu_lost_check,
    feo_m8_snap_made, feo_m8_snap_resolve, feo_m8_snap_raw, res_remove, snap_res_add, snap_res_remove_many,
    present_crop_rect, fg_shown_size, fg_scale, fg_snap_encode, resource_vis, cb_end,
    q4_commit_elapsed, q4_commit_slow, rec_own_begin, rec_own_putn, rec_own_push,
    RO_COMMIT_REAL, RO_SIGNAL, RO_NOTE
};
_Static_assert(sizeof(feo_m8_snap) == 640 && offsetof(__typeof__(feo_m8_snap), vrr) == 312 &&
    offsetof(__typeof__(feo_m8_snap), crop) == 536 && offsetof(__typeof__(feo_m8_snap), commit_op) == 624,
    "Rust presentation callbacks");
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// ---------- GPU clock keeper (Mac)",
        "#define SNAP_MAX 4",
        KEEP,
    )?;
    splice(
        src,
        "static void snap_note_present(uint64_t snap_v, uint64_t ticket) {",
        "// Do not wait during discard:",
        SNAP,
    )
}
