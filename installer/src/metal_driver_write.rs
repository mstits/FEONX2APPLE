//! Keep the replay thread's globals, wide interval locks and teardown in
//! the renderer. Pass whole page runs to Rust, including the rare rehash.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    // Address diagnostics read these fields from outside the replay thread.
    // Use atomic accesses on both sides of the existing cache-line ABI.
    splice(
        src,
        "typedef struct { _Alignas(128) uint64_t page[GW_WAYS];",
        "_Static_assert(sizeof(gw_set)",
        r#"typedef struct {
    _Alignas(128) _Atomic uint64_t page[GW_WAYS];
    _Atomic uint64_t fence[GW_WAYS], over_fence;
    uint64_t pad;
} gw_set;
_Static_assert(__builtin_offsetof(gw_set, fence) == 56 && __builtin_offsetof(gw_set, over_fence) == 112, "Unexpected GPU fence ABI");
"#,
    )?;
    splice(
        src,
        "static struct { uint64_t page, fence, mask; uint16_t lo, hi; } *g_ubwp;",
        "static int ubwp_on(void)",
        r#"typedef struct { uint64_t page, fence, mask; uint16_t lo, hi; } feo_write_page;
_Static_assert(sizeof(feo_write_page) == 32 && GW_WAYS == 7 && GW_PAGES == 64 &&
    sizeof(gwi_ent) == 24 && sizeof(gwi_set) == 24 &&
    offsetof(gwi_set, max_fence) == 16, "Unexpected GPU write table ABI");
static feo_write_page *g_ubwp;
static uint64_t g_ubwp_cap, g_ubwp_n, g_ubwp_all;
static gwi_set g_ubwp_wide;
extern int feo_ubwp_mark(feo_write_page **, uint64_t *, uint64_t *, uint64_t, uint64_t, uint64_t, uint64_t (*)(void));
extern int feo_ubwp_since(const feo_write_page *, uint64_t, uint64_t, uint64_t, uint64_t, int);
extern void feo_ubwp_prune(gwi_set *, uint64_t);
extern uint64_t feo_gw_put_pages(gw_set *, unsigned, uint64_t, uint64_t, uint64_t, uint64_t);
extern int gw_set_live(const gw_set *, unsigned, uint64_t, uint64_t, uint64_t);
extern uint64_t gw_set_fence(const gw_set *, unsigned, uint64_t, uint64_t, uint64_t);
static void ubwp_pages(uint64_t lo, uint64_t last, uint64_t fence) {
    if (!feo_ubwp_mark(&g_ubwp, &g_ubwp_cap, &g_ubwp_n, lo, last, fence, ubwp_watermark) && fence > g_ubwp_all)
        g_ubwp_all = fence;
}
static void ubwp_page(uint64_t pg, uint64_t fence) { ubwp_pages(pg << 12, (pg << 12) | 4095, fence); }
static void ubwp_wide_prune(void) {
    if (g_ubwp_wide.n) feo_ubwp_prune(&g_ubwp_wide, ubwp_watermark());
}
"#,
    )?;
    splice(
        src,
        "    for (uint64_t pg = p0; pg <= p1; pg++)\n        ubwp_page_range(",
        "static void gw_put(uint64_t lo,",
        r#"    ubwp_pages(lo, hi - 1, fence);
}
static int ubwp_query(uint64_t lo, uint64_t hi, uint64_t done, int exact) {
    if (hi <= lo) return 0;
    if (g_gw_all > done || g_ubwp_all > done || gwi_live(&g_ubwp_wide, lo, hi, done)) return 1;
    return g_ubwp_n && feo_ubwp_since(g_ubwp, g_ubwp_cap, lo, hi, done, exact);
}
static int ubwp_since(uint64_t lo, uint64_t hi, uint64_t done) { return ubwp_query(lo, hi, done, 0); }
static int ubwp_since_exact(uint64_t lo, uint64_t hi, uint64_t done) { return ubwp_query(lo, hi, done, 1); }
static void gw_put_in(gw_set *t, unsigned bits, uint64_t lo, uint64_t hi, uint64_t fence, uint64_t done) {
    if (hi <= lo) return;
    ubwp_mark(lo, hi, fence);
    uint64_t first = lo >> 12, last = (hi - 1) >> 12;
    if (last - first >= GW_PAGES) {
        if (!gww_put_ranges(&lo, &hi, 1, 1, fence) && fence > g_gw_all) g_gw_all = fence;
    } else {
        gw_note_evict(feo_gw_put_pages(t, bits, first, last, fence, done));
    }
}
"#,
    )?;
    splice(src, "static int gw_set_live(", "static int gw_live_in(", "")?;
    splice(
        src,
        "static int gw_span_cmp(",
        "// The submission's GPU writes go into the page tables",
        r#"_Static_assert(sizeof(gw_span) == 16, "Unexpected GPU write span ABI");
extern int feo_gw_span_push(gw_span **, int *, int, int *, uint64_t, uint64_t);
extern int feo_gw_merge(gw_span *, int, int);
static int gw_span_push(int n, int *sorted, uint64_t lo, uint64_t hi) {
    return feo_gw_span_push(&g_gw_span, &g_gw_span_cap, n, sorted, lo, hi);
}
"#,
    )?;
    splice(
        src,
        "    if (nsp > 1) {\n        if (!sorted) qsort(g_gw_span,",
        "    int nw = 0;",
        "    if (nsp > 1) nsp = feo_gw_merge(g_gw_span, nsp, sorted);\n",
    )?;
    splice(
        src,
        "static uint64_t gw_set_fence(",
        "static uint64_t gw_fence_since(",
        "",
    )
}
