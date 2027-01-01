//! The submitter checks pending writes and retains ownership of the maps,
//! reverse index allocations and counters through renderer teardown.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static nvn_hmap g_ir =",
        "static int vc_on(void) {",
        r#"typedef struct {
    nvn_hmap entries;
    ir_level levels[2];
    ir_node *nodes;
    uint32_t len, cap, live;
    uint64_t candidates, checks, bad;
} feo_ir_cache;
_Static_assert(IR_MAX == 65536 && IR_SPAN == 8 && sizeof(ir_key) == 16 &&
    sizeof(ir_ent) == 56 && __builtin_offsetof(ir_ent, span) == 40 &&
    sizeof(ir_node) == 16 && sizeof(ir_level) == 48 &&
    sizeof(feo_ir_cache) == 176 && __builtin_offsetof(feo_ir_cache, nodes) == 128 &&
    __builtin_offsetof(feo_ir_cache, candidates) == 152, "Unexpected index-range ABI");
static feo_ir_cache feo_ir = {
    .entries = {.klen = sizeof(ir_key)},
    .levels = { {.map = {.klen = 8}}, {.map = {.klen = 8}} },
};
#define g_ir feo_ir.entries
#define g_ir_lv feo_ir.levels
#define g_ir_nodes feo_ir.nodes
#define g_ir_node_n feo_ir.len
#define g_ir_node_cap feo_ir.cap
#define g_ir_live feo_ir.live
#define g_ir_cand feo_ir.candidates
#define g_vc_checks feo_ir.checks
#define g_vc_bad feo_ir.bad
static uint64_t g_vc_stat, g_vc_conv, g_vc_whole;
extern void feo_ir_clear(feo_ir_cache *);
extern void feo_ir_gpu_write(feo_ir_cache *, uint64_t, uint64_t);
extern void feo_ir_minmax(const void *, int, int32_t, uint32_t *, uint32_t *);
extern int feo_ir_range(feo_ir_cache *, ir_key, int, uint32_t *, uint32_t *, int (*)(void));
"#,
    )?;
    splice(
        src,
        "static uint32_t ir_node_push(",
        "// Smallest and largest index of a direct indexed draw",
        r#"static void ir_clear(void) { feo_ir_clear(&feo_ir); }
static void vc_gpu_write(uint64_t dst, uint64_t n) {
    vk_gpu_write(dst, n ? n : 1);
    if (n && g_ir_live) feo_ir_gpu_write(&feo_ir, dst, n);
}
static void ix_minmax(const void *p, int isz, int32_t count, uint32_t *mn, uint32_t *mx) {
    feo_ir_minmax(p, isz, count, mn, mx);
}
"#,
    )?;
    splice(
        src,
        "    const void *p = (const void *)(uintptr_t)di->ibuf;\n    ir_key k",
        "// The vertex ids a direct draw reads:",
        r#"    ir_key key = {di->ibuf, di->count, di->itype};
    return feo_ir_range(&feo_ir, key, isz, mn, mx, vc_check);
}
"#,
    )?;
    splice(
        src,
        "static inline int ix_has_index(",
        "static int tri_restart_present(",
        "extern int ix_has_index(const uint8_t *, int, int32_t, uint32_t);\n",
    )
}
