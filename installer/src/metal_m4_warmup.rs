// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Connect the prewarm workers to the Rust cache and archive implementation.

pub(crate) fn apply(source: &str) -> Result<String, String> {
    let mut source = source.to_owned();
    let mut replace = |from: &str, until: &str, value: &str| -> Result<(), String> {
        let start = source
            .find(from)
            .ok_or_else(|| format!("Missing prewarm anchor {from}"))?;
        let length = source[start..]
            .find(until)
            .ok_or_else(|| format!("Missing prewarm anchor {until}"))?;
        source.replace_range(start..start + length, value);
        Ok(())
    };
    replace(
        "static nvn_hmap g_warm_seen =",
        "// Persistent key cache",
        INDEX,
    )?;
    replace(
        "static os_unfair_lock g_warm_rec_lock",
        "static int warm_hash_dir_msl(",
        RECORD,
    )?;
    replace(
        "static NSMutableArray<WarmKeyRec *> *warm_keys_load(",
        "// Key a list's warm_keys.bin",
        CACHE,
    )?;
    replace(
        "static id<MTL4Archive> warm_keys_lookup_pair(",
        "static void warm_load_begin(",
        VERIFY,
    )?;
    replace(
        "@interface WarmLater :",
        "static int warm_compute_offs(",
        CAPTURE,
    )?;
    replace(
        "static NSArray<NSString *> *warm_filter_paths(",
        "// Release unspecialized base pipelines",
        "extern NSArray<NSString *> *warm_filter_paths(NSArray<NSString *> *, NSString *, int, int *);\n",
    )?;
    replace(
        "static int prepare_workers(void) {",
        "// Compile-only prewarm task order",
        "extern int prepare_workers(void);\n",
    )?;
    replace(
        "static void warm_prog_begin(",
        "static void warm_prepare(",
        PROGRESS,
    )?;
    replace(
        "static NSArray<NSString *> *warm_paths(",
        "// The prewarm lists' pipelines",
        PATHS,
    )?;
    replace(
        "    MLOG(\"pipeline prewarm done: shaders",
        "    // All warm tasks have joined",
        "    feo_warm_finish_log(&g_warm_state, g_warm_t0, compile_only, g_comp4 != nil, g_arch_bundles.count || g_arch_cap);\n",
    )?;
    replace(
        "    uint64_t t0 = bp_now(), built0 = g_pb_built, arch0 = g_pb_archived;\n    dispatch_group_t g = feo_warm_launch",
        "    arch_flush_wait();",
        "    warm_prog_t prog;\n    feo_warm_prog_begin(&g_warm_state, &prog, lines, threads);\n    warm_run(tasks, &prog, 1);\n",
    )?;
    replace(
        "    MLOG(\"pipeline prebuild: the prewarm lists'",
        "    return lines;",
        "    feo_warm_prog_end(&g_warm_state, &prog, 0, front_progress, 1);\n",
    )?;
    replace(
        "static void warm_task(WarmTask *t) {",
        "static void warm_finish(void) {",
        TASKS,
    )?;
    replace(
        "static int warm_hash_dir_msl(",
        "static NSString *warm_keys_path(",
        FINGERPRINT,
    )?;
    replace(
        "static void warm_keys_rec_hash(",
        "extern int feo_warm_verify(",
        "extern void warm_keys_rec_hash(uint8_t *, const uint8_t *, NSArray<NSData *> *);\n",
    )?;
    Ok(source)
}

const INDEX: &str = r#"static nvn_hmap g_warm_seen = {.klen = sizeof(uint64_t)};
static os_unfair_lock g_warm_seen_lock = OS_UNFAIR_LOCK_INIT;
extern int feo_warm_claim(nvn_hmap *, os_unfair_lock *, uint64_t);
static int warm_claim_key(uint64_t k) { return feo_warm_claim(&g_warm_seen, &g_warm_seen_lock, k); }
typedef struct {
    const nvn_hmap *primary, *canonical;
    const void *tag;
    _Atomic int *(*compatibility)(ArchCompat *, pthread_mutex_t **);
    const int *compact;
    int (*takes)(id<MTL4Archive>);
    void (*mark)(id<MTL4Archive>);
    id<MTL4Archive> (*find)(MTL4PipelineDescriptor *, uint64_t *, uint64_t *);
    uint64_t (*key)(MTL4PipelineDescriptor *);
    MTL4PipelineDescriptor *(*fallback)(MTL4PipelineDescriptor *);
    int (*prepare)(MTL4PipelineDescriptor *, id<MTLFunction> __strong *);
    _Atomic uint64_t *asks;
    void (*verified)(ArchCompat *);
    NSArray *__strong *bundles, *__strong *run, *__strong *pairs;
    id<MTLComputePipelineState> (*bundle_compute)(MTL4ComputePipelineDescriptor *);
    id (*lookup)(MTL4PipelineDescriptor *, int, int *);
} feo_warm_archives;
static _Atomic int *feo_warm_compatibility(ArchCompat *c, pthread_mutex_t **lock) {
    if (lock) *lock = &c->probe;
    return &c->state;
}
static const feo_warm_archives g_warm_archives = {
    &g_arch_ix, &g_arch_ix3, &g_arch_compat_tag, feo_warm_compatibility, &g_compact_enabled,
    arch_compact_takes, arch_used, arch_index_find_ex, arch_key, mtl4_desc_sparse_off_false,
    arch_prep_desc, &g_arch_asks, arch_compat_mark_ok, &g_arch_bundles, &g_arch4, &g_arch4p,
    bundle_compute_unindexed, arch_lookup
};
extern int feo_warm_index(const feo_warm_archives *, MTL4PipelineDescriptor *, int, int *, uint64_t *, uint64_t *, int, MTL4PipelineDescriptor **);
static int arch_index_has_ex(MTL4PipelineDescriptor *d, int plain, int *compact, uint64_t *k2, uint64_t *k3) {
    return feo_warm_index(&g_warm_archives, d, plain, compact, k2, k3, 0, NULL);
}
static int arch_index_has_sparse_ex(MTL4PipelineDescriptor *d, int plain, int *compact, uint64_t *k2, uint64_t *k3, MTL4PipelineDescriptor **fb) {
    return feo_warm_index(&g_warm_archives, d, plain, compact, k2, k3, 1, fb);
}
static int arch_index_has(MTL4PipelineDescriptor *d, int plain, int *compact, uint64_t *key) {
    uint64_t a, b;
    int found = arch_index_has_ex(d, plain, compact, &a, &b);
    if (key) *key = a ? a : b;
    return found;
}
static int arch_index_has_sparse(MTL4PipelineDescriptor *d, int plain, int *compact, uint64_t *key, MTL4PipelineDescriptor **fb) {
    uint64_t a, b;
    int found = arch_index_has_sparse_ex(d, plain, compact, &a, &b, fb);
    if (key) *key = a ? a : b;
    return found;
}
"#;

const RECORD: &str = r#"static os_unfair_lock g_warm_rec_lock = OS_UNFAIR_LOCK_INIT;
static int g_warm_rec_on;
static nvn_hmap g_warm_rec_seen = {.klen = sizeof(warm_key_pair_t)};
static NSMutableData *g_warm_rec_keys, *g_warm_rec_na_text;
static uint32_t g_warm_rec_na_rps, g_warm_rec_na_cps, g_warm_rec_na_lines;
static _Atomic uint32_t g_warm_rec_uncacheable, g_warm_rec_uncaptured;
typedef struct {
    os_unfair_lock *lock;
    int *active;
    nvn_hmap *seen;
    NSMutableData *__strong *keys, *__strong *text;
    uint32_t *lines, *render, *compute;
    _Atomic uint32_t *invalid, *uncaptured;
} feo_warm_recording;
static const feo_warm_recording g_warm_recording = {
    &g_warm_rec_lock, &g_warm_rec_on, &g_warm_rec_seen, &g_warm_rec_keys, &g_warm_rec_na_text,
    &g_warm_rec_na_lines, &g_warm_rec_na_rps, &g_warm_rec_na_cps, &g_warm_rec_uncacheable, &g_warm_rec_uncaptured
};
extern void feo_warm_rec_begin(const feo_warm_recording *);
extern NSData *feo_warm_rec_finish(const feo_warm_recording *, uint32_t *, uint32_t *, NSData **, uint32_t *, uint32_t *, uint32_t *);
extern void feo_warm_rec_key(const feo_warm_recording *, uint64_t, uint64_t);
extern void feo_warm_rec_text(const feo_warm_recording *, NSString *, int);
static void warm_rec_begin(void) { feo_warm_rec_begin(&g_warm_recording); }
static NSData *warm_rec_finish(uint32_t *bad, uint32_t *lost, NSData **text, uint32_t *lines, uint32_t *render, uint32_t *compute) {
    return feo_warm_rec_finish(&g_warm_recording, bad, lost, text, lines, render, compute);
}
static void warm_rec_note_uncacheable(void) { atomic_fetch_add_explicit(&g_warm_rec_uncacheable, 1, memory_order_relaxed); }
static void warm_rec_note_key(uint64_t a, uint64_t b) { feo_warm_rec_key(&g_warm_recording, a, b); }
static void warm_rec_note_non_arch_line(NSString *s, int kind) { feo_warm_rec_text(&g_warm_recording, s, kind); }
"#;

// Read individual ivars under ARC. The Rust side owns the on-disk framing
// and never assumes an Objective-C object layout or a stable class size.
const CACHE: &str = r#"typedef struct {
    uint8_t env[32], file[32];
    uint32_t lines, rps, cps, mps, fz, stale, hits, count, bytes;
} feo_warm_header;
static void feo_warm_append(NSMutableArray *out, const feo_warm_header *h, NSData *keys, NSData *text) {
    WarmKeyRec *r = [WarmKeyRec new];
    memcpy(r->env_hash, h->env, 32); memcpy(r->file_hash, h->file, 32);
    r->lines = h->lines; r->rps = h->rps; r->cps = h->cps; r->mps = h->mps;
    r->skip_fz = h->fz; r->skip_stale = h->stale; r->arch_hits = h->hits;
    r->n_keys = h->count; r->non_arch_bytes = h->bytes; r->keys = keys; r->non_arch_text = text;
    [out addObject:r];
}
static void feo_warm_read(WarmKeyRec *r, feo_warm_header *h, NSData **keys, NSData **text) {
    memcpy(h->env, r->env_hash, 32); memcpy(h->file, r->file_hash, 32);
    h->lines = r->lines; h->rps = r->rps; h->cps = r->cps; h->mps = r->mps;
    h->fz = r->skip_fz; h->stale = r->skip_stale; h->hits = r->arch_hits;
    h->count = r->n_keys; *keys = r->keys; *text = r->non_arch_text;
}
extern NSMutableArray *feo_warm_keys_load(NSString *, void (*)(NSMutableArray *, const feo_warm_header *, NSData *, NSData *));
extern void feo_warm_keys_save(NSString *, NSArray *, void (*)(WarmKeyRec *, feo_warm_header *, NSData **, NSData **));
static NSMutableArray<WarmKeyRec *> *warm_keys_load(void) {
    return feo_warm_keys_load(warm_keys_path(), feo_warm_append);
}
static void warm_keys_save(NSArray<WarmKeyRec *> *records) {
    feo_warm_keys_save(warm_keys_path(), records, feo_warm_read);
}
"#;

const VERIFY: &str = r#"extern int feo_warm_verify(const feo_warm_archives *, NSData *, uint32_t, uint32_t);
static int warm_keys_verify_hit(WarmKeyRec *r) {
    return r && feo_warm_verify(&g_warm_archives, r->keys, r->n_keys, r->lines);
}
"#;

const CAPTURE: &str = r#"typedef struct {
    MTL4PipelineDescriptor *descriptor; NSString *context;
    uint64_t ids[3]; int count, kind, vertex, compact, done;
} feo_warm_job;
@interface WarmLater : NSObject { @public feo_warm_job job; } @end
@implementation WarmLater @end
static feo_warm_job *feo_warm_unpack(WarmLater *wl) { return &wl->job; }
static NSMutableArray<WarmLater *> *g_warm_later;
static _Atomic int g_warm_defer_on;
typedef struct {
    NSMutableArray<WarmLater *> *__strong *later;
    pthread_mutex_t *mutex; pthread_cond_t *changed;
    const int *busy_count; int capacity;
    feo_warm_job *(*unpack)(WarmLater *);
    __typeof__(&fn_ids) ids;
    __typeof__(&fn_busy) busy;
    __typeof__(&fn_wait_ms) wait_ms;
    __typeof__(&arch_capture_sparse_try) render;
    __typeof__(&arch_capture_cs_sparse_try) compute;
    uint64_t (*now)(void);
    _Atomic long *done;
    _Atomic int *stop, *teardown, *defer, *compile_only, *capped, *budget_stop;
    _Atomic int *failed, *compacted, *compact_bases, *compact_bad;
    _Atomic uint32_t *uncaptured;
    _Atomic uint64_t *compact_ns, *compiled, *hits, *shaders, *rps, *cps, *mps, *skip_fz, *skip_stale;
    _Atomic uint64_t *built, *archived, *reused, *spec, *legacy, *base_ns, *comp_ns;
    _Atomic uint64_t *cps_built, *cps_arch, *cps_run, *cps_build_ns, *cps_look_ns, *mtk_built, *mtk_dev, *mtk_arch;
    const int *compact_enabled; _Atomic int *spec_owner;
} feo_warm_state;
static const feo_warm_state g_warm_state = {
    &g_warm_later, &g_fn_mu, &g_fn_cv, &g_fn_nbusy, FN_BUSY_MAX, feo_warm_unpack,
    fn_ids, fn_busy, fn_wait_ms, arch_capture_sparse_try, arch_capture_cs_sparse_try, bp_now,
    &g_warm_done, &g_warm_stop, &g_gfx_teardown, &g_warm_defer_on, &g_warm_compile_only, &g_warm_capped, &g_warm_budget_stop,
    &g_pre_warm_failed, &g_compacted, &g_compact_bases, &g_compact_bad, &g_warm_rec_uncaptured,
    &g_compact_ns, &g_warm_compiled, &g_warm_arch_hits, &g_warm_shaders, &g_warm_rps, &g_warm_cps, &g_warm_mps, &g_warm_skip_fz, &g_warm_skip_stale,
    &g_pb_built, &g_pb_archived, &g_pb_reused, &g_pb_spec, &g_pb_legacy, &g_pb_base_ns, &g_pt_comp_ns,
    &g_cps_built, &g_cps_arch, &g_cps_run, &g_cps_build_ns, &g_cps_look_ns, &g_mtk_built, &g_mtk_dev, &g_mtk_arch,
    &g_compact_enabled, &g_spec_own
};
extern void feo_warm_capture(const feo_warm_state *, int, MTL4PipelineDescriptor *, int, int, NSString *, int, int);
extern void feo_warm_finish_log(const feo_warm_state *, uint64_t, int, int, int);
extern int feo_warm_defer_run(const feo_warm_state *, int);
static void warm_compile_capture_ex(int kind, MTL4PipelineDescriptor *d, int vd, int compact, NSString *ctx, int defer, int done) {
    feo_warm_capture(&g_warm_state, kind, d, vd, compact, ctx, defer, done);
}
static void warm_compile_capture(int kind, MTL4PipelineDescriptor *d, int vd, int compact, NSString *ctx, int defer) {
    warm_compile_capture_ex(kind, d, vd, compact, ctx, defer, 1);
}
"#;

const PROGRESS: &str = r#"extern void feo_warm_prog_begin(const feo_warm_state *, warm_prog_t *, long, int);
extern void feo_warm_prog_end(const feo_warm_state *, const warm_prog_t *, long, __typeof__(&front_progress), int);
extern void feo_warm_launch(const feo_warm_state *, NSArray *, warm_prog_t *, int,
    int (*)(void), int (*)(int), void (*)(void *, size_t), __typeof__(&front_progress), long);
static void warm_prog_begin(warm_prog_t *p, long total) { feo_warm_prog_begin(&g_warm_state, p, total, -1); }
static void warm_prog_end(const warm_prog_t *p, long cached) { feo_warm_prog_end(&g_warm_state, p, cached, front_progress, 0); }
static int feo_warm_deferred(int wait) { return feo_warm_defer_run(&g_warm_state, wait); }
static void feo_warm_run(void *ctx, size_t i) { warm_task(((__bridge NSArray *)ctx)[i]); }
static void warm_run(NSArray *tasks, warm_prog_t *prog, int offline) {
    feo_warm_launch(&g_warm_state, tasks, prog, offline, warm_budget_exceeded, feo_warm_deferred, feo_warm_run, front_progress, QOS_CLASS_USER_INITIATED);
}
static void warm_prepare_run(NSArray<WarmTask *> *tasks, warm_prog_t *prog) {
    warm_run(atomic_load_explicit(&g_warm_compile_only, memory_order_relaxed) ? warm_order(tasks) : tasks, prog, 0);
}
"#;

const PATHS: &str = r#"extern NSArray *feo_warm_paths(const char *, int, NSString *(*)(void), NSString *(*)(void), NSString *(*)(void));
static NSArray<NSString *> *warm_paths(const char *e) {
    return feo_warm_paths(e, g_pre_tool, pso_manifest_seed_path, pso_manifest_downloaded_path, pso_user_path);
}
"#;

const TASKS: &str = r#"_Static_assert(sizeof(pso_key) == 424 && offsetof(pso_key, sb_checked) == 417 &&
    offsetof(pso_key, lmap) == 328 && offsetof(pso_key, fsfn) == 336 && offsetof(pso_skey, k) == 88, "warmup pipeline key");
typedef struct {
    __unsafe_unretained id function;
    const char *key;
    int stage, mesh, no_task, reads_prim_id;
} feo_warm_shader;
static feo_warm_shader feo_warm_info(NvShader *s) {
    if (!s) return (feo_warm_shader){0};
    return (feo_warm_shader){s->fn, s->key, s->stage, s->mesh_kind, s->mesh_notask, s->rf.reads_prim_id};
}
static void feo_warm_publish(WarmTask *t, NvShader *vs, NvShader *fs, NvShader *ts, NSString *ck,
    id<MTLFunction> fn, const pso_key *key, id pipeline, int archived, int pull, int off) {
    WarmItem *item = [WarmItem new];
    item->kind = t->kind; item->object = pipeline; item->archived = archived;
    if (key) {
        item->pso = *key; item->vs = vs; item->fs = fs; item->ts = ts;
        item->vs_key = ck; item->fs_key = t->fkey; item->ts_key = t->tkey;
        item->fsfn = fn; item->pull = pull;
    } else { item->shader = vs; item->key = t->key; item->off = off; }
    warm_enqueue(item);
}
static int feo_warm_check(NvShader *ts, NvShader *vs, NvShader *fs) {
    return !sw_on(sb_fits_mode()) && sb_fits_elig3(ts, vs, fs);
}
static id<MTLFunction> feo_warm_specialize(const pso_skey *row, NvShader *fs) {
    uint32_t cls;
    if (!pso_fz_valid(row) || row->fz_desc.kind != 1 || !fs || pso_cls_cfmt(row->k.cfmt, fs, &cls)) return nil;
    int fx[32];
    for (int i = 0; i < 32; ++i) fx[i] = row->fz_desc.fx[i];
    return bf_fn(fs, fx, row->fz_desc.fbmask, row->k.lmap);
}
typedef struct {
    const feo_warm_state *state;
    const feo_warm_archives *archives;
    const feo_warm_recording *recording;
    int (*claim)(uint64_t); int (*exceeded)(void);
    __typeof__(&warm_shader_z) load;
    __typeof__(&feo_warm_info) shader;
    __typeof__(&feo_warm_publish) publish;
    __typeof__(&shcache_key) cache_key;
    __typeof__(&warm_compute_offs) offsets;
    int (*skip_mark)(void);
    __typeof__(&fn4_of_b) function;
    __typeof__(&fd_host_fc) host_constants;
    __typeof__(&cps_new_b_a) compute;
    __typeof__(&feo_warm_check) checked;
    __typeof__(&pso_key_keeps_src1_mrt) dual;
    __typeof__(&pso_key_drop_mrt_for_dual) drop_mrt;
    __typeof__(&pso_desc) describe;
    __typeof__(&pso_desc_formats_valid) valid;
    __typeof__(&pso_off) offset;
    __typeof__(&mtk_nop_fragment) nop;
    __typeof__(&mtk_desc4) describe_mesh;
    __typeof__(&mtk_build) build_mesh;
    __typeof__(&feo_warm_specialize) specialize;
    __typeof__(&pull_conversion) pull;
    __typeof__(&pso_desc_pull) describe_pull;
    __typeof__(&pso_desc_has_src1_mrt) has_src1;
    __typeof__(&pso_whole_direct) whole;
    __typeof__(&pso_desc4) describe4;
    __typeof__(&pso_build_ex_a) build;
} feo_warm_ops;
static const feo_warm_ops g_warm_ops = {
    &g_warm_state, &g_warm_archives, &g_warm_recording, warm_claim_key, warm_budget_exceeded,
    warm_shader_z, feo_warm_info, feo_warm_publish, shcache_key, warm_compute_offs, pool_mark_skip_mode,
    fn4_of_b, fd_host_fc, cps_new_b_a, feo_warm_check, pso_key_keeps_src1_mrt, pso_key_drop_mrt_for_dual,
    pso_desc, pso_desc_formats_valid, pso_off, mtk_nop_fragment, mtk_desc4, mtk_build, feo_warm_specialize,
    pull_conversion, pso_desc_pull, pso_desc_has_src1_mrt, pso_whole_direct, pso_desc4, pso_build_ex_a
};
typedef struct {
    __unsafe_unretained id owner, key, vertex, fragment, task, rows, face, whole;
    int kind, zero; uint32_t generation;
    int compile, defer, tool, compiler;
} feo_warm_task_args;
extern void feo_warm_task(const feo_warm_ops *, const feo_warm_task_args *);
static void warm_task(WarmTask *t) {
    feo_warm_task(&g_warm_ops, &(feo_warm_task_args){
        t, t->key, t->vkey, t->fkey, t->tkey, t->rs, PSO_FACE, PSO_WHOLE, t->kind,
        atomic_load(&g_depth_zero), atomic_load(&g_depth_dev_gen),
        g_comp4 && g_arch_cap && (g_pre_tool || atomic_load_explicit(&g_warm_compile_only, memory_order_relaxed)),
        atomic_load_explicit(&g_warm_defer_on, memory_order_relaxed), g_pre_tool, g_comp4 != nil
    });
}
"#;

const FINGERPRINT: &str = r#"static int pool_mark_skip_mode(void);
_Static_assert(sizeof(CC_SHA256_CTX) == 26 * sizeof(uint32_t), "CommonCrypto SHA256 context");
static NSString *feo_warm_sibling(MslSibLib *s) { return s->msl_dir; }
extern int feo_warm_env(uint8_t *, const char *, const uint64_t *, const void *, size_t, NSString *, NSString *,
    NSString *, NSDictionary *, NSString *, NSArray *, NSString *(*)(MslSibLib *));
static int warm_keys_env_hash(uint8_t out[32]) {
    live_configure();
    if (g_live_shaders || !g_msl_dir.length) return 0;
    uint64_t flags[] = {atomic_load(&g_depth_zero), rop_f16_need(), mwa_on(), hybrid_on(),
        pool_mark_skip_mode() != 0, bc_sw_mode(), pso_whole_on()};
    size_t len = 0;
    const void *clamp = host_msl_bytes("bias_clamp", &len);
    return feo_warm_env(out, DMSH_CHAIN, flags, clamp, len, g_dev.architecture.name, arch_os_build(),
        g_shmap_path, g_shmap, g_msl_dir, g_sib_libs, feo_warm_sibling);
}
"#;
