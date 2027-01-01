//! Storage, mirror and clear planning for Metal attachments. Retained objects,
//! autorelease pools, resource locks and encoder operations stay in the driver.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static ds_cc_ent g_ds_cc[",
        "static inline void ds_cc_sync(",
        r#"extern void *feo_cc_find(void *, int, uint32_t *, const void *, int);
static ds_cc_ent g_ds_cc[DS_CC_MAX]; static uint32_t g_ds_cc_next; static uint64_t g_ds_cc_seen_gen;
_Static_assert(sizeof g_ds_cc == 640 && offsetof(ds_cc_ent, d_dw) == 24, "Depth clear ABI");
"#,
    )?;
    splice(
        src,
        "static ds_cc_ent *ds_cc_find(",
        "// Clean-clear tracking for private, unaliased, 1-mip",
        r#"static ds_cc_ent *ds_cc_find(id<MTLTexture> t, int create) {
    ds_cc_sync();
    return feo_cc_find(g_ds_cc, 0, &g_ds_cc_next, (__bridge const void *)t, create);
}
static void ds_cc_inv(id t0) {
    if (!t0) return;
    ds_cc_sync();
    id<MTLTexture> t = t0;
    while (t.parentTexture) t = t.parentTexture;
    ds_cc_ent *e = feo_cc_find(g_ds_cc, 0, &g_ds_cc_next, (__bridge const void *)t, 0);
    if (e) e->d_ok = e->s_ok = 0;
}
"#,
    )?;
    splice(
        src,
        "static inline int col_cc_eq(",
        "static inline void col_cc_sync(",
        r#"static inline int col_cc_eq(MTLClearColor a, MTLClearColor b) {
    _Static_assert(sizeof a == 4 * sizeof(double), "Packed clear color");
    return memcmp(&a, &b, sizeof a) == 0;
}
static col_cc_ent g_col_cc[COL_CC_MAX]; static uint32_t g_col_cc_next; static uint64_t g_col_cc_seen_gen;
_Static_assert(sizeof g_col_cc == 3072 && offsetof(col_cc_ent, ok) == 40, "Color clear ABI");
"#,
    )?;
    splice(
        src,
        "static col_cc_ent *col_cc_find(",
        "static int g_rp_whole;",
        r#"static col_cc_ent *col_cc_find(id<MTLTexture> t, int create) {
    col_cc_sync();
    return feo_cc_find(g_col_cc, 1, &g_col_cc_next, (__bridge const void *)t, create);
}
static void col_cc_inv(id t0) {
    if (!t0) return;
    col_cc_sync();
    id<MTLTexture> t = t0;
    while (t.parentTexture) t = t.parentTexture;
    col_cc_ent *e = feo_cc_find(g_col_cc, 1, &g_col_cc_next, (__bridge const void *)t, 0);
    if (e) e->ok = 0;
}
static void col_cc_inv_all(void) {
    col_cc_sync();
    for (int i = 0; i < COL_CC_MAX; i++) g_col_cc[i].ok = 0;
}
"#,
    )?;
    splice(
        src,
        "static uint64_t g_gsbh_gen;",
        "// A store's place in the storage:",
        r#"typedef struct { uint64_t lo, hi; } feo_storage_span;
static uint64_t g_gsbh_gen; static feo_storage_span *g_gsbh; static int g_gsbh_n, g_gsbh_cap;
extern int feo_gsb_hold(feo_storage_span *, int, int, uint64_t, uint64_t, feo_storage_span *(*)(void));
extern int feo_gsb_held(const feo_storage_span *, int, uint64_t, uint64_t);
static feo_storage_span *gsb_grow(void) {
    g_gsbh_cap = g_gsbh_cap ? 2 * g_gsbh_cap : 64;
    return g_gsbh = realloc_or_die(g_gsbh, (size_t)g_gsbh_cap * sizeof *g_gsbh, "gsb_hold");
}
static void gsb_hold(const void *mem, uint64_t size) {
    if (!size) return;
    if (g_gsbh_gen != g_cbgen + 1) { g_gsbh_gen = g_cbgen + 1; g_gsbh_n = 0; }
    g_gsbh_n = feo_gsb_hold(g_gsbh, g_gsbh_n, g_gsbh_cap, (uintptr_t)mem, size, gsb_grow);
}
static int gsb_held(const void *mem, uint64_t size) {
    if (!size || g_gsbh_gen != g_cbgen + 1 || !g_gsbh_n) return 0;
    return feo_gsb_held(g_gsbh, g_gsbh_n, (uintptr_t)mem, size);
}
"#,
    )?;
    splice(
        src,
        "static int gsb_geom(",
        "static void gsb_missed(",
        r#"typedef struct { uint64_t lo, hi; uint32_t y, rows; } feo_gsb_band;
_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, serial) == 120 && sizeof(NVNcopyRegion) == 24 &&
    NVN_TEXTURE_TARGET_2D == 1 && NVN_TEXTURE_TARGET_3D == 2 && NVN_TEXTURE_FLAGS_LINEAR == 0x10 &&
    sizeof(gsb_geo) == 88 && offsetof(gsb_geo, tx) == 68 && sizeof(feo_gsb_band) == 24, "Storage geometry ABI");
extern int feo_gsb_geom(const tex_t *, unsigned, unsigned, unsigned, const NVNcopyRegion *, gsb_geo *);
extern int feo_gsb_bands(uint64_t, const gsb_geo *, unsigned, feo_gsb_band *);
static inline int gsb_geom(const tex_t *t, unsigned level, unsigned slice, unsigned n, const NVNcopyRegion *r, gsb_geo *g) {
    return feo_gsb_geom(t, level, slice, n, r, g);
}
"#,
    )?;
    splice(
        src,
        "static void gsb_tmp_drain(void) {",
        "        os_unfair_lock_unlock(&g_gsb_tmp_mu);",
        r#"_Static_assert(sizeof(gsb_tmp_ent) == 40 && offsetof(gsb_tmp_ent, buf) == 32, "Temporary mapping ABI");
extern int feo_gsb_retire(gsb_tmp_ent *, int *, uint64_t, void **);
extern void feo_gsb_drop(gsb_tmp_ent *, int, uintptr_t, uintptr_t);
extern const gsb_tmp_ent *feo_gsb_reuse(gsb_tmp_ent *, int, uintptr_t, uintptr_t, uint64_t);
static void gsb_tmp_drain(void) {
    uint64_t done = atomic_load_explicit(&g_done, memory_order_acquire);
    for (;;) {
        void *drop[64];
        os_unfair_lock_lock(&g_gsb_tmp_mu);
        int ndrop = feo_gsb_retire(g_gsb_tmp, &g_gsb_tmp_n, done, drop);
"#,
    )?;
    splice(
        src,
        "static void gsb_tmp_drop_range(uintptr_t lo, uintptr_t hi) {",
        "static int gsb_is_temp(",
        r#"static void gsb_tmp_drop_range(uintptr_t lo, uintptr_t hi) {
    if (hi <= lo) return;
    os_unfair_lock_lock(&g_gsb_tmp_mu);
    feo_gsb_drop(g_gsb_tmp, g_gsb_tmp_n, lo, hi);
    os_unfair_lock_unlock(&g_gsb_tmp_mu);
}
"#,
    )?;
    splice(
        src,
        "    for (int i = 0; i < g_gsb_tmp_n; i++) {",
        "    id<MTLBuffer> buf = pool_buf(a, b);",
        r#"    const gsb_tmp_ent *hit = feo_gsb_reuse(g_gsb_tmp, g_gsb_tmp_n, a, b, f);
    if (hit) {
        id<MTLBuffer> cached = (__bridge id<MTLBuffer>)hit->buf;
        *gpu_out = cached.gpuAddress + (hit->a <= tex_va ? tex_va - hit->a : 0);
        *dst_off_out = hit->a <= tex_va ? 0 : tex_va - hit->a;
    }
    os_unfair_lock_unlock(&g_gsb_tmp_mu);
    if (hit) return 1;
"#,
    )?;
    splice(
        src,
        "        uint64_t slo = 0, shi = t->L.size;",
        "            if (!emitted) return;",
        r#"        feo_gsb_band bands[10];
        int count = feo_gsb_bands(t->L.size, g, n, bands);
        uint64_t slo = bands[0].lo, shi = bands[0].hi;
        if (count && gsb_is_temp(va, slo, shi)) {
            if (!already_noted) { g_wr_epoch++; g_mdx_epoch++; sbw_note(va, t->L.size, SBW_GPU); }
            int emitted = 0;
            for (int i = 1; i <= count; i++) {
                feo_gsb_band band = bands[i];
                gsb_geo bg = *g; bg.by0 = band.y; bg.rows = band.rows;
                uint64_t bpg = 0, bdoff = 0;
                if (!gsb_temp_dst(va, band.lo, band.hi, &bpg, &bdoff) && !mtl_gpu_addr(va, t->L.size, &pb, &po, &bpg)) continue;
                gsb_swz_emit(ce, ps, t, &bg, 1, src, (uint64_t)(band.y - g->by0) * pitch, pitch, img, bpg, bdoff, 0, 0, eb, e0n, e1s, e1n);
                emitted = 1;
            }
"#,
    )?;
    mirrors(src)?;
    clears(src)
}

fn mirrors(src: &mut String) -> Result<()> {
    splice(
        src,
        "typedef struct { gsb_geo g; size_t pitch, img, need;",
        "// Drain all deferred render-target writebacks",
        r#"typedef struct { gsb_geo g; size_t pitch, img, off, bytes; int end, idx, shift, ok; } rtmd_plan;
_Static_assert(RTMD_MAX == 256 && RTMD_STAGING_CAP == 8388608 && sizeof(rtmd_ent) == 168 &&
    offsetof(rtmd_ent, lo) == 152 && sizeof(rtmd_plan) == 136 && offsetof(rtmd_plan, end) == 120, "Mirror ABI");
static rtmd_ent g_rtmd[RTMD_MAX];
static uint64_t g_rtmd_env_lo = UINT64_MAX, g_rtmd_env_hi = 0;
extern int feo_rtmd_hits(const rtmd_ent *, int, feo_storage_span, feo_storage_span);
extern int feo_rtmd_overlap(const rtmd_ent *, int, const tex_t *, int);
extern int feo_rtmd_merge(rtmd_ent *, int *, rtmd_ent *, void (*)(void *));
extern int feo_rtmd_plan(const rtmd_ent *, int, rtmd_plan *, int (*)(const rtmd_ent *, gsb_geo *, int *));
static int rtmd_hits_range(uint64_t lo, uint64_t hi) {
    return feo_rtmd_hits(g_rtmd, g_nrtmd, (feo_storage_span){g_rtmd_env_lo, g_rtmd_env_hi}, (feo_storage_span){lo, hi});
}
static int rtmd_overlaps_tex(const tex_t *t) { return feo_rtmd_overlap(g_rtmd, g_nrtmd, t, 0); }
static int rtmd_overlaps_alias(const tex_t *t) { return feo_rtmd_overlap(g_rtmd, g_nrtmd, t, 1); }
static void rtmd_release(void *obj) { CFBridgingRelease(obj); }
static int rtmd_prepare(const rtmd_ent *m, gsb_geo *g, int *shift) {
    id<MTLTexture> mt = (__bridge id<MTLTexture>)m->tex;
    if (!gsb_target(&m->t)) return 0;
    if (!gsb_host_ok(&m->t, mt) || m->level >= mt.mipmapLevelCount)
        gsb_missed(&m->t, m->level, "the host texture does not hold its bytes");
    else if (gsb_geom(&m->t, m->level, m->slice, m->n, NULL, g) || (16 % g->bpb))
        gsb_missed(&m->t, m->level, "a region or layout the store does not take");
    else if (g->d3 || m->slice + m->n <= mt.arrayLength * (mt.textureType == MTLTextureTypeCube || mt.textureType == MTLTextureTypeCubeArray ? 6 : 1)) {
        *shift = rb_copy_shift(&m->t, mt);
        return 1;
    }
    return 0;
}
"#,
    )?;
    splice(
        src,
        "    int valid[RTMD_MAX], nv = 0;",
        "    for (int i = 0; i < n; i++) CFBridgingRelease(tmp[i].tex);",
        r#"    int nv = feo_rtmd_plan(tmp, n, plan, rtmd_prepare);
    id<MTLComputePipelineState> ps = nv ? gsb_swz_pso() : nil;
    for (int s = 0; s < nv; s = plan[s].end) {
        int e = plan[s].end;
        if (!plan[s].bytes || !gsb_st_ensure(plan[s].bytes)) {
            for (int k = s; k < e; k++) {
                rtmd_ent *m = &tmp[plan[k].idx];
                gsb_missed(&m->t, m->level, "no staging buffer");
            }
            continue;
        }
        id<MTL4ComputeCommandEncoder> be = blit();
        for (int k = s; k < e; k++) {
            rtmd_plan *p = &plan[k];
            rtmd_ent *m = &tmp[p->idx];
            id<MTLTexture> mt = (__bridge id<MTLTexture>)m->tex;
            const gsb_geo *g = &p->g;
            for (unsigned z = 0; z < m->n; z++)
                enc_b_copy_texture_buffer(be, mt, g->d3 ? 0 : m->slice + z, m->level,
                    MTLOriginMake(g->tx, g->ty, g->d3 ? m->slice + z : 0), MTLSizeMake(g->tw, g->tth, 1),
                    g_gsb_st, p->off + (size_t)z * p->img + (g->xb0 & 15u), p->pitch, p->img);
        }
        for (int k = s; k < e; k++) {
            rtmd_plan *p = &plan[k];
            if (!p->shift) continue;
            uint64_t addr = g_gsb_st.gpuAddress + p->off + (p->g.xb0 & 15u);
            p->ok = rb_swap_gpu(addr, p->pitch, p->img, addr, p->pitch, p->img,
                p->g.xb1 - p->g.xb0, p->g.rows, tmp[p->idx].n, p->shift);
        }
        id<MTL4ComputeCommandEncoder> ce = nil;
        for (int k = s; k < e; k++) {
            rtmd_plan *p = &plan[k];
            rtmd_ent *m = &tmp[p->idx];
            if (p->ok) gsb_swz_one(&ce, ps, &m->t, &p->g, m->n, g_gsb_st.gpuAddress + p->off, p->pitch, p->img, 1);
        }
    }
"#,
    )?;
    splice(
        src,
        "        int need_drain = 0, covered = 0;",
        "        if (lo < g_rtmd_env_lo)",
        r#"        rtmd_ent item = {t, tex, lv, sl, cnt, lo, hi};
        int action = feo_rtmd_merge(g_rtmd, &g_nrtmd, &item, rtmd_release);
        if (action > 0) { CFBridgingRelease(tex); continue; }
        if (action < 0) rt_mirror_drain();
        g_rtmd[g_nrtmd++] = item;
"#,
    )
}

fn clears(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void bare_dims(NSUInteger *w, NSUInteger *h);\nstatic void *rp_begin_ex_(int clear_only) {",
        "static void *rp_begin_ex_(int clear_only) {",
        r#"static void bare_dims(NSUInteger *w, NSUInteger *h);
typedef int (*feo_area_scan)(NSUInteger, NSUInteger, NSUInteger *, NSUInteger *);
extern int feo_cc_extent(const ds_cc_ent *, uint32_t, double, uint32_t, NSUInteger, NSUInteger, feo_area_scan, NSUInteger *);
static void cc_extent(MTL4RenderPassDescriptor *pd, const ds_cc_ent *cache, uint32_t mask, NSUInteger w, NSUInteger h, feo_area_scan scan) {
    int cd = (mask & AD_MASK_DEPTH) && pd.depthAttachment.loadAction == MTLLoadActionClear;
    int cs = (mask & AD_MASK_STENCIL) && pd.stencilAttachment.loadAction == MTLLoadActionClear;
    NSUInteger area[2];
    if (feo_cc_extent(cache, cd | (cs << 1), cd ? pd.depthAttachment.clearDepth : 0,
        cs ? pd.stencilAttachment.clearStencil : 0, w, h, scan, area)) {
        pd.renderTargetWidth = g_rp_aw = area[0];
        pd.renderTargetHeight = g_rp_ah = area[1];
    }
}
"#,
    )?;
    splice(
        src,
        "        if (!has_col_cl && cc_e && pw * ph >= (1u << 22)) {",
        "    // Render-pass area shrinking:",
        r#"        if (!has_col_cl && cc_e && pw * ph >= (1u << 22))
            cc_extent(pd, cc_e, att_mask, pw, ph, NULL);
    }
"#,
    )?;
    splice(
        src,
        "        NSUInteger min_w = 0, min_h = 0;\n        int cd =",
        "    // Defer clean-clear state updates",
        r#"        if (rpa_ok) cc_extent(pd, cc_e, att_mask, pw, ph, rpa_scan);
    }
"#,
    )
}
