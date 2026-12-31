//! The renderer owns the pool table, validity flag and g_mu. All indexing
//! and prefix updates run in Rust while that lock is held.
pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    super::splice(
        src,
        "static int pidx_cmp(",
        "static int vseg_clear_skip_locked(",
        r#"_Static_assert(REACH_SPAN == 3 && sizeof(pool_ent) == 104 &&
    __builtin_offsetof(pool_ent, lo) == 0 && __builtin_offsetof(pool_ent, hi) == 8 &&
    __builtin_offsetof(pool_ent, reach) == 72, "Unexpected memory pool ABI");
extern void feo_pidx_sort(const pool_ent *, int, int **, uintptr_t **, int *);
extern void feo_pidx_insert(const pool_ent *, int, int **, uintptr_t **, int *, int);
extern int feo_pidx_remove(const pool_ent *, int, int *, uintptr_t *, int, int);
extern int feo_pidx_first_base_overlap(const pool_ent *, int, const int *, uintptr_t);
static void pidx_sort(void) {
    if (g_pidx_ok) return;
    feo_pidx_sort(g_pools, g_npool, &g_pidx, &g_pidx_maxhi, &g_pidx_cap);
    g_pidx_ok = 1;
}
static void pidx_insert_locked(int idx) {
    if (g_pidx_ok)
        feo_pidx_insert(g_pools, g_npool, &g_pidx, &g_pidx_maxhi, &g_pidx_cap, idx);
}
static void pidx_before_swap_remove_locked(int rm, int last) {
    if (g_pidx_ok)
        g_pidx_ok = feo_pidx_remove(g_pools, g_npool, g_pidx, g_pidx_maxhi, rm, last);
}
static int pidx_first_base_overlap(uintptr_t lo) {
    return feo_pidx_first_base_overlap(g_pools, g_npool, g_pidx, lo);
}
"#,
    )
}
