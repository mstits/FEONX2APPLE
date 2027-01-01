// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Wire the private Metal replay state to Rust's render compiler.

fn replace(src: &mut String, start: &str, end: &str, body: &str) -> Result<(), String> {
    let i = src
        .find(start)
        .ok_or_else(|| format!("missing render pipeline start {start:?}"))?;
    let n = src[i..]
        .find(end)
        .ok_or_else(|| format!("missing render pipeline end {end:?}"))?;
    src.replace_range(i..i + n, body);
    Ok(())
}

pub(crate) fn apply(source: &str) -> Result<String, String> {
    let mut s = source.to_owned();
    replace(
        &mut s,
        "static void pso_col4(",
        "// Whether any sized storage/uniform binding",
        COMPILER,
    )?;
    replace(
        &mut s,
        "// Whether any sized storage/uniform binding",
        "// ---- Parallel precompile:",
        KEYS,
    )?;
    replace(
        &mut s,
        "// Whether the submission's prediction",
        "void mtl_hybrid_stats(",
        JOBS,
    )?;
    replace(
        &mut s,
        "    uint64_t d[28]; for (int i = 0; i < 28; i++) d[i] = v[i] - p[i];",
        "// ---- Prebuild: the base of every shader pair",
        REPORT,
    )?;
    replace(
        &mut s,
        "// A pipeline Metal refused: when a colour",
        "// As prog_get: a plain pointer",
        HINT,
    )?;
    replace(
        &mut s,
        "// The pipelines of slice-merged passes (g_sm_plan)",
        "static NSString *warm_key(",
        DRAW,
    )?;
    Ok(s)
}

const COMPILER: &str = r#"_Static_assert(sizeof(pbase_key) == 896 && offsetof(pbase_key, va) == 152 &&
    FN_OFF_MASK == 63 && FN_SPEC_BZ == 64 && FN_SPEC_ROP == 128 && FN_OFF_SB == 16 &&
    MTLPixelFormatUnspecialized == 263 && MTLColorWriteMaskUnspecialized == 16 &&
    MTL4BlendStateUnspecialized == 2 && MTLBlendFactorUnspecialized == 19 &&
    MTLBlendOperationUnspecialized == 5, "Metal 4 render ABI");
static _Atomic int g_pso_whole = -1, g_spec_own;
typedef struct {
    dispatch_group_t __strong *done, *looked;
    id<MTLRenderPipelineState> __strong *ps, *found;
    NSError *__strong *error;
    int *compiled, *archived, *found_arch;
} feo_m4_job_fields;
feo_m4_job_fields feo_m4_job(PbaseBuild *job) {
    return (feo_m4_job_fields){&job->done, &job->looked, &job->ps, &job->found,
        &job->error, &job->compiled, &job->archived, &job->found_arch};
}
static int feo_m4_any_archive(void) { return g_arch4.count || g_arch4p.count; }
typedef struct { nvn_hmap *hot, *archive, *warm; } feo_m4_cache;
const struct {
    __typeof__(fn4_of_b_sb) *fn4;
    __typeof__(fn_dev_b_sb) *legacy_fn;
    __typeof__(dev_rps) *device;
    __typeof__(pso_desc_has_src1_mrt) *dual;
    __typeof__(fd_sparse_off_true) *sparse_off;
    __typeof__(sparse_stage_known_bad) *bad;
    __typeof__(sparse_stage_mark_bad) *mark;
    __typeof__(err_compiler_died) *died;
    __typeof__(pso4_compiler) *compiler;
    __typeof__(mtl4_desc_sparse_off_false) *fallback;
    __typeof__(sparse_desc_known_bad) *desc_bad;
    __typeof__(sparse_desc_mark_bad) *desc_mark;
    __typeof__(plain_rps) *plain;
    __typeof__(bp_now) *now;
    __typeof__(arch_lookup_sparse_ex) *lookup;
    __typeof__(arch_capturing) *capturing;
    __typeof__(arch_capture_sparse) *capture;
    __typeof__(feo_m4_any_archive) *any_archive;
    __typeof__(arch_note_new) *note_new;
    __typeof__(plain_spec) *specialize;
    feo_m4_cache cache;
    nvn_hmap *miss, *pending, *trimmed;
    os_unfair_lock *lock;
    _Atomic uint32_t *archive_n;
    _Atomic int *whole, *own;
    int *compact_enabled;
    _Atomic int *warm_running, *cap;
    int *pre_tool;
    _Atomic int *compacted, *bases, *bad_compact;
    _Atomic uint64_t *compact_ns, *legacy, *reused, *archived, *hits, *hit_ns, *misses, *miss_ns, *comp_ns, *built, *base_ns, *spec, *spec_ns;
} feo_m4_compiler = {
    fn4_of_b_sb, fn_dev_b_sb, dev_rps, pso_desc_has_src1_mrt, fd_sparse_off_true,
    sparse_stage_known_bad, sparse_stage_mark_bad, err_compiler_died, pso4_compiler,
    mtl4_desc_sparse_off_false, sparse_desc_known_bad, sparse_desc_mark_bad, plain_rps,
    bp_now, arch_lookup_sparse_ex, arch_capturing, arch_capture_sparse, feo_m4_any_archive, arch_note_new, plain_spec,
    { &g_pbase, &g_pbase_arch, &g_pbase_warm }, &g_pbase_miss, &g_pbase_pending, &g_pbase_trimmed, &g_pbase_lock,
    &g_pbase_arch_n, &g_pso_whole, &g_spec_own, &g_compact_enabled, &g_warm_running, &g_arch_cap, &g_pre_tool,
    &g_compacted, &g_compact_bases, &g_compact_bad, &g_compact_ns, &g_pb_legacy, &g_pb_reused,
    &g_pb_archived, &g_pt_hit_n, &g_pt_hit_ns, &g_pt_miss_n, &g_pt_miss_ns, &g_pt_comp_ns,
    &g_pb_built, &g_pb_base_ns, &g_pb_spec, &g_pt_spec_ns
};
extern void pso_col4(MTL4RenderPipelineColorAttachmentDescriptor *, MTLRenderPipelineColorAttachmentDescriptor *);
extern MTL4RenderPipelineDescriptor *pso_desc4_sb(MTLRenderPipelineDescriptor *, int, uint64_t, sb_pair);
extern MTL4RenderPipelineDescriptor *pso_desc4(MTLRenderPipelineDescriptor *, int, uint64_t);
extern int pso_whole_on(void);
extern int pso_whole_direct(MTLRenderPipelineDescriptor *);
extern void pbase_key_of_sb(MTLRenderPipelineDescriptor *, uint64_t, sb_pair, pbase_key *);
extern void pbase_key_of(MTLRenderPipelineDescriptor *, uint64_t, pbase_key *);
extern id<MTLRenderPipelineState> pso_build_dev_sb(MTLRenderPipelineDescriptor *, uint64_t, sb_pair, NSError **);
extern id<MTLRenderPipelineState> pso_build_dev(MTLRenderPipelineDescriptor *, uint64_t, NSError **);
extern MTL4RenderPipelineDescriptor *spec_desc(id, _Atomic int *);
extern int pso_desc_formats_valid(MTLRenderPipelineDescriptor *, int *, uint32_t *);
extern id<MTLRenderPipelineState> pso_build_ex_sb(MTLRenderPipelineDescriptor *, uint64_t, sb_pair, NSError **, int, int *);
extern id<MTLRenderPipelineState> pso_build_ex_a(MTLRenderPipelineDescriptor *, uint64_t, NSError **, int, int *);
extern id<MTLRenderPipelineState> pso_build_ex(MTLRenderPipelineDescriptor *, uint64_t, NSError **, int);
extern id<MTLRenderPipelineState> pso_build(MTLRenderPipelineDescriptor *, uint64_t, NSError **);
"#;

const KEYS: &str = r#"_Static_assert(sizeof(pso_key) == 424 && offsetof(pso_key, border) == 416 &&
    offsetof(pso_key, blend) == 72 && sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, sbx) == 24 &&
    NVN_RB_SBUFP == 6 && NVN_RB_UBOP == 12 && NVN_RESOURCE_STAGES == 7 &&
    DMSH_BLEND_ZERO_BITS == 2 && DMSH_BLEND_ROUND_BITS == 3, "Metal shader key ABI");
static int pool_mark_off(void);
static int g_sb_flip, g_pso_pred;
static int sb_fits_mode(void) { static int m = -1; if (m < 0) m = sw_mode("DM_NVN_SB_FITS", 1); return m; }
typedef struct {
    const char *name;
    const _Atomic uint32_t *live;
    const nvn_rbind *bindings;
    const void *inputs;
    int nb, nv, stage;
    uint32_t outputs;
    uint8_t sparse, pool, image_writes, tex_pool, depth_zero, blend_zero, early, pull, layer, typed;
} feo_m4_shader;
feo_m4_shader feo_m4_read_shader(__unsafe_unretained NvShader *s) {
    if (!s) return (feo_m4_shader){0};
    const nvn_refl *r = &s->rf;
    return (feo_m4_shader){s->key, r->sblen_fits ? &s->sb_live : NULL, r->b, r->v,
        r->nb, r->nv, s->stage, r->color_known ? r->color_mask : UINT32_MAX,
        !!r->sblen, !!r->pool, !!r->img_pool_rw, !!r->tex_pool, !!s->depth_zero, !!s->has_bz,
        !!s->early_read_only, !!s->has_pull, !!s->layer_out, !!s->u_name};
}
typedef struct {
    const uint8_t *map;
    const blend_st *blend;
    const va_st *attributes;
    const vs_st *streams;
    int nattr;
    uint32_t enabled, channels, coverage;
    uint8_t bias, indirect, depth, test, write, always, stencil, counting;
} feo_m4_raster;
feo_m4_raster feo_m4_read_raster(void) {
    return (feo_m4_raster){g_pso_lmap, S.blend, S.attr, S.stream, S.nattr, S.color.blend_en, S.chmask.mask, S.ms.a2c,
        g_pso_bc, g_pso_icb, g_pso_pred || R.rt.depth, S.ds.dt, S.ds.dw, S.ds.df == NVN_DEPTH_FUNC_ALWAYS,
        S.ds.st, g_vis_counting && g_vis_need};
}
typedef struct {
    void *fn;
    id<MTLComputePipelineState> __strong *pipeline;
    uint32_t *mask;
    uint8_t *wide;
    int8_t *failed;
} feo_m4_geometry;
feo_m4_geometry feo_m4_read_geometry(__unsafe_unretained NvShader *s) {
    return (feo_m4_geometry){(__bridge void *)s->fn, &s->geo_pso, &s->geo_pso_sb, &s->geo_pso_gwide, &s->geo_pso_failed};
}
static int feo_m4_pso_fits(void) { return sw_on(sb_fits_mode()); }
const struct {
    __typeof__(mtl_gpu_addr_len) *address;
    __typeof__(bz_word_for) *zero;
    __typeof__(rop_word_for) *round;
    __typeof__(feo_m4_pso_fits) *fits;
    __typeof__(dev_cps) *device;
    __typeof__(defer_obj_unref) *defer;
    __typeof__(atest_key) *alpha;
    __typeof__(lop_key) *logic;
    __typeof__(pool_mark_off) *mark_off;
    __typeof__(border_need) *border;
    const p_bind_buf (*ubo)[16], (*ssbo)[16];
    const _Atomic int *wide;
} feo_m4_keys = {mtl_gpu_addr_len, bz_word_for, rop_word_for, feo_m4_pso_fits, dev_cps, defer_obj_unref,
    atest_key, lop_key, pool_mark_off, border_need, S.ubo, S.ssbo, &g_gmem_need_radix};
extern int sbuf_sparse_need_sh(NvShader *, int);
extern uint64_t pso_off(const pso_key *, NvShader *, int);
extern int sb_fits_elig3(NvShader *, NvShader *, NvShader *);
extern uint8_t sb_checked_need3(NvShader *, NvShader *, NvShader *);
extern uint8_t sb_checked_need(NvShader *, NvShader *);
extern uint32_t sb_mask_for(NvShader *, uint8_t);
extern sb_pair sb_pair_of(const pso_key *, NvShader *, NvShader *);
extern uint32_t cps_sb_mask(NvShader *);
extern int cps_off(NvShader *, int, int, int);
extern id<MTLComputePipelineState> geo_pso_for(NvShader *, const char *, uint32_t, int);
extern int pso_early_read_only(NvShader *);
extern void pso_key_fill(pso_key *, NvShader *, NvShader *, const uint32_t *, uint32_t, uint32_t, uint32_t, int);
extern void pso_key_vbuf_bias(pso_key *, uint32_t);
"#;

const JOBS: &str = r#"_Static_assert(PSO_PEND_MAX == 384 && PSO_PEND_ACTIVE == 2 && PSO_PREDICT_BUDGET == 2 &&
    sizeof(g_pp[0]) == 496 && offsetof(__typeof__(g_pp[0]), used) == 440 &&
    offsetof(__typeof__(g_pp[0]), order) == 488 && QOS_CLASS_UTILITY == 0x11 &&
    QOS_CLASS_USER_INITIATED == 0x19, "Pending pipeline ABI");
static uint64_t g_pw_n[5], g_pw_ns[5];
static nvn_hmap g_demand_rec = {.klen = sizeof(pso_key)};
static nvn_hmap g_pso_hy = {.klen = sizeof(pso_key)}, g_pso_hy_evict = {.klen = sizeof(pso_key)};
static nvn_hmap g_pso_hy_warm = {.klen = sizeof(pso_key)}, g_pso_pull_fail = {.klen = sizeof(pso_key)};
static int g_pso_pull;
static _Atomic uint64_t g_hy_draws, g_hy_made, g_hy_none, g_hy_kicked, g_hy_ns;
static NSMutableSet<NSData *> *g_hy_kick_set;
static os_unfair_lock g_hy_lock = OS_UNFAIR_LOCK_INIT, g_sm_amp_lock = OS_UNFAIR_LOCK_INIT;
enum { SM_AMP_MAX = 128 };
static struct { pso_key k; id<MTLRenderPipelineState> ps; int done; } g_sm_amp[SM_AMP_MAX];
static int g_sm_amp_n;
const struct {
    void *slots;
    pthread_mutex_t *mu;
    pthread_cond_t *cv;
    __typeof__(pthread_cond_wait) *wait;
    _Atomic int *teardown;
    _Atomic uint64_t *kicked, *finished;
    uint64_t *taken, *stolen, *submit_mark, *serial;
    feo_m4_cache pipelines, hybrid;
    nvn_hmap *failed, *pull_failed, *demand;
    int *pull;
    _Atomic uint64_t *made, *none, *queued, *hy_ns;
    os_unfair_lock *hy_lock;
    NSMutableSet<NSData *> *__strong *kick_set;
    os_unfair_lock *amp_lock;
    void *amp;
    int *amp_n;
    const void *face, *amplified, *discard;
    uint64_t *bp_n, *bp_ns, *wait_n, *wait_ns;
    _Atomic uint64_t *pred_ns;
    __typeof__(pso_desc) *desc;
    __typeof__(pull_fn) *pull_fn;
    __typeof__(pull_conversion) *convert;
    __typeof__(pso_predict_rest) *predict;
} feo_m4_jobs = {
    g_pp, &g_pp_mu, &g_pp_cv, pthread_cond_wait, &g_gfx_teardown, &g_pp_kicked, &g_pp_done_n,
    &g_pp_taken, &g_pp_stolen, &g_pp_submit_mark, &g_sub_serial,
    {&g_pso, &g_pso_evict, &g_pso_warm}, {&g_pso_hy, &g_pso_hy_evict, &g_pso_hy_warm},
    &g_pso_fail, &g_pso_pull_fail, &g_demand_rec, &g_pso_pull, &g_hy_made, &g_hy_none, &g_hy_kicked, &g_hy_ns,
    &g_hy_lock, &g_hy_kick_set, &g_sm_amp_lock, g_sm_amp, &g_sm_amp_n, FSP_MARK, AMP_MARK, DISCARD_MARK,
    &g_bp_pso_n, &g_bp_pso_ns, g_pw_n, g_pw_ns, &g_pt_pred_ns, pso_desc, pull_fn, pull_conversion, pso_predict_rest
};
unsigned *feo_m4_budget(PsoPredictBudget *budget) { return budget ? &budget->admitted : NULL; }
extern void feo_m4_worker(int, uint32_t, MTLRenderPipelineDescriptor *, uint64_t, sb_pair);
void feo_m4_push(dispatch_queue_t q, int i, uint32_t gen, MTLRenderPipelineDescriptor *d, uint64_t off, sb_pair pair) {
    bg_async(q, ^{ @autoreleasepool { feo_m4_worker(i, gen, d, off, pair); } });
}
extern void feo_m4_amp_worker(int, int, MTLRenderPipelineDescriptor *, uint64_t, sb_pair, NvShader *, NvShader *);
void feo_m4_amplify(int i, int face, MTLRenderPipelineDescriptor *d, uint64_t off, sb_pair pair, NvShader *vs, NvShader *fs) {
    bg_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{ @autoreleasepool { feo_m4_amp_worker(i, face, d, off, pair, vs, fs); } });
}
void feo_m4_record(const pso_key *k, NvShader *vs, NvShader *fs, int merged) {
    pso_skey sk; char hex[sizeof sk * 2 + 1];
    pso_skey_from(k, vs, fs, merged, merged ? &g_pso_fz : NULL, &sk);
    pso_skey_hex(&sk, hex);
    pso_record("R\t%s\n", hex);
    pso_user_record("R\t%s\n", hex);
}
void feo_m4_trace(const pso_key *k, __unsafe_unretained NvShader *vs, __unsafe_unretained NvShader *fs, int hit) {
    if (hit < 0) PD("J pipeline source=predict key=%016llx vs=%s fs=%s depth=%u stencil=%u samples=%u", (unsigned long long)nvn_hm_hash(k, sizeof *k), vs->key, fs ? fs->key : "-", k->dfmt, k->sfmt, k->samples);
    else PD("J pipeline source=draw pass=%llu key=%016llx cache=%d vs=%s fs=%s depth=%u stencil=%u samples=%u", g_pass.serial,
            (unsigned long long)nvn_hm_hash(k, sizeof *k), hit, vs->key, fs ? fs->key : "-", k->dfmt, k->sfmt, k->samples);
}
extern int pso_predict_due(int);
extern dispatch_queue_t pp_bg_queue(void);
extern int pso_pend_find(const pso_key *);
extern int pso_pend_slot(const pso_key *, int, uint32_t *);
extern void pso_pend_start(int, uint32_t, MTLRenderPipelineDescriptor *, uint64_t, dispatch_queue_t);
extern int pso_pend_kick_d(const pso_key *, MTLRenderPipelineDescriptor *, int, PsoPredictBudget *);
extern int pso_pend_kick(const pso_key *, NvShader *, NvShader *, PsoPredictBudget *);
extern int pso_pend_kick_next(const pso_key *, NvShader *, NvShader *);
extern void demand_record(const pso_key *, NvShader *, NvShader *);
extern int pso_pend_demand_d(const pso_key *, MTLRenderPipelineDescriptor *, NvShader *);
extern int pso_pend_demand(const pso_key *, NvShader *, NvShader *);
extern id<MTLRenderPipelineState> pso_pend_take_a(const pso_key *, int *);
extern id<MTLRenderPipelineState> pso_pend_take(const pso_key *);
extern int pso_pend_try_a(const pso_key *, id<MTLRenderPipelineState> *, int *);
extern int pso_pend_try(const pso_key *, id<MTLRenderPipelineState> *);
extern int hybrid_on(void);
extern MTLRenderPipelineDescriptor *pso_desc_pull(const pso_key *, NvShader *, NvShader *);
extern void hy_base_kick_sb(MTLRenderPipelineDescriptor *, uint64_t, sb_pair);
extern id<MTLRenderPipelineState> hybrid_get(const pso_key *, NvShader *, NvShader *);
extern id<MTLRenderPipelineState> pull_pso(const pso_key *, NvShader *, NvShader *);
extern id<MTLRenderPipelineState> sm_amp_get(const pso_key *, NvShader *, NvShader *);
"#;

const REPORT: &str = r#"    static uint64_t last[15];
    uint64_t extra[18] = {0};
    memcpy(extra, g_pw_n, sizeof g_pw_n);
    memcpy(extra + 5, g_pw_ns, sizeof g_pw_ns);
    extra[10] = g_cps_arch; extra[11] = g_cps_run; extra[12] = g_cps_built;
    extra[13] = g_cps_look_ns; extra[14] = g_cps_build_ns;
    extra[15] = g_bc_draws; extra[16] = g_bc_skipped_fs; extra[17] = g_bc_loaded;
    extern void feo_m4_report(char *, size_t, const uint64_t *, uint64_t *, const uint64_t *, uint64_t *);
    feo_m4_report(o, n, v, p, extra, last);
}

"#;

const HINT: &str = r#"extern const char *feo_m4_hint(NvShader *, const uint32_t *, char *, size_t);
static const char *pso_fout_hint(NvShader *fs, const uint32_t cfmt[8], char *b, size_t n) {
    return feo_m4_hint(fs, cfmt, b, n);
}
"#;
const DRAW: &str = r#"typedef struct {
    __unsafe_unretained NvShader *vs, *fs;
    __unsafe_unretained id<MTLFunction> fragment;
    const uint32_t *colors;
    const uint8_t *map;
    uint32_t depth, stencil, samples;
    int discard, amplify;
} feo_m4_draw_state;
extern void *feo_m4_draw(const feo_m4_draw_state *, int, uint32_t);
static void *pso_get_(__unsafe_unretained NvProg *pr, int pm_override, uint32_t vbuf_bias) {
    g_pso_pull = 0;
    if (!pr->sh[0]) { RED_ONCE(13, "program has no vertex shader (or it is not mapped)"); return NULL; }
    feo_m4_draw_state state = {pr->sh[0], pr->sh[1], g_pso_fsfn, g_pass.cfmt, g_pso_lmap,
        g_pass.dfmt, g_pass.sfmt, g_pass.samples, S.rast_discard, g_pso_amp};
    return feo_m4_draw(&state, pm_override, vbuf_bias);
}
"#;
