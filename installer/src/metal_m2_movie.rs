//! NVN texture staging. The driver still owns ARC resource classes, encoder
//! switches and reset-visible counters. Queue operations are implemented in
//! the host's metal_m2_movie module.
use super::splice;
use anyhow::Result;

pub(crate) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static uint64_t g_tex_zeroed;",
        "static int clear_rect_zero(int i);",
        r#"typedef struct { int open; unsigned count; void *tex[16]; uint8_t gpu[16]; } feo_zero_queue;
static feo_zero_queue g_zero_queue;
#define g_zp_open g_zero_queue.open
#define g_zp_n g_zero_queue.count
#define g_zp g_zero_queue.tex
#define g_zp_gpu g_zero_queue.gpu
static uint64_t g_zp_cleared, g_zp_game;
_Static_assert(sizeof(feo_zero_queue) == 152 && sizeof(MTLSize) == 24 && sizeof(MTLOrigin) == 24 &&
    MTLLoadActionClear == 2 && MTLStoreActionStore == 1 && sizeof(MTLClearColor) == 32 &&
    MTLTextureTypeCube == 5 && MTLTextureTypeCubeArray == 6 && MTLTextureTypeTextureBuffer == 9 &&
    MTLPixelFormatA8Unorm == 1 && MTLPixelFormatRGB9E5Float == 93 && MTLPixelFormatDepth16Unorm == 250 &&
    MTLPixelFormatDepth32Float == 252 && MTLPixelFormatStencil8 == 253 && MTLPixelFormatX32_Stencil8 == 261,
    "Unexpected initial texture ABI");
extern void feo_m2_zero(feo_zero_queue *, const tex_t *, id<MTLTexture>);
extern void *feo_m2_take(feo_zero_queue *, id<MTLTexture>);
extern void feo_m2_close(feo_zero_queue *);
static void tex_zero_fill(id<MTLTexture> mt) { feo_m2_zero(NULL, NULL, mt); }
static void tex_zero_fill_rt(const tex_t *t, id<MTLTexture> mt) { feo_m2_zero(&g_zero_queue, t, mt); }
static id<MTLTexture> zp_take(id<MTLTexture> t) { return (__bridge id<MTLTexture>)feo_m2_take(&g_zero_queue, t); }
static void zp_close(void) { feo_m2_close(&g_zero_queue); }
id feo_m2_zero_buffer(size_t n) NS_RETURNS_RETAINED { return zero_buf(n); }
void feo_m2_zero_note(id<MTLTexture> t) { tex_wf_note_id(t); }
int feo_m2_zero_main_ready(void) { return g_cb && !g_tf_enc && !enc_open() && (!g_cb_enc || g_cb_enc == g_blit); }
void feo_m2_zero_begin(int main, int render) {
    if (main) {
        if (g_b2b_n) b2b_flush();
        enc_close_blit();
        return;
    }
    up_begin();
    if (render && g_up_ce) { m4_end_local(g_up_ce); g_up_ce = nil; g_up_dispatched = 0; }
}
void feo_m2_zero_encode(MTL4RenderPassDescriptor *pd, int main) {
    if (main) { enc_r_end(enc_r_begin(pd)); return; }
    id<MTL4RenderCommandEncoder> e = [g_up_cb renderCommandEncoderWithDescriptor:pd];
    [e barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:resource_vis()];
    m4_end_local(e);
}
void feo_m2_zero_end(id<MTLTexture> t, int render) {
    if (render) {
        g_up_ce = [g_up_cb computeCommandEncoder];
        [g_up_ce barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:resource_vis()];
        [g_up_ce setArgumentTable:g_up_ct];
    }
    [g_up_texs addObject:t];
    if (!g_cb) up_flush();
}
void feo_m2_zero_blit(id<MTLBuffer> b, size_t row, size_t img, MTLSize size, id<MTLTexture> t, NSUInteger slice, NSUInteger level, MTLOrigin origin) {
    up_blit_add_at(b, 0, row, img, size, t, slice, level, origin);
}
extern int nvn_flushed(const void *, uint64_t);
extern int mem_any(const uint8_t *, uint64_t);
extern int tex_init_fill(const tex_t *, id<MTLTexture>);
int feo_m2_init_upload(const tex_t *t, id<MTLTexture> mt) {
    if (pkg_upload(t, NULL, mt, 0, nil, NULL, 0, NULL) != mt) return 0;
    tex_wf_note_tex(mt);
    return 1;
}
"#,
    )?;
    splice(
        src,
        "static int linear_fit(const tex_t *t,",
        "typedef struct { nvn_hmap live, retired, unc; } cpu_pool;",
        r#"extern int linear_fit(const tex_t *, uint32_t *, void **, uint64_t *, size_t *);
extern int gws_owned(uintptr_t, uintptr_t);
extern int linear_gpu_may_write(const tex_t *);
extern int linear_storage_ok(const tex_t *);
extern id<MTLTexture> tex_linear(const tex_t *, int *) NS_RETURNS_RETAINED;
NSUInteger feo_m2_align(NSUInteger n) { return tbuf_align(n); }
int feo_m2_too_large(const tex_t *t) { return tex_2d_size_exceeds_limit(t); }
MTLTextureUsage feo_m2_img_usage(const tex_t *t, MTLPixelFormat pf) { return img_usage(t, pf); }
void feo_m2_linear_failed(const tex_t *t, int reason, size_t row) {
    if (reason == 64) RED_ONCE(64, "linear texture storage is not in a memory pool (%ux%u format %#x)", t->d.width, t->d.height, t->d.format);
    else RED_ONCE(65, "linear texture %ux%u format %#x flags %#x: rows of %zu bytes no view can take, a private texture the CPU's writes do not reach (the GPU wrote its storage, or first used off the submit thread)", t->d.width, t->d.height, t->d.format, t->d.flags, row);
}
"#,
    )?;
    splice(
        src,
        "static _Atomic uint64_t g_movie_gen;",
        "// Direct linear sub-region staging",
        r#"extern _Atomic uint64_t g_movie_gen, g_movie_trim_last;
extern int g_nmovie_kept;
extern nvn_hmap g_movie_pools;
extern uint64_t g_movie_kept[8];
_Static_assert(sizeof(movie_tex_t) == 216 && __builtin_offsetof(movie_tex_t, slots) == 152 &&
    __builtin_offsetof(movie_tex_t, latest) == 208 && sizeof(MTLTextureSwizzleChannels) == 4, "Unexpected movie slot ABI");
extern void movie_free_detached(movie_tex_t *);
extern int movie_tex_resolve(const tex_t *, int, id<MTLTexture> __strong *, void **);
extern int movie_read_texels(const tex_t *, unsigned, unsigned, const NVNcopyRegion *, uint8_t *, size_t);
extern void feo_m2_movie_trim(int, uint64_t);
extern int feo_m2_movie_write(const tex_t *, const void *, int, int, size_t);
static void movie_trim(int all) { feo_m2_movie_trim(all, g_spare_idle_ns); }
int mtl_tex_movie_write(const tex_t *t, const void *src, int w, int h, size_t row) {
    return g_dev ? feo_m2_movie_write(t, src, w, h, row) : 0;
}
id feo_m2_buffer(size_t cap) NS_RETURNS_RETAINED {
    id<MTLBuffer> b = [g_dev newBufferWithLength:cap options:MTLResourceStorageModeShared];
    if (b) res_add(b);
    return b;
}
_Noreturn void feo_m2_failure(const char *what) { MDIE("%s: out of memory", what); }
id feo_m2_shared(const tex_t *t) NS_RETURNS_RETAINED { return pkg_shared(t); }
int feo_m2_submit(void) { return on_sub_thread(); }
void *feo_m2_device(void) { return (__bridge void *)g_dev; }
id feo_m2_description(const tex_t *t) NS_RETURNS_RETAINED { return tex_desc(t, 1); }
void feo_m2_share(const tex_t *t, NvPkg *pk) { pkg_share_put(t, pk); }
void feo_m2_drop_edges(NvPkg *pk) { pkg_edges_drop(pk); }
void *feo_m2_view(NvPkg *pk, const tex_t *t, int off, id<MTLTexture> __strong *owned) {
    return tex_mtl_result(pkg_tex_for(pk, t, off, owned != NULL), owned);
}
typedef struct { uint64_t serial; uint32_t used; int walking; } feo_movie_submission;
feo_movie_submission feo_m2_submission(void) { return (feo_movie_submission){ g_sub_serial, g_tu_now, g_pool_walk }; }
int feo_m2_sub_open(void) { return atomic_load_explicit(&g_sub_open, memory_order_relaxed) != 0; }
uint64_t feo_m2_done(void) { return atomic_load(&g_done); }
int feo_m2_lost(id<MTLTexture> t) { return atomic_load_explicit(&g_up_lost_n, memory_order_relaxed) && up_lost_take(t); }
uint64_t feo_m2_lost_gen(void) { return atomic_load(&g_up_lost_gen); }
void feo_m2_count_upload(int reused) { if (reused) g_pkg_reuploads++; else g_pkg_uploads++; }
void feo_m2_replace(NvPkg *pk, id<MTLTexture> texture) {
    pkg_replace_texture(pk, texture);
    pk->stored = 0; pk->part = 0;
}
void feo_m2_retire(NvPkg *pk, id<MTLTexture> old, id<MTLTexture> texture) {
    if (old.parentTexture) defer_obj_unref(old);
    else {
        if (pk->spare && pk->spare != texture) defer_obj_release(pk->spare);
        pk->spare = old; pk->spare_fence = g_fence + 1; spare_note(pk);
    }
}
void feo_m2_movie_failed(const tex_t *t, int off) {
    if (off) RED_ONCE(168, "movie texture ser=%llu resolved first off the submit thread: no host texture until the submit thread uploads it", (unsigned long long)t->serial);
    else RED_ONCE(2, "failed to create MTLTexture %ux%u format %#x target %d", t->d.width, t->d.height, t->d.format, t->d.target);
}
void feo_m2_movie_begin(const tex_t *t, id<MTLTexture> mt) {
    tex_meta_set(mt, t, TEX_META_PACKAGED, 0);
    res_add(mt);
    up_begin();
}
void feo_m2_movie_end(id<MTLTexture> mt, NvMovieLease *lease, uint64_t start) {
    NvMovieSlot *s = lease->slot;
    if (!g_up_views) g_up_views = [NSMutableArray array];
    [g_up_views addObject:lease];
    up_blit_add(s->buf, 0, s->row, s->row * s->th, MTLSizeMake(s->tw, s->th, 1), mt, 0, 0);
    [g_up_texs addObject:mt];
    g_bp_up_bytes += s->row * s->th;
    if (!g_cb) up_flush();
    uint64_t dt = clock_gettime_nsec_np(CLOCK_MONOTONIC) - start;
    atomic_fetch_add(&g_upload_ns, dt); g_up_total_ns += dt;
}
"#,
    )?;
    splice(
        src,
        "static _Atomic size_t g_wt_alias_va;",
        "@interface NvWtAlias",
        r#"extern _Atomic size_t g_wt_alias_va;
extern void feo_m2_unmap(void *, size_t);
"#,
    )?;
    splice(
        src,
        "@implementation NvWtAlias",
        "@interface NvWtSlab",
        r#"@implementation NvWtAlias
- (void)dealloc { feo_m2_unmap(base, len); }
@end
"#,
    )?;
    splice(
        src,
        "static pthread_mutex_t g_wt_mu =",
        "// Diagnostic DM_NVN_REUPLOADS=1:",
        r#"pthread_mutex_t feo_m2_wt_mu = PTHREAD_MUTEX_INITIALIZER;
typedef struct {
    void *slabs[WT_SLAB_MAX]; size_t count; void *current;
    wt_patch_t *list; size_t len, cap;
} feo_write_queue;
_Static_assert(sizeof(feo_write_queue) == 104 && __builtin_offsetof(feo_write_queue, len) == 88 &&
    sizeof(wt_patch_t) == 88 && __builtin_offsetof(wt_patch_t, flight) == 84 &&
    sizeof(NVNcopyRegion) == 24 && WT_WAVE_MAX == 256, "Unexpected partial write ABI");
feo_write_queue feo_m2_writes;
// Reset hooks in nvn_teardown.inc inspect these under the same mutex.
#define g_wt_mu feo_m2_wt_mu
#define g_wt_slabs feo_m2_writes.slabs
#define g_nwt_slabs feo_m2_writes.count
#define g_wt_cur feo_m2_writes.current
#define g_wt_patches feo_m2_writes.list
#define g_nwt_patches feo_m2_writes.len
#define g_cwt_patches feo_m2_writes.cap
extern _Atomic uint64_t g_wt_blits_total, g_wt_bytes_total, g_wt_trim_last;
extern NSHashTable * __unsafe_unretained g_wt_alias_pkgs;
extern int feo_wt_kind(const tex_t *);
extern void feo_m2_release(const wt_patch_t *);
extern void feo_m2_drop_pool(const void *);
extern void feo_m2_wt_trim(int, uint64_t);
extern NvWtAlias *feo_m2_map(NvPkg *, uint64_t) NS_RETURNS_RETAINED;
extern int feo_m2_write(const tex_t *, unsigned, unsigned, const NVNcopyRegion *, const uint8_t *, size_t, size_t, int, int, int);
extern void feo_m2_flush(NvPkg *);
extern void feo_m2_flush_list(wt_patch_t *, size_t, uint32_t);
static int wt_pkg_eligible(const NvPkg *pk, const tex_t *t) {
    return pk && pk->tex && !pk->tex.parentTexture && !pk->sparse && !pk->ps && !pk->view && !pk->movie_gen && feo_wt_kind(t);
}
static void wt_patch_release(wt_patch_t *p) { feo_m2_release(p); }
static void wt_drop_pool(const void *pool) { feo_m2_drop_pool(pool); }
static void wt_trim(int all) { feo_m2_wt_trim(all, g_spare_idle_ns); }
static void wt_flush_pending(void) { feo_m2_flush(nil); }
static void wt_flush_one_pkg(NvPkg *target) { feo_m2_flush(target); }
void feo_m2_pending(int pending) { atomic_store_explicit(&g_wt_pending, pending, memory_order_release); }
int mtl_tex_write_subregion(const tex_t *t, unsigned level, unsigned layer, const NVNcopyRegion *r, const uint8_t *src, size_t row, size_t img, int bw, int bh, int bpb) {
    static int on = -1;
    if (on < 0) { const char *e = getenv("DM_NVN_WT_SUBREGION"); on = !e || atoi(e) != 0; }
    return on && g_dev && t && src && t->mem && t->serial && bpb && !dirtycheck() && feo_m2_write(t, level, layer, r, src, row, img, bw, bh, bpb);
}
id feo_m2_alias(NvPkg *pk, uint64_t time) NS_RETURNS_RETAINED { return feo_m2_map(pk, time); }
void feo_m2_emit_patches(wt_patch_t *p, size_t n) { feo_m2_flush_list(p, n, g_tu_now); }
int feo_m2_clean(NvPkg *pk, const tex_t *t) { return pkg_edges_clean(pk, t); }
id feo_m2_reupload(NvPkg *pk, id<MTLTexture> reuse, uint64_t *stamp) NS_RETURNS_RETAINED {
    unsigned taken = 0;
    return pkg_upload(pk->wt_t, stamp, reuse, pk->tex.usage, nil, pk->span, pk->stamp, &taken);
}
void feo_m2_follow(NvPkg *pk, int snapshot) {
    if (snapshot) pkg_edges_take(pk, pk->wt_t);
    bcp_up_follow(pk->wt_t, pk->tex);
    ua_note_cpu_write(pk->wt_t, pk->tex);
}
void feo_m2_blit(const wt_patch_t *p, id<MTLTexture> mt, int lease, int barrier) {
    NvWtSlab *slab = (__bridge NvWtSlab *)p->slab;
    up_begin();
    if (lease) {
        atomic_fetch_add_explicit(&slab->in_flight, 1, memory_order_acq_rel);
        NvWtLease *hold = [NvWtLease new]; hold->slab = slab;
        if (!g_up_views) g_up_views = [NSMutableArray array];
        [g_up_views addObject:hold];
    }
    up_blit_add_at(slab->buf, p->off, p->row, p->img, MTLSizeMake(p->w, p->h, p->d), mt, p->slice, p->level, MTLOriginMake(p->x, p->y, p->z));
    if (barrier) g_up_blits[g_nup_blits - 1].bar = 1;
}
void feo_m2_finish_upload(void) { if (!g_cb) up_flush(); }
"#,
    )
}
