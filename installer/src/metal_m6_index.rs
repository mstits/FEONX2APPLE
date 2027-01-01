// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The render thread owns the cached shader and attachment state. Keep ARC
//! references, shader ivar access and texture-registry lookup in its driver.
use super::splice;
use anyhow::Result;

const CONFLICTS: &str = r#"_Static_assert(NVN_RB_SAMPU == 14 && NVN_RB_SBUFQ == 33 && NVN_RB_TBUFU == 31 &&
    NVN_RB_TEXD == 17 && NVN_RB_TEXA == 19 && NVN_RB_TEXH == 24 && NVN_RB_IMGQ == 45 &&
    NVN_RESOURCE_STAGES == 7 && NVN_SEPTEX_SLOT0 == 128 && MTLTextureTypeTextureBuffer == 9 &&
    sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, soff) == 12 && offsetof(nvn_rbind, atom) == 16 &&
    sizeof(((NvShader *)nil)->ubd_ix) == 23, "conflict reflection ABI");
const struct {
    const p_bind_buf (*ubo)[16], (*ssbo)[16];
    const NVNbufferRange *vertex;
    const uint64_t *args, *uniform, *deferred, (*slot)[16];
    const int *pending, *alias;
    const uint64_t *sparse, *version, *hits, *lo, *hi;
    uint64_t *v_version, *v_sparse, *refused;
    uint16_t *clean;
    const _Atomic uint64_t *vp, *feedback;
    const uint64_t *ready;
    const _Atomic uint64_t *frame;
    const uint64_t *pass;
} feo_m6_i_state = {
    S.ubo, S.ssbo, S.vbuf, g_args_gen, g_args_ugen, g_args_ubd_ugen, g_ubo_sgen,
    &g_nubd, &g_ubd_has_alias, &g_ubd_sparse_gen, &g_ubd_ver, &g_ubd_hitn, &g_ubd_env_lo, &g_ubd_env_hi,
    &g_vbuf_ubd_ver, &g_vbuf_ubd_sgen, &g_ubp_refused, &g_vbuf_ubd_clean, &g_nvn_vp_gen, &g_fbc_gen,
    &g_ubp_ready, &g_cur_frame, &g_stat_pass
};
typedef struct {
    const nvn_rbind *bindings;
    const uint32_t *extent;
    int count, stage, dynamic;
    uint64_t *textures, *registration, *version, *sparse, *args, *uniform, *feedback;
    uint8_t *envelope, *n, *indices;
} feo_m6_reflection;
_Static_assert(sizeof(feo_m6_reflection) == 112 && sizeof(feo_m6_i_state) == 184, "replay state");
feo_m6_reflection feo_m6_i_reflect(__unsafe_unretained NvShader *s) {
    return (feo_m6_reflection){s->rf.b, s->cb_ext, s->rf.nb, s->stage,
        s->rf.bindless || s->rf.pool || s->rf.dyn || s->rf.htab,
        &s->ubdt_agen, &s->ubdt_fgen, &s->ubsc_ver, &s->ubsc_sgen, &s->ubsc_agen, &s->ubsc_ugen,
        &s->ubsc_fgen, &s->ubsc_use_env, &s->ubd_nu, s->ubd_ix};
}
void *feo_m6_i_shader(__unsafe_unretained NvProg *pr, int st) { return (__bridge void *)pr->sh[st]; }
unsigned feo_m6_i_streams(__unsafe_unretained NvShader *s) { return vs_streams(&s->rf); }
int feo_m6_i_cbuf(__unsafe_unretained NvShader *s) { return args_cbuf_only(s) && !s->ab_hu_mask; }
int feo_m6_i_list(__unsafe_unretained NvShader *s, int tex, const uint8_t **out) {
    return tex ? sh_tex_list(s, out) : sh_buf_list(s, out);
}
int feo_m6_i_shadow(uint64_t lo, uint64_t hi, const uint8_t **cpu) {
    uint64_t gpu;
    return ubp_get(lo, hi, &gpu, cpu);
}
void feo_m6_i_wait(void) { mdi_wait(); }
int feo_m6_i_mirror(uint64_t lo, uint64_t hi) { return rtmd_hits_range(lo, hi); }
int feo_m6_i_overlap(const tex_t *t, int alias) { return alias ? rtmd_overlaps_alias(t) : rtmd_overlaps_tex(t); }
int feo_m6_i_updates(uint64_t lo, uint64_t hi) { return ubd_overlaps_phys(lo, hi); }
int feo_m6_i_hits(uint64_t lo, uint64_t hi) { return ubd_hits(lo, hi); }
int feo_m6_i_covers(uint64_t lo, uint64_t hi) { return ubd_covers(lo, hi); }
int feo_m6_i_alias(uint64_t lo, uint64_t hi) { return ubd_alias_hits(lo, hi); }
int feo_lc_fetch(int, int, const nvn_rbind *, int, tex_t *);
uint64_t feo_lc_address(int, const nvn_rbind *);
int feo_m6_i_fetch(int slot, int stage, const nvn_rbind *b, tex_t *out) { return feo_lc_fetch(slot, stage, b, 0, out); }
uint64_t feo_m6_i_address(int slot, const nvn_rbind *b) { return feo_lc_address(slot, b); }
void feo_m6_i_lock(int enter) {
    if (enter) os_unfair_lock_lock(&g_rmu);
    else os_unfair_lock_unlock(&g_rmu);
}
// Registry lock held by the caller throughout the reflected texture walk.
int feo_m6_i_buffer(int st, const nvn_rbind *b, int k, NVNbufferRange *out) {
    int tid;
    if (b->kind == NVN_RB_TEXD)
        tid = bound_tex_id(bound_handle(S.tex[st][k] ? S.tex[st][k] : S.tex[st][NVN_SEPTEX_SLOT0 + k]));
    else if (b->kind == NVN_RB_TEXA) tid = bound_tex_id(c2_handle(st, b->off + 8 * k));
    else if (b->kind == NVN_RB_IMGQ) tid = ubo_tex_id(push_handle(st, b->off));
    else if (b->kind == NVN_RB_IMGU) tid = ubo_tex_id(ubo_handle(st, b->reg, b->off));
    else if (b->kind == NVN_RB_TEXU || b->kind == NVN_RB_TBUFU)
        tid = ubo_tex_id(b->n ? ubo_handle(st, b->reg, b->off + 8 * k) : ubo_bind_handle(st, b));
    else tid = bound_tex_id(b->kind == NVN_RB_IMG ? bound_img(st, b->reg) : bound_tex(st, b->reg));
    if (tid < 0 || tid >= g_ntreg || !g_treg[tid].ok || g_treg[tid].gone) return 0;
    const tex_t *t = &g_treg[tid].t;
    if (t->d.target != NVN_TEXTURE_TARGET_BUFFER) return 0;
    int bw, bh;
    *out = (NVNbufferRange){(uint64_t)t->mem, (uint64_t)t->d.width * nvn_fmt_bpb(t->d.format, &bw, &bh)};
    return 1;
}
extern int feo_m6_i_draw(__unsafe_unretained NvProg *, const p_draw *, const p_draw_idx *, int);
extern int ubd_conflict_sh(__unsafe_unretained NvShader *, int);
extern int feo_m6_i_dispatch(__unsafe_unretained NvShader *, uint64_t, int);
static int ubd_conflict(__unsafe_unretained NvProg *p, const p_draw *d, const p_draw_idx *x) { return feo_m6_i_draw(p, d, x, 0); }
static int ubd_conflict_cs(NvShader *cs, uint64_t ind) { return feo_m6_i_dispatch(cs, ind, 0); }
static int rtmd_conflict_prog(__unsafe_unretained NvProg *p, const p_draw *d, const p_draw_idx *x) { return feo_m6_i_draw(p, d, x, 1); }
static int rtmd_conflict_cs(NvShader *cs, uint64_t ind) { return feo_m6_i_dispatch(cs, ind, 1); }
"#;

pub fn apply(source: &mut String) -> Result<()> {
    splice(
        source,
        "static void fsp_encode(id<MTLRenderCommandEncoder> en,",
        "    int vis_on = g_vis_counting && g_vis_need && g_rp.has_vis, last = -1;",
        FACES,
    )?;
    splice(
        source,
        "    NSUInteger tw = g_pass.tw, th = g_pass.th;\n    MTLViewport v = S.has_vp ?",
        "    enc_r_viewport(en, v); g_ed.vp = v;",
        RASTER,
    )?;
    splice(
        source,
        "static void ixc_take(const p_draw *dw,",
        "static void ixc_run(const p_draw *dw,",
        BATCHES,
    )?;
    splice(
        source,
        "    if (g_ixc_epoch != g_wr_epoch || g_ixc_sub != g_sub_serial ||",
        "    if (g_enc) { g_ixc_splits++;",
        r#"    int n0 = feo_m6_ix_batch(g_ixc, &g_ixc_n, &g_ixc_epoch, &g_ixc_sub, &g_ixc_wr, dw, di, FEO_OP_INDIRECT);
"#,
    )?;
    splice(
        source,
        "static void wide_take(const p_draw_idx *di)",
        "// The face-split pass's draw",
        "",
    )?;
    splice(
        source,
        "    if (g_wide_epoch != g_wr_epoch || g_wide_sub != g_sub_serial ||",
        "    int n = g_wide_n - n0;",
        r#"    int n0 = feo_m6_ix_batch(g_wide, &g_wide_n, &g_wide_epoch, &g_wide_sub, &g_wide_wr, NULL, di, FEO_OP_WIDE);
"#,
    )?;
    splice(
        source,
        "extern int feo_ix_scan(feo_restart_cache *",
        "static int trst_prepared(",
        r#"extern int feo_m6_ix_restart(feo_restart_cache *, const p_draw_idx *, uint64_t *, const trst_ent **);
void feo_m6_ix_land(void) { ubd_land(); }
"#,
    )?;
    splice(
        source,
        "    int n0 = feo_ix_scan(&restart_cache,",
        "    id<MTL4ComputeCommandEncoder> ce = dispatch_enc();",
        r#"    uint64_t jobs;
    const trst_ent *first;
    int nj = feo_m6_ix_restart(&restart_cache, di, &jobs, &first);
    if (!nj) return first;
"#,
    )?;
    splice(
        source,
        "    PD(\"T %llu restart compact ib=",
        "    if (!g_trst_runs++)",
        r#"    PD("T %llu restart compact ib=%#llx count=%d jobs=%d", g_stat_pass, (unsigned long long)first->ibuf, first->count, nj);
"#,
    )?;
    splice(
        source,
        "    return di ? &g_trst[n0] : NULL;",
        "\n}",
        "    return di ? first : NULL;",
    )?;
    splice(
        source,
        "static int fsm_taken_has(",
        "static void fsm_attach(MTL4RenderPassDescriptor *pd) {",
        FACE_SCAN,
    )?;
    splice(
        source,
        "// After the pass's own draw: the joined draws",
        "static void wide_run(const p_draw_idx *di) {",
        FACE_RUN,
    )?;
    splice(
        source,
        "static uint64_t g_ubpk_same, g_ubpk_diff;",
        "// Draws of an indirect-count multi-draw",
        CONFLICTS,
    )
}
const FACE_SCAN: &str = r#"// Joined draws retain command and pipeline pointers only until the replay
// reaches those same ops. The open pass owns the borrowed Metal objects.
_Static_assert(FSM_MAX == 7 && FSM_TAKEN == 64 && VIS_SLOTS == 8192 && OP_SET_RT == 8 &&
    NVN_FACE_FRONT_AND_BACK == 3 && NVN_RB_SBLEN == 35 && sizeof(fsm_draw) == 352 &&
    offsetof(fsm_draw, ps) == 288 && sizeof(g_fsp_plan) == 12 && sizeof(p_scissor) == 16 &&
    sizeof(p_set_rt) == 240 && sizeof(view_t) == 16, "face replay ABI");
const struct {
    p_set_rt *targets;
    int *has_rt, *has_sc;
    p_scissor *scissor;
    int *feedback, *discard;
    typeof(g_fsp_plan) *plan;
    __unsafe_unretained id<MTLRenderPipelineState> *pipelines;
    fsm_draw *draws;
    int *planned, *drain, *mirrors;
    const uint8_t **taken;
    int *count;
    uint64_t *serial, *moved;
    int *faces, *physical;
    uint8_t *layers;
} feo_m6_f_state = {
    &R.rt, &R.has_rt, &R.has_sc, &R.sc, &S.tf_on, &S.rast_discard, &g_fsp_plan, g_fsp_ps,
    g_fsm, &g_fsm_np, &g_fsm_drain, &g_nrtmd, g_fsm_taken, &g_fsm_ntaken, &g_fsm_taken_sub,
    &g_fsm_moved, &g_rp.fsp_n, &g_rp.fsp_phys, g_rp.fsp_layer
};
_Static_assert(sizeof(feo_m6_f_state) == 152, "face state");
typedef struct { NSUInteger width, height, levels, layers; } feo_m6_face_size;
feo_m6_face_size feo_m6_f_size(const tex_t *t) {
    id<MTLTexture> tex = tex_made(t);
    if (!tex || !(tex.usage & MTLTextureUsageRenderTarget) || tex.sampleCount != 1 ||
        (tex.textureType != MTLTextureType2DArray && tex.textureType != MTLTextureTypeCube &&
         tex.textureType != MTLTextureTypeCubeArray)) return (feo_m6_face_size){0};
    return (feo_m6_face_size){tex.width, tex.height, tex.mipmapLevelCount,
        tex.arrayLength * (tex.textureType == MTLTextureType2DArray ? 1 : 6)};
}
int feo_m6_f_cull(void) { return S.poly.cull; }
int feo_m6_f_op(uint32_t op, const void *a) { return state_op(op, a); }
void *feo_m6_f_program(void) {
    prog_resolve();
    return S.prog ? (__bridge void *)prog_get(S.prog) : NULL;
}
void feo_m6_f_test(NvProg *pr, const p_draw *d, const p_draw_idx *x) { fsp_plan(pr, d, x); }
void feo_m6_f_prepare(NvProg *pr, const p_draw *d, const p_draw_idx *x) {
    ua_prepare_prog(pr, 0x1f);
    image_prepare(pr, 0x1f);
    vbuf_prepare(&pr->sh[0]->rf, d, x);
}
void feo_m6_f_moved(int k) {
    PD("L %llu face-split draw into ser=%llu lv%lu sl%lu joined as attachment %d", g_stat_pass,
        (unsigned long long)g_fsm[k].ser, (unsigned long)g_fsm[k].level, (unsigned long)g_fsm[k].slice, k + 1);
}
extern int fsm_take(const uint8_t *);
extern void feo_m6_f_walk(void *, id<MTL4RenderCommandEncoder>, int, op_cursor *, const uint64_t *, int);
// Snapshot the complete driver state, including opaque bindings. Planning
// must restore the PSO key. Encoding dirties both pipeline caches.
void feo_m6_f_replay(void *scan, id<MTL4RenderCommandEncoder> en, int n) {
    static typeof(S) saved[2];
    int run = !scan, pso = g_pso_dirty, dss = g_dss_dirty, faces = g_rp.fsp_n;
    memcpy(&saved[run], &S, sizeof S);
    typeof(R) targets = R;
    typeof(g_fsp_plan) plan = g_fsp_plan;
    uint8_t layers[8]; memcpy(layers, g_rp.fsp_layer, sizeof layers);
    __unsafe_unretained id<MTLRenderPipelineState> ps[8];
    for (int i = 0; i < 8; i++) ps[i] = g_fsp_ps[i];
    op_cursor cursor = {.p = g_exec_next, .ret_n = g_ret_n};
    memcpy(cursor.ret, g_ret, sizeof(*g_ret) * (size_t)g_ret_n);
    feo_m6_f_walk(scan, en, n, &cursor, g_rest, g_nrest);
    memcpy(&S, &saved[run], sizeof S);
    R = targets;
    g_pso_dirty = run | pso; g_dss_dirty = run | dss;
    state_restore_caches(); prog_resolve();
    if (run) { g_rp.fsp_n = faces; memcpy(g_rp.fsp_layer, layers, sizeof layers); }
    else g_fsp_plan = plan;
    for (int i = 0; i < 8; i++) g_fsp_ps[i] = ps[i];
}
extern void feo_m6_f_plan(NvProg *, const p_draw *, const p_draw_idx *, uint64_t, size_t, int, uint32_t);
static void fsm_plan(NvProg *pr, const p_draw *d, const p_draw_idx *x) {
    g_fsm_np = 0; g_fsm_drain = 0;
    if (!fsm_on() || !g_exec_next || (unsigned)g_ret_n > 8 || g_nlc || g_nubd || !pr) return;
    feo_m6_f_plan(pr, d, x, g_sub_serial, mtl_pf_bytes((MTLPixelFormat)g_fsp_plan.fmt),
        g_vis_counting && g_vis_need, g_vis_n);
}
"#;

const FACE_RUN: &str = r#"int feo_m6_f_encode(id<MTL4RenderCommandEncoder> en, NvProg *p, const p_draw *d, const p_draw_idx *x) {
    return fsm_encode(en, p, d, x);
}
static void fsm_run(id<MTL4RenderCommandEncoder> en) {
    int n = g_fsm_na;
    g_fsm_na = 0;
    if (n && g_exec_next && (unsigned)g_ret_n <= 8) feo_m6_f_replay(NULL, en, n);
}
"#;

const BATCHES: &str = r#"const struct {
    const uint8_t *const *next, *const *returns;
    const int *depth;
    const uint64_t *const *rest;
    const int *remaining;
    const uint64_t *epoch, *submission;
    const p_prim_restart *restart;
    const int *pending;
    uint32_t full;
} feo_m6_ix_position = {&g_exec_next, g_ret, &g_ret_n, &g_rest, &g_nrest,
    &g_wr_epoch, &g_sub_serial, &S.restart, &g_nubd, GAME_BARRIER_FULL};
_Static_assert(sizeof(feo_m6_ix_position) == 80 && FEO_OP_INDIRECT == 1 && FEO_OP_WIDE == 2, "index replay position");
extern int feo_m6_ix_batch(void *, int *, uint64_t *, uint64_t *, uint64_t *, const p_draw *, const p_draw_idx *, unsigned);
"#;

const FACES: &str = r#"extern int feo_m6_f_indices(const p_draw_idx *, uint64_t, uint64_t *, uint64_t *);
const uint8_t *feo_m6_f_source(uint64_t a, size_t n) {
    void *buffer; uint64_t offset;
    if (!mtl_addr(a, n, &buffer, &offset)) return NULL;
    const uint8_t *bytes = [(__bridge id<MTLBuffer>)buffer contents];
    return bytes ? bytes + offset : NULL;
}
int feo_m6_f_gpu(uint64_t a, size_t n, uint64_t *gpu, uint64_t *len) {
    void *buffer; uint64_t offset;
    if (!mtl_gpu_addr_len(a, n, &buffer, &offset, gpu, len)) return 0;
    *len -= offset;
    return 1;
}
static void fsp_encode(id<MTLRenderCommandEncoder> encoder, MTLPrimitiveType mp, const p_draw *dw, const p_draw_idx *di) {
    __unsafe_unretained id<MTL4RenderCommandEncoder> en = (id)encoder;
    uint64_t gpu = 0, il = 0;
    const wide_ent *w = di && di->itype == 0 && wide_wanted(di) ? wide_find(di) : NULL;
    if (di && !feo_m6_f_indices(di, w ? w->gpu : 0, &gpu, &il)) { RED_ONCE(22, "index buffer is in no memory pool"); return; }
    MTLIndexType ty = di && (unsigned)di->itype <= 1 ? MTLIndexTypeUInt16 : MTLIndexTypeUInt32;
"#;

const RASTER: &str = r#"    MTLViewport v;
    MTLScissorRect sc;
    extern int feo_m6_f_raster(const float *, const float *, int, const uint8_t *, size_t, size_t, MTLViewport *, MTLScissorRect *);
    if (!feo_m6_f_raster(S.has_vp ? S.vp[0] : NULL, S.dr, vp_origin_ll(), S.vp_sw[0], g_pass.tw, g_pass.th, &v, &sc)) return 0;
"#;
