//! Pass analysis borrows the renderer cursor. Texture and program
//! comparisons and access to Metal storage remain renderer callbacks.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void rpa_draw_far(NSUInteger tw, NSUInteger th, int has_sc, const p_scissor *sc, int has_vp, const float vp[4], int use_vp, NSUInteger *dw, NSUInteger *dh) {",
        "static int sh_splits_sub_rt(",
        r#"typedef struct { NSUInteger width, height; } feo_pass_extent;
typedef struct { p_scissor sc; float vp[4]; int has_sc, has_vp, mode, wide; } feo_pass_region;
typedef struct { op_cursor *cursor; const uint64_t *rest; int count, unbind, defer, cont, subset; } feo_pass_stream;
typedef void (*feo_pass_bind)(const prog_t **, const p_bind_program *);
typedef int (*feo_pass_splits)(const prog_t *const *);
typedef int (*feo_pass_target)(const p_set_rt *, int, int);
_Static_assert(sizeof(feo_pass_region) == 48 && sizeof(feo_pass_stream) == 40 && UBQ_MAX == 4096 &&
    __builtin_offsetof(p_set_rt, color) == 8 && __builtin_offsetof(p_set_rt, depth) == 208 &&
    __builtin_offsetof(p_multi_draw, prim) == 36 && __builtin_offsetof(p_copy_b2t, tex) == 8 &&
    __builtin_offsetof(p_copy_t2t, dst) == 8 && __builtin_offsetof(p_clear_buf, size) == 8 &&
    OP_BEGIN == 2 && OP_SIGNAL_EVENT == 4 && OP_SET_RT == 8 && OP_CLEAR_COLOR == 9 &&
    OP_CLEAR_DS == 10 && OP_SCISSOR == 12 && OP_BIND_STATE == 15 && OP_POLY_OFFSET == 24 &&
    OP_COPY_B2T == 31 && OP_COPY_T2T == 36 && OP_CLEAR_TEX == 38 && OP_RENDER_COND == 41 &&
    OP_FENCE_SYNC == 42 && OP_TF_STATE == 44 && OP_DRAW_TEX == 51 && OP_DLSS == 54 &&
    OP_PATCH_SIZE == 58 && OP_LINE_WIDTH == 59 && OP_BIND_AS == 62 && OP_REPORT_VALUE == 65,
    "Unexpected pass analysis command ABI");
extern feo_pass_extent feo_pass_far(const feo_pass_region *, feo_pass_extent, int);
extern int feo_pass_area(feo_pass_stream *, feo_pass_region *, feo_pass_extent, feo_pass_extent *, feo_pass_target);
extern const p_set_rt *feo_pass_depth(feo_pass_stream *, const prog_t **, int, feo_pass_bind, feo_pass_splits, int (*)(const p_set_rt *, int));
extern int feo_pass_confirm(feo_pass_stream *, const prog_t **, feo_pass_bind, feo_pass_splits);
extern int feo_pass_split(const nvn_rbind *, int, int, int);
extern int feo_pass_writes(const nvn_rbind *, int, uint32_t);
extern uint32_t feo_pass_used(uint32_t, uint32_t, uint32_t, int, int, int);
static feo_pass_region pass_region(void) {
    feo_pass_region region = {.sc = R.sc, .has_sc = R.has_sc, .has_vp = S.has_vp, .mode = S.poly.mode, .wide = g_wl.on};
    memcpy(region.vp, S.vp[0], sizeof region.vp);
    return region;
}
static void rpa_draw_far(NSUInteger tw, NSUInteger th, int has_sc, const p_scissor *sc, int has_vp, const float vp[4], int use_vp, NSUInteger *dw, NSUInteger *dh) {
    feo_pass_region region = {.has_sc = has_sc, .has_vp = has_vp};
    if (has_sc) region.sc = *sc;
    if (has_vp) memcpy(region.vp, vp, sizeof region.vp);
    feo_pass_extent far = feo_pass_far(&region, (feo_pass_extent){tw, th}, use_vp);
    *dw = far.width; *dh = far.height;
}
static int pass_area_target(const p_set_rt *r, int cont, int sub) {
    const p_set_rt *cur = g_rp.rt_sub ? &g_rp.rt_super : &R.rt;
    if (cont && (rt_same(cur, r) || (sub && rt_prefix(cur, r)))) return 1;
    int sl;
    return g_rp.sm_pass && sm_rt_slice(&R.rt, r, &sl) && sl >= g_rp.sm_lo && sl <= g_rp.sm_hi;
}
static int rpa_scan(NSUInteger tw, NSUInteger th, NSUInteger *pw, NSUInteger *ph) {
    feo_pass_region region = pass_region();
    int tri = (g_fd_dw || g_fd_di) && S.poly.mode == NVN_POLYGON_MODE_FILL && !g_wl.on && rpa_tri_prim(g_fd_dw ? g_fd_dw->prim : g_fd_di->prim);
    feo_pass_extent size = {tw, th}, far = feo_pass_far(&region, size, tri);
    if (far.width * far.height * 2 > tw * th) return 0;
    if (!g_rp.fsp_pass && g_exec_next && g_ret_n <= 8) {
        op_cursor cur = {.p = g_exec_next, .ret_n = g_ret_n, .pass_multi = 1};
        memcpy(cur.ret, g_ret, sizeof(*g_ret) * (size_t)g_ret_n);
        int cont = rtc_on(), unb = cont && unb_on();
        int sub = cont && (rtsub_on() || rt_sub_depth_on()) && !g_rp.sm_pass && !g_nbcrt;
        feo_pass_stream stream = {&cur, g_rest, g_nrest, unb, ubd_on(), cont, sub};
        const char *saved = g_rt_diff;
        int ok = feo_pass_area(&stream, &region, size, &far, pass_area_target);
        g_rt_diff = saved;
        if (!ok) return 0;
    }
    *pw = far.width; *ph = far.height;
    return 1;
}
"#,
    )?;
    splice(
        src,
        "    if (sh->rf.dyn || sh->rf.pool || (sh->rf.bindless && !handles)) return 1;",
        "static int prog_splits_sub_rt(",
        r#"    if (sh->rf.dyn || sh->rf.pool || (sh->rf.bindless && !handles)) return 1;
    return feo_pass_split(sh->rf.b, sh->rf.nb, handles, narrow);
}
static int pass_depth_target(const p_set_rt *r, int sub) {
    const p_set_rt *cur = &R.rt;
    if (rt_same(cur, r)) return 0;
    if (!r->depth) return -1;
    int nr = rt_ncolor(r), nc = rt_ncolor(cur);
    if (nr < 1 || nr > nc || (nr < nc && !sub)) return -1;
    p_set_rt cx = *cur, rx = *r;
    cx.n = nr;
    for (int k = nr; k < 8; k++) { cx.color[k] = NULL; cx.has_cview[k] = 0; }
    rx.depth = NULL; rx.has_dview = 0;
    return rt_same(&cx, &rx) ? 1 : -1;
}
"#,
    )?;
    splice(
        src,
        "    int sw_seen = prog_swrites(cur_pr);",
        "    const tex_t *d = found->depth;",
        r#"    int writes = prog_swrites(cur_pr);
    feo_pass_stream scan = {&op, g_rest, g_nrest, unb_on(), ubd_on(), 1, rtsub_on()};
    const char *saved = g_rt_diff;
    const p_set_rt *found = feo_pass_depth(&scan, bst, writes, bst_apply_bind, bst_splits_sub_rt, pass_depth_target);
    g_rt_diff = saved;
    if (!found) return 0;
"#,
    )?;
    splice(
        src,
        "    // Confirm the [C, D] segment actually draws",
        "    // Refuse if the current draw",
        "    if (!feo_pass_confirm(&scan, bst, bst_apply_bind, bst_splits_sub_rt)) return 0;\n",
    )?;
    splice(
        src,
        "    if (sh->rf.route_b && sh->has_mem_w && sh->has_mem_w_sbro == sh->sb_ro)",
        "    if (sh->rf.route_b) { sh->has_mem_w_sbro",
        r#"    if (sh->rf.route_b && sh->has_mem_w && sh->has_mem_w_sbro == sh->sb_ro) return sh->has_mem_w - 1;
    int w = feo_pass_writes(sh->rf.b, sh->rf.nb, sh->sb_ro);
"#,
    )?;
    splice(
        src,
        "    if (rast_discard) return 0;\n    uint32_t used = 0;",
        "static int fd_read_ubo_f32(",
        r#"    if (rast_discard) return 0;
    int colors = !fs ? 0 : !fs->rf.color_known ? -1 : col->logic_op == NVN_LOGIC_OP_COPY ? fs->rf.color_mask : 255;
    int depth = (fs && fs->rf.writes_depth) || (ds->dt && (ds->df != NVN_DEPTH_FUNC_ALWAYS || ds->dw)) || dbnd->on;
    return feo_pass_used(load_mask, cm->mask, fs && fs->rf.omap_known ? fs->rf.omap : UINT32_MAX, colors, depth, ds->st);
}
"#,
    )?;
    splice(
        src,
        "static int fd_tri_visible(",
        "static uint32_t pass_first_draw_cover_mask(MTL4RenderPassDescriptor *pd, uint32_t load_mask) {",
        r#"static int pass_vertex_bytes(int fmt) {
    int bits, sign;
    return fmt == 0x2E || vconv_ncomp(fmt) || vconv_i2f(fmt, &bits, &sign) ? vattr_bytes(fmt) : 0;
}
static const uint8_t *pass_vertices(uint64_t lo, uint64_t hi) {
    if (nvn_sparse_read_alias(lo, hi) || pend_hits(lo, hi - lo) || g_sbw_over ||
        sbw_hits(lo, hi) || hw_sub_hits(lo, hi) || gw_live(lo, hi)) return NULL;
    void *mb; uint64_t mo;
    if (!mtl_addr(lo, hi - lo, &mb, &mo) || !nvn_host_readable(lo, hi - lo)) return NULL;
    const uint8_t *src = [(__bridge id<MTLBuffer>)mb contents];
    return src ? src + mo : NULL;
}
typedef struct { feo_pass_extent size; NSUInteger format; int eligible; } feo_pass_attachment;
typedef struct {
    const nvn_pos_expr *expr;
    const va_st *attr;
    const vs_st *stream;
    const NVNbufferRange *buffers;
    const p_draw *draw;
    const p_draw_idx *indexed;
    const uint8_t *(*indices)(const p_draw_idx *);
    int (*bytes)(int);
    const uint8_t *(*vertices)(uint64_t, uint64_t);
    int (*uniform)(int, uint16_t, float *);
    int (*decode)(int, const uint8_t *, float *);
    int nattr, clamp, zero, cull, ccw;
    p_prim_restart restart;
    uint32_t tri, z_ubo;
    int z_slot;
    uint32_t z_off;
    float z_w;
    int origin;
    uint32_t swizzle, blend, channels, omap, colors;
    int depth;
    feo_pass_region area;
} feo_pass_cover_state;
_Static_assert(sizeof(nvn_pe_op) == 8 && sizeof(nvn_pos_expr) == 520 && NVN_PE_FMA == 8 &&
    sizeof(nvn_rbind) == 28 && __builtin_offsetof(nvn_rbind, reg) == 4 && NVN_RB_IMGQ == 45 &&
    sizeof(p_draw) == 48 && sizeof(p_draw_idx) == 56 && sizeof(va_st) == 4 && sizeof(vs_st) == 8 &&
    sizeof(feo_pass_attachment) == 32 && sizeof(feo_pass_cover_state) == 216 &&
    __builtin_offsetof(feo_pass_cover_state, area) == 164, "Unexpected pass geometry ABI");
extern uint32_t feo_pass_cover(const feo_pass_cover_state *, const feo_pass_attachment *, uint32_t);
"#,
    )?;
    splice(
        src,
        "    int use_pos_expr = !use_fs_tri && vs->rf.pos_expr != NULL;",
        "// Bounded, zero-malloc scan of the pass about to open:",
        r#"    if (!use_fs_tri && !vs->rf.pos_expr) return 0;
    feo_pass_attachment attachments[9] = {0};
    for (int i = 0; i <= 8; i++) {
        if (i < 8 && (i >= R.rt.n || !(load_mask >> i & 1))) continue;
        MTLRenderPassAttachmentDescriptor *a = i == 8 ? (MTLRenderPassAttachmentDescriptor *)pd.depthAttachment : pd.colorAttachments[i];
        id<MTLTexture> t = a.texture;
        if (t) attachments[i] = (feo_pass_attachment){{mip_extent(t.width, a.level), mip_extent(t.height, a.level)},
            t.pixelFormat, t.sampleCount == 1 && t.textureType != MTLTextureType3D};
    }
    uint32_t sw; memcpy(&sw, S.vp_sw[0], 4);
    feo_pass_cover_state state = {
        vs->rf.pos_expr, S.attr, S.stream, S.vbuf, g_fd_dw, g_fd_di, index_cpu_view, pass_vertex_bytes,
        pass_vertices, fd_read_ubo_f32, fd_decode_vattr_f4, S.nattr, S.depth_clamp, vs->depth_zero,
        S.poly.cull, (S.poly.front == NVN_FRONT_FACE_CCW) != g_queue_origin_ll, S.restart,
        use_fs_tri ? vs->rf.fs_tri : 0, vs->rf.fs_tri_z_ubo, vs->rf.fs_tri_z_slot, vs->rf.fs_tri_z_off,
        vs->rf.fs_tri_z_w, vp_origin_ll(), sw, S.color.blend_en, S.chmask.mask,
        fs && fs->rf.omap_known ? fs->rf.omap : UINT32_MAX, fs ? fs->rf.color_mask : 0,
        S.ds.dt && S.ds.dw && S.ds.df == NVN_DEPTH_FUNC_ALWAYS && !S.ds.st && !S.dbnd.on, pass_region()
    };
    return feo_pass_cover(&state, attachments, load_mask);
}
"#,
    )?;
    splice(
        src,
        "static uint32_t pass_unused_load_mask(uint32_t load_mask) {",
        "#include \"nvn_accel.inc\"",
        r#"typedef struct {
    const prog_t *bst[5];
    chmask_st channels;
    color_st color;
    ds_st ds;
    p_depth_bounds bounds;
    int discard;
} feo_pass_draw_state;
_Static_assert(sizeof(feo_pass_draw_state) == 72 && __builtin_offsetof(feo_pass_draw_state, ds) == 48, "Unexpected draw state ABI");
typedef uint32_t (*feo_pass_mask)(const feo_pass_draw_state *, uint32_t, pulm_pc_ent *);
extern uint32_t feo_pass_unused(feo_pass_stream *, feo_pass_draw_state *, uint32_t, uint32_t, pulm_pc_ent *,
    feo_pass_bind, feo_pass_mask, feo_pass_target, int (*)(const uint8_t *, const p_dispatch *));
static uint32_t pass_mask(const feo_pass_draw_state *s, uint32_t mask, pulm_pc_ent *pc) {
    return pass_draw_used_mask_cached(s->bst, &s->channels, &s->color, &s->ds, &s->bounds, s->discard, mask, pc);
}
static int pass_load_target(const p_set_rt *r, int cont, int sub) {
    if (!cont) return 0;
    if (rt_same(&R.rt, r)) return 1;
    return sub && rt_leads(&R.rt, r) ? 2 : 0;
}
static int pass_skip_dispatch(const uint8_t *p, const p_dispatch *d) { return csh_has(p) || dispatch_empty(d); }
static uint32_t pass_unused_load_mask(uint32_t load_mask) {
    if (g_fb_n || g_fb_early_seq == g_draw_seq || g_fb_learn_seq == g_draw_seq ||
        !g_exec_next || g_ret_n > 8 || g_geo_program || g_mtk.on || g_geo_mesh.on || g_pvm.on || g_wl.on)
        return 0;
    feo_pass_draw_state state = {{0}, S.chmask, S.color, S.ds, S.dbnd, S.rast_discard};
    memcpy(state.bst, S.bst, sizeof state.bst);
    pulm_pc_ent pc[16] = {{0}};
    uint32_t used = pass_mask(&state, load_mask, pc);
    if (used == load_mask) return 0;
    op_cursor op = {.p = g_exec_next, .ret_n = g_ret_n, .pass_multi = 1};
    memcpy(op.ret, g_ret, sizeof(*g_ret) * (size_t)g_ret_n);
    feo_pass_stream scan = {&op, g_rest, g_nrest, unb_on(), 0, rtc_on(), rtsub_on() || rt_sub_depth_on()};
    const char *saved = g_rt_diff;
    uint32_t unused = feo_pass_unused(&scan, &state, load_mask, used, pc, bst_apply_bind, pass_mask, pass_load_target, pass_skip_dispatch);
    g_rt_diff = saved;
    return unused;
}
"#,
    )?;
    Ok(())
}
