//! Queue scheduling and the deferred-update and GPU hazard indexes.
//! Keep the storage referenced by replay and nvn_teardown.inc at stable addresses.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    queues(src)?;
    deferred(src)?;
    writes(src)?;
    replay(src)?;
    copies(src)?;
    completion(src)?;
    transfer(src)?;
    options(src)?;
    uniforms(src)?;
    Ok(())
}

fn queues(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "typedef struct { feo_snap_slab *pick, *drop;",
        "static pthread_mutex_t g_ubq_mu =",
        r#"_Static_assert(sizeof(feo_snap_slab) == 64 && sizeof(feo_snap_pool) == 56 &&
    sizeof(ubq_slot) == 48 && offsetof(ubq_slot, gen) == 12 && sizeof(b2tq_ent) == 40 &&
    sizeof(mtl_ubq) == 56 && sizeof(mtl_sbq) == 56 && sizeof(mtl_b2tq) == 56 &&
    offsetof(mtl_ubq, slot) == 24 && offsetof(mtl_b2tq, ent) == 24 &&
    sizeof(feo_snap_span) == 24 && NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS == 1 &&
    sizeof(p_copy_b2t) == 64 && offsetof(p_copy_b2t, src) == 0 && offsetof(p_copy_b2t, tex) == 8 &&
    offsetof(p_copy_b2t, r.width) == 48 && offsetof(p_copy_b2t, r.depth) == 56 &&
    offsetof(tex_t, d.format) == 8 && sizeof(nvn_fmt_info) == 3 &&
    COPY_STRIDES_OFF == 192 && sizeof(p_copy_strides) == 16, "Unexpected submit snapshot ABI");
extern uint64_t feo_m1_watermark(void);
extern uint64_t feo_m1_snap_trim(unsigned, uint64_t, unsigned *);
extern uint64_t feo_m1_snap_drop(feo_snap_slab *, unsigned *);
extern void feo_snap_destroy(void *);
"#,
    )?;
    splice(
        src,
        "static uint64_t ubwp_watermark(void) {",
        "void mtl_ubq_release(mtl_ubq *t, uint64_t fence) {",
        r#"static uint64_t ubwp_watermark(void) { return feo_m1_watermark(); }
const struct {
    pthread_mutex_t *mu;
    feo_snap_pool *pool[3];
    _Atomic uint64_t *done, *fence;
    typeof(&mtl_wait) wait;
    typeof(&pool_gen_cur) pool_gen;
    typeof(&nvn_sparse_gen_fast) sparse_gen;
    typeof(&mtl_pool_span_flags) span;
    typeof(&nvn_sparse_read_alias) read_alias;
    typeof(&nvn_sparse_alias) alias;
    void *current[3];
    const uint8_t **base;
    uint64_t *reads, *handles;
} feo_m1_queues = {
    &g_ubq_mu, {g_snaps, g_snaps+1, g_snaps+2}, &g_done, &g_fence, mtl_wait,
    pool_gen_cur, nvn_sparse_gen_fast, mtl_pool_span_flags, nvn_sparse_read_alias, nvn_sparse_alias,
    {&g_ubq_cur_tab, &g_b2tq_cur_tab, &g_sbq_cur_tab}, &g_b2tq_cur_base, &g_ubo_rc_gen, &g_hu_gen
};
_Static_assert(sizeof(feo_m1_queues) == 144 && offsetof(mtl_b2tq, cur) == 52 &&
    MTLResourceStorageModeShared == 0, "Unexpected snapshot queue ABI");
int feo_m1_small_set(void) { return small_working_set(g_dev ? g_dev.recommendedMaxWorkingSetSize : 0); }
void *feo_m1_slab_device(void) { if (!g_dev) mtl_init(); return (__bridge void *)g_dev; }
void feo_m1_add_buffer(void *p) { res_add((__bridge id<MTLBuffer>)p); }
void feo_m1_remove_buffer(void *p) { res_remove((__bridge_transfer id<MTLBuffer>)p); }
static void b2tq_drop_list(b2tq_slab *drop) { feo_m1_snap_drop(drop, NULL); }
static void sbq_drop_list(sbq_slab *drop) { feo_m1_snap_drop(drop, NULL); }
extern void mtl_ubq_take(mtl_ubq *, uint64_t, uint64_t);
extern void mtl_b2tq_take(mtl_b2tq *, const void *, uint32_t, uint32_t);
extern void mtl_ubq_set(mtl_ubq *);
extern void mtl_b2tq_set(mtl_b2tq *, const uint8_t *);
extern void mtl_sbq_set(mtl_sbq *);
"#,
    )?;
    splice(
        src,
        "void mtl_ubq_release(mtl_ubq *t, uint64_t fence) {",
        "// ---------- Submit-time buffer-to-texture snapshots",
        r#"static uint64_t ubq_trim(uint64_t idle, unsigned *n) { return feo_m1_snap_trim(SNAP_UB, idle, n); }
static uint64_t b2tq_trim(uint64_t idle, unsigned *n) { return feo_m1_snap_trim(SNAP_TEX, idle, n); }
static uint64_t sbq_trim(uint64_t idle, unsigned *n) { return feo_m1_snap_trim(SNAP_SB, idle, n); }
"#,
    )
}

fn deferred(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void ubd_pf_reset(void) {",
        "static uint64_t g_vbuf_ubd_ver,",
        r#"static int g_ubd_phys_alias_only;
const struct {
    feo_ubd_index *index;
    ubd_ent *entries;
    int *count;
    ubd_prun_ent *runs;
    int *nruns;
    uint64_t *lo, *hi;
    int *alias, *unknown;
    uint64_t *generation;
    int *alias_only;
    uint64_t *hits;
    int (*read_alias)(uint64_t, uint64_t);
    uint64_t (*backing)(uint64_t, uint64_t);
    int (*visit)(uint64_t, uint64_t, int (*)(uint64_t, uint64_t));
} feo_m1_dirty = {
    &g_ubd_index, g_ubd, &g_nubd, g_ubd_prun, &g_ubd_nprun, &g_ubd_penv_lo, &g_ubd_penv_hi,
    &g_ubd_has_alias, &g_ubd_phys_unknown, &g_ubd_sparse_gen, &g_ubd_phys_alias_only, &g_ubd_hitn,
    nvn_sparse_read_alias, nvn_sparse_backing_span, nvn_sparse_backing_address_hits
};
_Static_assert(sizeof(feo_m1_dirty) == 120 && offsetof(ubd_memo_ent, phits) == 42, "Unexpected sparse index ABI");
extern void ubd_pf_reset(void);
extern void ubd_note_phys(uint64_t, uint64_t, int, uint64_t *, uint64_t *);
extern int ubd_alias_hits(uint64_t, uint64_t);
extern int ubd_overlaps_phys(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "static int ubd_phys_run_scan(",
        "static int ubd_covers(",
        "",
    )
}

fn writes(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static inline void gw_note_evict(",
        "static uint64_t g_ubp_made,",
        "",
    )?;
    splice(
        src,
        "static int gww_put_ranges(",
        "// ---------- Submit-time uniform snapshots",
        "",
    )?;
    splice(
        src,
        "extern int feo_ubwp_mark(",
        "// The records the host writes into guest memory",
        r#"static int ubwp_on(void) { return mtl_ub_snap_mode() >= 2 || mtl_b2t_snap_on() || mtl_sb_snap_on(); }
const struct {
    _Atomic uint64_t *done;
    gw_set *gpu;
    uint64_t *all, *evicted;
    gwi_set *wide;
    os_unfair_lock *lock;
    feo_write_page **pages;
    uint64_t *capacity, *count, *snapshot_all;
    gwi_set *snapshot_wide;
    int (*insert)(gwi_set *, const uint64_t *, const uint64_t *, size_t, int, uint64_t);
    int (*enabled)(void);
    uint64_t (*watermark)(void);
} feo_m1_writes = {
    &g_done, g_gwx, &g_gw_all, &g_gw_evict_fence, &g_gww, &g_gww_lk,
    &g_ubwp, &g_ubwp_cap, &g_ubwp_n, &g_ubwp_all, &g_ubwp_wide, gwi_put, ubwp_on, ubwp_watermark
};
_Static_assert(sizeof(feo_m1_writes) == 112 && GW_BITS == 15 && GWR_BITS == 10, "Unexpected write index ABI");
extern int ubwp_since(uint64_t, uint64_t, uint64_t);
extern int ubwp_since_exact(uint64_t, uint64_t, uint64_t);
extern int gw_live_in(const gw_set *, unsigned, uint64_t, uint64_t);
"#,
    )
}

fn replay(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void hw_note(uint64_t addr) {",
        "// Inline updates of submissions still running,",
        r#"extern void hw_note(uint64_t);
extern int hw_sub_hits(uint64_t, uint64_t);
extern int hw_live(uint64_t, uint64_t);
extern int gw_live(uint64_t, uint64_t);
extern int gw_live_exact(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "extern int feo_hz_live(",
        "extern int feo_hz_since(",
        r#"typedef struct { uint64_t lo, hi; } gw_span;
static gw_span *g_gw_span;
static int g_gw_span_cap;
const struct {
    feo_pending *pending;
    feo_storage *storage;
    const uint8_t *(*source)(const upd_ent *);
    _Atomic uint64_t *fence;
    um_ent **updates;
    gw_span **spans;
    int *span_capacity;
    feo_hz_record *reports;
    uint64_t *next, *sparse, *overflow;
    gw_set *report_pages;
    uint64_t **addresses;
    int *count, *capacity;
    uint64_t *lo, *hi;
} feo_m1_replay = {
    &feo_pend, &feo_sbw, upd_cpu, &g_fence, &g_um, &g_gw_span, &g_gw_span_cap, g_hwr,
    &g_nhwr, &g_hw_virtual_fence, &g_hw_overflow_fence, g_gwr, &g_hw_sub, &g_nhw_sub,
    &g_hw_cap, &g_hw_sub_lo, &g_hw_sub_hi
};
_Static_assert(sizeof(feo_m1_replay) == 136 && offsetof(feo_pending, over) == 88 &&
    offsetof(gwi_ent, lo) == 0 && offsetof(gwi_ent, hi) == 8 && sizeof(gw_span) == 16 &&
    SBW_GPU == 1 && SBW_REPORT == 2, "Unexpected submission writer ABI");
extern void gw_commit(uint64_t);
extern uint64_t gw_fence_since(uint64_t, uint64_t, uint64_t);
"#,
    )
}

fn copies(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int bw_hit(uint64_t lo, uint64_t hi) {",
        "static uint64_t g_wr_epoch;",
        "extern int bw_hit(uint64_t, uint64_t);\nextern int br_hit(uint64_t, uint64_t);\n",
    )?;
    splice(
        src,
        "static void drw_note(uint64_t lo, uint64_t n) {",
        "static void post(post_op o);",
        r#"static inline void args_dirty_all(void);
static uint64_t g_drain_gen = 1;
typedef struct { uint64_t *lo, *hi; int *len; } feo_m1_ranges;
const struct {
    feo_m1_ranges writes, reads, dispatch_writes, dispatch_reads, drained;
    int *over;
    uint64_t *serial, *sub, *other, *epoch, *tracked, *generation;
    int *alias, *ops;
    uint32_t *copies;
    void (*note)(uint64_t, uint64_t, int);
    void (*barrier)(void), (*dirty)(void);
} feo_m1_blits = {
    {g_bw_lo, g_bw_hi, &g_bw_n}, {g_br_lo, g_br_hi, &g_br_n},
    {g_dw_lo, g_dw_hi, &g_dw_n}, {g_dr_lo, g_dr_hi, &g_dr_n}, {g_drw_lo, g_drw_hi, &g_ndrw},
    &g_drw_over, &g_sub_serial, &g_drain_sub, &g_drain_other, &g_wr_epoch, &g_wr_tracked, &g_drain_gen,
    &g_blit_alias, &g_blit_ops, &g_gp_copies, trst_note_write, blit_barrier, args_dirty_all
};
_Static_assert(sizeof(feo_m1_blits) == 224 && BW_MAX == 64 && DRW_N == 512, "Unexpected copy state ABI");
extern void feo_m1_drw_note(uint64_t, uint64_t);
static void drw_note(uint64_t lo, uint64_t n) { feo_m1_drw_note(lo, n); }
extern void drw_drained(void);
extern int drw_valid(void);
extern int drw_hits(uint64_t, uint64_t);
extern int drw_hits_backing(uint64_t, uint64_t);
extern void feo_m1_blit_write(uint64_t, uint64_t);
extern void feo_m1_blit_order(uint64_t, uint64_t, uint64_t, uint64_t);
extern void feo_m1_blit_texture(void);
static id<MTL4ComputeCommandEncoder> blit_buf(uint64_t rlo, uint64_t rhi, uint64_t wlo, uint64_t whi) {
    feo_m1_blit_write(wlo, whi);
    id<MTL4ComputeCommandEncoder> e = blit_raw();
    feo_m1_blit_order(rlo, rhi, wlo, whi);
    return e;
}
static id<MTL4ComputeCommandEncoder> blit(void) {
    id<MTL4ComputeCommandEncoder> e = blit_raw();
    feo_m1_blit_texture();
    return e;
}
"#,
    )
}

fn completion(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void vis_post(uint32_t mode, uint64_t addr) {",
        "static void b2b_before_texture_upload(",
        r#"enum { POST_BUFFER_COPY = 4, POST_SHADOW_WB = 5, POST_LOOP_HIT = 6 };
int nvn_shadow_arm(uint64_t, uint64_t);
void nvn_shadow_writeback(uint64_t, uint64_t);
int nvn_sparse_pool(const void *);
static uint64_t g_b2b_cuts, g_b2b_runs, g_b2b_bytes;
const struct {
    post_op **records;
    size_t *count;
    typeof(&post) append;
    vis_slot **slots;
    int *nslots, *current;
    feo_hz_copies *history;
    uint64_t *generation, *lo, *hi;
    int *len, *over;
    typeof(&pend_backing) backing;
    __strong id *command;
} feo_m1_completion = {
    &g_post, &g_npost, post, &g_vs, &g_nvs, &g_vis_cur, &feo_copies,
    &g_cbgen, g_b2b_lo, g_b2b_hi, &g_b2b_n, &g_b2b_over, pend_backing, &g_cb
};
_Static_assert(sizeof(feo_m1_completion) == 112 && sizeof(vis_slot) == 16 && sizeof(vis_list) == 8 &&
    sizeof(post_op) == 64 && offsetof(post_op, addr) == 24 && offsetof(post_op, vis) == 40 &&
    offsetof(post_op, copy_end) == 56 && offsetof(tex_t, L.size) == 48 &&
    offsetof(tex_t, mem) == 88 && offsetof(tex_t, pool) == 96, "Unexpected completion ABI");
extern void vis_post(uint32_t, uint64_t);
extern void feo_m1_shadow_write(uint64_t, uint64_t);
static void post_shadow_wb(uint64_t a, uint64_t n) { feo_m1_shadow_write(a, n); }
extern int post_shadow_order(const void *, const void *);
extern void post_shadow_coalesce(void);
extern void buffer_copy_note(uint64_t, uint64_t);
extern int b2b_range_dep(uint64_t, uint64_t);
extern int b2b_texture_dep(const tex_t *);
"#,
    )
}

fn transfer(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void draw_copy_flush(void) {",
        "static int g_nlc;",
        r#"extern void draw_copy_flush(void);
void feo_m1_draw_blit(const draw_copy *c, int mark) {
    id<MTL4ComputeCommandEncoder> e = blit_buf(c->src, c->src + c->size, c->dst, c->dst + c->size);
    if (mark) nvn_buffer_write_ranges(c->dst, c->size, buffer_copy_note);
    enc_b_copy_buffer(e, c->from, c->so, c->to, c->dof, c->size);
}
void feo_m1_end_draw_blits(void) { enc_b_end(g_blit); g_blit = nil; }
"#,
    )?;
    splice(
        src,
        "static void sub_copy(uint64_t src, uint64_t dst, uint64_t n, int replay) {",
        "// Inline uniform update (UpdateUniformBuffer):",
        r#"const struct {
    draw_copy *queue;
    int *len;
    uint64_t *generation, *writes, *indirect;
    typeof(&sub_haz_span) hazard;
    typeof(&enc_open) open;
    typeof(&draw_copy_defer) draw, uniform;
    typeof(&rc_copy) conditional;
    typeof(&pend_add) pending;
    typeof(&pool_gen_cur) pool_gen;
} feo_m1_transfers = {
    g_draw_copy, &g_ndraw_copy, &g_draw_copy_pool_gen, &g_wr_epoch, &g_mdx_epoch, sub_haz_span,
    enc_open, draw_copy_defer, sub_copy_defer_ub, rc_copy, pend_add, pool_gen_cur
};
_Static_assert(sizeof(feo_m1_transfers) == 96 && sizeof(draw_copy) == 56 &&
    offsetof(draw_copy, from) == 40 && SUB_HAZ_STORAGE == 3, "Unexpected buffer copy ABI");
extern void sub_copy(uint64_t, uint64_t, uint64_t, int);
"#,
    )?;
    splice(
        src,
        "// Encode the deferred copies in order (rp_end, once the pass has ended)",
        "// The bytes [lo, lo+n) as the deferred updates leave them",
        r#"const struct {
    ubd_ent *entries;
    int *count, *copies;
    uint64_t *version, *reads, *handles;
    uint32_t *counter;
} feo_m1_uniforms = {
    g_ubd, &g_nubd, &g_ubd_has_copy, &g_ubd_ver, &g_ubo_rc_gen, &g_hu_gen, &g_gp_ubd
};
_Static_assert(sizeof(feo_m1_uniforms) == 56, "Unexpected deferred copy ABI");
extern void feo_m1_flush_updates(void);
static void ubd_flush(void) { feo_m1_flush_updates(); }
"#,
    )
}

fn options(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int ubd_on(void) {",
        "void mtl_ubd_stats",
        "extern int ubd_on(void);\n",
    )?;
    splice(
        src,
        "// Across passes (DM_NVN_UB_LAZY=",
        "typedef struct { uint64_t lo, hi; } ubd_cov_ent;",
        "extern int ubd_lazy(void);\n",
    )?;
    splice(
        src,
        "// Bindings the deferred updates cover only in part.",
        "enum { GW_BITS =",
        "extern int ub_partial_on(void);\n",
    )?;
    splice(
        src,
        "// ---------- Submit-time uniform snapshots",
        "int nvn_host_readable(uint64_t a, uint64_t n);",
        "// ---------- Submit-time uniform snapshots (metal_m1_snap.rs) ----------\n",
    )?;
    splice(
        src,
        "// ---------- Submit-time buffer-to-texture snapshots",
        "typedef struct feo_snap_cache {",
        "// ---------- Submit-time compute storage masks ----------\n",
    )
}

fn uniforms(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "extern void feo_ubd_add(",
        "static int g_ubd_phys_alias_only;",
        r#"_Static_assert(offsetof(feo_ubd_index, env_lo) == 0 && offsetof(feo_ubd_index, env_hi) == 8,
    "Unexpected deferred envelope ABI");
extern void ubd_pf_add(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "static inline ubd_memo_ent *ubd_memo(",
        "_Static_assert(sizeof(ubd_ent) == 56",
        r#"extern ubd_memo_ent *ubd_memo(uint64_t, uint64_t);
extern int ubd_hits_scan(uint64_t, uint64_t);
extern int ubd_hits(uint64_t, uint64_t);
extern int ubd_covers(uint64_t, uint64_t);
extern uint64_t ubd_shadow(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "static uint64_t ubd_shadow_(uint64_t lo, uint64_t hi) {",
        "const struct {\n    ubd_ent *entries;",
        "",
    )
}
