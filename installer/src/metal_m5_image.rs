//! Storage-image views, lazy ShaderWrite upgrades and preparation. The ARC
//! renderer still owns the static caches and registers access to its helpers.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int img_atomic_ok(id<MTLTexture> t, const nvn_rbind *b);",
        "static inline id<MTLTexture> img_binding(",
        r#"extern int feo_m5_image_atomic(__unsafe_unretained id<MTLTexture>, const nvn_rbind *);
extern void *feo_m5_image_binding(int, const nvn_rbind *, uint64_t *, int *, uint8_t *);
#define img_atomic_ok feo_m5_image_atomic
#define img_binding_tt feo_m5_image_binding
"#,
    )?;
    splice(
        src,
        "static int img_pool_matches(",
        "static int *g_img_delta;",
        r#"extern void feo_m5_image_bound(int);
#define img_pool_note_bound feo_m5_image_bound
"#,
    )?;
    splice(
        src,
        "static inline int img_spkg_covered(",
        "static int *g_ipool_ids,",
        r#"extern size_t feo_m5_image_bytes(void);
static size_t img_pool_table_bytes(void) { return feo_m5_image_bytes(); }
"#,
    )?;
    splice(
        src,
        "// One element of an image pool table:",
        "// Resolve shader image writes before",
        POOLS,
    )?;
    splice(
        src,
        "typedef struct {\n    uint64_t writes, sparse, pairs;\n    int lazy, latched;",
        "static int image_inspect(",
        "",
    )?;
    splice(
        src,
        "// A bindless image pool (NVN_RB_IMGP) only flags",
        "static int bcp_kind(const tex_t *t);",
        "",
    )?;
    splice(
        src,
        "static void iprep_collect_comp_fams(",
        "static int *g_img_prep_ids;",
        "",
    )?;
    splice(
        src,
        "static int image_inspect(",
        "// Image atomics run natively",
        BRIDGE,
    )?;
    splice(
        src,
        "static int img_atomic_ok(id<MTLTexture> t, const nvn_rbind *b) {",
        "// Snapshot substitution for same-pass feedback sampling",
        "",
    )?;
    splice(
        src,
        "static int img_pool_writable_format(MTLPixelFormat pf, int target) {",
        "typedef struct {\n    int (*live)(const tex_t *),",
        r#"extern int feo_m5_image_writable(MTLPixelFormat, int);
static int img_pool_writable_format(MTLPixelFormat pf, int target) { return feo_m5_image_writable(pf, target); }
"#,
    )?;
    splice(
        src,
        "static id<MTLTexture> dummy_img_atomic(int dtt, int dpf, int wide) {",
        "// Snapshot substitution for same-pass feedback sampling",
        r#"extern void *feo_m5_image_dummy(void *, __strong id<MTLTexture> *, int, int, int, void (*)(id<MTLAllocation>, int));
static id<MTLTexture> dummy_img_atomic(int dtt, int dpf, int wide) {
    return (__bridge id<MTLTexture>)feo_m5_image_dummy((__bridge void *)g_dev, g_dummy_atomic_cache[dtt & 7], dtt, dpf, wide, res_add_at);
}
"#,
    )?;
    splice(
        src,
        "static inline void fb_pool_note_depth_write(id<MTLTexture> t) {",
        "static id<MTLBuffer> fb_pool_table(",
        r#"extern int feo_m5_image_depth(id<MTLTexture>, id<MTLTexture>, id<MTLTexture>);
static inline void fb_pool_note_depth_write(id<MTLTexture> t) {
    if (g_fb_pool_root && t && feo_m5_image_depth(t, g_fb_pool_root, g_fb_pool_snapshot)) g_fb_pool_dw_seq++;
}
"#,
    )?;
    splice(
        src,
        "static int fb_image_view(",
        "static uint64_t g_args_reg_seen,",
        r#"extern int feo_m5_image_feedback(int, const nvn_rbind *, id<MTLTexture>);
#define fb_image_view feo_m5_image_feedback
"#,
    )?;
    Ok(())
}

const BRIDGE: &str = r#"static int m5_image_tracked(id h) {
    NvPkg *p = [h isKindOfClass:[NvPkg class]] ? (NvPkg *)h : nil;
    return p && (p->ps || !p->sp_untracked);
}
static int m5_image_compressed(NvImageHeap *owner) { return owner->compressed; }
static uint64_t m5_image_dimensions(NvImageHeap *owner) { return atomic_load_explicit(&owner->valid_wh, memory_order_acquire); }
static void m5_image_aliases(void *ctx, void (*visit)(void *, const alias_key *, void *)) {
    own_alias_each_locked(^(const alias_key *key, id shared) { visit(ctx, key, (__bridge void *)shared); });
}
typedef struct m5_image_views {
    __typeof__(&tex_fast_rid_meta) fast;
    __typeof__(&img_fit_for) fit;
    int (*dev64)(void), (*class_view)(MTLTextureType, MTLPixelFormat, int);
    uint64_t (*dummy_ids)[4];
    _Atomic int *warning;
} m5_image_views;
const m5_image_views feo_m5_image_views = {
    tex_fast_rid_meta, img_fit_for, dev_atomic64, img_needs_class_view_pf, g_dummy_img_rid, &g_red_once[32]
};
typedef struct { int **ptr, *cap; } m5_image_scratch;
typedef struct { const nvn_rbind *bindings; int count; } m5_image_stage;
typedef struct {
    os_unfair_lock *lock;
    uint64_t **occupied;
    const feo_image_policy *policy;
    int *base;
    int *check;
    _Atomic uint64_t *pairs;
    uint64_t *barrier;
    _Atomic unsigned *compressed;
    os_unfair_lock *family_lock;
    comp_fam_ent **families;
    uint32_t *family_count;
    nvn_hmap *index;
    char *key;
    _Atomic uint64_t *latched;
    _Atomic int *made;
    img_prep_ent *entries;
    int *next;
    m5_image_scratch prepare, upgrade, decomp;
    __typeof__(&tbuf_view_format) buffer_format;
    __typeof__(&tbuf_format_view) buffer_view;
    __typeof__(&fit_layers) layers;
    __typeof__(&vc_get_registered) get_view;
    __typeof__(&vc_put_registered) put_view;
    __typeof__(&defer_obj_release) defer;
    int (*alias_shared)(const tex_t *);
    __typeof__(&treg_fam_pool_ok) family_ok;
    __typeof__(&tbuf_lead) lead;
    __typeof__(&res_check) check_resource;
    int (*sampled)(const treg_t *), (*tracked)(id);
    uint64_t (*epoch)(void);
    int (*fresh)(const treg_t *);
    __typeof__(&tex_wf_note_tex) note, wrote;
    __typeof__(&col_cc_inv) invalidate;
    __typeof__(&sparse_gpu_wrote) sparse_wrote;
    __typeof__(&tex_mtl_resolve) resolve;
    __typeof__(&tex_mtl_replay_ref) replay;
    __typeof__(&tex_atomic_alias) atomic_alias;
    __typeof__(&fam_owner) family;
    int (*is_compressed)(NvImageHeap *);
    uint64_t (*dimensions)(NvImageHeap *);
    __typeof__(&img_usage) usage;
    __typeof__(&fam_decompress) decompress;
    int (*alias_on)(void);
    __typeof__(&bcp_wrote) alias_wrote;
    __typeof__(&ua_before_read) read, write;
    __typeof__(&ua_pend_add) pend;
    __typeof__(&fam_is_valid) valid;
    __typeof__(&fam_prepare_write) prepare_write;
    __typeof__(&rp_end_at) end;
    __typeof__(&tex_upgrade) upgrade_texture;
    void (*dirty)(void);
    __typeof__(&bcp_find) paired;
    __typeof__(&tex_made) materialized;
    int (*bridge)(int, int);
    __typeof__(&ttype) texture_type;
    __typeof__(&m5_image_aliases) aliases;
    int (*lazy)(void);
    uint64_t (*bound)(int, int);
    int (*id_of)(uint64_t);
    void (*bump)(int, int);
    uint32_t (*handle)(int, int, int), (*push)(int, int);
    int (*uniform_id)(uint32_t);
    void (*feedback)(uint64_t);
} m5_image_api;
const m5_image_api feo_m5_images = {
    &g_rmu, &g_treg_occ, &image_policy, &S.tex_base, &g_res_check_on,
    &g_bcp_pair_gen, &g_fb_bar, &g_image_heap_comp_n, &g_comp_fam_lk,
    &g_comp_fams, &g_comp_fams_n, &g_imshape_treg, &g_image_heap_owner_key, &g_nvn2_sw_latched_mask,
    &g_nvn2_sw_unlatched_made, g_iprep, &g_iprep_next, {&g_img_prep_ids, &g_img_prep_cap},
    {&g_img_upgrade_ids, &g_img_upgrade_cap}, {&g_img_decomp_ids, &g_img_decomp_cap},
    tbuf_view_format,
    tbuf_format_view, fit_layers, vc_get_registered, vc_put_registered, defer_obj_release, alias_shared,
    treg_fam_pool_ok, tbuf_lead, res_check, treg_sampled_pkg, m5_image_tracked, treg_ep, treg_view_fresh,
    tex_wf_note_tex, tu_wrote, col_cc_inv, sparse_gpu_wrote, tex_mtl_resolve, tex_mtl_replay_ref,
    tex_atomic_alias, fam_owner, m5_image_compressed, m5_image_dimensions, img_usage, fam_decompress,
    bcp_on, bcp_wrote, ua_before_read, ua_before_write_only, ua_pend_add, fam_is_valid, fam_prepare_write,
    rp_end_at, tex_upgrade, args_dirty_all, bcp_find, tex_made, pool_bridge_pair,
    ttype, m5_image_aliases, lazy_sw_on, bound_img, bound_tex_id, reg_bump, ubo_handle, push_handle,
    ubo_tex_id, fb_snap_invalidate
};
_Static_assert(sizeof(m5_image_api) == 72 * 8 && sizeof(m5_image_views) == 6 * 8 && sizeof(m5_image_stage) == 16 &&
    sizeof(img_prep_ent) == 80 && offsetof(img_prep_ent, bcp_ids) == 64 &&
    sizeof(tex_t) == 128 && sizeof(alias_key) == 56 && sizeof(vc_key) == 28 && DMY_NT == 10 &&
    offsetof(treg_t, view_fam_wh) == 40 && offsetof(treg_t, view_ser) == 48 && offsetof(treg_t, view_sw) == 82 &&
    offsetof(treg_t, retired) == 504 && offsetof(treg_t, evicted) == 522 && offsetof(nvn_rbind, img_rd) == 25 &&
    NVN_RB_IMG == 4 && NVN_RB_IMGU == 30 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 &&
    MTLTextureUsageShaderWrite == 2 && MTLTextureUsagePixelFormatView == 16 && MTLTextureUsageShaderAtomic == 32 &&
    MTLPixelFormatR32Uint == 53 && MTLPixelFormatR32Sint == 54 && MTLPixelFormatRG32Uint == 103 &&
    MTLPixelFormatBGRA8Unorm == 80 && MTLPixelFormatB5G6R5Unorm == 40 && MTLPixelFormatBGR5A1Unorm == 43 &&
    MTLHeapTypePlacement == 1 && MTLStorageModePrivate == 2 && MTLResourceStorageModePrivate == 32 &&
    MTLTextureTypeTextureBuffer == 9 && NVN_TEXTURE_TARGET_2D == 1, "Metal storage image ABI");
extern void feo_m5_image_shader(m5_image_stage, int);
extern void feo_m5_image_program(const m5_image_stage *, unsigned, int8_t *);
static void image_prepare_shader(NvShader *sh, int st) {
    if (sh) feo_m5_image_shader((m5_image_stage){sh->rf.b, sh->rf.nb}, st);
}
static void image_prepare(__unsafe_unretained NvProg *pr, unsigned stages) {
    if (!pr || pr->c_img == 1) return;
    m5_image_stage bindings[6] = {0};
    for (int st = 0; st < 6; ++st) {
        if (pr->c_img && !(stages & (1u << st))) continue;
        __unsafe_unretained NvShader *sh = pr->sh[st];
        if (sh) bindings[st] = (m5_image_stage){sh->rf.b, sh->rf.nb};
    }
    feo_m5_image_program(bindings, stages, &pr->c_img);
}
"#;

const POOLS: &str = r#"extern int feo_m5_image_element(int, const nvn_rbind *, uint64_t *, uint32_t *, int *, int *);
static uint64_t m5_image_log_position(int slot) { return g_plog[slot].n; }
static void m5_image_log_build(int slot, int n, int meta) { plog_build_k(slot, n, meta); }
typedef struct {
    treg_t **rows;
    int *count;
    uint64_t *submission;
    __typeof__(&dummy_img) dummy;
    feo_image_query (*query)(const nvn_rbind *, int);
    __typeof__(&feo_m5_image_element) element;
    img_pool *tables;
    int *next;
    uint64_t *overflow, *mappings, *writes;
    _Atomic uint64_t *runs;
    uint64_t *runs_noted, *shadows, *dirty_log, *trans;
    _Atomic int *capacity;
    int *walking, *writable;
    uint64_t *skipped, *fallback, *kept, *builds, *patches, *generation;
    uint64_t (*position)(int);
    _Atomic int *warning;
    __typeof__(&pool_table_take) take;
    __typeof__(&pool_patch_take_k) patch;
    __typeof__(&pool_table_give) give;
    __typeof__(&pool_fallback_table) replace;
    uint64_t (*seen)(void);
    __typeof__(&dummy_img_atomic) atomic_sink;
    void (*note)(void), (*build)(int, int, int);
    void (*log)(int, uint32_t, uint64_t, uint32_t);
    void (*begin)(int), (*add)(int, pool_ids *, int), (*mark)(int, int), (*keep)(int, pool_ids *, const pool_ids *);
} m5_image_pools;
const m5_image_pools feo_m5_image_pools = {
    &g_treg, &g_ntreg, &g_sub_serial, dummy_img, image_query, feo_m5_image_element,
    g_ipool, &g_ipool_next, &g_sp_notes_over, &g_sp_noted, &g_sp_notes_sw, &g_prun_gen,
    &g_prun_noted, &g_sp_sh_noted, &g_sp_dlog_noted, &g_treg_trans_gen, &g_tpool_n, &g_pool_walk, &g_ipool_rw_walk,
    &g_stat_ipool_spkg_sel_skip, &g_stat_ipool_spkg_fallback, &g_stat_ipool_kept, &g_stat_ipool_builds,
    &g_stat_ipool_patched, &g_psnap_gen, m5_image_log_position, &g_red_once[187], pool_table_take, pool_patch_take_k,
    pool_table_give, pool_fallback_table, img_seen_gpu, dummy_img_atomic, tex_wf_note_rw_img,
    m5_image_log_build, plog_add_lead_k, ids_begin, ids_add, ids_mark, ids_keep
};
_Static_assert(IMG_POOLS == 16 && POOL_SNAPS == 24 && POOL_IDS_MAX == 32768 && REG_LOG == 32768 && SER_LOG == 32768 &&
    REG_POOL == 2 && DMSH_POOL_HEAD == 16 && DMSH_POOL_BIAS == 4 && sizeof(pool_ids) == 16 && sizeof(img_pool) == 192 &&
    offsetof(img_pool, dead) == 112 && sizeof(feo_image_query) == 80 && sizeof(m5_image_pools) == 40 * 8, "Metal image pool ABI");
extern uint64_t feo_m5_image_gpu(const nvn_rbind *, int, __unsafe_unretained id<MTLBuffer> *);
#define img_pool_gpu feo_m5_image_gpu
"#;
