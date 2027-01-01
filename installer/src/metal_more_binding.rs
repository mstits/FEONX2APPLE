//! Keep ARC storage and C declarations local to the renderer. Reuse the
//! existing Rust learning and notification kernels on both sides of replay.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static id<MTLBuffer> fb_pool_table(const nvn_rbind *b) {",
        "// Called with g_rmu held after img_binding",
        r#"extern id<MTLBuffer> feo_more_binding_pool(const void *, int, uint64_t, uint64_t, const nvn_rbind *);
extern int feo_more_binding_feedback(int, id, uint8_t, int, uint64_t, uint64_t, const void *, const uint8_t *);
_Static_assert(sizeof(g_fb_pool_table[0]) == 16 && FB_POOL_TABLES == 8, "feedback pool ABI");
static id<MTLBuffer> fb_pool_table(const nvn_rbind *b) {
    return feo_more_binding_pool(g_fb_pool_table, g_fb_pool_nt, g_fb_pool_seq, g_draw_seq, b);
}
static inline int fb_snapshot_slot(int stage, id<MTLTexture> texture, uint8_t dtt) {
    return feo_more_binding_feedback(stage, texture, dtt, g_fb_n, g_fb_seq, g_draw_seq, g_fb_src, g_fb_dtt);
}
"#,
    )?;
    splice(
        src,
        "static uint64_t g_args_reg_seen,",
        "static int g_args_hull;",
        r#"static uint64_t g_args_seen[4];
#define g_args_sparse_seen g_args_seen[3]
extern int feo_more_binding_sync(uint64_t *, uint64_t, const _Atomic uint64_t *, const _Atomic uint64_t *,
    __typeof__(&nvn_dirty_now), __typeof__(&nvn_sparse_gen));
static inline __attribute__((always_inline)) void args_sync_dirty(void) {
    if (feo_more_binding_sync(g_args_seen, g_sub_reg_gen, &g_reg_gen, &g_ser_gen, nvn_dirty_now, nvn_sparse_gen))
        args_dirty_all();
}
"#,
    )?;
    splice(
        src,
        "static inline unsigned treg_levels(int tid) {",
        "// Texture ID paired with a single-sampler binding",
        r#"extern unsigned feo_more_binding_levels(unsigned, unsigned, unsigned, unsigned, int, unsigned, int, uint64_t, uint64_t (*)(void));
static inline unsigned treg_levels(int tid) {
    if (tid < 0 || tid >= g_ntreg) return 0;
    const treg_t *r = &g_treg[tid];
    if (!r->ok || r->gone) return 0;
    int range = r->has_v && r->v.set_levels;
    return feo_more_binding_levels(r->t.d.target, r->t.d.levels, range ? r->v.base_level : 0,
        range ? r->v.nlevels : 0, range, r->view ? r->view_nl : 0, r->sp, r->view_ser, treg_ep);
}
"#,
    )?;
    splice(
        src,
        "extern int feo_gml_snapshot(",
        "static NSMutableArray<id<MTLBuffer>> *g_gml_free;",
        "",
    )?;
    splice(
        src,
        "static void gml_read(id<MTLBuffer> b,",
        "static void gml_writeback(NSArray<NvGmlLog *> *logs,",
        r#"typedef struct {
    pthread_mutex_t *lock, *shadow_lock;
    const void *records; const uint64_t *record_count;
    feo_gml_ranges *ranges; feo_gml_snap *snap;
    feo_gml_shadows *refs; feo_gml_report *report;
    NSMutableArray *__strong *free_list;
    __typeof__(&feo_m5_collect) collect;
    __typeof__(&m5_age) age;
    void (*log)(const char *), (*overflow)(void);
    uint64_t (*now)(void); const _Atomic uint64_t *published;
} feo_binding_log;
static uint64_t binding_now(void) { return clock_gettime_nsec_np(CLOCK_MONOTONIC); }
static void binding_log(const char *message) { MLOG("%s", message); }
static void binding_overflow(void) {
    RED_ONCE(141, "raw global memory: the stores wrote in more than %d pools: they count as a write anywhere from now on", GML_MAX);
}
static feo_gml_shadows binding_refs;
static feo_gml_report binding_report;
static const feo_binding_log binding_log_api = {
    &g_gml_mu, &g_gsr_mu, g_gsr, &g_gsr_n, &gml_ranges, &gml_snap, &binding_refs,
    &binding_report, &g_gml_free, feo_m5_collect, m5_age, binding_log, binding_overflow,
    binding_now, &g_sub_serial_pub
};
extern void feo_more_binding_read(const feo_binding_log *, id, id, int, uint64_t, id);
static void gml_read(id<MTLBuffer> b, id<MTLBuffer> map, int predicted, uint64_t fence, NSMutableData *writes) {
    feo_more_binding_read(&binding_log_api, b, map, predicted, fence, writes);
}
"#,
    )?;
    splice(
        src,
        "static uint64_t gml_take(id<MTLBuffer> map) {",
        "static const m5_notifications api = {",
        r#"static void binding_untracked(void) { sbw_note(0, 0, SBW_GPU); }
extern id<MTLBuffer> feo_more_binding_take(const feo_binding_log *, const m5_notifications *, __typeof__(&feo_m5_notify),
    uint64_t, void (*)(void), int (*)(void), int *, int *) NS_RETURNS_RETAINED;
static uint64_t gml_take(id<MTLBuffer> map) {
    uint64_t nvn_shadow_gen(void); int nvn_shadow_active(void); int nvn_shadow_arm_gml(const uint64_t *, const uint64_t *, const uint8_t *, int);
    "#,
    )?;
    splice(
        src,
        "        shadow = feo_m5_notify(&api, g_gml_snap_lo,",
        "    if (!b) { b = [g_dev newBufferWithLength:GML_BYTES",
        r#"    int predict, shadow;
    id<MTLBuffer> b = feo_more_binding_take(&binding_log_api, &api, feo_m5_notify, g_sub_serial,
        binding_untracked, nvn_shadow_active, &predict, &shadow);
"#,
    )?;
    splice(
        src,
        "static inline ubq_slot *ubq_find_clean(",
        "// Bindless handle (TEXU / SAMPU)",
        r#"typedef struct {
    pthread_mutex_t *lock; void *records; uint64_t *count;
    const _Atomic uint64_t *fence; const int *enabled, *storage_over, *pending_over;
    uint64_t *uniform_misses, *storage_misses, *storage_used;
    int (*pending)(uint64_t, uint64_t), (*storage)(uint64_t, uint64_t), (*host)(uint64_t, uint64_t);
    int (*since)(uint64_t, uint64_t, uint64_t, int);
} feo_binding_guard;
static int binding_since(uint64_t lo, uint64_t hi, uint64_t done, int storage) {
    return storage ? ubwp_since_exact(lo, hi, done) : ubwp_since(lo, hi, done);
}
static const feo_binding_guard binding_guard = {
    &g_gsr_mu, g_gsr, &g_gsr_n, &g_fence, &g_gml_on, &g_sbw_over, &g_pend_over,
    &g_ubs_sub_gpu, &g_sbq_gpu, &g_sbq_used, pend_hits, sbw_hits_exact, hw_sub_hits, binding_since
};
extern ubq_slot *feo_more_binding_validate(const feo_binding_guard *, ubq_slot *, uint64_t, uint64_t, uint64_t, int);
static inline ubq_slot *ubq_find_clean(uint64_t addr, uint64_t need_len) {
    mtl_ubq *t = g_ubq_cur_tab;
    if (!t || !t->n) return NULL;
    ubq_slot *s = feo_buffer_snapshot(t->slot, t->cap, t->gen, addr, need_len);
    return feo_more_binding_validate(&binding_guard, s, addr, need_len, t->done, 0);
}
static sbq_slot *sbq_find(__unsafe_unretained NvShader *sh, uint64_t addr, uint64_t size) {
    mtl_sbq *t = g_sbq_cur_tab;
    if (!t || !t->n) return NULL;
    sbq_slot *s = feo_buffer_storage(t->slot, t->cap, t->gen, addr, size, sh->rf.b, sh->rf.nb, sh->sb_ro, S.ssbo[5], mtl_pool_span);
    return feo_more_binding_validate(&binding_guard, s, addr, size, t->done, 1);
}
"#,
    )
}
