//! Adapt the deferred uniform index in the pinned Metal renderer. Sparse
//! mapping callbacks and the ownership of buffer objects stay with replay.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "enum { UBD_PF = 1024, UBD_PF_MAX",
        "    g_ubd_has_alias = 0; g_ubd_phys_unknown = 0; g_ubd_nprun = 0;",
        r#"typedef struct { uint64_t lo, hi; } ubd_cov_ent;
typedef struct { uint64_t lo, hi, ver, sgen, shadow; int8_t hits, covers, phits, ahits; } ubd_memo_ent;
enum { UBD_PF = 1024, UBD_BM_SHIFT = 21, UBD_BM_DIRTY_MAX = 2048, UBD_MEMO = 512 };
static const uint64_t UBD_BM_BASE = 0x7000000000ull;
typedef struct {
    uint64_t pages[UBD_PF], bitmap[(1u << UBD_BM_SHIFT) / 64];
    uint32_t dirty[UBD_BM_DIRTY_MAX];
    ubd_cov_ent coverage[UBD_MAX];
    ubd_memo_ent memo[UBD_MEMO];
} feo_ubd_storage;
typedef struct {
    uint64_t env_lo, env_hi, base, ver, hitn;
    int wide, anchored, dirty_count, dirty_overflow, occupied, full, count, overflow;
    feo_ubd_storage *data;
} feo_ubd_index;
_Static_assert(UBD_MAX == 512 && UBD_PRUN_MAX == 128 &&
    sizeof(ubd_ent) == 56 && __builtin_offsetof(ubd_ent, plo) == 16 &&
    sizeof(ubd_prun_ent) == 16 && sizeof(ubd_cov_ent) == 16 &&
    sizeof(ubd_memo_ent) == 48 && __builtin_offsetof(ubd_memo_ent, hits) == 40 &&
    sizeof(feo_ubd_index) == 80 && __builtin_offsetof(feo_ubd_index, data) == 72 &&
    sizeof(feo_ubd_storage) == 311296, "Unexpected deferred uniform ABI");

// Keep the large arrays zero-filled and retain the replay and teardown names.
static feo_ubd_storage g_ubd_store;
static feo_ubd_index g_ubd_index = {
    .env_lo = UINT64_MAX, .base = UBD_BM_BASE, .ver = 1, .data = &g_ubd_store
};
#define g_ubd_env_lo g_ubd_index.env_lo
#define g_ubd_env_hi g_ubd_index.env_hi
#define g_ubd_ver g_ubd_index.ver
#define g_ubd_hitn g_ubd_index.hitn
#define g_ubd_bm_base g_ubd_index.base
#define g_ubd_bm_anchored g_ubd_index.anchored
#define g_ubd_bm_n g_ubd_index.dirty_count
#define g_ubd_bm_over g_ubd_index.dirty_overflow
#define g_ubd_bm_dirty g_ubd_store.dirty
#define g_ubd_pf_n g_ubd_index.occupied
#define g_ubd_pf_full g_ubd_index.full
#define g_ubd_cov g_ubd_store.coverage
#define g_nubd_cov g_ubd_index.count
#define g_ubd_cov_over g_ubd_index.overflow

extern void feo_ubd_add(feo_ubd_index *, uint64_t, uint64_t);
extern void feo_ubd_reset(feo_ubd_index *);
extern ubd_memo_ent *feo_ubd_memo(feo_ubd_index *, uint64_t, uint64_t);
extern int feo_ubd_scan(const feo_ubd_index *, const ubd_ent *, size_t, uint64_t, uint64_t);
extern int feo_ubd_hits(feo_ubd_index *, const ubd_ent *, size_t, uint64_t, uint64_t);
extern int feo_ubd_covers(feo_ubd_index *, const ubd_ent *, size_t, uint64_t, uint64_t);
extern int feo_ubd_physical(const ubd_ent *, size_t, const ubd_prun_ent *, size_t, uint64_t, uint64_t, int, uint64_t);

static void ubd_pf_add(uint64_t lo, uint64_t hi) {
    feo_ubd_add(&g_ubd_index, lo, hi);
}
static void ubd_pf_reset(void) {
    feo_ubd_reset(&g_ubd_index);
"#,
    )?;
    splice(
        src,
        "static int ubd_hits_scan(",
        "static int g_ubd_phys_alias_only;",
        r#"static uint64_t g_vbuf_ubd_ver, g_vbuf_ubd_sgen; static uint16_t g_vbuf_ubd_clean;
static inline ubd_memo_ent *ubd_memo(uint64_t lo, uint64_t hi) {
    return feo_ubd_memo(&g_ubd_index, lo, hi);
}
static int ubd_hits_scan(uint64_t lo, uint64_t hi) {
    return feo_ubd_scan(&g_ubd_index, g_ubd, (size_t)g_nubd, lo, hi);
}
static int ubd_hits(uint64_t lo, uint64_t hi) {
    if (hi <= g_ubd_env_lo || lo >= g_ubd_env_hi) return 0;
    return feo_ubd_hits(&g_ubd_index, g_ubd, (size_t)g_nubd, lo, hi);
}
static int ubd_phys_run_scan(uint64_t lo, uint64_t hi, int alias_only, uint64_t delta, int valid) {
    if (hi <= lo || hi <= g_ubd_penv_lo || lo >= g_ubd_penv_hi) return 0;
    return feo_ubd_physical(g_ubd, (size_t)g_nubd, g_ubd_prun, (size_t)g_ubd_nprun,
                            lo, hi, alias_only && valid, delta);
}
"#,
    )?;
    splice(
        src,
        "static int ubd_covers(uint64_t lo, uint64_t hi) {",
        "// GPU address of the shadow of uniform range",
        r#"static int ubd_covers(uint64_t lo, uint64_t hi) {
    return feo_ubd_covers(&g_ubd_index, g_ubd, (size_t)g_nubd, lo, hi);
}
"#,
    )
}
