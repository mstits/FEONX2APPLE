// SPDX-License-Identifier: MIT
//! The renderer still declares the tables used by registration, teardown and
//! its diagnostics. Rust owns cache policy, lifetimes, row views and promotion.
use super::splice;
use anyhow::Result;

const DROPS: &str = r#"static uint64_t g_stand_live, g_stand_done;
extern void treg_drop_im(treg_t *);
extern void treg_drop_stand(treg_t *);
extern void feo_m3_drop_views(treg_t *);
static void treg_drop_views(treg_t *r) { feo_m3_drop_views(r); }
void feo_m3_defer(id o, int keep) { if (keep) defer_obj_unref(o); else defer_obj_release(o); }
void feo_m3_res_check(id o, const char *name, int index) { res_check(o, name, index); }
extern void feo_m3_check_views(uint64_t);
static void pool_snap_res_check(void);
static void treg_res_check(void) {
    if (!g_res_check_on) return;
    os_unfair_lock_lock(&g_rmu);
    feo_m3_check_views(treg_ep());
    pool_snap_res_check();
    os_unfair_lock_unlock(&g_rmu);
}
// Texture views by the Metal texture they are views of. Attached sets follow
// the package, others follow the owning texture until the next commit.
"#;

const SETS: &str = r#"static _Atomic uint64_t g_tb2_retire_gen = 1;
static inline uint64_t vc_addr(id<MTLTexture> t) { return (uint64_t)(uintptr_t)(__bridge void *)t; }
extern void vc_pool_unlink(vc_set *);
extern void feo_m3_set_free(void *);
static void vc_set_free(void *p) { feo_m3_set_free(p); }
extern id<MTLTexture> vc_set_get(vc_set *, const vc_key *);
extern id<MTLTexture> vc_get(id<MTLTexture>, const vc_key *);
"#;

const ROWS: &str = r#"extern int feo_m3_put(uint64_t, const void *, const vc_key *, id<MTLTexture>, vc_set **);
static int vc_put_registered(id<MTLTexture> base, const void *pool, const vc_key *k, id<MTLTexture> v, NvPkg *pkg) {
    return feo_m3_put(vc_addr(base), pool, k, v, vc_package_set(pkg, base));
}
static void vc_put(id<MTLTexture> base, const void *pool, const vc_key *k, id<MTLTexture> v) {
    feo_m3_put(vc_addr(base), pool, k, v, NULL);
}
extern void feo_m3_commit_views(void);
static void vc_commit(void) { feo_m3_commit_views(); }
extern void vc_drop_pool(const void *);
extern void tb2_gone_clear(void);
extern void feo_m3_drop_buffers(const void *const *, int);
static void tb2_gone_drop_bufs(const void *const *bufs, int n) { feo_m3_drop_buffers(bufs, n); }

static uint64_t g_tb2_binds, g_tb2_made, g_tb2_fail, g_tb2_copy, g_tb2_copy_bytes;
typedef struct { void *src, *view; uint64_t epoch, rid; } feo_m3_copy;
typedef struct { void *buf; uint64_t off, n, vf, rid; void *v; } feo_m3_row;
static feo_m3_copy g_tb2_stage[64];
static feo_m3_row g_tb2_gone[1024];
static int g_tb2_gone_n;
const struct {
    os_unfair_lock *renderer, *owner;
    treg_t **registrations;
    int *count;
    nvn_hmap *views, *pools;
    uint64_t *hits, *made, *uncached, *stands;
    _Atomic uint64_t *generation;
    feo_m3_row *rows;
    int *row_count;
    feo_m3_copy *copies;
    uint64_t *binds, *created, *failed, *copied, *bytes;
    _Atomic uint64_t *fence;
    _Atomic int *warnings;
    int *missing;
} feo_m3_views = {
    &g_rmu, &g_smu, &g_treg, &g_ntreg, &g_vc, &g_vc_pool,
    &g_vc_hit, &g_vc_new, &g_vc_uncached, &g_stand_live, &g_tb2_retire_gen,
    g_tb2_gone, &g_tb2_gone_n, g_tb2_stage, &g_tb2_binds, &g_tb2_made, &g_tb2_fail,
    &g_tb2_copy, &g_tb2_copy_bytes, &g_fence, g_red_once, &g_res_missing
};
_Static_assert(sizeof(feo_m3_views) == 176 && sizeof(vc_set) == 392 && offsetof(vc_set, rows) == 352 &&
    sizeof(vc_key) == 28 && VC_WAYS == 8 && VC_WAYS_MAX == 64 && VC_MAX == 16384 &&
    sizeof(treg_t) == 600 && offsetof(treg_t, view_tbuf_root) == 240 && offsetof(treg_t, palt) == 264 &&
    offsetof(treg_t, im) == 416 && offsetof(treg_t, rows) == 440 && offsetof(treg_t, stand) == 528 &&
    sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, tbx) == 22 && NVN_RB_TEXU == 13 &&
    sizeof(feo_m3_copy) == 32 && sizeof(feo_m3_row) == 48 && sizeof(g_red_once)/sizeof(*g_red_once) > 193,
    "Metal view and registration ABI");
_Static_assert(MTLTextureTypeTextureBuffer == 9 && MTLTextureType2D == 2 && NVN_DPF_FLOAT == 0 &&
    MTLStorageModePrivate == 2 && MTLTextureUsageShaderRead == 1 &&
    MTLPixelFormatR32Uint == 53 && MTLPixelFormatR32Sint == 54 && MTLPixelFormatR32Float == 55 &&
    MTLPixelFormatRG32Uint == 103 && MTLPixelFormatRG32Sint == 104 && MTLPixelFormatRG32Float == 105 &&
    MTLPixelFormatRGBA32Uint == 123 && MTLPixelFormatRGBA32Sint == 124 && MTLPixelFormatRGBA32Float == 125,
    "Metal row format ABI");
extern MTLPixelFormat tbuf_view_format(MTLPixelFormat, int);
extern id<MTLTexture> tbuf_as_2d(int, id<MTLTexture>, int, uint64_t *, uint32_t *);
extern id<MTLTexture> tbuf_rows_copy(id<MTLTexture>, id<MTLBuffer>, size_t, MTLPixelFormat, uint32_t, uint32_t, uint32_t, NSUInteger, uint64_t *);
extern void *tbuf_rows_fast(int, void *, const nvn_rbind *, int, uint32_t *, uint64_t *, uint8_t *, uint32_t *);
uint32_t feo_m3_tbuf_lead(int tid, id<MTLTexture> t) { return tbuf_lead(tid, t); }
NSUInteger feo_m3_tbuf_align(MTLPixelFormat pf) { return tbuf_align([g_dev minimumLinearTextureAlignmentForPixelFormat:pf]); }
void *feo_m3_rows_alloc(size_t n, size_t *offset) {
    id<MTLBuffer> b;
    *offset = arena_alloc(n, &b);
    return (__bridge_retained void *)b;
}
void feo_m3_rows_resident(id<MTLTexture> v) { res_add(v); }
void *feo_m3_rows_alias(id<MTLBuffer> b, size_t off, size_t n, size_t *actual) {
    id<MTLBuffer> alias = nvn_rows_alias(g_dev, b, off, n, actual);
    if (!alias) return NULL;
    int had_alias = (resource_vis() & MTL4VisibilityOptionResourceAlias) != 0;
    NvRowsAlias *token = [NvRowsAlias new];
    token->src = b;
    atomic_fetch_add(&g_rows_alias_n, 1);
    objc_setAssociatedObject(alias, &g_tb2_src_key, token, OBJC_ASSOCIATION_RETAIN);
    res_add(alias);
    if (!had_alias && g_cb_enc)
        [(id<MTL4CommandEncoder>)g_cb_enc barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:resource_vis()];
    return (__bridge_retained void *)alias;
}
"#;

const CHUNKS: &str = r#"static int g_big_ind_resolve_force = -1;
const struct {
    os_unfair_lock *mutex, *retire_lock;
    NSMutableArray<id<MTLBuffer>> *__strong *retired;
    _Atomic unsigned *retired_count, *large_count, *chunked_count;
    int *force;
    id<MTLDevice> __strong *device;
    big_pool *big;
    int *big_count;
    pool_ent **pools;
    int *pool_count;
    int (*by_memory)(const void *);
    int (*meets)(uintptr_t, uintptr_t);
    void (*resident)(int);
    int (*full)(big_pool *, const char *);
    int (*create)(big_pool *, uintptr_t, uintptr_t, uintptr_t, int);
    void (*take)(big_pool *, NSMutableArray<id<MTLBuffer>> *);
    void (*note)(NSArray<id<MTLBuffer>> *);
    void (*release)(NSMutableArray<id<MTLBuffer>> *);
    void (*remove)(id<MTLAllocation>);
    void (*commit)(void), (*drain)(void), (*drain_buffers)(CFSetRef);
    id<MTLBuffer> (*root_buffer)(id);
    void (*bump)(int, int);
} feo_m3_chunks = {
    &g_mu, &g_big_retire_lk, &g_big_retire, &g_big_retire_n, &g_big_n, &g_big_chunked_n,
    &g_big_ind_resolve_force, &g_dev, g_big, &g_nbig, &g_pools, &g_npool, big_by_mem, addr_meets,
    pool_res, big_full_locked, big_new, big_take_chunks_locked, big_retire_chunks_note, pool_gone_release,
    res_remove, res_commit, defer_drain_wait, defer_drain_buffers, tex_root_buf, reg_bump
};
_Static_assert(sizeof(feo_m3_chunks) == 208 && sizeof(alias_key) == 56 && BIG_MAX == 32 &&
    sizeof(big_pool) == 64 && offsetof(big_pool, full) == 48 && sizeof(pool_ent) == 104 &&
    offsetof(pool_ent, reach) == 72 && REACH_WHOLE == 0, "Metal chunk promotion ABI");
extern int feo_m3_take_texture(void *, const alias_key *, id, id<MTLBuffer>);
extern void feo_m3_lost(void *, uint64_t);
void feo_m3_collect(void *context) {
    own_drop_where_locked(^int(id o) { return feo_m3_take_texture(context, NULL, o, tex_root_buf(o)); },
                          ^(uint64_t serial) { feo_m3_lost(context, serial); });
    own_alias_each_locked(^(const alias_key *k, id o) { feo_m3_take_texture(context, k, o, tex_root_buf(o)); });
}
int feo_m3_await_gpu(void) {
    if (!g_cb) { mtl_finish_gpu(); return 1; }
    if (!on_sub_thread()) return 0;
    int drained = gpu_read_wait(WS_DIAG);
    up_wait_zero(&g_up_pending, WS_DIAG);
    args_dirty_all();
    return drained;
}
extern void feo_m3_flush_chunks(void);
static void big_retired_chunks_flush(void) { feo_m3_flush_chunks(); }
extern void feo_m3_promote(const void *, const char *);
static void big_promote(const void *mem, const char *why) { feo_m3_promote(mem, why); }
extern const void *big_chunk_mem_for_addr(uint64_t);
extern void big_prepare_addr(uint64_t, const char *);
extern int big_ind_should_resolve(uint64_t);
extern int big_gmem_needs_promote(void);
extern void big_prepare_gmem(void);
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// Memory pool Finalize: for texture IDs",
        "typedef struct { uint32_t pf, l0, nl, s0, ns;",
        DROPS,
    )?;
    splice(
        src,
        "static void vc_pool_link(vc_set *s) {",
        "static vc_set **vc_package_set(",
        SETS,
    )?;
    splice(
        src,
        "static int vc_put_registered(id<MTLTexture>",
        "// DM_TBUF_ALIGN=<bytes>",
        ROWS,
    )?;
    splice(
        src,
        "// The format a texture buffer's rows are viewed in.",
        "static int big_can_drain_now(void) {",
        "",
    )?;
    splice(
        src,
        "// Drop every unpinned buffer-backed texture",
        "// The ID stays registered, as in the game's texture pool",
        CHUNKS,
    )
}
