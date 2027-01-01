//! Move completion-time store learning and replay snapshots to Rust. Keep
//! Metal buffers, Objective-C collections and both mutexes in the renderer.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    // Existing teardown and shadow diagnostics use these arrays directly.
    splice(
        src,
        "static uint64_t g_gml_lo[GML_MAX]",
        "static uint64_t g_gml_sbw_pgen,",
        r#"typedef struct {
    uint64_t lo[GML_MAX], hi[GML_MAX], last[GML_MAX], gen, logs, miss;
    int n, stable, over;
} feo_gml_ranges;
typedef struct {
    uint64_t lo[GML_MAX], hi[GML_MAX];
    uint8_t hot[GML_MAX];
    int n, raw;
    uint64_t sub, gen, key;
} feo_gml_snap;
typedef struct { uint64_t spans[GSR_N][2]; int n, unchecked; } feo_gml_shadows;
typedef struct { uint16_t index, learned; } feo_gml_hit;
typedef struct { feo_gml_hit hits[DMSH_GMEM_MAP_ENTRIES]; int count, added, shadowed; } feo_gml_report;
_Static_assert(GML_MAX == 4096 && GML_ARM_IDLE == 256 && GML_STABLE == 2 &&
    GSR_N == 16384 && sizeof(g_gsr[0]) == 24 && DMSH_GMEM_MAP_ENTRY == 32 &&
    DMSH_GMEM_MAP_ENTRIES == 16384 && GML_WORDS == 512 &&
    sizeof(feo_gml_ranges) == 98344 && sizeof(feo_gml_snap) == 69664 &&
    sizeof(feo_gml_shadows) == 262152 && sizeof(feo_gml_report) == 65548, "Unexpected Metal store log ABI");
extern int feo_gml_insert(feo_gml_ranges *, uint64_t, uint64_t, uint64_t);
extern int feo_gml_snapshot(const feo_gml_ranges *, feo_gml_snap *, uint64_t);
extern void feo_gml_collect(const void *, uint64_t, uint64_t, feo_gml_shadows *);
extern void feo_gml_learn(feo_gml_ranges *, const uint32_t *, const uint8_t *, uint64_t,
    const feo_gml_shadows *, int, feo_gml_report *);
static NSMutableArray<id<MTLBuffer>> *g_gml_free;
static feo_gml_ranges gml_ranges = { .gen = 1 };
static feo_gml_snap gml_snap;
#define g_gml_lo gml_ranges.lo
#define g_gml_hi gml_ranges.hi
#define g_gml_last_sub gml_ranges.last
#define g_gml_gen gml_ranges.gen
#define g_gml_logs gml_ranges.logs
#define g_gml_miss gml_ranges.miss
#define g_gml_n gml_ranges.n
#define g_gml_stable gml_ranges.stable
#define g_gml_over gml_ranges.over
#define g_gml_snap_lo gml_snap.lo
#define g_gml_snap_hi gml_snap.hi
#define g_gml_snap_hot gml_snap.hot
#define g_gml_snap_n gml_snap.n
#define g_gml_snap_raw_n gml_snap.raw
#define g_gml_snap_sub gml_snap.sub
#define g_gml_snap_gen gml_snap.gen
#define g_gml_snap_key gml_snap.key
"#,
    )?;
    splice(
        src,
        "static int gml_insert_locked(",
        "static void gml_read(id<MTLBuffer>",
        r#"static inline __attribute__((unused)) int gml_insert_locked(uint64_t lo, uint64_t hi, uint64_t sub) {
    return feo_gml_insert(&gml_ranges, lo, hi, sub);
}
"#,
    )?;
    splice(
        src,
        "    int nr = 0, unchecked = 0; static uint64_t rlo[GSR_N]",
        "        if (writes) {\n            post_op range",
        r#"    static feo_gml_shadows refs;
    static feo_gml_report report;
    pthread_mutex_lock(&g_gml_mu);
    if (predicted) {
        pthread_mutex_lock(&g_gsr_mu);
        feo_gml_collect(g_gsr, g_gsr_n, fence, &refs);
        pthread_mutex_unlock(&g_gsr_mu);
    }
    feo_gml_learn(&gml_ranges, w, t, cur_sub, predicted ? &refs : NULL, writes != nil, &report);
    added = report.added;
    shadowed = report.shadowed;
    int nr = predicted ? refs.n : 0, unchecked = predicted && refs.unchecked;
    for (int i = 0; i < report.count; ++i) {
        feo_gml_hit hit = report.hits[i];
        uint64_t e[2]; memcpy(e, t + (size_t)hit.index * DMSH_GMEM_MAP_ENTRY, sizeof e);
"#,
    )?;
    splice(
        src,
        "        if (g_gml_over) continue;",
        "        os_unfair_lock_lock(&g_mu); int p = pool_peek(e[0]);",
        "        if (!hit.learned) continue;\n",
    )?;
    splice(
        src,
        "        added++;\n        if (g_gml_n <= 64)",
        "    uint64_t logs = g_gml_logs,",
        r#"        if (hit.learned <= 64) MLOG("raw global memory: stores reach %#llx..%#llx (pool table entry %d)",
            (unsigned long long)e[0], (unsigned long long)e[1], hit.index);
    }
"#,
    )?;
    splice(
        src,
        "    int predict = !g_gml_over && g_gml_stable >= GML_STABLE;",
        "    { static int said; if (predict && !said++)",
        "    int n = feo_gml_snapshot(&gml_ranges, &gml_snap, g_sub_serial);\n    int predict = n >= 0;\n",
    )?;
    splice(
        src,
        "    int n = 0;\n    if (predict) {\n        if (g_gml_snap_sub",
        "    pthread_mutex_unlock(&g_gml_mu);",
        "",
    )
}
