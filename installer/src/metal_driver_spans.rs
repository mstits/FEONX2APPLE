//! Keep the renderer's lock, allocation and Objective-C lifetime boundaries.
//! Rust resolves guest ranges and computes cache limits across those boundaries.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    // Keep the section boundary used by the standalone index comparison.
    splice(
        src,
        "static int vseg_clear_skip_locked(",
        "static void pool_gone_release(",
        r#"static int vseg_clear_skip_locked(uintptr_t lo, uintptr_t hi, int check) {
    extern int feo_vseg_clear_skip(uintptr_t, uintptr_t, int);
    return feo_vseg_clear_skip(lo, hi, check);
}
"#,
    )?;
    splice(
        src,
        "void mtl_vbuf_add(",
        "static void vtex_add(",
        r#"extern void bbuf_drop_range(uintptr_t, uintptr_t);
extern int big_bbuf_bound(uint64_t, uintptr_t, uintptr_t, uintptr_t *, uintptr_t *);
typedef struct {
    const void *key;
    uintptr_t lo, hi, ordinary_lo, ordinary_hi;
    int action, cursor, record, large, noted, still;
} feo_detach;
_Static_assert(sizeof(feo_detach) == 64, "Unexpected pool detach ABI");
extern const void *feo_pool_detach_next(feo_detach *);
enum { FEO_REMOVE = 0, FEO_CHUNKS = 3, FEO_SUBSUMED = 4, FEO_COVERED = 5, FEO_TEXTURE = 6 };
// g_keep pins each buffer until the native strong reference takes over.
static NSMutableArray<id<MTLBuffer>> *pool_detach(feo_detach *d, NSMutableArray<id<MTLBuffer>> *prior) {
    NSMutableArray<id<MTLBuffer>> *gone = prior;
    const void *raw;
    while ((raw = feo_pool_detach_next(d))) {
        id<MTLBuffer> b = (__bridge id<MTLBuffer>)raw;
        [g_keep removeObject:b];
        if (!gone) gone = [NSMutableArray array];
        [gone addObject:b];
        if (!g_dead_pools) g_dead_pools = [NSHashTable weakObjectsHashTable];
        [g_dead_pools addObject:b];
    }
    return gone;
}
"#,
    )?;
    splice(
        src,
        "        // Reclaim any sparse segment or ordinary pool",
        "        if (gone) pool_gone_release(gone);",
        r#"        feo_detach d = {.action = FEO_TEXTURE, .lo = lo, .hi = hi};
        gone = pool_detach(&d, nil);
"#,
    )?;
    splice(
        src,
        "static void vtex_del(uint64_t serial) {",
        "// On-demand residency of memory pools:",
        "extern void vtex_del(uint64_t);\n",
    )?;
    splice(
        src,
        "static void big_moved(",
        "// Replaced pool-run ranges",
        "extern void big_moved(int);\n",
    )?;
    splice(
        src,
        "static void prun_note_locked(",
        "// The no-copy buffer goes through deferred release",
        r#"typedef struct { vrange_tab *table; size_t *count; _Atomic size_t *mirror; } feo_registry;
typedef struct {
    pool_ent **pools;
    int *count, *last, *spans, **order;
    uintptr_t **max_hi;
    void (*sort)(void);
    int (*first)(uintptr_t);
    big_pool *big;
    int *nbig;
    feo_registry vbuf, bbuf, vtex;
    _Atomic uint64_t *gen, *vgen;
    os_unfair_lock *mu, *leaf;
    int (*touch)(uintptr_t, uintptr_t);
    void (*unmap)(uintptr_t, uintptr_t);
    void *notes;
    _Atomic uint64_t *sequence;
    int *valid, *resident;
    _Atomic unsigned *chunked, *large_count;
    void (*before_remove)(int, int);
    int (*skippable)(const pool_ent *);
} feo_span_state;
_Static_assert(sizeof(feo_span_state) == 264 && sizeof(pool_ent) == 104 &&
    __builtin_offsetof(pool_ent, res) == 48 && __builtin_offsetof(pool_ent, end) == 64 &&
    __builtin_offsetof(pool_ent, flags) == 96 && sizeof(big_pool) == 64 &&
    __builtin_offsetof(big_pool, chunk) == 40 && sizeof(g_prun[0]) == 32 &&
    PRUN_N == 1024 && BIG_S == 0x1000000 && MTL_LEN_UNKNOWN == UINT64_MAX &&
    REACH_WHOLE == 0 && REACH_END == 1 && REACH_SHORT == 2 && REACH_SPAN == 3 &&
    NVN_MEMORY_POOL_FLAGS_VIRTUAL == 0x200, "Unexpected pool lookup ABI");
const feo_span_state feo_spans = {
    &g_pools, &g_npool, &g_plast, &g_nspan, &g_pidx, &g_pidx_maxhi,
    pidx_sort, pidx_first_base_overlap, g_big, &g_nbig,
    {&g_vbuf, &g_vbuf.n, &g_vbuf_n}, {&g_bbuf, &g_bbuf.n, &g_bbuf_n},
    {&g_vtex, &g_vtex.n, &g_vtex_n}, &g_pool_gen, &g_vbuf_gen, &g_mu, &g_bbuf_lk,
    vtouch_add_locked, vtouch_drop_range_locked, g_prun, &g_prun_gen,
    &g_pidx_ok, &g_pool_res_n, &g_big_chunked_n, &g_big_n,
    pidx_before_swap_remove_locked, pool_vtex_skippable_locked
};
extern void feo_prun_note(uint64_t, uint64_t, const void *);
extern int prun_notes_take(uint64_t *, uint64_t (*)[2], const void **, int *, int);
"#,
    )?;

    splice(
        src,
        "    as_drop_pool(mem);\n    int bg = -1, noted",
        "// Once out of the table and with g_pool_gen bumped",
        r#"    as_drop_pool(mem);
    feo_detach d = {.action = FEO_REMOVE, .key = mem, .record = record_run};
    pool_detach(&d, gone);
    if (d.hi > d.lo) gsb_tmp_drop_range(d.lo, d.hi);
    if (d.ordinary_hi > d.ordinary_lo) {
        gsb_tmp_drop_range(d.ordinary_lo, d.ordinary_hi);
        if (!d.still) vtouch_drop_range_locked(d.ordinary_lo, d.ordinary_hi);
    }
}
"#,
    )?;
    splice(
        src,
        "static void big_take_chunks_locked(",
        "    memset(b->chunk, 0,",
        r#"static void big_take_chunks_locked(big_pool *b, NSMutableArray<id<MTLBuffer>> *gone) {
    feo_detach d = {.action = FEO_CHUNKS, .key = b->mem};
    pool_detach(&d, gone);
"#,
    )?;
    // Leave the original chunk allocation, retirement and publication together.
    splice(
        src,
        "// The entry of a large pool for [addr, addr + len):",
        "    int n = big_new(b, lo, lo + BIG_S, end,",
        r#"static int big_make_chunk(big_pool *b, uintptr_t lo, uintptr_t end, int i) {
    uintptr_t k = (lo - b->a) >> 24;
"#,
    )?;
    splice(
        src,
        "static int pool_held_impl(",
        "// Create or reuse a cross-segment",
        r#"extern int pool_held(uint64_t, uint64_t);
extern int pool_held_base(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "    // Retire any smaller REACH_SPAN strictly subsumed",
        "    if (g_npool < 0) MDIE(",
        r#"    @autoreleasepool {
        feo_detach d = {.action = FEO_SUBSUMED, .lo = lo, .hi = hi};
        NSMutableArray<id<MTLBuffer>> *gone = pool_detach(&d, nil);
        if (gone) pool_gone_release(gone);
    }
"#,
    )?;
    splice(
        src,
        "// Find an existing resident REACH_SPAN",
        "// The entry for a GPU use of [addr, addr + len):",
        r#"static void vspan_reclaim_covered_locked(uintptr_t lo, uintptr_t hi) {
    @autoreleasepool {
        feo_detach d = {.action = FEO_COVERED, .lo = lo, .hi = hi};
        NSMutableArray<id<MTLBuffer>> *gone = pool_detach(&d, nil);
        if (gone) pool_gone_release(gone);
    }
}
"#,
    )?;
    splice(
        src,
        "// The entry for a GPU use of [addr, addr + len):",
        "static int pool_find_ex(",
        r#"typedef struct {
    big_pool *big;
    uintptr_t lo, hi, end, min_lo;
    int old, cache;
} feo_span_plan;
_Static_assert(sizeof(feo_span_plan) == 48, "Unexpected pool plan ABI");
enum { FEO_WHOLE = -2, FEO_CHUNK = -3, FEO_SPAN = -4 };
extern int feo_span_resolve(uint64_t, uint64_t, feo_span_plan *);
extern void feo_span_cache(const feo_span_plan *, int, uintptr_t *, uintptr_t *, int *, int *);
// No Metal allocation or deferred release crosses a Rust frame. A new
// span can move the pool table, so compute cache limits only afterwards.
static int pool_find_ex_pc(uint64_t addr, uint64_t len, const char *why, const void **promote_mem, uintptr_t *pc_lo, uintptr_t *pc_hi, int *pc_reach, int *pc_whole_ord) {
    feo_span_plan p;
    int i = feo_span_resolve(addr, len, &p);
    if (i == FEO_WHOLE) {
        if (promote_mem && p.big->has_chunks && big_can_drain_now()) {
            *promote_mem = p.big->mem;
            return -2;
        }
        return big_full_locked(p.big, why);
    }
    if (i == FEO_CHUNK) i = big_make_chunk(p.big, p.lo, p.end, p.old);
    else if (i == FEO_SPAN) i = vspan_get_locked(p.lo, p.hi);
    if (i >= 0 && p.cache && (pc_lo || pc_whole_ord))
        feo_span_cache(&p, i, pc_lo, pc_hi, pc_reach, pc_whole_ord);
    return i;
}
"#,
    )?;
    splice(
        src,
        "// The entry that holds addr, or -1, making no buffer:",
        "static int mtl_lookup_why_ex(",
        r#"extern int pool_peek(uint64_t);
extern uint64_t pool_wired_bytes_locked(uintptr_t, uintptr_t);
extern int mtl_pool_span_flags(uint64_t, uint64_t *, uint64_t *, uint32_t *);
"#,
    )
}
