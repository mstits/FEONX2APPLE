//! Keep the queue's storage shared with teardown. ARC copies the asynchronous
//! handlers and owns their captures. The Rust presenter handles command order,
//! texture lifetime, ticket retirement and pacing.
use super::splice;
use anyhow::Result;

const HISTORY: &str = r#"static _Atomic uint64_t g_drawable_ns, g_present_stall_ns, g_present_hold_v;
static id<MTLSharedEvent> g_present_hold;
extern void pres_seen_frame(uint64_t);
extern void pres_seen(uint64_t, double);
"#;

const PRESENT: &str = r#"static uint64_t g_fg_shown, g_present_alloc_wait_ns;
static int g_fg_owing, g_pq_used_q4 = 1;
static double g_link_it_tin;
static id<MTLSharedEvent> g_ext_ev, g_snap_ev;
static void snap_note_present(uint64_t, uint64_t);
extern void feo_m8_display_drain(void);
static void present_drain_inflight(void) { feo_m8_display_drain(); }
extern void pq_done_catchup_locked(void);
extern void present_ring_free(void);
extern int present_now(id<MTLTexture>, uint64_t, double, uint64_t, uint64_t, const int *, uint64_t, unsigned, id<CAMetalDrawable>, double, double, uint64_t, uint64_t, int *);
int front_fullscreen(void);
int front_screen_builtin(void);
_Static_assert(PRING == 1024 && SHOTQ_MAX == 8 && sizeof(g_shotq[0]) == 1032 &&
    PRESENT_VI_HDR == 1 && PRESENT_ORIGIN_LL == 2 && PRESENT_METALFX == 2 &&
    EXT_SERIAL == (1ull << 62) && FRONT_MAC_PQ_AUTO == -1 && sizeof(g_pring[0]) == 24 &&
    MTLStageBlit == (1ull << 28) && MTLStageAll == INT64_MAX && MTLTextureUsagePixelFormatView == 16 &&
    MTLTextureType2D == 2 && MTLStorageModePrivate == 2 && sizeof(MTLTextureSwizzleChannels) == 4,
    "Rust presenter ABI");
const struct {
    void *mu, *cv, *red, *history;
    _Atomic uint64_t *recorded, *shown, *seen, *waits, *wait_ns, *timeouts, *drawable, *stall, *hold_v;
    _Atomic uint64_t *drained, *late, *frame;
    _Atomic int *suspended, *lost, *presenting, *capture;
    int *depth, *classic, *inflight, *owing, *used_q4;
    double *tin, *duration, *enqueue;
    uint64_t *frames, *count, *serial, *done, *read, *fences, *completed, *alloc_wait, *fg_shown;
    uint64_t *tick, *empty, *held, *dropped, *latched, *latch_out;
    void *dev, *q4, *pq4, *snap, *ext, *hold, *pring_ev, *pres_ev, *ring, *alloc, *cb, *uv, *retire;
    void *shot_mu, *shots;
    int *shot_count;
    uint64_t *start, *first, *libs, *lib_ns, *psos, *pso_ns, *shaders, *rps, *cps, *bytes, *uploads, *reuploads, *up_ns;
} feo_m8_display_present = {
    &g_pq_mu, &g_pq_cv, g_red_once, &g_present_history,
    &g_rec_frame, &g_seen_frame, &g_pres_seen, &g_sdw_n, &g_sdw_ns, &g_sdw_to, &g_drawable_ns, &g_present_stall_ns, &g_present_hold_v,
    &g_link_drained, &g_link_latch_late_gpu, &g_cur_frame,
    &g_present_suspended, &g_gpu_lost, &g_link_presenting, &g_cap_pending,
    &g_sdw_depth, &g_classic_busy, &g_pq_inflight, &g_fg_owing, &g_pq_used_q4,
    g_pres_tin, &g_present_gpu_s, &g_link_it_tin,
    g_pres_frm, &g_present_n, &g_present_ser, &g_pq_done, &g_pq_read, g_present_alloc_fence, g_present_alloc_done, &g_present_alloc_wait_ns, &g_fg_shown,
    &g_link_tick_n, &g_link_empty, &g_link_held, &g_link_dropped, &g_link_latched, &g_link_latch_out,
    &g_dev, &g_q4, &g_pq4, &g_snap_ev, &g_ext_ev, &g_present_hold, &g_pring_ev, &g_pres_ev, g_pring, g_present_alloc4, g_present_cb, g_present_uv, &g_ext_retire,
    &g_shotq_mu, g_shotq, &g_nshotq,
    &g_bp_t0, &g_bp_first_present, &g_bp_lib_n, &g_bp_lib_ns, &g_bp_pso_n, &g_bp_pso_ns, &g_warm_claim_shaders,
    &g_warm_claim_rps, &g_warm_claim_cps, &g_bp_up_bytes, &g_pkg_uploads, &g_pkg_reuploads, &g_up_total_ns
};
void feo_m8_display_flags(unsigned f) { t_present_vi = !!(f & PRESENT_VI_HDR); t_present_origin_ll = !!(f & PRESENT_ORIGIN_LL); }
void feo_m8_display_pass(uint64_t serial) { PD("X ser=%llu", serial); }
int feo_m8_display_boot(void) { return bootprof(); }
void feo_m8_display_keep(double period) { gpu_keep_note(period); }
void feo_m8_display_add(id<MTLAllocation> a) { res_add(a); }
void feo_m8_display_remove(id<MTLAllocation> a) { res_remove(a); }
void feo_m8_display_res_commit(void) { res_commit(); }
void feo_m8_display_end(id cb, id set) { cb_end(cb, set); }
void feo_m8_display_order(id cb) { mfx_order(cb, nil, MTLOriginMake(0,0,0), MTLSizeMake(0,0,0), nil); }
void feo_m8_display_retire(NSArray *a) { ext_retire(a); }
void feo_m8_display_lost(NSError *error, const char *where) { gpu_lost_check(error, where); }
int feo_m8_display_mode(void) { return present_queue_mode(); }
int feo_m8_display_sw(int mode) { return sw_on(mode); }
int feo_m8_display_ensure(void) { return present_queue_ensure(); }
void feo_m8_display_snap(uint64_t v, uint64_t seq) { snap_note_present(v, seq); }
NSUInteger feo_m8_display_visibility(void) { return resource_vis(); }
int feo_m8_display_fg(void) { return fg_on(); }
void feo_m8_display_finish(void) { mtl_finish_gpu(); }
void feo_m8_display_shot(id src, const char *path, const int *crop) { shot(src, path, 1, crop); }
void feo_m8_display_grab(id src, const int *crop, CAMetalLayer *layer) { if (g_grab_cb) grab_present(src, crop, layer.drawableSize); }
void feo_m8_display_capture(id src, const int *crop) { grab_capture(src, crop); }
void feo_m8_display_layer(MTLPixelFormat pf) { hdr_layer_update(pf); }
void feo_m8_display_pso(MTLPixelFormat src, MTLPixelFormat dst) { present_pipeline(dst, present_route(src, dst)); }
int feo_m8_display_encode(id cb, id src, id dst, const int *crop, id uv) { return present_encode_m4(cb, src, dst, crop, uv, &g_fx_present); }
id feo_m8_display_read_cb(void) { return q_cb(); }
extern void feo_m8_display_luma(const uint8_t *, NSUInteger, NSUInteger, uint64_t, uint64_t);
void feo_m8_display_readback(id<MTLCommandBuffer> cb, id<MTLBuffer> rb, NSUInteger w, NSUInteger h, uint64_t n) {
    uint64_t ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    dispatch_group_enter(g_present_readbacks);
    [cb addCompletedHandler:^(id<MTLCommandBuffer> _) {
        feo_m8_display_luma(rb.contents, w, h, n, ns);
        dispatch_group_leave(g_present_readbacks);
    }];
}
extern void feo_m8_display_error(NSError *, uint64_t, int);
void feo_m8_display_copy_commit(id<MTL4CommandBuffer> cb, uint64_t ticket) {
    MTL4CommitOptions *options = [MTL4CommitOptions new];
    [options addFeedbackHandler:^(id<MTL4CommitFeedback> f) { if (f.error) feo_m8_display_error(f.error, ticket, 1); }];
    os_unfair_lock_lock(&g_res_commit_mu);
    uint64_t elapsed = q4_commit_elapsed(&cb, 1, options);
    [g_q4 signalEvent:g_pring_ev value:ticket];
    os_unfair_lock_unlock(&g_res_commit_mu);
    q4_commit_slow(elapsed, "present_copy (present copy)");
}
typedef struct { uint64_t ticket, slot, signal, pin; double latch; int fx; } feo_m8_display_submission;
extern void feo_m8_display_completed(feo_m8_display_submission, id<MTL4CommitFeedback>, double);
void feo_m8_display_submit(id<MTL4CommandQueue> q, id<MTL4CommandBuffer> cb, id src, feo_m8_display_submission job) {
    MTL4CommitOptions *options = [MTL4CommitOptions new];
    __block double committed = 0;
    [options addFeedbackHandler:^(id<MTL4CommitFeedback> f) { (void)src; feo_m8_display_completed(job, f, committed); }];
    id<MTL4CommandBuffer> buffers[] = {cb};
    os_unfair_lock_lock(&g_res_commit_mu);
    committed = CACurrentMediaTime();
    [q commit:buffers count:1 options:options];
    os_unfair_lock_unlock(&g_res_commit_mu);
}
extern void feo_m8_display_shown(uint64_t, double);
void feo_m8_display_receipt(id<CAMetalDrawable> dr, uint64_t ticket) {
    [dr addPresentedHandler:^(id<MTLDrawable> d) { feo_m8_display_shown(ticket, d.presentedTime); }];
}
"#;

const CENSUS: &str = r#"_Static_assert(NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS == 1 && NVN_MEMORY_POOL_FLAGS_VIRTUAL == 512 &&
    NVN_MEMORY_POOL_FLAGS_COMPRESSIBLE == 128 && NVN_FORMAT_DEPTH24_STENCIL8 == 53 &&
    MTLPixelFormatDepth32Float_Stencil8 == 260 && TEX_META_GPU_ONLY == 0 && TEX_META_INIT_FILL == 1 &&
    TEX_META_PACKAGED == 2 && TEX_META_SPARSE_PLACED == 3 && SP16_PAGE == 16384, "Census ABI");
typedef struct { uintptr_t mem; uint64_t bytes; uint32_t flags, format; uint8_t kind, sparse; } feo_m8_census_meta;
int feo_m8_census_meta_get(id t, feo_m8_census_meta *out) {
    NvTexMeta *m = objc_getAssociatedObject(t, &g_tex_meta_key);
    if (!m) return 0;
    *out = (feo_m8_census_meta){m->mem, m->guest_bytes, m->pool_flags, m->nvn_format, m->kind, m->sparse_pool};
    return 1;
}
extern void feo_m8_census_named(void *, id, unsigned, const void *, uint64_t);
extern void feo_m8_census_descriptor(void *, int);
extern void feo_m8_census_resident(void *, id, uint64_t, int);
static void feo_m8_census_name(void *ctx, id o, unsigned kind, const void *key, uint64_t flags) {
    id<MTLTexture> t = [o isKindOfClass:[NvPkg class]] ? ((NvPkg *)o)->tex : o;
    if ([t conformsToProtocol:@protocol(MTLTexture)]) feo_m8_census_named(ctx, t.parentTexture ?: t, kind, key, flags);
}
void feo_m8_census_walk(void *ctx) {
    void (^name)(id) = ^(id o) {
        feo_m8_census_name(ctx, o, 0, NULL, 0);
        if ([o isKindOfClass:[NvPkg class]]) feo_m8_census_name(ctx, ((NvPkg *)o)->spare, 1, NULL, 0);
    };
    os_unfair_lock_lock(&g_smu);
    own_each_locked(^(uint64_t serial, id o, int ghost) { (void)serial; (void)ghost; name(o); });
    own_alias_each_locked(^(const alias_key *k, id o) { (void)k; name(o); });
    os_unfair_lock_unlock(&g_smu);
    os_unfair_lock_lock(&g_rmu);
    for (int i = 0; i < g_ntreg; ++i) {
        treg_t *r = g_treg + i;
        if (!r->ok) continue;
        feo_m8_census_descriptor(ctx, r->retired);
        void *views[] = {r->view, r->alt, r->im, r->palt[0], r->palt[1], r->palt[2], r->palt[3], r->palt[4]};
        for (int k = 0; k < 8; ++k) if (views[k]) {
            uint64_t flags = r->t.d.flags;
            if (!k && r->t.mem && !r->gone && r->t.pool && r->t.pool->magic == MAGIC('P','O','O','L'))
                flags |= (uint64_t)r->t.pool->flags << 32;
            feo_m8_census_name(ctx, (__bridge id)views[k], r->retired ? 3 : 2, k ? NULL : r->t.mem, flags);
        }
    }
    os_unfair_lock_unlock(&g_rmu);
    pthread_mutex_lock(&g_deferred_mu);
    for (NvDeferredRelease *d in g_deferred) feo_m8_census_name(ctx, d->object, 4, NULL, 0);
    pthread_mutex_unlock(&g_deferred_mu);
    os_unfair_lock_lock(&g_res_mu);
    NSArray *res = g_res_objects.allObjects, *tmp = g_tmp_res_objects.allObjects;
    os_unfair_lock_unlock(&g_res_mu);
    for (id a in res) feo_m8_census_resident(ctx, a, res_bytes(a), [a conformsToProtocol:@protocol(MTLTexture)]);
    for (id a in tmp) feo_m8_census_resident(ctx, a, res_bytes(a), [a conformsToProtocol:@protocol(MTLTexture)]);
}
int feo_m8_census_gmem(const pool_ent *p) { return pool_in_gmem(p); }
int feo_m8_census_touch(uintptr_t lo, uintptr_t hi) { return vtouch_overlaps(lo, hi); }
const struct {
    os_unfair_lock *mu, *recycle;
    pthread_mutex_t *sparse;
    int *npool;
    pool_ent **pools;
    void *vbuf, *vtex, *heaps, *slabs;
    unsigned *recycled;
    uint64_t *recycled_bytes, *tiles, *units, *shared;
    _Atomic uint64_t *slots, *arenas, *arena_bytes, *geometry, *snapshots, *edges, *libs, *lib_bytes;
} feo_m8_census_memory = {
    &g_mu, &g_rh_lk, &g_sp_mu, &g_npool, &g_pools, &g_vbuf, &g_vtex, &g_sp_heaps, &g_sp16_heaps,
    &g_rh_n, &g_rh_bytes, &g_sp_live, &g_sp16_live, &g_sp_shared, &g_up_slot_held_bytes, &g_arena_live,
    &g_arena_live_bytes, &g_gb_live_bytes, &g_snap_res_alloc_bytes, &g_pkg_edge_bytes, &g_lib_data_n, &g_lib_data_bytes
};
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static char census_flags_key;",
        "static void mtl_bump_teardown(void) {",
        CENSUS,
    )?;
    splice(
        src,
        "// Get the actual presentation time of the nth present",
        "// The screen's progress, for the acquire's wait",
        "",
    )?;
    splice(
        src,
        "void mtl_present_recorded(uint64_t frame) {",
        "// ---------- HDR output",
        HISTORY,
    )?;
    splice(
        src,
        "static void present_gpu_note(double s, int fx) {",
        "// ---------- Present thread",
        PRESENT,
    )
}
