//! The render-pass scans operate on the replay thread. Shader cache entries
//! keep their original ARC owners and the existing 16-slot replacement policy.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "typedef struct { op_cursor *cursor; const uint64_t *rest; int count, unbind, defer, cont, subset; } feo_pass_stream;",
        "_Static_assert(sizeof(feo_pass_region)",
        "",
    )?;
    splice(
        src,
        " && sizeof(feo_pass_stream) == 40 && UBQ_MAX",
        " && UBQ_MAX",
        "",
    )?;
    splice(
        src,
        "extern int feo_pass_area(",
        "extern int feo_pass_split(",
        "",
    )?;
    splice(
        src,
        "static int pass_area_target(",
        "static int sh_splits_sub_rt(",
        r#"extern int feo_scan_area(feo_pass_region *, feo_pass_extent, int, NSUInteger *, NSUInteger *);
static int rpa_scan(NSUInteger tw, NSUInteger th, NSUInteger *pw, NSUInteger *ph) {
    feo_pass_region region = pass_region();
    int prim = g_fd_dw ? g_fd_dw->prim : g_fd_di ? g_fd_di->prim : -1;
    return feo_scan_area(&region, (feo_pass_extent){tw, th}, prim, pw, ph);
}
"#,
    )?;
    splice(
        src,
        "static int pass_depth_target(",
        "static int sh_has_mem_write(",
        r#"extern int feo_scan_depth(void *, p_set_rt *);
static int rt_depth_preattach_try(p_set_rt *out_super) {
    if (!rt_sub_depth_on() || !rtc_on() || !g_exec_next || g_ret_n > 8 || g_rp.rt_sub ||
        g_fb_early_seq == g_draw_seq || g_fb_learn_seq == g_draw_seq) return 0;
    NvProg *pr = S.prog ? prog_get(S.prog) : g_geo_program;
    return pr && feo_scan_depth((__bridge void *)pr, out_super);
}
"#,
    )?;
    splice(
        src,
        "static uint32_t pass_draw_used_mask_cached(",
        "typedef struct {\n    const prog_t *bst[5];",
        "",
    )?;
    splice(
        src,
        "typedef uint32_t (*feo_pass_mask)(",
        "#include \"nvn_accel.inc\"",
        PASS,
    )?;
    splice(
        src,
        "static void rt_sub_check(NvProg *pr) {",
        "static void lc_push(void);",
        DRAW,
    )?;
    splice(
        src,
        "static int lc_keeps(uint32_t op) {",
        "static void dispatch(const p_dispatch *dp);",
        "extern int lc_keeps(uint32_t);\n\n",
    )?;
    splice(
        src,
        "static int rt_has_depth(void) {",
        "static __attribute__((noinline, cold)) void draw_entry_passdump_cold",
        "static int rt_has_depth(void) { return feo_scan_has_depth(g_enc != nil, g_pass.hd, R.has_rt); }\n",
    )?;
    splice(
        src,
        "                int conflict = 0;\n                for (int k = 0; k < R.rt.n && k < 8 && !conflict;",
        "            R.dup_prefer = (uint8_t)~new_omit;",
        "                if (feo_scan_conflict(new_omit, R.clear_c)) { rp_begin_ex(1); rp_end(); }\n            }\n",
    )?;
    splice(
        src,
        "        uint32_t udc_chk = g_rp.unused_dc;",
        "        if (need) {\n            PD(\"M %llu draw uses an attachment",
        r#"        uint32_t need = feo_scan_load((__bridge void *)pr, g_rp.unused_dc,
            g_mtk.on || g_geo_mesh.on || g_pvm.on || g_wl.on || g_geo_program || g_fb_n ||
            g_fb_early_seq == g_draw_seq || g_fb_learn_seq == g_draw_seq);
"#,
    )?;
    splice(
        src,
        "    if (R.has_sc && !g_enc && !S.rast_discard && !(R.sc.x <= 0",
        "    if (!g_enc && dual_c0) {",
        r#"    if (R.has_sc && !g_enc && !S.rast_discard) {
        NSUInteger tw0, th0;
        if (feo_scan_empty(&R.sc, &tw0, &th0)) { PD("Z %llu draw skipped (before the pass begins): empty scissor (%d,%d %dx%d, target %lux%lu)", g_stat_pass + 1, R.sc.x, R.sc.y, R.sc.w, R.sc.h, (unsigned long)tw0, (unsigned long)th0); return; }
    }
"#,
    )?;
    Ok(())
}

const DRAW: &str = r#"extern const char *feo_scan_extra(void *, int, int, uint32_t);
extern int feo_scan_has_depth(int, int, int);
extern int feo_scan_conflict(uint8_t, const uint8_t *);
extern uint32_t feo_scan_load(void *, uint32_t, int);
extern int feo_scan_empty(const p_scissor *, NSUInteger *, NSUInteger *);
static void rt_sub_check(NvProg *pr) {
    if (!g_rp.rt_sub || !g_enc) return;
    NvShader *fs = pr && !S.rast_discard ? pr->sh[1] : nil;
    const char *why = feo_scan_extra((__bridge void *)pr, fs != nil, fs && fs->rf.color_known, fs ? fs->rf.color_mask : 0);
    if (why) { PD("M %llu leading-target continuation ends: the draw %s (%s)", g_stat_pass, why, g_dsr_why ?: "-"); rp_end(); }
}
"#;

const PASS: &str = r#"static void *scan_lookup(uint64_t serial, pulm_pc_ent *entry) {
    if (!entry) return (__bridge void *)serial_get(serial);
    if (entry->ser != serial) { entry->ser = serial; entry->p = serial_get(serial); }
    return (__bridge void *)entry->p;
}
static uint8_t scan_stages(void *p) { return ((__bridge NvProg *)p)->stages; }
static void *scan_shader(void *p, int st) { return (__bridge void *)((__bridge NvProg *)p)->sh[st]; }
static uint32_t scan_mask(void *vs, void *fs, const feo_pass_draw_state *s, uint32_t mask) {
    return pass_draw_used_mask_shaders((__bridge NvShader *)vs, (__bridge NvShader *)fs, &s->channels,
        &s->color, &s->ds, &s->bounds, s->discard, mask);
}
static uint32_t scan_live_mask(void *vs, void *fs, uint32_t mask) {
    return pass_draw_used_mask_shaders((__bridge NvShader *)vs, (__bridge NvShader *)fs,
        &S.chmask, &S.color, &S.ds, &S.dbnd, S.rast_discard, mask);
}
static int pass_skip_dispatch(const uint8_t *p, const p_dispatch *d) { return csh_has(p) || dispatch_empty(d); }
const struct {
    p_set_rt *live, *super;
    int *subset, *slice, *low, *high, *face, *blocked, *lazy, *sampled;
    const uint8_t **next, **returns; int *depth;
    const uint64_t **rest; int *count; const char **diff; const prog_t **programs;
    int (*cont)(void), (*unbind)(void), (*sub)(void), (*depth_on)(void), (*defer)(void), (*mode)(void), (*narrow)(void);
    typeof(rt_same) *same, *prefix, *leads; typeof(sm_rt_slice) *match;
    typeof(rt_ncolor) *colors; typeof(rt_dup_slot) *duplicate; typeof(tex_lsize) *size;
    typeof(nvn_fmt_to_mtl) *format; typeof(tex_storage_overlap) *overlap; typeof(lc_overlaps_tex) *pending;
    typeof(scan_lookup) *lookup; typeof(scan_stages) *stages; typeof(scan_shader) *shader;
    typeof(sh_splits_sub_rt) *split; typeof(prog_swrites) *writes; typeof(draw_samples_rt) *samples;
    typeof(scan_mask) *mask; typeof(pass_skip_dispatch) *skip;
    typeof(lop_on) *logic; typeof(rt_slot_same) *sibling, *compatible;
    typeof(scan_live_mask) *used; typeof(rt_dims) *dimensions;
} feo_scan_api = {
    &R.rt, &g_rp.rt_super, &g_rp.rt_sub, &g_rp.sm_pass, &g_rp.sm_lo, &g_rp.sm_hi, &g_rp.fsp_pass,
    &g_nbcrt, &g_nlc, &g_samples_fb_left, &g_exec_next, g_ret, &g_ret_n, &g_rest, &g_nrest, &g_rt_diff, S.bst,
    rtc_on, unb_on, rtsub_on, rt_sub_depth_on, ubd_on, fb_mode, rt_texu_on, rt_same, rt_prefix, rt_leads,
    sm_rt_slice, rt_ncolor, rt_dup_slot, tex_lsize, nvn_fmt_to_mtl, tex_storage_overlap, lc_overlaps_tex,
    scan_lookup, scan_stages, scan_shader, sh_splits_sub_rt, prog_swrites, draw_samples_rt, scan_mask, pass_skip_dispatch,
    lop_on, rt_slot_same, rt_slot_same_fmt, scan_live_mask, rt_dims
};
_Static_assert(sizeof(feo_scan_api) == 376 && sizeof(op_cursor) == 88 && sizeof(p_set_rt) == 240 &&
    sizeof(pulm_pc_ent) == 16 && offsetof(prog_t, serial) == 104 && sizeof(view_t) == 16 &&
    MTLPixelFormatDepth16Unorm == 250 && MTLPixelFormatDepth32Float == 252 && MTLPixelFormatStencil8 == 253 &&
    MTLPixelFormatDepth32Float_Stencil8 == 260 && MTLPixelFormatX32_Stencil8 == 261 &&
    NVN_DRAW_PRIMITIVE_TRIANGLES == 4 && NVN_DRAW_PRIMITIVE_QUADS == 7 && NVN_DRAW_PRIMITIVE_QUAD_STRIP == 8 &&
    OP_WAIT_EVENT == 56 && OP_WAIT_SYNC == 57 && OP_COUNT_ == 66 &&
    NVN_POLYGON_MODE_FILL == 2 && NVN_TEXTURE_TARGET_3D == 2 && PROG_ST_MESH == 64 && PROG_ST_UNKNOWN == 128,
    "Rust render pass scan ABI");
extern uint32_t feo_scan_unused(feo_pass_draw_state *, uint32_t, pulm_pc_ent *);
static uint32_t pass_unused_load_mask(uint32_t load_mask) {
    if (g_fb_n || g_fb_early_seq == g_draw_seq || g_fb_learn_seq == g_draw_seq ||
        !g_exec_next || g_ret_n > 8 || g_geo_program || g_mtk.on || g_geo_mesh.on || g_pvm.on || g_wl.on)
        return 0;
    feo_pass_draw_state state = {{0}, S.chmask, S.color, S.ds, S.dbnd, S.rast_discard};
    memcpy(state.bst, S.bst, sizeof state.bst);
    pulm_pc_ent pc[16] = {{0}};
    return feo_scan_unused(&state, load_mask, pc);
}
"#;
