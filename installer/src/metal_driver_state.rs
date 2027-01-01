//! Render-target identity, alias checks and pass grouping. The renderer
//! keeps ownership of replay snapshots and the array of redirect buffers.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static inline int state_ne(",
        "static inline void state_vbuf_range(",
        r#"#define FEO_STATE_OFF(k) (__builtin_offsetof(typeof(S), k) - __builtin_offsetof(typeof(S), blend))
_Static_assert(FEO_STATE_OFF(color) == 64 && FEO_STATE_OFF(chmask) == 68 && FEO_STATE_OFF(ms) == 72 &&
    FEO_STATE_OFF(poly) == 84 && FEO_STATE_OFF(ds) == 88 && sizeof(ms_st) == 10 && sizeof(ds_st) == 8 &&
    sizeof(va_st) == 4 && sizeof(vs_st) == 8 && __builtin_offsetof(p_bind_state, bytes) == 4 &&
    __builtin_offsetof(p_bind_vattr, st) == 8 && __builtin_offsetof(p_bind_vstream, st) == 8, "Unexpected replay state");
#undef FEO_STATE_OFF
extern int feo_state_bind(const void *, void *);
extern int feo_state_vertices(const void *, void *, int *, unsigned *);
static inline void state_bind_state(const void *a) {
    switch (feo_state_bind(a, S.blend)) {
        case 1: PSO_DIRTY(); break;
        case 2: g_ed_dirty |= ED_CULL | ED_WIND | ED_FILL | ED_BIAS | ED_CLIP; break;
        case 3: g_dss_dirty = 1; break;
    }
}
static inline void state_bind_vattr(const void *a) {
    if (feo_state_vertices(a, S.attr, &S.nattr, NULL)) { g_vattr_gen++; PSO_DIRTY_V(); }
}
static inline void state_bind_vstream(const void *a) {
    if (feo_state_vertices(a, S.stream, &S.nstream, &g_vbuf_dirty)) { g_vstream_gen++; PSO_DIRTY_V(); }
}
"#,
    )?;
    splice(
        src,
        "static int tex_storage_overlap(const tex_t *a, const tex_t *b);",
        "\n",
        "extern int tex_storage_overlap(const tex_t *, const tex_t *);",
    )?;
    splice(
        src,
        "static int rt_slot_same(const p_set_rt *r,",
        "// The layers an attached render target view covers",
        r#"_Static_assert(sizeof(p_set_rt) == 240 && __builtin_offsetof(p_set_rt, color) == 8 &&
    __builtin_offsetof(p_set_rt, cview) == 72 && __builtin_offsetof(p_set_rt, has_cview) == 200 &&
    __builtin_offsetof(p_set_rt, depth) == 208 && __builtin_offsetof(p_set_rt, has_dview) == 232 &&
    sizeof(view_t) == 16 && __builtin_offsetof(view_t, swz) == 10 && sizeof(MTLClearColor) == 32 &&
    sizeof(tex_t) == 128 && __builtin_offsetof(tex_t, d) == 4 && __builtin_offsetof(tex_t, L) == 48 &&
    __builtin_offsetof(tex_t, mem) == 88 && __builtin_offsetof(tex_t, serial) == 120 &&
    NVN_TEXTURE_TARGET_2D == 1 && NVN_TEXTURE_TARGET_3D == 2, "Unexpected target layout");
extern int rt_slot_same(const p_set_rt *, int, int);
extern int rt_slot_same_fmt(const p_set_rt *, int, int);
extern int rt_dup_slot(const p_set_rt *, int);
extern uint8_t rt_dup_omit(const p_set_rt *, uint8_t);
extern uint8_t rt_dup_next_omit(const p_set_rt *, uint8_t, uint8_t);
extern void feo_rt_clears(const p_set_rt *, uint8_t, uint8_t *, MTLClearColor *, uint64_t *);
static int rt_dup_has(const p_set_rt *r) { return r->n > 1 && rt_dup_omit(r, 0) != 0; }
static void rt_dup_clear_transfer(uint8_t omit) {
    if (omit) feo_rt_clears(&R.rt, omit, R.clear_c, R.cc, R.clear_c_bar);
}
"#,
    )?;
    splice(
        src,
        "static void rt_sub(const p_set_rt *r, int k, uint64_t *ser, int *lv, int *sl);",
        "\n",
        "extern void rt_sub(const p_set_rt *, int, uint64_t *, int *, int *);",
    )?;
    splice(
        src,
        "static int view_same(const view_t *x,",
        "static int rtsub_on(void)",
        r#"static const char *g_rt_diff;
extern int rt_ncolor(const p_set_rt *);
extern int feo_rt_compare(const p_set_rt *, const p_set_rt *, const char **, int);
extern int feo_rt_bounds(const p_set_rt *, size_t, size_t, uint32_t);
uint32_t feo_rt_samples(uint32_t n) { return gpu_samples(n); }
"#,
    )?;
    splice(
        src,
        "static int rt_leads(const p_set_rt *a,",
        "static int g_sm_m = -1;",
        r#"static int rt_same(const p_set_rt *a, const p_set_rt *b) {
    return feo_rt_compare(a, b, &g_rt_diff, 0);
}
static int rt_leads(const p_set_rt *a, const p_set_rt *b) {
    return feo_rt_compare(a, b, &g_rt_diff, 1);
}
static int rt_prefix(const p_set_rt *a, const p_set_rt *b) {
    return rt_leads(a, b) && feo_rt_bounds(b, g_pass.tw, g_pass.th, g_pass.samples);
}
"#,
    )?;
    splice(
        src,
        "static int sm_nc(const p_set_rt *a)",
        "static int g_sm_mrt_m",
        "extern int sm_nc(const p_set_rt *);\n",
    )?;
    splice(
        src,
        "static int tex_storage_overlap(const tex_t *a, const tex_t *b);\nstatic int sm_rt_slice(",
        "static int draw_samples_rt(NvProg *pr);",
        r#"int feo_rt_policy(unsigned which) {
    switch (which) {
        case 0: return rt_sub_depth_on();
        case 1: return rtsub_on();
        case 2: return sm_mrt_on();
        default: return ubd_on();
    }
}
extern int sm_rt_slice(const p_set_rt *, const p_set_rt *, int *);
extern int sm_scan(const uint8_t *, const p_set_rt *, int, int *, int *, uint64_t *);
"#,
    )?;
    splice(
        src,
        "// b names the same single non-3D colour target",
        "static int rg_prog_ok(",
        "",
    )?;
    splice(
        src,
        "// Exact state-target signature of an op inside a regrouped segment:",
        "enum { RG_SEGS =",
        r#"_Static_assert(OP_JUMP == 1 && OP_UPDATE_UB == 7 && OP_SET_RT == 8 && OP_VIEWPORTS == 11 &&
    OP_BIND_PROGRAM == 14 && OP_BIND_STATE == 15 && OP_BIND_VBUF == 18 && OP_BIND_UBO == 19 &&
    OP_BIND_TEX == 21 && OP_BIND_SAMP == 22 && OP_STENCIL == 23 && OP_DRAW == 25 &&
    OP_DRAW_IDX == 26 && OP_BARRIER == 28 && OP_VP_SWIZZLE == 46 && OP_BIND_TEX1 == 47 &&
    OP_BIND_UBO_SMALL == 49 && OP_BIND_VBUF1 == 50 && OP_PUSH_CONST == 53 && OP_DEPTH_BOUNDS == 64 &&
    __builtin_offsetof(p_bind_handles, h) == 24 && __builtin_offsetof(p_draw, ind) == 24 &&
    __builtin_offsetof(p_draw_idx, ind) == 32 && __builtin_offsetof(p_stencil, which) == 16 &&
    DM_PRIM_MESH_TASKS == 64 && DM_PRIM_MESH_TASKS_3D == 65, "Unexpected grouped pass commands");
"#,
    )?;
    splice(
        src,
        "static int rg_in_buf(",
        "static void sm_plan(NvProg *pr)",
        r#"_Static_assert(RG_SEGS == 192 && RG_BUFS == 32 && RG_OPS == 64, "Unexpected pass limits");
extern int feo_rg_contains(const uint8_t *, uint8_t *const *, const size_t *);
extern const uint8_t *feo_rg_plan(const uint8_t *, const p_set_rt *, const prog_t *,
    uint8_t **, size_t *, int *, int *, int *);
int feo_rg_texture_ok(uint64_t handle, const tex_t *target) {
    int tid = bound_tex_id(bound_handle(handle));
    if (tid < 0) return 1;
    os_unfair_lock_lock(&g_rmu);
    tex_t t = tid < g_ntreg && g_treg[tid].ok ? g_treg[tid].t : (tex_t){0};
    os_unfair_lock_unlock(&g_rmu);
    return t.serial && !tex_storage_overlap(&t, target);
}
static const uint8_t *rg_plan(const uint8_t *p, NvProg *pr) {
    if (!rg_on() || !p || feo_rg_contains(p, g_rg_buf, g_rg_cap) || S.tf_on || S.rast_discard || !rg_prog_ok(pr)) return NULL;
    const prog_t *prog = S.prog;
    if (S.bst[0] != prog || S.bst[1] != prog || S.bst[2] || S.bst[3] || S.bst[4]) prog = NULL;
    int nseg, no;
    const uint8_t *r = feo_rg_plan(p, &R.rt, prog, g_rg_buf, g_rg_cap, &g_rg_next, &nseg, &no);
    if (r) {
        g_rg_runs++;
        g_rg_segs += (uint64_t)nseg;
        if (g_rg_runs == 1) MLOG("level-grouped run: %d one-draw passes into %d levels of texture ser=%llu replayed level by level (first case pass %llu; DM_NVN_LEVEL_GROUP)", nseg + 1, no, (unsigned long long)R.rt.color[0]->serial, g_stat_pass + 1);
        PD("M %llu level-grouped run: %d segments, %d levels", g_stat_pass + 1, nseg, no);
    }
    return r;
}
"#,
    )?;
    splice(
        src,
        "static int tex_storage_overlap_direct(",
        "static int g_samples_fb_left;",
        "extern int tex_storage_overlap_direct(const tex_t *, const tex_t *);\n",
    )?;
    splice(
        src,
        "static int dsr_pool_span(",
        "static int dsr_sbuf_hits_rt(",
        r#"typedef struct { uint64_t spans[68][2], generation; uint32_t n, next; } feo_pool_cache;
_Static_assert(sizeof(feo_pool_cache) == 1104, "Unexpected pool span cache layout");
extern int feo_dsr_pool(feo_pool_cache *, uint64_t, uint64_t, uint64_t *, uint64_t *);
static int dsr_pool_span(uint64_t addr, uint64_t *lo, uint64_t *hi) {
    static feo_pool_cache cache;
    return feo_dsr_pool(&cache, pool_gen_cur(), addr, lo, hi);
}
extern int dsr_range_hits_rt(uint64_t, uint64_t, int, const uint64_t *, const uint64_t *,
    uint64_t, uint64_t, int, int, uint16_t, uint16_t);
"#,
    )?;
    splice(
        src,
        "static void rt_sub(const p_set_rt *r,",
        "// The readable-tile version of fragment shader",
        "",
    )
}
