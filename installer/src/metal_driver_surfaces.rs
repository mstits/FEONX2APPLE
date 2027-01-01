//! NVN storage, movie and WriteTexels adapters. Keep ARC ownership,
//! resource lookup and logging on the renderer side of the boundary.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void cpu_tex_drop_pool(const void *pool);",
        "static void ua_drop_pool(",
        r#"extern void cpu_tex_drop_pool(const void *);
extern void gws_drop_pool(const pool_t *);
extern void gws_drop_range(uintptr_t, uintptr_t);
extern void movie_tex_reinit(const tex_t *);
extern void movie_tex_retire(const tex_t *);
extern void movie_tex_drop_pool(const void *);
"#,
    )?;
    splice(
        src,
        "// Whether a linear texture's storage holds its content",
        "// Linear textures (LINEAR) in a CPU-visible pool:",
        r#"extern int gws_owned(uintptr_t, uintptr_t);
extern int linear_gpu_may_write(const tex_t *);
extern int linear_storage_ok(const tex_t *);
"#,
    )?;
    // Public NVN CPU fixtures inspect the live table and span list under
    // the same locks as the engine. Keep an unboxed read-only projection.
    splice(
        src,
        "// CPU-written block-linear textures (WriteTexels):",
        "// A pool's zero-copy buffer,",
        r#"typedef struct { nvn_hmap live, retired, unc; } cpu_pool;
typedef struct { uintptr_t lo, hi; uint64_t stamp, seen; const void *rg; int taken; } gws_span;
_Static_assert(sizeof(tex_t) == 128 && __builtin_offsetof(tex_t, has_layout) == 44 &&
    __builtin_offsetof(tex_t, L) == 48 && __builtin_offsetof(tex_t, mem) == 88 &&
    __builtin_offsetof(tex_t, pool) == 96 && __builtin_offsetof(tex_t, serial) == 120 &&
    __builtin_offsetof(pool_t, flags) == 4 && __builtin_offsetof(pool_t, size) == 16 &&
    sizeof(gws_span) == 48 && sizeof(cpu_pool) == 96 && sizeof(os_unfair_lock) == 4 &&
    MTL_REWRITE_UPLOADED == 0 && MTL_REWRITE_GPU == 1 && MTL_REWRITE_GPU_NOW == 2 &&
    MTL_REWRITE_ZERO == 3 && MTL_REWRITE_PENDING == 4, "Unexpected texture storage ABI");
os_unfair_lock g_cpu_tex_mu = OS_UNFAIR_LOCK_INIT;
pthread_mutex_t g_gws_mu = PTHREAD_MUTEX_INITIALIZER;
extern _Atomic uint64_t g_gws_clear_gen;
extern nvn_hmap g_cpu_pools;
extern _Atomic uint64_t g_cpu_pool_bits[64];
extern unsigned g_cpu_tex_n;
extern cpu_pool *cpu_pool_get(const void *, int);
extern const gws_span *feo_surface_spans(size_t *);
extern void gws_set(uintptr_t, uintptr_t);
extern size_t gws_find(uintptr_t);
static inline size_t feo_span_count(void) { size_t n; feo_surface_spans(&n); return n; }
#define g_gws feo_surface_spans(NULL)
#define g_ngws feo_span_count()
"#,
    )?;
    splice(
        src,
        "static void gws_drop_range(uintptr_t lo, uintptr_t hi) {",
        "// The GPU owns the texture's content:",
        "",
    )?;
    splice(
        src,
        "void mtl_tex_cpu_written(const tex_t *t) {",
        "// WriteTexels wrote a linear texture's storage",
        r#"extern int tex_cpu_written(const tex_t *);
extern int tex_from_storage(const tex_t *);
extern int tex_unc(const tex_t *);
extern int tex_storage_ok(const tex_t *, int);
extern int tex_storage_readable(const tex_t *);
extern int tex_cpu_content(const tex_t *);
extern void cpu_unc_take(const tex_t *);
extern void feo_surface_retire(const tex_t *);
static int alias_shared(const tex_t *t);
int feo_surface_alias(const tex_t *t) { return alias_shared(t); }
int feo_surface_resolved(uint64_t s) { return tex_get(s) != nil; }
void feo_surface_wait(const tex_t *t) { mtl_gpu_write_wait_tex(t); }
int feo_surface_any(const tex_t *t) { return mem_any(t->mem, t->L.size); }
void feo_surface_log(const tex_t *t, int unc) {
    if (unc < 0) {
        static int n; if (n++ < 16) MLOG("CPU-written texture ser=%llu %ux%ux%u format %#x target %d levels %u: uploaded / re-uploaded like a swizzled texture", (unsigned long long)t->serial, t->d.width, t->d.height, t->d.depth, t->d.format, t->d.target, t->d.levels);
        return;
    }
    static uint64_t n[2]; if (n[unc]++ < 4) MLOG("texture written by the CPU before its first use ser=%llu %ux%ux%u format %#x%s pool flags %#x: uploaded from its storage, re-uploaded when it changes (%llu so far)",
        (unsigned long long)t->serial, t->d.width, t->d.height, t->d.depth, t->d.format, unc ? " (uncompressed, in storage the GPU has not written)" : "", t->pool->flags, (unsigned long long)n[unc]);
}
"#,
    )?;
    splice(
        src,
        "static void cpu_unc_drop(void) {",
        "// in_storage (may be NULL):",
        r#"extern unsigned feo_surface_collect(void);
void feo_surface_promote(uint64_t s, int fmt) {
    __unsafe_unretained id o = tex_get(s);
    if ([o isKindOfClass:[NvPkg class]]) {
        NvPkg *pk = o;
        if (atomic_load_explicit(&pk->wt_gen, memory_order_acquire) != pk->wt_flushed) wt_flush_one_pkg(pk);
        atomic_store_explicit(&pk->wt_ok, 0, memory_order_release);
        id<MTLTexture> mt = pkg_tex_for_fmt(pk, fmt, 0, 1);
        if (mt) tex_put(s, mt);
    }
}
static void cpu_unc_drop(void) {
    unsigned n = feo_surface_collect();
    if (n) { static int nl; if (nl++ < 8) MLOG("storage the GPU writes: %u uncompressed textures taken from it are GPU textures from now on", n); }
}
"#,
    )?;
    splice(
        src,
        "    image_desc_del_locked(t->serial);\n    os_unfair_lock_lock(&g_cpu_tex_mu);",
        "    os_unfair_lock_unlock(&g_smu);",
        "    image_desc_del_locked(t->serial);\n    feo_surface_retire(t);\n",
    )?;
    splice(
        src,
        "// One level of a 2D colour image, single-sample or 4-sample,",
        "// Whether this GPU lays the pair out",
        "extern int pair_shape(const tex_t *);\nextern int pair_of(const nvn_texdesc *, const nvn_texdesc *);\n",
    )?;
    movies(src)?;
    patches(src)
}

fn movies(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void movie_kept_flush(void);",
        "static void movie_trim(int all);",
        "extern void movie_kept_flush(void);\n",
    )?;
    splice(
        src,
        "static pthread_mutex_t g_movie_mu =",
        "    if (a == b) return 1;\n    if (rgb3_comp_bytes",
        r#"pthread_mutex_t g_movie_mu = PTHREAD_MUTEX_INITIALIZER;
extern _Atomic unsigned g_movie_live_n;
static _Atomic uint64_t g_movie_gen;
static uint64_t g_movie_trim_last;
extern int g_nmovie_kept;
extern nvn_hmap g_movie_pools;
extern uint64_t g_movie_kept[8];
extern void movie_kept_add(uint64_t);
int feo_movie_compat(uint32_t a, uint32_t b) {
"#,
    )?;
    splice(
        src,
        "static nvn_hmap *movie_pool_get(",
        "    if (!mv) return;\n    @autoreleasepool",
        r#"typedef struct { uint64_t s[1 + MOVIE_ALIAS_MAX]; int n, epoch; } movie_notes_t;
_Static_assert(sizeof(movie_notes_t) == 80 && sizeof(movie_tex_t) == 216 &&
    __builtin_offsetof(movie_tex_t, aliases) == 88 && __builtin_offsetof(movie_tex_t, slots) == 152 &&
    __builtin_offsetof(movie_tex_t, latest) == 208, "Unexpected movie slot ABI");
extern movie_tex_t *movie_lookup_locked(const tex_t *);
extern int movie_match_locked(const movie_tex_t *, const tex_t *);
extern movie_notes_t movie_notes_take_locked(const movie_tex_t *);
extern void movie_notes_emit(const movie_notes_t *);
extern movie_tex_t *feo_movie_prepare(const tex_t *, unsigned, movie_tex_t **);
extern int feo_movie_snapshot(const tex_t *, uint64_t *, uint64_t *, uint64_t *);
extern int feo_movie_trim(uint64_t, uint64_t, int, void **);
extern void feo_movie_copy(void *, const void *, size_t, size_t, size_t, size_t, size_t, int);
extern int feo_movie_read(void *, const void *, size_t, size_t, size_t, size_t, const NVNcopyRegion *);
int feo_movie_idle(void *slot) {
    NvMovieSlot *s = (__bridge NvMovieSlot *)slot;
    return !s->writing && atomic_load_explicit(&s->in_flight, memory_order_acquire) == 0;
}
void movie_free_detached(movie_tex_t *mv) {
"#,
    )?;
    splice(
        src,
        "static void movie_tex_reinit(const tex_t *t) {",
        "static void movie_trim(int all) {",
        "",
    )?;
    splice(
        src,
        "    for (uint32_t p = 0; p < g_movie_pools.cap",
        "    pthread_mutex_unlock(&g_movie_mu);",
        "    nd = feo_movie_trim(now, g_spare_idle_ns, all, drops);\n",
    )?;
    splice(
        src,
        "    nvn_hmap *pm = movie_pool_get(t->pool, 1);",
        "    for (int i = 0; i < mv->nslots; i++) {",
        r#"    movie_tex_t *mv = feo_movie_prepare(t, (unsigned)bpb, &old_mv);
    if (!mv) MDIE("mtl_tex_movie_write: out of memory");
"#,
    )?;
    splice(
        src,
        "    movie_free_detached(old_mv);",
        "    if (!picked) {",
        "    movie_free_detached(old_mv);\n",
    )?;
    splice(
        src,
        "    uint8_t *dst = picked->buf.contents;",
        "    picked->w = (uint32_t)w;",
        "    feo_movie_copy(picked->buf.contents, src, dst_row, cap, src_row, wb, h, picked->w > (uint32_t)w || picked->h > (uint32_t)h);\n",
    )?;
    splice(
        src,
        "    movie_tex_t *mv = movie_lookup_locked(t);\n    if (movie_match_locked(mv, t)) {\n        matched = 1; cur_gen",
        "    pthread_mutex_unlock(&g_movie_mu);",
        "    movie_tex_t *mv;\n    matched = feo_movie_snapshot(t, &cur_gen, &owner_ser, &up_ser);\n",
    )?;
    splice(
        src,
        "    size_t x0 = (size_t)r->xoffset * (size_t)s->bpb,",
        "// Direct linear sub-region staging",
        "    return feo_movie_read(dst, s->buf.contents, s->row, s->cap, row, s->bpb, r);\n}\n",
    )
}

fn patches(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int wt_pkg_eligible(",
        "static void wt_patch_release(",
        r#"typedef struct { size_t bytes, rows, depth, align, pitch, image, total; } feo_wt_layout;
typedef struct { const void *tex; uint16_t lv, sl, tx0, ty0, tx1, ty1, z0, z1; } wt_box;
_Static_assert(sizeof(wt_patch_t) == 88 && __builtin_offsetof(wt_patch_t, flight) == 84 &&
    sizeof(wt_box) == 24 && sizeof(feo_wt_layout) == 56 && sizeof(NVNcopyRegion) == 24 &&
    WT_WAVE_MAX == 256 && WT_PATCH_MAX == (1u << 20), "Unexpected partial write ABI");
extern int feo_wt_kind(const tex_t *);
extern int feo_wt_plan(const tex_t *, unsigned, const NVNcopyRegion *, int, int, int, feo_wt_layout *);
extern void feo_wt_copy(const feo_wt_layout *, uint8_t *, const uint8_t *, size_t, size_t);
extern int wt_bl_check_or_write(uint8_t *, size_t, const tex_t *, unsigned, unsigned, const NVNcopyRegion *, const uint8_t *, size_t, size_t, int, int, int);
extern size_t feo_wt_append(wt_patch_t **, size_t *, size_t *, const wt_patch_t *, int, unsigned);
extern size_t feo_wt_take(wt_patch_t *, size_t *, const void *, wt_patch_t **);
extern int feo_wt_wave(wt_box *, int *, const wt_patch_t *, const void *);
static int wt_pkg_eligible(const NvPkg *pk, const tex_t *t) {
    return pk && pk->tex && !pk->tex.parentTexture && !pk->sparse && !pk->ps && !pk->view && !pk->movie_gen && feo_wt_kind(t);
}
"#,
    )?;
    splice(
        src,
        "// Validate that every slice of region r fits in t's block-linear layout",
        "int mtl_tex_write_subregion(",
        "",
    )?;
    splice(
        src,
        "    if ((t->d.flags & (NVN_TEXTURE_FLAGS_LINEAR | NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET)) || t->d.samples > 1 || rb_packed_shift(t->d.format) || rgb3_comp_bytes(t->d.format) || fmt_depth(t->d.format)) return 0;",
        "    @autoreleasepool {\n    NvPkg *pk = pkg_shared(t);",
        r#"    feo_wt_layout plan;
    if (!feo_wt_plan(t, level, r, bw, bh, bpb, &plan)) return 0;
    size_t total = plan.total, align = plan.align;
"#,
    )?;
    splice(
        src,
        "    uint8_t *dst = (uint8_t *)slab->buf.contents + off;\n    for (int z = 0; z < nz; z++)",
        "    // Synchronously update guest storage",
        "    feo_wt_copy(&plan, (uint8_t *)slab->buf.contents + off, src, row, img);\n",
    )?;
    splice(
        src,
        "    size_t add = is3d ? 1 : (size_t)nz;",
        "    pthread_mutex_lock(&g_wt_mu);",
        "",
    )?;
    splice(
        src,
        "    if (g_nwt_patches + add > g_cwt_patches) {",
        "    uint64_t gen = atomic_fetch_add_explicit(&pk->wt_gen",
        "",
    )?;
    splice(
        src,
        "    if (is3d) {\n        g_wt_patches[g_nwt_patches++]",
        "    atomic_store_explicit(&g_wt_pending, 1,",
        r#"    wt_patch_t patch = { .slab = (__bridge void *)slab, .pkg = (__bridge void *)pk,
        .off = off, .row = plan.pitch, .img = plan.image, .gen = gen, .own_gen = own_gen,
        .x = r->xoffset, .y = r->yoffset, .z = r->zoffset, .w = r->width, .h = r->height,
        .d = (uint32_t)plan.depth, .level = (uint16_t)level };
    size_t add = feo_wt_append(&g_wt_patches, &g_nwt_patches, &g_cwt_patches, &patch, is3d, layer0);
    if (!add) MDIE("WriteTexels patch queue: out of memory");
"#,
    )?;
    splice(
        src,
        "    typedef struct { const void *tex; uint16_t lv, sl, tx0",
        "    typedef struct { __unsafe_unretained NvPkg *pk; int reup; } wt_chk;",
        "",
    )?;
    splice(
        src,
        "        wt_box bx = {",
        "        up_blit_add_at(slab->buf, p->off,",
        "        int hit = feo_wt_wave(wave, &nwave, p, (__bridge const void *)mt);\n",
    )?;
    splice(
        src,
        "        if (hit || nwave == WT_WAVE_MAX)",
        "        pk->wt_flushed = p->gen;",
        "        if (hit) g_up_blits[g_nup_blits - 1].bar = 1;\n",
    )?;
    splice(
        src,
        "    wt_patch_t *list = NULL; size_t n = 0, cap = 0;",
        "    uint64_t g_now = atomic_load_explicit(&target->wt_gen,",
        r#"    wt_patch_t *list = NULL;
    pthread_mutex_lock(&g_wt_mu);
    size_t n = feo_wt_take(g_wt_patches, &g_nwt_patches, (__bridge const void *)target, &list);
    if (n == SIZE_MAX) MDIE("wt_flush_one_pkg: out of memory");
    size_t w = g_nwt_patches;
"#,
    )
}
