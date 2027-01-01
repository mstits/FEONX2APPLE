// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shader catalog, draw ordering, attachment stores and queue restore.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static NSString *msl_dir_at(",
        "#include \"nvn_live.inc\"",
        "extern NSString *msl_dir_at(uint8_t);\n",
    )?;
    splice(
        src,
        "static void shmap_load_tables(",
        "typedef struct {\n    const feo_shader_index *index;",
        CATALOG,
    )?;
    splice(
        src,
        "static void feo_m3_register(",
        "extern void feo_m3_add_sibling(",
        r#"extern void feo_m3_register(int, uint8_t, NSString *, NSString *);
extern void feo_m3_primary(NSString *, NSString *, NSString *);
"#,
    )?;
    splice(
        src,
        "static inline NSUInteger shader_arg_len(",
        "// One specialization of a shader",
        "extern NSUInteger shader_arg_len(NvShader *);\n",
    )?;
    splice(
        src,
        "extern int feo_m3_constants(",
        "static NSMutableArray<WarmItem",
        r#"_Static_assert(offsetof(nvn_refl, c1_len) == 290 && offsetof(nvn_refl, c1) == 400, "Unexpected shader constant ABI");
extern void feo_shader_store(NvShader *, os_unfair_lock *, const feo_constant_banks *, id);
static inline void c1_ensure(__unsafe_unretained NvShader *o) {
    if (o && o->rf.has_c1 && !o->c1buf && !o->c1_zero) feo_shader_store(o, &g_c1_lock, &feo_banks, g_dev);
}

"#,
    )?;
    splice(
        src,
        "static int mwa_on(void) {",
        "enum {\n    FC_HOST_BORDER",
        r#"extern int feo_shader_workaround(os_unfair_lock *, int *);
static int mwa_on(void) { return feo_shader_workaround(&g_mwa_lk, &g_mwa_on); }
"#,
    )?;
    splice(
        src,
        "static NSDictionary *feo_m3_extents(",
        "const struct {\n    uint8_t (*index)",
        "extern void msl_sib_tables_load(MslSibLib *);\nextern NSDictionary *feo_m3_extents(uint8_t);\n",
    )?;
    splice(
        src,
        "static inline void cbsize_dirty_all(",
        "static inline int args_changed(",
        "",
    )?;
    splice(
        src,
        "static void bare_dims(NSUInteger *w, NSUInteger *h) {",
        "static int g_vbar_pass_m =",
        DRAW,
    )?;
    splice(
        src,
        "static void order_draw(",
        "// NVN's BindProgram",
        r#"extern void order_draw(NvProg *, int);
extern void swrite_note(NvProg *);
extern uint8_t rt_draw_write_slots(const p_set_rt *, NvShader *);
extern int stencil_draw_may_write(void);
extern void udc_note_draw(NvProg *, uint32_t);
"#,
    )?;
    splice(
        src,
        "typedef struct {\n    uint64_t keys[512][5];",
        "_Static_assert(sizeof S == 36336",
        r#"_Static_assert(sizeof(prog_t) == 112 && offsetof(prog_t, serial) == 104 &&
    PROG_ST_MESH == 64 && PROG_ST_UNKNOWN == 128, "Unexpected stage program ABI");
extern const prog_t *bind_stages(const prog_t *, int);
extern void prog_resolve(void);
extern void state_restore_caches(void);
extern void feo_shader_reset(void);
static void state_reset(void) { feo_shader_reset(); }

"#,
    )?;
    splice(
        src,
        "typedef struct { void (*retire)(id); __unsafe_unretained NSMutableArray *drop; } feo_pipeline_sink;",
        "static nvn_hmap g_pso_fail",
        "extern uint32_t pso_gen_drain_warm(nvn_hmap *, nvn_hmap *, void (*)(id), NSMutableArray *);\n",
    )?;
    Ok(())
}

const CATALOG: &str = r#"static const char *feo_shader_chain(void) { return DMSH_CHAIN; }
static NSString *feo_shader_game(int program) {
    const dm_game_t *game = dm_game_program_count() > 1 ? dm_game_by_program(program) : NULL;
    return game ? @(game->id) : nil;
}
const struct {
    void *directory, *siblings;
    int *valid;
    void *full, *extents;
    const char *(*chain)(void);
    NSData *(*read)(NSString *);
    NSString *(*game)(int);
} feo_shader_catalog = {&g_msl_dir, &g_sib_libs, &g_c1_full_valid, &g_c1_full, &g_cb_ext,
    feo_shader_chain, msl_data, feo_shader_game};
_Static_assert(sizeof(feo_shader_catalog) == 64, "Unexpected shader catalog ABI");
"#;

const DRAW: &str = r#"extern void feo_shader_bare(NSUInteger *, NSUInteger *);
static void bare_dims(NSUInteger *w, NSUInteger *h) { feo_shader_bare(w, h); }
static int g_state_inited;
static void mtl_bump_teardown(void);
static void feo_shader_trace(const char *why, const char *what) { PD("M %llu %s; %s", g_stat_pass, why, what); }
static void feo_shader_end(void) { rp_end_at("order_draw", __LINE__); }
const struct {
    typeof(S) *draw;
    typeof(R) *render;
    void *encoder;
    int *order, *barrier, *late, *draws;
    uint64_t *barriers, *pass;
    int *written, *stages;
    uint64_t *epoch;
    sd_att *stores;
    int *count;
    uint32_t *pending;
    uint8_t *duplicates;
    _Atomic int *warning;
    MTL4VisibilityOptions (*visibility)(void);
    void (*trace)(const char *, const char *), (*end)(void);
    int *skip, *tiled, *initialized, *pipeline_dirty, *depth_dirty;
    unsigned *dynamic_dirty, dynamic_mask;
    uint32_t *unaligned, *vertex_dirty;
    uint16_t *clean;
    uint64_t *sizes;
    _Atomic uint64_t *feedback;
    uint64_t *generations[4];
    void (*dirty)(void);
    _Atomic int *teardown;
    void (*bump)(void);
} feo_shader_draw_driver = {
    &S, &R, &g_enc, &g_rp.order, &g_rp.vbar, &g_rp.late_res, &g_rp.vdraws,
    &g_order_vbar, &g_stat_pass, &g_pass_swrite, &g_pass_swst, &g_vbuf_write_epoch,
    g_sd, &g_nsd, &g_sd_pend, &g_sd_dup_mask, &g_red_once[79], resource_vis, feo_shader_trace, feo_shader_end,
    &g_rc_skip, &g_fb_tiled_bar, &g_state_inited, &g_pso_dirty, &g_dss_dirty, &g_ed_dirty, ED_ALL_DYN,
    &g_vbuf_unaligned_mask, &g_vbuf_dirty, &g_vbuf_ubd_clean, g_cbsize_gen, &g_fbc_gen,
    {&g_vattr_gen, &g_vstream_gen, &g_pso_st_sgen, &g_mpso_sgen}, args_dirty_all, &g_gfx_teardown, mtl_bump_teardown
};
_Static_assert(sizeof(feo_shader_draw_driver) == 312 && offsetof(typeof(feo_shader_draw_driver), generations) == 256 &&
    offsetof(typeof(S), blend) == 72 && offsetof(typeof(S), color) == 136 && offsetof(typeof(S), chmask) == 140 &&
    offsetof(typeof(S), poly) == 156 && offsetof(typeof(S), ds) == 160 && offsetof(typeof(S), st_vmask) == 31680 &&
    offsetof(typeof(S), st_wmask) == 31688 && offsetof(typeof(S), vp) == 31716 && offsetof(typeof(S), dr) == 31972 &&
    offsetof(typeof(S), has_vp) == 31996 && offsetof(typeof(S), patch_size) == 32004 && offsetof(typeof(S), line_width) == 32008 &&
    offsetof(typeof(S), rast_discard) == 36324 && offsetof(typeof(R), sc) == 596 && offsetof(typeof(R), has_sc) == 612 &&
    sizeof(p_set_rt) == 240 && offsetof(p_set_rt, color) == 8 && sizeof(ds_st) == 8 && sizeof(blend_st) == 8 &&
    NVN_BLEND_FUNC_ONE == 2 && NVN_BLEND_FUNC_ZERO == 1 && NVN_BLEND_EQUATION_ADD == 1 && NVN_LOGIC_OP_COPY == 3 &&
    NVN_ALPHA_FUNC_ALWAYS == 8 && NVN_FACE_NONE == 0 && NVN_FRONT_FACE_CCW == 1 && NVN_POLYGON_MODE_FILL == 2 &&
    NVN_DEPTH_FUNC_LESS == 2 && NVN_STENCIL_FUNC_ALWAYS == 8, "Unexpected draw state ABI");
_Static_assert(sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, reg) == 4 &&
    NVN_RB_SBUFP == 6 && NVN_RB_IMG == 4 && NVN_RB_SBUFU == 16 && NVN_RB_GMEM == 28 &&
    NVN_RB_IMGU == 30 && NVN_RB_SBUFQ == 33 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 &&
    NVN_RB_SBLEN == 35 && sizeof(sd_att) == 64 && offsetof(sd_att, wrote) == 34 &&
    offsetof(nvn_refl, nb) == 0 && offsetof(nvn_refl, b) == 16 && MTLStageVertex == 1 && MTLStageFragment == 2,
    "Unexpected draw hazard ABI");
extern int prog_swrites(NvProg *);
extern void order_note(NvProg *);
"#;
