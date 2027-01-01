//! Keep Metal object access, blocks and the existing teardown-owned arrays in
//! the renderer. Registration, dirty logs and index walks run in Rust.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    for function in [
        "treg_finish_submission",
        "treg_sparse_notes",
        "treg_sampled_pkg_notes",
        "treg_ghost_touch_sub",
        "treg_drop_serial_views",
        "treg_retire_serial",
    ] {
        splice(
            src,
            &format!("static void {function}("),
            "(",
            &format!("extern void {function}"),
        )?;
    }
    splice(
        src,
        "static void treg_drop_transient_all(int force);",
        "static void pool_seen_clear",
        "",
    )?;
    splice(
        src,
        "static void ser_sync(void) {",
        "static inline uint64_t treg_ep",
        "extern void ser_sync(void);\n",
    )?;
    splice(
        src,
        "static void spkg_cell_add(",
        "// Sparse mappings as serial notes.",
        r#"extern void treg_sampled_pkg_add(int);
extern void treg_sampled_pkg_del(int);
"#,
    )?;
    splice(
        src,
        "static void treg_sparse_notes(void) {",
        "                if (rp->t.d.target == NVN_TEXTURE_TARGET_BUFFER) {",
        r#"// Only the physical backing check needs access to the Objective-C objects.
int feo_registry_physical(const treg_t *rp, int sp_npg, const uint64_t *sp_blks, int sp_nblks) {
    uint64_t lo = (uint64_t)(uintptr_t)rp->t.mem;
    int write_hit = 0;
"#,
    )?;
    splice(
        src,
        "            }\n        }\n        if (!hit && !write_hit) continue;",
        "static int *g_treg_transient;",
        "    return write_hit;\n}\n",
    )?;
    splice(
        src,
        "static void treg_unlink(",
        "static void pool_snap_res_check(void);",
        "",
    )?;
    splice(
        src,
        "static void treg_drop_transient_all(int force) {",
        "// Texture views by the Metal texture",
        "",
    )?;
    splice(
        src,
        "static void imshape_treg_idx(",
        "// Which texture IDs shaders read through a pool",
        r#"extern void imshape_treg_idx(int, const tex_t *, int);
typedef void (^feo_drop_owner)(const uint64_t *, size_t);
static void feo_drop_notify(const void *block, const uint64_t *serials, size_t count) {
    ((__bridge feo_drop_owner)block)(serials, count);
}
extern void feo_treg_finalize_locked(const void *, const void *, void (*)(const void *, const uint64_t *, size_t));
static void treg_finalize_pool(const void *pool, feo_drop_owner drop_owner) {
    os_unfair_lock_lock(&g_rmu);
    vc_drop_pool(pool);
    feo_treg_finalize_locked(pool, (__bridge const void *)drop_owner, feo_drop_notify);
    os_unfair_lock_unlock(&g_rmu);
}
"#,
    )?;
    splice(
        src,
        "void mtl_reg_tex_gone(int tid) {",
        "static int treg_log_want(",
        "extern void mtl_reg_tex_gone(int);\n",
    )?;
    splice(
        src,
        "static int reg_tex_locked_ex(",
        "    if (logged_want)",
        r#"_Static_assert(sizeof(treg_t) == 600 && sizeof(tex_t) == 128 && sizeof(view_t) == 16 &&
    sizeof(spkg_cell) == 16 && sizeof(imshape_bucket) == 16 && sizeof(imshape_key) == 16 &&
    sizeof(samp_par) == 40 && offsetof(samp_par, border) == 24 &&
    offsetof(treg_t, view_span) == 24 && offsetof(treg_t, view_ser) == 48 && offsetof(treg_t, used) == 76 &&
    offsetof(treg_t, t) == 88 && offsetof(treg_t, t.d.target) == 92 && offsetof(treg_t, t.d.flags) == 100 &&
    offsetof(treg_t, t.L.size) == 136 && offsetof(treg_t, t.mem) == 176 && offsetof(treg_t, t.pool) == 184 &&
    offsetof(treg_t, t.off) == 192 && offsetof(treg_t, t.serial) == 208 && offsetof(treg_t, v) == 216 &&
    offsetof(treg_t, has_v) == 232 && offsetof(treg_t, view_stamp) == 256 && offsetof(treg_t, prev) == 488 &&
    offsetof(treg_t, gone) == 508 && offsetof(treg_t, transient_sub) == 512 && offsetof(treg_t, sp) == 521 &&
    offsetof(treg_t, in_pool) == 524 && offsetof(treg_t, reg_frame) == 552 && offsetof(treg_t, stand_no) == 561 &&
    offsetof(treg_t, sampled_pkg) == 562 && offsetof(treg_t, sampled_pkg_pos) == 564 &&
    offsetof(treg_t, sampled_pkg_aux_pos) == 568 && offsetof(treg_t, sampled_pkg_lo) == 576 &&
    offsetof(treg_t, used_sub) == 592 && NVN_TEXTURE_TARGET_BUFFER == 10 && NVN_TEXTURE_TARGET_RECTANGLE == 7 &&
    (NVN_TEXTURE_FLAGS_LINEAR | NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET) == 80 && STAND_WAIT == 2 &&
    SPKG_CELL_SHIFT == 18 && SPKG_MAX_CELLS == 64 && PRUN_N == 1024 && SER_LOG == 32768 &&
    OWN_NOTE_GHOST_EVICT == 1, "Rust descriptor registry layout");
typedef struct { int **ids; size_t *len, *cap; } feo_id_list;
const struct {
    os_unfair_lock *lock; treg_t **textures;
    feo_id_list all, untracked, large, sparse;
    _Atomic size_t *live, *untracked_live; nvn_hmap *cells;
    _Atomic uint64_t *run_gen; uint64_t *mapping, *runs, *shadow, *pages, *writes, *overflow;
    uint64_t (**map_buf)[2], (**run_buf)[2], (**shadow_buf)[2], **serials; size_t *capacity;
    void (*drop_buffers)(const void *const *, int);
    nvn_hmap *serial_index, *pool_index; os_unfair_lock *serial_lock;
} feo_texture_registry = {
    &g_rmu, &g_treg,
    {&g_sampled_pkg_ids, &g_sampled_pkg_n, &g_sampled_pkg_cap},
    {&g_sampled_pkg_nospan, &g_sampled_pkg_nospan_n, &g_sampled_pkg_nospan_cap},
    {&g_sampled_pkg_large, &g_sampled_pkg_large_n, &g_sampled_pkg_large_cap},
    {&g_treg_sp, &g_ntreg_sp, &g_treg_sp_cap},
    &g_sampled_pkg_live, &g_sampled_pkg_nospan_live, &g_sampled_pkg_cells,
    &g_prun_gen, &g_sp_noted, &g_prun_noted, &g_sp_sh_noted, &g_sp_dlog_noted, &g_sp_notes_sw, &g_sp_notes_over,
    &g_sp_notes_r, &g_sp_notes_pr, &g_sp_notes_shr, &g_sp_notes_ser, &g_sp_notes_ser_cap,
    tb2_gone_drop_bufs, &g_treg_serial, &g_treg_pool, &g_treg_ser_lk
};
typedef void (*feo_reg_index)(int, const tex_t *, int);
const struct {
    int *count; uint64_t **occupied; int *words;
    feo_id_list transient; uint64_t *transient_gen; int *any; uint64_t *retired_used, *submission, *epoch, *synced;
    _Atomic uint64_t *serials, *locations, *feedback, *frame; _Atomic int *rectangle;
    nvn_hmap *shape; int (*shape_wants)(const tex_t *); feo_reg_index pair, alias;
    void (*bump)(int,int), (*clear)(int), (*retype)(int), (*drop_views)(treg_t *), (*drop_stand)(treg_t *);
    int (*shared)(const tex_t *), (*target)(const tex_t *, const view_t *); uint64_t (*location)(const tex_t *);
} feo_lifetime = {
    &g_ntreg, &g_treg_occ, &g_ntreg_occ,
    {&g_treg_transient, &g_ntreg_transient, &g_treg_transient_cap}, &g_treg_trans_gen,
    &g_treg_sub_transient_any, &g_retired_used_sub, &g_sub_serial, &g_treg_ep, &g_ser_synced,
    g_tser, g_tloc, &g_fbc_gen, &g_cur_frame, &g_has_rect_tex, &g_imshape_treg, imshape_treg_wants,
    bcp_idx, ua_reg_idx, reg_bump, pool_seen_clear, pool_seen_retype, treg_drop_views, treg_drop_stand,
    alias_shared, tex_reg_target_of, tex_loc_tag
};
extern int reg_tex_locked(int, const tex_t *, const view_t *);
extern int feo_treg_unreg_range(int, int, int);
void mtl_unreg_tex_range(int base, int count) {
    if (count <= 0 || (int64_t)base + count <= 0) return;
    int want = treg_log_want(), logged_want = feo_treg_unreg_range(base, count, want);
"#,
    )?;
    splice(
        src,
        "void mtl_reg_samp(int sid, const samp_par *sp) {",
        "// Handles of deferred binds",
        r#"typedef struct { void ***views; uint64_t **ids; } feo_sampler_variant;
const struct {
    samp_par **params; uint8_t **valid; uint64_t **occupied; int *words, *count;
    float (**weights)[4]; feo_sampler_variant variants[6];
    _Atomic int *border; _Atomic uint64_t *open, *committed;
} feo_samplers = {
    &g_sreg, &g_sreg_ok, &g_sreg_occ, &g_nsreg_occ, &g_nsreg, &g_sbk,
    {{&g_sview, &g_srid}, {&g_sview_w, &g_srid_w}, {&g_sview_g, &g_srid_g},
     {&g_sview_wg, &g_srid_wg}, {&g_sview_u, &g_srid_u}, {&g_sview_wu, &g_srid_wu}},
    &g_border_any, &g_sub_open, &g_fence
};
extern void mtl_reg_samp(int, const samp_par *);
extern void mtl_unreg_samp_range(int, int);
void feo_sampler_retire(void *const *old, size_t n, uint64_t fence, int bulk) {
    @autoreleasepool {
        if (bulk) defer_objs_at(old, n, 1, fence);
        for (size_t i = 0; i < n; i++) {
            if (!bulk) defer_obj_at((__bridge id)old[i], 1, fence);
            CFRelease(old[i]);
        }
    }
}
"#,
    )
}
