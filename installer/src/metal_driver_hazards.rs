//! Submit-thread hazards. Device calls, the worker queue and storage for the
//! replay rings stay in the renderer so its existing teardown stays in charge.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static uint64_t ubd_shadow_(uint64_t lo, uint64_t hi) {",
        "// Encode the deferred copies in order",
        r#"_Static_assert(sizeof(ubd_ent) == 56 && __builtin_offsetof(ubd_ent, buf) == 48, "Unexpected deferred update");
extern uint64_t feo_hz_deferred(const ubd_ent *, int, uint64_t, uint64_t, void *);
const uint8_t *feo_hz_contents(const ubd_ent *e) { return (const uint8_t *)e->buf.contents + e->off; }
uint64_t feo_hz_allocate(size_t bytes, uint8_t **cpu) {
    id<MTLBuffer> ab;
    size_t o = arena_alloc(bytes, &ab);
    *cpu = (uint8_t *)ab.contents + o;
    return ab.gpuAddress + o;
}
static uint64_t ubd_shadow_(uint64_t lo, uint64_t hi) {
    return feo_hz_deferred(g_ubd, g_nubd, lo, hi, NULL);
}
"#,
    )?;
    splice(
        src,
        "static void ubd_read(uint64_t lo, size_t n, void *out) {",
        "// Bindings the deferred updates cover only in part.",
        r#"static void ubd_read(uint64_t lo, size_t n, void *out) {
    if (n) feo_hz_deferred(g_ubd, g_nubd, lo, lo + n, out);
}
"#,
    )?;
    splice(
        src,
        "static uint64_t g_b2b_pending_gen,",
        "static void sub_cut_(int force);",
        r#"typedef struct {
    uint64_t generation, lo, hi;
    struct { uint64_t lo, hi; } ranges[B2B_PENDING_MAX];
    unsigned n;
} feo_hz_copies;
_Static_assert(sizeof(feo_hz_copies) == 1056 && B2B_MAX == 4096, "Unexpected copy history");
static feo_hz_copies feo_copies = { .lo = UINT64_MAX };
#define g_b2b_pending_gen feo_copies.generation
#define g_b2b_pending_hi feo_copies.hi
"#,
    )?;
    splice(
        src,
        "static void post_shadow_wb(uint64_t a, uint64_t n) {",
        "static int post_shadow_order(",
        r#"_Static_assert(sizeof(post_op) == 64 && __builtin_offsetof(post_op, addr) == 24 &&
    __builtin_offsetof(post_op, copy_end) == 56 && POST_SHADOW_WB == 5, "Unexpected completion record");
extern int feo_hz_extend(post_op *, size_t, int, uint64_t, uint64_t);
extern size_t feo_hz_coalesce(post_op *, size_t);
static void post_shadow_wb(uint64_t a, uint64_t n) {
    if (!n || !nvn_shadow_arm(a, n)) return;
    uint64_t end = n > UINT64_MAX - a ? UINT64_MAX : a + n;
    if (!feo_hz_extend(g_post, g_npost, POST_SHADOW_WB, a, end))
        post((post_op){.kind = POST_SHADOW_WB, .addr = a, .copy_end = end});
}
"#,
    )?;
    splice(
        src,
        "static void post_shadow_coalesce(void) {",
        "// A copy can move texture storage",
        r#"static void post_shadow_coalesce(void) { g_npost = feo_hz_coalesce(g_post, g_npost); }
static void post_buffer_copy(uint64_t dst, uint64_t n) {
    if (n && !feo_hz_extend(g_post, g_npost, POST_BUFFER_COPY, dst, dst + n))
        post((post_op){.kind = POST_BUFFER_COPY, .addr = dst, .copy_end = dst + n});
}
"#,
    )?;
    splice(
        src,
        "static void b2b_note(uint64_t dst, uint64_t n) {",
        "static int b2b_texture_dep(const tex_t *t) {",
        r#"extern void feo_hz_copy_note(feo_hz_copies *, uint64_t, uint64_t, uint64_t, uint64_t *, uint64_t *, int *, int *);
extern int feo_hz_copy_hits(const feo_hz_copies *, uint64_t, uint64_t);
static void buffer_copy_note(uint64_t dst, uint64_t n) {
    if (!n) return;
    post_buffer_copy(dst, n);
    pend_backing(dst, n);
    feo_hz_copy_note(&feo_copies, g_cbgen, dst, n, g_b2b_lo, g_b2b_hi, &g_b2b_n, &g_b2b_over);
}
int nvn_sparse_pool(const void *pool);
static int b2b_range_dep(uint64_t lo, uint64_t n) { return feo_hz_copy_hits(&feo_copies, lo, n); }
"#,
    )?;
    splice(
        src,
        "static struct { uint64_t lo, fence; } g_hwr[HW_N];",
        "static uint64_t g_hw_virtual_fence,",
        r#"typedef struct { uint64_t lo, fence; } feo_hz_record;
_Static_assert(HW_N == 4096 && sizeof(feo_hz_record) == 16, "Unexpected report ABI");
static feo_hz_record g_hwr[HW_N];
static uint64_t g_nhwr;
"#,
    )?;
    splice(
        src,
        "static int hw_sub_hits(uint64_t lo, uint64_t hi) {",
        "static int um_page_live(uint64_t lo, uint64_t hi, uint64_t done);",
        r#"extern int feo_hz_sub_hits(const uint64_t *, int, uint64_t, uint64_t);
extern uint64_t feo_hz_report_fence(const feo_hz_record *, uint64_t, uint64_t, uint64_t, uint64_t);
extern uint64_t feo_hz_publish(feo_hz_record *, uint64_t *, uint64_t *, const uint64_t *, int, uint64_t, uint64_t);
static int hw_sub_hits(uint64_t lo, uint64_t hi) {
    return g_nhw_sub && hi > g_hw_sub_lo && g_hw_sub_hi > lo && feo_hz_sub_hits(g_hw_sub, g_nhw_sub, lo, hi);
}
static uint64_t hw_fence(uint64_t lo, uint64_t hi, uint64_t since) {
    if (!g_nhwr || g_hwr[(g_nhwr - 1) % HW_N].fence <= since || !gw_set_live(g_gwr, GWR_BITS, lo, hi, since)) return 0;
    return feo_hz_report_fence(g_hwr, g_nhwr, lo, hi, since);
}
static int hw_live(uint64_t lo, uint64_t hi) { return hw_fence(lo, hi, g_done) != 0; }
"#,
    )?;
    splice(
        src,
        "static int um_page_live(uint64_t lo, uint64_t hi, uint64_t done) {",
        "// Sub-page variant of gw_live",
        r#"_Static_assert(UM_N == 256 && sizeof(um_ent) == 12312 && __builtin_offsetof(um_ent, val) == 8216, "Unexpected overlay ABI");
extern int feo_hz_live(const um_ent *, uint64_t, uint64_t, uint64_t, int);
extern uint64_t feo_hz_um_fence(const um_ent *, uint64_t, uint64_t, uint64_t);
extern uint64_t feo_hz_put(um_ent **, uint64_t, uint64_t, const uint8_t *, uint64_t, uint64_t);
static int um_page_live(uint64_t lo, uint64_t hi, uint64_t done) {
    return g_um && feo_hz_live(g_um, lo, hi, done, 0);
}
static int um_range_live(uint64_t lo, uint64_t hi, uint64_t done) {
    return g_um && feo_hz_live(g_um, lo, hi, done, 1);
}
"#,
    )?;
    splice(
        src,
        "static void um_put(uint64_t lo,",
        "// Coalesce contiguous, duplicate, and overlapping GPU write spans",
        r#"void feo_hz_write(uint64_t lo, uint64_t hi, uint64_t fence, uint64_t done, int report) {
    if (report) gw_put_in(g_gwr, GWR_BITS, lo, hi, fence, done);
    else gw_put(lo, hi, fence, done);
}
static void um_put(uint64_t lo, uint64_t hi, const uint8_t *src, uint64_t fence, uint64_t done) {
    ubwp_mark(lo, hi, fence);
    gw_note_evict(feo_hz_put(&g_um, lo, hi, src, fence, done));
}
"#,
    )?;
    splice(
        src,
        "    int ring = g_nhw_sub <= HW_N",
        "int nvn_host_readable(uint64_t a, uint64_t n);   // hle_nvn.c: guest memory and sparse pools",
        r#"    if (g_nhw_sub) gw_note_evict(feo_hz_publish(g_hwr, &g_nhwr, &g_hw_overflow_fence,
        g_hw_sub, g_nhw_sub, fence, done));
}
static uint64_t gw_fence_since(uint64_t lo, uint64_t hi, uint64_t since) {
    if (hi <= lo || atomic_load_explicit(&g_fence, memory_order_relaxed) <= since) return 0;
    uint64_t f = MAX(g_gw_evict_fence, g_gw_all);
    uint64_t whole = gwi_fence(&g_gww, lo, hi, since), page = gw_set_fence(g_gwx, GW_BITS, lo, hi, since);
    uint64_t updates = g_um ? feo_hz_um_fence(g_um, lo, hi, since) : 0, reports = hw_fence(lo, hi, since);
    return MAX(MAX(whole, page), MAX(MAX(updates, reports), f > since ? f : 0));
}
extern int feo_hz_since(const feo_pending *, uint64_t, uint64_t, int, int *);
static int pend_since(uint64_t lo, uint64_t hi, int since, int *out) {
    return feo_hz_since(&feo_pend, lo, hi, since, out);
}
"#,
    )?;
    splice(
        src,
        "static uint64_t g_ubp_ready;",
        "// DM_NVN_UB_PARTIAL controls keeping a pass open.",
        r#"typedef struct { ubp_ent entries[UBP_CACHE]; uint64_t ready; uint32_t next; } feo_hz_cache;
_Static_assert(sizeof(ubp_ent) == 56 && __builtin_offsetof(ubp_ent, ready) == 48 &&
    sizeof(feo_hz_cache) == 912 && UBP_MAX_BYTES == 65536, "Unexpected shadow cache ABI");
static feo_hz_cache feo_shadows;
#define g_ubp_ready feo_shadows.ready
extern int feo_hz_shadow(feo_hz_cache *, const feo_pending *, const um_ent *,
    uint64_t, uint64_t, uint32_t, int, uint64_t *, const uint8_t **);
int feo_hz_check(uint64_t lo, uint64_t hi, int cached) {
    if (sbw_hits(lo, hi)) return 1;
    if (g_gml_on) {
        pthread_mutex_lock(&g_gsr_mu);
        uint64_t i = g_gsr_n++ % GSR_N;
        g_gsr[i].fence = g_fence + 1; g_gsr[i].lo = lo; g_gsr[i].hi = hi;
        pthread_mutex_unlock(&g_gsr_mu);
    }
    if (cached) return 0;
    if (gw_live_in(g_gwx, GW_BITS, lo, hi)) return 2;
    if (hw_live(lo, hi)) return 5;
    return nvn_host_readable(lo, hi - lo) ? 0 : 4;
}
uint8_t *feo_hz_reserve(size_t bytes, uint64_t *gpu, uint64_t *done) {
    __unsafe_unretained id<MTLBuffer> ab = nil;
    arena_at at = arena_sub_take(bytes, &ab);
    *gpu = at.gpu; *done = atomic_load_explicit(&g_done, memory_order_acquire);
    return at.cpu;
}
int feo_hz_defer(void) { return ubc_on(); }
void feo_hz_wait(uint64_t ready) { ubc_wait(ready); }
uint64_t feo_hz_copy(uint8_t *dst, const uint8_t *src, size_t n) { return ubc_push(dst, src, n); }
const uint8_t *feo_hz_source(const upd_ent *u) { return upd_cpu(u); }
void feo_hz_after_copy(void) {
#ifdef UBP_T_AFTER_COPY
    UBP_T_AFTER_COPY();
#endif
}
static int ubp_shadow(uint64_t lo, uint64_t hi, uint64_t *gpu, const uint8_t **cpu) {
    int result = feo_hz_shadow(&feo_shadows, &feo_pend, g_um, lo, hi, g_sbw_gen, g_sbw_over, gpu, cpu);
    if (result < 0) { g_ubp_why[-1 - result]++; return 0; }
    if (result == 1) g_ubp_made++;
    else g_ubp_reused++;
    return 1;
}
"#,
    )
}
