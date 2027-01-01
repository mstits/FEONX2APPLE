//! The hot bump pointer lives in the Rust pool. Only the rollover path
//! crosses the ABI. The Objective-C callbacks own Metal and residency calls.
use super::splice;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub(super) fn apply(src: &mut String, tree: &Path) -> Result<()> {
    splice(
        src,
        "@interface NvArena : NSObject",
        "static arena_at arena_sub_take(size_t n, __unsafe_unretained id<MTLBuffer> *buf) {",
        r#"typedef struct { void *buf; uint8_t *cpu; uint64_t gpu; size_t used, len; uint64_t fence; } feo_arena;
typedef struct feo_arena_pool feo_arena_pool;
typedef struct {
    feo_arena (*create)(size_t, size_t, int);
    void (*retire)(void *, size_t, int, int);
} feo_arena_device;
static feo_arena_pool *g_arenas, *g_gb_pool;
static feo_arena *g_cur_arena;
static uint64_t g_arena_epoch = 1, g_gb_made;
static _Atomic uint64_t g_gb_live_bytes;
enum { ARENA_IDLE = 600 };
static feo_arena feo_arena_create(size_t len, size_t minimum, int priv) {
    id<MTLBuffer> b = [g_dev newBufferWithLength:len options:priv ? MTLResourceStorageModePrivate : MTLResourceStorageModeShared];
    if (!b) MDIE("cannot allocate %zu bytes of %s scratch", minimum, priv ? "geometry" : "frame");
    res_add(b);
    if (priv) {
        g_gb_made++;
        uint64_t now = atomic_fetch_add_explicit(&g_gb_live_bytes, b.length, memory_order_relaxed) + b.length;
        static uint64_t nlog;
        if (nlog++ < 8) MLOG("geometry scratch block %llu: %zu MB (%llu MB in all)", (unsigned long long)g_gb_made, b.length >> 20, (unsigned long long)(now >> 20));
    } else {
        g_arena_made++; g_arena_live++; g_arena_live_bytes += b.length;
    }
    return (feo_arena){(__bridge_retained void *)b, priv ? NULL : b.contents, b.gpuAddress, 0, b.length, 0};
}
static void feo_arena_retire(void *raw, size_t len, int priv, int trim) {
    id<MTLBuffer> b = (__bridge_transfer id<MTLBuffer>)raw;
    if (!trim) return;
    res_remove(b);
    if (priv) atomic_fetch_sub_explicit(&g_gb_live_bytes, len, memory_order_relaxed);
    else { g_arena_live--; g_arena_live_bytes -= len; g_arena_freed++; g_arena_freed_bytes += len; }
}
static const feo_arena_device feo_scratch = {feo_arena_create, feo_arena_retire};
extern feo_arena *feo_arena_begin(feo_arena_pool **, uint64_t, uint64_t, int, const feo_arena_device *);
extern feo_arena *feo_arena_grow(feo_arena_pool **, size_t, uint64_t, const feo_arena_device *);
extern void feo_arena_commit(feo_arena_pool *, feo_arena_pool *, uint64_t, uint64_t, uint64_t, int, const feo_arena_device *);
extern void feo_arena_free(feo_arena_pool **, int, const feo_arena_device *);
extern void feo_geometry_reset(feo_arena_pool *);
extern int feo_geometry_fits(const feo_arena_pool *, uint64_t);
extern uint64_t feo_geometry_take(feo_arena_pool **, uint64_t, uint64_t, const feo_arena_device *);
extern uint64_t feo_geometry_trim(feo_arena_pool *, uint64_t, unsigned *, uint64_t, uint64_t, const feo_arena_device *);
static void geo_big_reset(void) { feo_geometry_reset(g_gb_pool); }
static int geo_big_fits(uint64_t n) { return feo_geometry_fits(g_gb_pool, n); }
static uint64_t geo_big_take(uint64_t n) { return feo_geometry_take(&g_gb_pool, n, g_done, &feo_scratch); }
static uint64_t geo_big_trim(uint64_t idle, unsigned *out) {
    return feo_geometry_trim(g_gb_pool, idle, out, g_done, g_fence, &feo_scratch);
}
void arena_begin(void) {
    static int trim = -1;
    if (trim < 0) { const char *e = getenv("DM_NVN_ARENA_TRIM"); trim = !e || atoi(e); }
    g_arena_epoch++; g_ubo_rc_gen++; g_hu_gen++;
    g_cur_arena = feo_arena_begin(&g_arenas, g_done, g_fence, trim, &feo_scratch);
    ubq_trim(ARENA_IDLE, NULL);
    b2tq_trim(ARENA_IDLE, NULL);
    sbq_trim(ARENA_IDLE, NULL);
}
void arena_commit(uint64_t fence) {
    static int share = -1;
    if (share < 0) { const char *e = getenv("DM_NVN_ARENA_SHARE"); share = !e || atoi(e); }
    g_arena_epoch++; g_ubo_rc_gen++; g_hu_gen++;
    feo_arena_commit(g_arenas, g_gb_pool, fence, g_done, g_fence, share, &feo_scratch);
    g_cur_arena = NULL;
}
static __attribute__((noinline, cold)) feo_arena *arena_take_slow(size_t n) {
    os_unfair_lock_lock(&g_mu);
    g_cur_arena = feo_arena_grow(&g_arenas, n, g_done, &feo_scratch);
    os_unfair_lock_unlock(&g_mu);
    return g_cur_arena;
}
static inline __attribute__((always_inline)) arena_at arena_take_u(size_t n, __unsafe_unretained id<MTLBuffer> *buf) {
    n = (n + 255) & ~(size_t)255;
    feo_arena *a = g_cur_arena;
    if (__builtin_expect(!a || n > a->len - a->used, 0)) a = arena_take_slow(n);
    size_t off = a->used;
    a->used += n;
    *buf = (__bridge id<MTLBuffer>)a->buf;
    return (arena_at){off, a->cpu + off, a->gpu + off};
}
"#,
    )?;
    // The comparison fixtures may stage only the renderer translation unit.
    let teardown = tree.join("dm/gfx/nvn/nvn_teardown.inc");
    if teardown.try_exists()? {
        let mut text = fs::read_to_string(&teardown)?;
        for (before, after) in [
            (
                "g_arenas = nil; g_sub_arenas = nil; g_cur_arena = nil;",
                "feo_arena_free(&g_arenas, 0, &feo_scratch); g_cur_arena = NULL;",
            ),
            (
                "g_gb_pool = nil; g_gb_sub = nil; g_gb_cur = nil;",
                "feo_arena_free(&g_gb_pool, 1, &feo_scratch);",
            ),
        ] {
            let pos = text.find(before).context("Missing arena teardown")?;
            text.replace_range(pos..pos + before.len(), after);
        }
        fs::write(teardown, text)?;
    }
    Ok(())
}
