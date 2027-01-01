//! Borrow the replay thread's active command block. It is still published
//! through the original queue under its lock when a block fills.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static inline __attribute__((always_inline)) void enc_r_pso(",
        "// A GPU address below ZA_LOW",
        r#"_Static_assert(REC_BLK_WORDS == 8192 && offsetof(rec_blk, w) == 16 && sizeof(MTLSize) == 24 &&
    MTLDepthClipModeClip == 0 && MTLDepthClipModeClamp == 1 &&
    RO_R_PSO == 15 && RO_R_DSS == 16 && RO_R_VIEWPORT == 17 && RO_R_SCISSOR == 18 &&
    RO_R_CULL == 19 && RO_R_WINDING == 20 && RO_R_FILL == 21 && RO_R_BIAS == 22 && RO_R_CLIP == 23 &&
    RO_R_DBND == 24 && RO_R_SREF == 25 && RO_R_BLEND == 26 && RO_R_VIS == 27 &&
    RO_R_DRAW == 30 && RO_R_DRAW_INST == 31 && RO_R_DRAW_IND == 32 && RO_R_DRAW_IDX == 33 &&
    RO_R_DRAW_IDX_IND == 34 && RO_R_EXEC_ICB == 35 && RO_C_PSO == 42 && RO_C_DISPATCH == 43 &&
    RO_C_DISPATCH_IND == 44, "Unexpected Metal record format");
extern void enc_r_pso(id, id), enc_r_dss(id, id), enc_r_viewport(id, MTLViewport), enc_r_scissor(id, MTLScissorRect);
extern void enc_r_cull(id, MTLCullMode), enc_r_winding(id, MTLWinding), enc_r_fill(id, MTLTriangleFillMode);
extern void enc_r_depth_bias(id, float, float, float), enc_r_depth_clip(id, BOOL), enc_r_depth_bounds(id, float, float);
extern void enc_r_stencil_ref(id, uint32_t, uint32_t), enc_r_blend_color(id, float, float, float, float);
extern void enc_r_visibility(id, MTLVisibilityResultMode, NSUInteger);
extern void enc_r_draw(id, MTLPrimitiveType, NSUInteger, NSUInteger);
extern void enc_r_draw_instanced(id, MTLPrimitiveType, NSUInteger, NSUInteger, NSUInteger, NSUInteger);
extern void enc_r_draw_indirect(id, MTLPrimitiveType, uint64_t);
extern void enc_r_draw_indexed(id, MTLPrimitiveType, NSUInteger, MTLIndexType, uint64_t, NSUInteger, NSUInteger, NSInteger, NSUInteger);
extern void enc_r_draw_indexed_indirect(id, MTLPrimitiveType, MTLIndexType, uint64_t, NSUInteger, uint64_t);
extern void enc_r_exec_icb(id, id, uint64_t);
extern void enc_c_pso(id, id), enc_c_dispatch(id, MTLSize, MTLSize), enc_c_dispatch_indirect(id, uint64_t, MTLSize);
"#,
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) void enc_r_draw(",
        "static void ubd_land_compute(void);",
        r#"const struct {
    const void *singleton;
    rec_blk **current;
    uint64_t *(*slow)(uint32_t, uint32_t, uint32_t);
    uint64_t *draws;
    uint32_t *dispatches;
    void (*address_note)(const char *, long, uint64_t, int);
} feo_m1_stream = {&g_rec_enc_singleton, &g_rb_cur, rec_put_slow, &g_cm_mdraws, &g_gp_disp, za_note_};
_Static_assert(sizeof(feo_m1_stream) == 48 && ZA_LOW == 0x100000, "Unexpected encoder ABI");
"#,
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) void enc_c_pso(",
        "static inline __attribute__((always_inline)) void enc_c_args(",
        "",
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) void enc_c_dispatch(",
        "static inline id enc_b_begin(",
        "",
    )?;
    splice(
        src,
        "static void gp_end(id e);",
        "// An encoder's end barrier",
        "extern void gp_end(id);\n",
    )?;
    splice(
        src,
        "static pthread_mutex_t g_gp_rep_mu",
        "static uint64_t g_bw_load,",
        "",
    )?;
    splice(
        src,
        "static int gp_active(void) {",
        "static void gp_periodic_finish(void) {",
        r#"extern int gp_active(void);
extern void gp_report(int, int, int, int, gp_lab *, uint64_t);
"#,
    )?;
    splice(
        src,
        "static void gp_begin(id e, char kind,",
        "static void fbd_written(id t);",
        r#"extern void gp_begin(id, char, MTL4RenderPassDescriptor *);
const struct {
    gp_slot *slots;
    int *slot, *last;
    gp_lab **labels;
    int *capacity, *count, *dropped, *state, *index;
    long *first, *through, *every;
    uint64_t *frame, *skipped;
    const void **encoder;
    double *minimum;
    uint64_t *quiet, *reported, *load, *store, *last_load, *last_store, *pass, *draws;
    _Atomic uint64_t *current;
    uint32_t *segment, *copies, *dispatches, *updates;
    int *segment_work, *pending;
    const void *heap, *device;
    uint64_t (*now)(void);
    void (*finish)(void);
} feo_m1_profile = {
    g_gp_slots, &g_gp_slot, &g_gp_last_slot, &g_gp_lab, &g_gp_lab_cap, &g_gp_n, &g_gp_dropped,
    &g_gp_state, &g_gp_cur, &g_gp_f0, &g_gp_f1, &g_gp_every, &g_gp_frame, &g_gp_skip_frame, &g_gp_e,
    &g_gp_min_ms, &g_gp_quiet, &g_gp_reported, &g_bw_load, &g_bw_store, &g_gp_bw_l0, &g_gp_bw_s0,
    &g_stat_pass, &g_stat_draw, &g_cur_frame, &g_seg, &g_gp_copies, &g_gp_disp, &g_gp_ubd, &g_seg_work,
    &g_ts_pend, &g_ts_heap, &g_dev, commit_now, gp_periodic_finish
};
_Static_assert(sizeof(feo_m1_profile) == 280 && sizeof(gp_slot) == 72 && sizeof(gp_lab) == 64 &&
    offsetof(gp_lab, cpu_begin) == 48 && GP_MAX == 4096 && GP_HEAPS == 8 && GP_SLOTS == 4 &&
    MTL4CounterHeapTypeTimestamp == 1 && MTL4TimestampGranularityRelaxed == 0 &&
    MTLRenderStageVertex == 1 && MTLRenderStageFragment == 2 && MTLLoadActionLoad == 1, "Unexpected profiler ABI");
"#,
    )?;
    splice(
        src,
        "static inline void rpw_add(void *root)",
        "static int g_last_end_relaxed",
        "extern int rpw_has(void *);\n",
    )?;
    splice(
        src,
        "static int ad_pass(MTL4RenderPassDescriptor *d,",
        "static int alias_scope(void)",
        "extern void ad_note(MTL4RenderPassDescriptor *, uint32_t), rpw_note(MTL4RenderPassDescriptor *, uint32_t);\n",
    )?;
    splice(
        src,
        "    int bg = barrier_game();",
        "    [e setArgumentTable:g_vt atStages:MTLRenderStageVertex];",
        "    feo_m1_entry(e, d, clear_only, att_mask);\n",
    )?;
    splice(
        src,
        "// Clear-only passes (rp_begin_ex(1):",
        "static inline id<MTL4RenderCommandEncoder> enc_r_begin_pass_ex(",
        r#"extern void feo_m1_entry(id, MTL4RenderPassDescriptor *, int, uint32_t);
static int feo_m1_scoped(void) { int mode = alias_scope(); return mode && sw_on(mode); }
const struct {
    void *roots;
    int *root_count, *root_all, *seen;
    void *owners;
    int *owner_count, *owner_all, *wrote_buffer, *primitive, *game, *last_relaxed, *clear_relaxed, *relaxed, *flushed;
    uint32_t *mask;
    void *descriptor;
    uint64_t *skip, *full, *need, *free, *wrote, *buffers, *overflow, *skipped;
    void *(*owner)(id<MTLTexture>, void **);
    void (*sync)(void), (*dump)(MTL4RenderPassDescriptor *, int, int);
    MTL4VisibilityOptions (*visibility)(void);
    int (*scoped)(void), (*defer)(void), (*game_mode)(void);
} feo_m1_hazards = {
    g_rpw, &g_rpw_n, &g_rpw_all, &g_rpw_nseen, g_ad, &g_ad_n, &g_ad_all, &g_rp_wrote_buf, &g_prim_pend,
    &g_game_barrier, &g_last_end_relaxed, &g_rp.clear_relaxed, &g_rp.ad_relaxed, &g_rp.ad_flushed, &g_rp.ad_mask, &g_ad_pd,
    &g_bar_skip, &g_bar_full, &g_ad_need, &g_ad_free, &g_ad_wr, &g_ad_bufatt, &g_ad_over, &g_ad_skipped,
    ad_owner, ad_sync_ext, ad_dump, resource_vis, feo_m1_scoped, barrier_prim_on, barrier_game
};
_Static_assert(sizeof(feo_m1_hazards) == 248 && RPW_MAX == 64 && sizeof(g_ad) == 512 &&
    NVN_BARRIER_ORDER_PRIMITIVES_BIT == 1 && GAME_BARRIER_FULL == 9 && MTLStoreActionDontCare == 0 &&
    MTL4VisibilityOptionResourceAlias == 2 && MTLStageAll == INT64_MAX, "Unexpected render barrier ABI");
"#,
    )?;
    splice(
        src,
        "// The table persists across encoders and submissions.",
        "const struct {\n    const void *singleton;",
        r#"extern void enc_r_vbuf_vb(id, NSUInteger, uint64_t), enc_r_vbuf_vb_s(id, NSUInteger, uint64_t, uint32_t);
extern void enc_r_vbuf(id, NSUInteger, uint64_t), enc_r_args(id, MTLRenderStages, uint64_t, NSUInteger);
extern void enc_r_mesh_table(id), enc_c_args(id, uint64_t, NSUInteger);
static void *feo_m1_real(__unsafe_unretained id t) { return (__bridge void *)((DmRecTable *)t)->real; }
const struct {
    const void *vertex, *fragment, *compute;
    uint64_t *addresses, *fragments;
    uint32_t *strides, *valid, *fragment_valid, *stride_valid, *dirty;
    uint64_t *set, *skip;
    int *mesh_table, *record;
    int (*mode)(void);
    void (*flush_mesh)(void);
    void *(*real)(__unsafe_unretained id);
} feo_m1_tables = {
    &g_vt, &g_ft, &g_ct, g_vt_addr, g_ft_addr, g_vt_stride, &g_vt_valid, &g_ft_valid, &g_vt_stride_valid, &g_vbuf_dirty,
    &g_vbuf_set, &g_vbuf_skip, &g_rp.mesh_table, &g_rec, rec_on, geo_mesh_ft_change, feo_m1_real
};
_Static_assert(sizeof(feo_m1_tables) == 136 && MTLRenderStageMesh == 16 && RO_T_ADDR == 54 && RO_T_ADDR_STRIDE == 55,
    "Unexpected argument table ABI");
"#,
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) void enc_c_args(",
        "static inline id enc_b_begin(",
        "",
    )?;
    splice(
        src,
        "static void pkg_kept_add(uint64_t serial) {",
        "// The first submission: the prepare step",
        "extern void pkg_kept_add(uint64_t);\n",
    )?;
    splice(
        src,
        "void mtl_sub_begin(void) {",
        "    if (g_cb) MDIE(\"submit re-entered\");",
        "static void feo_m1_begin_command(void) {\n",
    )?;
    splice(
        src,
        "    // Do not wait for the GPU mid-frame",
        "    ts_sub_begin();",
        "}\nstatic void feo_m1_begin_resources(void) {\n",
    )?;
    splice(
        src,
        "\n\nstatic void rp_end_at(const char *fn, int line);",
        "static void rp_end_at(const char *fn, int line);",
        r#"
static void feo_m1_wait_allocator(uint64_t fence) { mtl_wait_at(fence, UINT64_MAX, WS_ALLOC); }
void nvn_shadow_sync(void);
const struct {
    void *objects;
    const void *device, *command;
    uint64_t *fences;
    int *count, *current, *used;
    uint64_t *frame, *shared, *shares, *waits, *grown;
    _Atomic uint64_t *completed, *current_frame;
    uint64_t *samples, *total, *maximum, *histogram, *encoders, *encoders_start, *draws, *draws_start;
    uint64_t *largest, *large_encoders, *large_draws, *last;
    int (*level)(void);
    void (*wait)(uint64_t);
} feo_m1_allocators = {
    g_alloc4, &g_dev, &g_cb, g_alloc_fence, &g_alloc_n, &g_alloc_cur, &g_alloc_used, &g_alloc_frame,
    &g_alloc_shared, &g_alloc_shares, &g_alloc_waits, &g_alloc_grown, &g_fb_done, &g_cur_frame,
    &g_cm_sub_n, &g_cm_sub_sum, &g_cm_sub_max, g_cm_hist, &g_cm_enc, &g_cm_enc0, &g_cm_mdraws, &g_cm_mdraws0,
    &g_cm_big_z, &g_cm_big_enc, &g_cm_big_draws, &g_cm_last, allocprof_level, feo_m1_wait_allocator
};
const struct {
    uint64_t *serial;
    _Atomic uint64_t *published;
    uint32_t *segment;
    int *work, *need, *tiled;
    _Atomic uint64_t *done, *fence;
    int *kept, *kept_count;
    uint64_t *kept_serials;
    seg_clk **clock;
    void (*retired)(void), (*sync)(void), (*put_clock)(seg_clk *), (*cut)(void);
    int (*drain)(void);
    void (*trim)(void), (*probe)(void), (*tick)(void);
    uint64_t (*spare_trim)(int, unsigned *);
    void (*movie_trim)(int), (*write_trim)(int), (*pressure)(void), (*sweep)(void), (*cache)(void);
    void (*claim)(void), (*command)(void), (*complete)(void);
} feo_m1_submission = {
    &g_sub_serial, &g_sub_serial_pub, &g_seg, &g_seg_work, &g_vis_need, &g_fb_tiled_bar, &g_done, &g_fence,
    &g_pkg_kept, &g_npkg_kept, g_pkg_kept_sers, &g_sclk, big_retired_chunks_flush, nvn_shadow_sync, seg_clk_put,
    sub_cut_begin, defer_drain, rh_trim, pm_probe_sync, tu_tick, spare_trim, movie_trim, wt_trim, mem_trim,
    pkg_sweep, pso_cache_tick, warm_claim, feo_m1_begin_command, feo_m1_begin_resources
};
_Static_assert(sizeof(feo_m1_allocators) == 224 && sizeof(feo_m1_submission) == 232 && ALLOC_MAX == 8 &&
    ALLOC_SHARE == 64 && sizeof(g_pkg_kept_sers) == 512, "Unexpected submission ABI");
"#,
    )?;
    splice(
        src,
        "extern feo_reports *feo_rc_new(",
        "extern rc_report *feo_rc_find(",
        "",
    )?;
    splice(
        src,
        "extern uint8_t feo_rc_source(",
        "static feo_reports *g_rc_reports;",
        "",
    )?;
    splice(
        src,
        "static inline uint8_t rc_source(",
        "// ---------- Occlusion queries",
        r#"const struct {
    feo_reports **table;
    uint64_t *epoch;
    _Atomic uint64_t *complete;
    rc_fallback_fn fallback;
} feo_m1_reports = {&g_rc_reports, &g_rc_change_gen, &g_rc_complete, rc_fallback};
extern uint8_t rc_source(uint64_t, unsigned, uint8_t *, int *);
extern int rc_value(uint64_t, uint64_t *);
extern void rc_forget(void), rc_commit(uint64_t), rc_note_val(uint64_t, int, uint64_t), rc_note(uint64_t, int);
extern void rc_write(uint64_t, uint64_t, const void *, unsigned), rc_copy(uint64_t, uint64_t, uint64_t);
extern void rc_gpu_write(uint64_t, uint64_t), rc_gpu_write_ranges(const uint64_t *, const uint64_t *, int);
"#,
    )?;
    splice(
        src,
        "extern int feo_sbw_slot(",
        "static uint64_t *g_hw_sub;",
        "extern int sbw_slot(uint64_t, int);\n",
    )?;
    splice(
        src,
        "extern int feo_sbw_record(",
        "typedef struct { uint64_t lo, n, sub, fence,",
        "extern int sbw_record_range(uint64_t, uint64_t, int);\n",
    )?;
    splice(
        src,
        "static void sbw_note_inner(",
        "static void sbw_note(uint64_t lo,",
        "extern void sbw_note_inner(uint64_t, uint64_t, int, int);\n",
    )?;
    splice(
        src,
        "extern int feo_sbw_hits(",
        "static inline unsigned pend_bucket(",
        r#"extern int sbw_hits(uint64_t, uint64_t), sbw_hits_exact(uint64_t, uint64_t);
extern uint64_t ucb_handle(uint64_t, uint64_t), ucb_handle_addr(uint64_t), sbw_len(uint64_t, void *, uint64_t);
"#,
    )?;
    splice(
        src,
        "static void pend_reset(void) {",
        "static void vc_gpu_write(",
        r#"const struct {
    feo_pending *pending;
    feo_storage *storage;
    gwi_set *scratch;
    int *reports, *updates;
    uint64_t *read_epoch, *handle_epoch;
    void (*reset)(void);
} feo_m1_encoder_writes = {&feo_pend, &feo_sbw, &feo_gwi_scratch, &g_nhw_sub, &g_nupd, &g_ubo_rc_gen, &g_hu_gen, gml_sub_reset};
extern void pend_reset(void);
extern int pend_put(uint64_t, uint64_t, int), pend_last(uint64_t, uint64_t), pend_hits(uint64_t, uint64_t);
extern int pend_chains(uint64_t, uint64_t), pend_read_at(int, uint64_t, uint64_t, void *, int *);
extern int pend_read(uint64_t, uint64_t, void *, int *);
"#,
    )?;
    splice(
        src,
        "extern int feo_pend_put(",
        "static id g_cb;",
        r#"const struct {
    sbw_dedup_ent *keys;
    uint32_t *next;
    uint64_t *serial;
    _Atomic uint64_t *fence;
    uint64_t *drain, *vertex, *args, *short_count;
    uint32_t *generation;
    void (*draw)(uint64_t, uint64_t), (*conversion)(uint64_t, uint64_t), (*shadow)(uint64_t, uint64_t);
    int (*dirty)(uint64_t, uint64_t);
    void (*index)(uint64_t, uint64_t), (*trust)(uint64_t, uint64_t, int);
} feo_m1_changes = {
    g_sbw_dedup, &g_sbw_dedup_i, &g_sub_serial, &g_fence, &g_drain_gen, &g_vk_made, &g_args_seq, &g_ub_short,
    &g_sbw_gen, drw_note, vk_gpu_write, post_shadow_wb, ubd_dirty, vc_gpu_write, trst_note_write
};
_Static_assert(sizeof(feo_m1_changes) == 120 && sizeof(feo_m1_reports) == 32 && sizeof(feo_m1_encoder_writes) == 64 &&
    sizeof(sbw_dedup_ent) == 72 && SBW_GPU == 1, "Unexpected write tracking ABI");
extern int pend_add(uint64_t, uint64_t, int);
extern void pend_backing(uint64_t, uint64_t);
"#,
    )?;
    Ok(())
}
