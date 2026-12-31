//! Keep the Metal driver's reset, completion and teardown paths attached
//! to the same arrays that Rust indexes on the submit thread.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static uint32_t g_pend_lv;",
        "typedef struct { int32_t e, next; } pend_node;",
        "",
    )?;
    splice(
        src,
        "static pend_node *g_pend_node;",
        "typedef struct { uint64_t lo; size_t off;",
        "",
    )?;
    splice(
        src,
        "static upd_ent *g_upd;",
        "// Other writes to guest memory in this submission,",
        r#"typedef struct {
    uint64_t *lo, *hi;
    uint8_t *kind;
    uint32_t *updates;
    upd_ent *descriptors;
    pend_node *nodes;
    int *indices;
    uint64_t min, max;
    int len, cap, node_len, node_cap, over;
    uint32_t levels, generation;
    int32_t heads[PEND_HB];
    uint32_t tags[PEND_HB];
} feo_pending;
_Static_assert(PEND_HB == 8192 && PEND_SPAN == 8 && PEND_LAST_SPAN == 64 && PEND_LV == 16 &&
    sizeof(pend_node) == 8 && sizeof(upd_ent) == 32 && sizeof(feo_pending) == 65640 &&
    __builtin_offsetof(feo_pending, heads) == 100, "Unexpected pending write ABI");
static feo_pending feo_pend = { .generation = 1 };
static int g_nupd;
#define g_pend_lo feo_pend.lo
#define g_pend_hi feo_pend.hi
#define g_pend_kind feo_pend.kind
#define g_pend_upd feo_pend.updates
#define g_upd feo_pend.descriptors
#define g_pend_node feo_pend.nodes
#define g_ubp_idx feo_pend.indices
#define g_pend_min_lo feo_pend.min
#define g_pend_max_hi feo_pend.max
#define g_npend feo_pend.len
#define g_pend_cap feo_pend.cap
#define g_npnode feo_pend.node_len
#define g_pnode_cap feo_pend.node_cap
#define g_pend_over feo_pend.over
#define g_pend_lv feo_pend.levels
#define g_pend_gen feo_pend.generation
#define g_pend_head feo_pend.heads
#define g_pend_hgen feo_pend.tags
void *feo_pending_resize(void *p, size_t len) { return realloc(p, len); }
"#,
    )?;
    splice(
        src,
        "static gwi_ent *g_gwi_tmp;",
        "enum { SBW_INIT =",
        r#"_Static_assert(sizeof(gwi_ent) == 24 && sizeof(gwi_set) == 24 &&
    __builtin_offsetof(gwi_set, max_fence) == 16, "Unexpected interval ABI");
static gwi_set feo_gwi_scratch;
#define g_gwi_tmp feo_gwi_scratch.v
#define g_gwi_tcap feo_gwi_scratch.cap
#ifdef GWI_T_READ
static void feo_observe_interval(void) { GWI_T_READ(); }
void (*const feo_gwi_read)(void) = feo_observe_interval;
#else
void (*const feo_gwi_read)(void) = NULL;
#endif
static inline void gwi_clear(gwi_set *w) { w->n = 0; w->max_fence = 0; }
extern int gwi_first(const gwi_set *, uint64_t);
extern int gwi_live(const gwi_set *, uint64_t, uint64_t, uint64_t);
extern uint64_t gwi_fence(const gwi_set *, uint64_t, uint64_t, uint64_t);
extern int feo_gwi_put(gwi_set *, gwi_set *, const uint64_t *, const uint64_t *, size_t, int, uint64_t);
static int gwi_put(gwi_set *w, const uint64_t *lo, const uint64_t *hi, size_t step, int n, uint64_t fence) {
    return feo_gwi_put(w, &feo_gwi_scratch, lo, hi, step, n, fence);
}
"#,
    )?;
    splice(
        src,
        "static sbw_ent *g_sbwp;",
        "static uint64_t *g_hw_sub;",
        r#"enum { SBW_GPU = 1, SBW_REPORT = 2 };
typedef struct {
    sbw_ent *pages;
    uint32_t *list;
    uint32_t cap, shift, count;
    int over;
    gwi_set wide;
} feo_storage;
_Static_assert(SBW_INIT == 16384 && SBW_WPAGES == 64 && sizeof(sbw_ent) == 16 &&
    __builtin_offsetof(sbw_ent, hi) == 14 && sizeof(feo_storage) == 56 &&
    __builtin_offsetof(feo_storage, wide) == 32, "Unexpected storage write ABI");
static feo_storage feo_sbw;
#define g_sbwp feo_sbw.pages
#define g_sbw_list feo_sbw.list
#define g_sbw_cap feo_sbw.cap
#define g_sbw_shift feo_sbw.shift
#define g_nsbw feo_sbw.count
#define g_sbw_over feo_sbw.over
#define g_sbw_w feo_sbw.wide
extern int feo_sbw_slot(feo_storage *, uint32_t, uint64_t, int);
static int sbw_slot(uint64_t page, int add) {
    return feo_sbw_slot(&feo_sbw, g_pend_gen, page, add);
}
"#,
    )?;
    splice(src, "static int gwi_covers(", "static int ubd_dirty(", "")?;
    splice(
        src,
        "static int sbw_record_range(",
        "typedef struct { uint64_t lo, n, sub, fence,",
        r#"extern int feo_sbw_record(feo_storage *, gwi_set *, uint32_t, uint64_t, uint64_t, int);
static int sbw_record_range(uint64_t lo, uint64_t n, int src) {
    return feo_sbw_record(&feo_sbw, &feo_gwi_scratch, g_pend_gen, lo, n, src);
}
"#,
    )?;
    splice(
        src,
        "static int sbw_hits(",
        "// The bytes a writable storage binding",
        r#"extern int feo_sbw_hits(const feo_storage *, uint32_t, uint64_t, uint64_t, int);
static int sbw_hits(uint64_t lo, uint64_t hi) {
    return feo_sbw_hits(&feo_sbw, g_pend_gen, lo, hi, 0);
}
static int sbw_hits_exact(uint64_t lo, uint64_t hi) {
    return feo_sbw_hits(&feo_sbw, g_pend_gen, lo, hi, 1);
}
"#,
    )?;
    splice(
        src,
        "static int pend_put(",
        "static int pend_add(",
        r#"extern int feo_pend_put(feo_pending *, uint64_t, uint64_t, int, uint64_t *);
static int pend_put(uint64_t dst, uint64_t n, int kind) {
    return feo_pend_put(&feo_pend, dst, n, kind, &g_hu_gen);
}
"#,
    )?;
    splice(
        src,
        "static int pend_last(",
        "static int pend_hits(",
        r#"extern int feo_pend_last(const feo_pending *, uint64_t, uint64_t);
static int pend_last(uint64_t a, uint64_t n) {
    return feo_pend_last(&feo_pend, a, n);
}
"#,
    )?;
    Ok(())
}
