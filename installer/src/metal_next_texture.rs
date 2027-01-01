// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the Metal ownership boundaries and synchronization in the renderer.
//! Copy ordering, sparse mapping plans and the swizzle kernel ABI live in Rust.

use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    copies(src)?;
    storage(src)?;
    pressure(src)?;
    Ok(())
}

fn copies(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void up_diag(void);\nstatic void up_flush(void) {",
        "    up_owner_check(\"up_flush\");",
        r#"static void feo_tex_barrier(id<MTL4ComputeCommandEncoder> b) {
    [b barrierAfterEncoderStages:MTLStageBlit beforeEncoderStages:MTLStageBlit visibilityOptions:MTL4VisibilityOptionDevice];
}
static void feo_tex_add(NSMutableSet *targets, id tex) { [targets addObject:tex]; }
const struct {
    typeof(&feo_tex_barrier) barrier;
    typeof(&enc_b_copy_texture_buffer) read;
    typeof(&enc_b_copy_buffer_texture) write;
    typeof(&enc_b_copy_texture) copy;
    typeof(&feo_tex_add) add;
} feo_tex_copies = {feo_tex_barrier, enc_b_copy_texture_buffer, enc_b_copy_buffer_texture, enc_b_copy_texture, feo_tex_add};
extern void feo_tex_blits(id, const up_blit *, size_t);
extern void feo_tex_targets(NSMutableSet *, const up_blit *, size_t);
static void up_diag(void);
static void up_flush(void) {
"#,
    )?;
    splice(
        src,
        "        id<MTLTexture> from = nil;\n        for (int i = 0; i < g_nup_blits;",
        "    if (b) { m4_end_local(b); g_up_ce = nil; }",
        r#"        feo_tex_blits(b, g_up_blits, g_nup_blits);
    }
"#,
    )?;
    splice(
        src,
        "    NSMutableSet *targets = [NSMutableSet setWithArray:g_up_texs];",
        "    NSArray *dsts = targets.allObjects;",
        r#"    NSMutableSet *targets = [NSMutableSet setWithArray:g_up_texs];
    feo_tex_targets(targets, g_up_blits, g_nup_blits);
"#,
    )
}

fn storage(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "// Whether what the GPU writes into the texture belongs in its storage.",
        "// Storage stored into in the command buffer",
        r#"_Static_assert(offsetof(tex_t, pool) == 96 && offsetof(pool_t, flags) == 4 && NVN_MEMORY_POOL_FLAGS_CPU_UNCACHED == 2 &&
    NVN_TEXTURE_TARGET_BUFFER == 10 && NVN_TEXTURE_TARGET_1D_ARRAY == 3 && MTLPixelFormatStencil8 == 253 && MTLTextureType3D == 7,
    "Texture storage eligibility ABI");
extern int feo_tex_target(const tex_t *), feo_tex_host(const tex_t *, id<MTLTexture>);
static int gsb_target(const tex_t *t) { return feo_tex_target(t); }
static int gsb_host_ok(const tex_t *t, id<MTLTexture> mt) { return feo_tex_host(t, mt); }
"#,
    )?;
    splice(
        src,
        "static int gsb_is_temp(uint64_t tex_va,",
        "    os_unfair_lock_lock(&g_mu);",
        r#"int feo_tex_temp(uint64_t addr, uint64_t len) {
"#,
    )?;
    splice(
        src,
        "static int gsb_temp_dst(uint64_t tex_va,",
        "    uint64_t f = defer_fence_now();",
        r#"int feo_tex_mapping(uintptr_t a, uintptr_t b, uint64_t *base, uint64_t *gpu) {
"#,
    )?;
    splice(
        src,
        "        id<MTLBuffer> cached = (__bridge id<MTLBuffer>)hit->buf;",
        "    os_unfair_lock_unlock(&g_gsb_tmp_mu);",
        r#"        *gpu = ((__bridge id<MTLBuffer>)hit->buf).gpuAddress;
        *base = hit->a;
    }
"#,
    )?;
    splice(
        src,
        "    uint64_t gpu = (uint64_t)a <= tex_va ?",
        "    os_unfair_lock_lock(&g_gsb_tmp_mu);",
        r#"    *gpu = buf.gpuAddress;
    *base = a;
"#,
    )?;
    splice(
        src,
        "    *gpu_out = gpu; *dst_off_out = dst_off;",
        "    if (!already_noted) gsb_hold(t->mem, t->L.size);",
        r#"    return 1;
}
typedef struct {
    __autoreleasing id<MTL4ComputeCommandEncoder> *ce;
    __unsafe_unretained id<MTLComputePipelineState> pipeline;
    uint64_t source, pitch, image;
    __unsafe_unretained id<MTLBuffer> edges;
    uint64_t ranges[3];
} feo_tex_write;
_Static_assert(sizeof(feo_tex_write) == 72 && offsetof(feo_tex_write, ranges) == 48, "Texture swizzle ABI");
extern int feo_tex_store(const feo_tex_write *, const tex_t *, const gsb_geo *, unsigned, int, int);
void *feo_tex_arena(size_t size, uint64_t *gpu) {
    id<MTLBuffer> b;
    size_t offset = arena_alloc(size, &b);
    *gpu = b.gpuAddress + offset;
    return (uint8_t *)b.contents + offset;
}
id<MTL4ComputeCommandEncoder> feo_tex_encoder(__autoreleasing id<MTL4ComputeCommandEncoder> *ce) {
    return *ce = dispatch_enc();
}
int feo_tex_pages(const void *pool, uint64_t a, uint64_t n, uint64_t *out) { return sp_pages_gpu(pool, a, n, out, 1); }
void feo_tex_written(const tex_t *t) { g_wr_epoch++; g_mdx_epoch++; sbw_note((uintptr_t)t->mem, t->L.size, SBW_GPU); }
void feo_tex_missed(const tex_t *t, unsigned level) { gsb_missed(t, level, "a sparse texture's storage the store cannot address"); }
static void gsb_swz_one(id<MTL4ComputeCommandEncoder> *ce, id<MTLComputePipelineState> ps, const tex_t *t,
        const gsb_geo *g, unsigned n, uint64_t src, size_t pitch, size_t img, int already_noted) {
    if (!ps) return;
    int sparse = t->pool && nvn_sparse_pool(t->pool);
    __unsafe_unretained id o = tex_get(t->serial);
    NvPkg *pk = [o isKindOfClass:[NvPkg class]] ? o : nil;
    feo_tex_write w = {ce, ps, src, pitch, img, nil, {0}};
    __attribute__((objc_precise_lifetime)) id<MTLBuffer> eb = pkg_edges_gpu(pk, t, w.ranges, w.ranges + 1, w.ranges + 2);
    w.edges = eb;
    if (!feo_tex_store(&w, t, g, n, already_noted, sparse)) return;
"#,
    )
}

fn pressure(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static const uint64_t CRIT_DRAIN_MIN_BYTES =",
        "static uint64_t pkg_evict_idle(",
        "",
    )?;
    splice(
        src,
        "static void mem_trim_reclaim(",
        "    sys_mem_t m = sys_mem(); char snap_s[40];",
        r#"static uint64_t feo_tex_clock(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
static void feo_tex_census(void) {
    dispatch_async(mp_census_queue(), ^{
        res_top("[mem] memory pressure");
        mem_census("[mem] memory pressure");
        atomic_store_explicit(&g_mp_census_busy, 0, memory_order_release);
    });
}
static own_dead_stats feo_tex_dead(int critical) {
    return sw_on(tu_mode()) ? tu_pass_pressure(critical) : (own_dead_stats){0};
}
static uint64_t feo_tex_deferred(uint64_t fence, uint64_t ws, int budget, uint64_t *wait, uint64_t *bytes) {
    pthread_mutex_lock(&g_deferred_mu);
    uint64_t count = g_deferred.count;
    if (fence && (!budget || res_budget_pressure(res_alloc_bytes_total(), ws) >= 3)) {
        uint64_t done = atomic_load_explicit(&g_done, memory_order_acquire);
        for (NvDeferredRelease *d in g_deferred) {
            if (d->fence > done && d->fence <= fence) {
                if (d->fence > *wait) *wait = d->fence;
                if (!d->keep_resident && [d->object conformsToProtocol:@protocol(MTLResource)]) *bytes += res_bytes(d->object);
            }
        }
    }
    pthread_mutex_unlock(&g_deferred_mu);
    return count;
}
static void feo_tex_wait(uint64_t fence, uint64_t ns) {
    if (on_sub_thread()) rec_publish();
    (void)mtl_wait_at(fence, ns, WS_DIAG);
}
const struct {
    const uint32_t *now; uint32_t *last; int *level; uint32_t *sweep;
    uint64_t *census_ns; _Atomic int *busy; const _Atomic uint64_t *done; const uint64_t *serial; const _Atomic uint64_t *fence;
    typeof(&res_alloc_bytes_total) total; typeof(&feo_tex_clock) clock; typeof(&feo_tex_census) census;
    typeof(&feo_tex_dead) targets; typeof(&spare_trim) spare;
    typeof(&movie_trim) movie, patches; typeof(&pkg_evict_idle) evict;
    typeof(&geo_big_trim) scratch, snapshots[3]; typeof(&pso_cache_pressure_trim) pipelines;
    typeof(&res_commit) commit; typeof(&feo_tex_deferred) deferred; typeof(&feo_tex_wait) wait;
} feo_tex_pressure = {
    &g_tu_now, &g_budget_trim_last, &g_budget_trim_lv, &g_sweep_last, &g_mp_census_ns, &g_mp_census_busy, &g_done, &g_sub_serial, &g_fence,
    res_alloc_bytes_total, feo_tex_clock, feo_tex_census, feo_tex_dead, spare_trim, movie_trim, wt_trim,
    pkg_evict_idle, geo_big_trim, {ubq_trim, b2tq_trim, sbq_trim}, pso_cache_pressure_trim, res_commit, feo_tex_deferred, feo_tex_wait
};
typedef struct {
    uint64_t t0, d0, d1, rb, sb, eb, gb, ub;
    own_dead_stats tu_st;
    unsigned rn, sn, en, gn, un; uint32_t idle_ds; int lv, from_budget;
} feo_trim_report;
_Static_assert(sizeof(feo_tex_pressure) == 25 * sizeof(void *) && sizeof(feo_trim_report) == 120 &&
    offsetof(feo_trim_report, rn) == 88 && offsetof(own_dead_stats, bytes) == 16 && BUDGET_TRIM_CRIT_DS == 10, "Texture trim ABI");
extern int feo_tex_trim(int, uint64_t, feo_trim_report *);
static void mem_trim(void) {
    if (atomic_load(&g_gfx_teardown)) return;
    int request = atomic_exchange(&g_mp_want, 0);
    feo_trim_report r;
    if (!feo_tex_trim(request, g_dev.recommendedMaxWorkingSetSize, &r)) return;
    atomic_fetch_add(&g_mp_trims, 1);
    atomic_fetch_add(&g_mp_freed, r.rb + r.sb + r.eb + r.gb + r.ub + r.tu_st.bytes);
"#,
    )?;
    splice(
        src,
        "         from_budget ? (lv == 2 ?",
        "         (unsigned long long)m.free,",
        r#"         r.from_budget ? (r.lv == 2 ? "residency budget critical" : "residency budget") : (r.lv == 2 ? "critical" : "warn"),
         r.rn, (unsigned long long)(r.rb >> 20), r.tu_st.n, (unsigned long long)(r.tu_st.bytes >> 20), r.sn, (unsigned long long)(r.sb >> 20),
         r.idle_ds / 10, r.en, (unsigned long long)(r.eb >> 20), g_evict_why[0], g_evict_why[1], g_evict_why[2], g_evict_why[3], g_evict_why[4],
         r.gn, (unsigned long long)(r.gb >> 20), r.un, (unsigned long long)(r.ub >> 20), (unsigned long)(r.d0 > r.d1 ? r.d0 - r.d1 : 0),
         (unsigned long)r.d1, (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - r.t0) / 1e6,
"#,
    )
}
