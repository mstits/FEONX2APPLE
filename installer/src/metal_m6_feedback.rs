// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Adapt the pinned replay renderer to the native feedback planner. Keep
//! registry access, ARC slot assignment and the asynchronous PSO builder on
//! the Metal side of the boundary.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "// Component cmp of vector vec of the uniform slot",
        "// One draw of the later pass: verify",
        r#"_Static_assert(sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, off) == 8 && offsetof(nvn_rbind, sreg) == 14 &&
    sizeof(p_bind_buf) == 24 && sizeof(samp_par) == 40 && NVN_REFL_MAXB == 255 && DMSH_SREG_C2 == 255 && NTEX == 256, "feedback bindings");
_Static_assert(NVN_RB_CBUF == 1 && NVN_RB_TEX == 3 && NVN_RB_IMG == 4 && NVN_RB_TBUF == 5 && NVN_RB_SBUFP == 6 &&
    NVN_RB_SAMPT == 11 && NVN_RB_UBOP == 12 && NVN_RB_TEXU == 13 && NVN_RB_SAMPU == 14 && NVN_RB_SBUFU == 16 &&
    NVN_RB_TEXD == 17 && NVN_RB_TEXA == 19 && NVN_RB_TEXP == 22 && NVN_RB_TEXH == 24 && NVN_RB_GMEM == 28 &&
    NVN_RB_IMGU == 30 && NVN_RB_TBUFU == 31 && NVN_RB_SBUFQ == 33 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45, "feedback kinds");
_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, serial) == 120 && sizeof(view_t) == 16 &&
    sizeof(p_set_rt) == 240 && offsetof(p_set_rt, depth) == 208, "feedback targets");
_Static_assert(MTLPixelFormatDepth16Unorm == 250 && MTLPixelFormatDepth32Float == 252 && MTLPixelFormatStencil8 == 253 &&
    MTLPixelFormatDepth32Float_Stencil8 == 260 && MTLPixelFormatX32_Stencil8 == 261 &&
    MTLTextureType2D == 2 && sizeof(MTLTextureSwizzleChannels) == 4 && MTLTextureSwizzleRed == 2, "feedback view");
int feo_m6fb_pending(uint64_t addr, float *out) {
    int kind, last = pend_last(addr, 4);
    return pend_read_at(last, addr, 4, out, &kind) ? 1 : last != -1 ? -1 : 0;
}
static unsigned mtl_pf_chmask(MTLPixelFormat pf);
unsigned feo_m6fb_channels(MTLPixelFormat pf) { return mtl_pf_chmask(pf); }
int feo_m6fb_integer(MTLPixelFormat pf) { return pf_int_kind(pf); }
extern int feo_m6fb_swizzle(MTLTextureSwizzleChannels, unsigned);
static inline int sw_tile(id<MTLTexture> t) { return feo_m6fb_swizzle(t.swizzle, mtl_pf_chmask(t.pixelFormat)); }
"#,
    )?;
    splice(
        src,
        "static inline int fb_shape(const fb_cache_t",
        "// The attachment's level and layer alone,",
        r#"extern int fb_live(const fb_cache_t *, int);
extern id<MTLTexture> fb_mtl_root_off(id<MTLTexture>, NSUInteger *, NSUInteger *);
extern const void *fb_rt_root(const tex_t *, const void **);
extern int fb_tid_aliases_rt(int, const tex_t *, const void **);
void *feo_m6fb_replay(const tex_t *t) { return (__bridge_retained void *)tex_mtl_replay(t); }
_Static_assert((MTLTextureUsageShaderRead | MTLTextureUsagePixelFormatView) == 0x11 && MTLStorageModePrivate == 2, "snapshot usage");
static uint64_t g_fb_dsplit_ser, g_fb_dsplit_bar, g_fb_dsplit_sub;
static const void *g_fb_dsplit_root;
_Static_assert(sizeof(fb_cache_t) == 400 && offsetof(fb_cache_t, snap) == 64 && offsetof(fb_cache_t, root) == 96 &&
    offsetof(fb_cache_t, r) == 140 && sizeof(fb_shape_t) == 48, "snapshot cache");
const struct {
    fb_cache_t *slots; uint64_t *counter, *bar, *tex_bar, *submission, *draw, *split, *split_sub; const void **root;
} feo_m6fb_cache = {g_fbc, &g_fbc_use, &g_fb_bar, &g_fb_tex_bar, &g_sub_serial, &g_draw_seq, &g_fb_dsplit_ser, &g_fb_dsplit_sub, &g_fb_dsplit_root};
void feo_m6fb_exhausted(void) {
    RED_ONCE(170, "same-pass feedback sampling: every snapshot entry is held by this draw; the attachment is read as it is");
}
int feo_m6fb_allocate(fb_cache_t *e, MTLTextureDescriptor *d) {
    if (e->snap) {
        if (e->view) { defer_obj_unref(e->view); e->view = nil; }
        defer_obj_release(e->snap); e->snap = nil;
    }
    e->snap = rh_place(d);
    if (!e->snap) e->snap = [g_dev newTextureWithDescriptor:d];
    if (!e->snap) return 0;
    res_add(e->snap); return 1;
}
extern void feo_m6fb_discard(uint64_t);
static void fb_snap_invalidate(uint64_t ser) { feo_m6fb_discard(ser); }
extern fb_cache_t *fb_snap_shape(uint64_t, const void *, int, int, const fb_shape_t *, int, int, int *);
static fb_cache_t *fb_snap_live(uint64_t ser, const void *root, int lv, int sl, const fb_shape_t *k) {
    return fb_snap_shape(ser, root, lv, sl, k, 0, 0, NULL);
}
"#,
    )?;
    splice(
        src,
        "static uint64_t fb_early_keyof(",
        "static int fb_tile_ready(",
        r#"_Static_assert(sizeof(fb_pinfo) == 52 && sizeof(g_fb_el[0]) == 64, "predicted feedback pass");
const struct { void *table; uint64_t *key, *early, *learn, *hits, *misses, *wait; }
    feo_m6fb_early = {g_fb_el, &g_fb_early_key, &g_fb_early_seq, &g_fb_learn_seq, &g_fb_early_n, &g_fb_early_miss, &g_fb_tile_wait};
int feo_m6fb_pass(fb_pinfo *pi) {
    memcpy(pi->cfmt, g_pass.cfmt, sizeof pi->cfmt);
    pi->dfmt = g_pass.dfmt; pi->sfmt = g_pass.sfmt; pi->samples = g_pass.samples;
    pi->tw = (uint32_t)g_pass.tw; pi->th = (uint32_t)g_pass.th;
    return g_rp.sm_pass;
}
extern int feo_m6fb_after(uint64_t, uint64_t);
static int fb_early_after(void) { return feo_m6fb_after(g_draw_seq, g_stat_pass); }
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) void sh_lists_make(",
        "static inline void sh_lists(NvShader *sh) {",
        r#"typedef struct {
    uint8_t *data; uint16_t dsr_mask, fb_mask; uint8_t tex, buf, dsr, unknown, bad, ok;
} feo_m6fb_indices;
_Static_assert(sizeof(feo_m6fb_indices) == 24, "compact index lists");
extern int feo_m6fb_lists(const nvn_rbind *, int, int, void *, feo_m6fb_indices *);
static __attribute__((noinline)) void sh_lists_make(NvShader *sh) {
    os_unfair_lock_lock(&g_sh_lists_lock);
    if (__atomic_load_n(&sh->lists_nb, __ATOMIC_ACQUIRE) != sh->rf.nb + 1) {
        feo_m6fb_indices a;
        if (!feo_m6fb_lists(sh->rf.b, sh->rf.nb, sh->rf.dyn || sh->rf.pool || sh->rf.htab, sh->lists_buf, &a)) {
            os_unfair_lock_unlock(&g_sh_lists_lock); MDIE("shader binding list allocation failed");
        }
        sh->lists_buf = a.data; sh->tex_idx = a.tex ? a.data : NULL;
        sh->buf_idx = a.buf ? a.data + a.tex : NULL; sh->dsr_idx = a.dsr ? a.data + a.tex + a.buf : NULL;
        sh->tex_n = a.tex; sh->buf_n = a.buf; sh->dsr_n = a.dsr; sh->has_unk_buf = a.unknown;
        sh->dsr_ubo_mask = a.dsr_mask; sh->dsr_ubo_bad = a.bad; sh->fb_texu_mask = a.fb_mask; sh->fb_texu_ok = a.ok;
        __atomic_store_n(&sh->lists_nb, (int16_t)(sh->rf.nb + 1), __ATOMIC_RELEASE);
    }
    os_unfair_lock_unlock(&g_sh_lists_lock);
}
"#,
    )?;
    splice(
        src,
        "// Pre-promote any chunked large pool",
        "static int g_fb_tiled_mode = -1;",
        r#"extern int feo_m6fb_large(int, int, const nvn_rbind *, const uint8_t *, uint8_t, const p_bind_buf *, const uint8_t *, size_t);
uint64_t feo_m6fb_ubo_addr(int stage, const nvn_rbind *b) {
    uint64_t addr = 0; ubo_read(stage, b->reg, b->off, 8, &addr); return addr;
}
int feo_m6fb_promote(uint64_t addr, const char *why, int query) {
    if (query) return why ? big_chunk_mem_for_addr(addr) != NULL : big_gmem_needs_promote();
    if (why) big_prepare_addr(addr, why); else big_prepare_gmem();
    return 0;
}
static int fb_large_shader(NvShader *sh, int stage, int query) {
    if (!sh || !atomic_load_explicit(&g_big_chunked_n, memory_order_relaxed)) return 0;
    sh_lists(sh);
    return sh->has_unk_buf && feo_m6fb_large(stage, query, sh->rf.b, sh->buf_idx, sh->buf_n,
        S.ssbo[stage], S.push[stage == 5], sizeof S.push[0]);
}
static void big_prepare_shader(NvShader *sh, int stage) { fb_large_shader(sh, stage, 0); }
static void big_prepare_draw(NvProg *pr, const p_draw_idx *di) {
    if (!atomic_load_explicit(&g_big_chunked_n, memory_order_relaxed)) return;
    if (di && di->ind) big_prepare_addr(di->ibuf, "indirect index buffer");
    if (pr) for (int st = 0; st < 5; st++) big_prepare_shader(pr->sh[st], st);
}
static int big_prog_needs_promote(NvProg *pr) {
    if (pr && atomic_load_explicit(&g_big_chunked_n, memory_order_relaxed))
        for (int st = 0; st < 5; st++) if (fb_large_shader(pr->sh[st], st, 1)) return 1;
    return 0;
}
"#,
    )?;
    splice(
        src,
        "static int fb_tile_plan(NvProg *pr,",
        "void mtl_fb_stats(",
        r#"typedef struct {
    __unsafe_unretained NvProg *pr;
    __unsafe_unretained NvShader *vs, *fs;
    const p_set_rt *targets; const nvn_rbind *bindings; const struct nvn_refl_bf *fetch;
    const p_bind_buf *uniforms; const uint8_t *indices;
    uint32_t written, proj, pos; int active, tiled; uint8_t textures, count, mask;
} feo_m6fb_draw;
_Static_assert(sizeof(feo_m6fb_draw) == 88 && sizeof(struct nvn_refl_bf) == 936 &&
    offsetof(struct nvn_refl_bf, fc_scale) == 680, "feedback draw");
int feo_m6fb_policy(NvShader *fs, const fb_pinfo *pi, int learn) {
    uint32_t cls;
    return !atest_on() && !lop_on() && pi->samples <= 1 && !S.rast_discard && !geo_drawing() && !pv_mesh_drawing() &&
        (!(S.color.blend_en & 1) || !blend_reads_src1(adv_blend(S.blend[0]))) && (learn || !pso_cls_cfmt(pi->cfmt, fs, &cls));
}
int feo_m6fb_can_learn(void) { return fb_early_on() && !g_fb_noearly; }
extern int feo_m6fb_projective(uint32_t, int, const uint8_t *, const float *, int, NSUInteger, NSUInteger);
int feo_m6fb_screen(NvProg *pr, int locn, NSUInteger w, NSUInteger h) {
    if (!pr->sh[0] || pr->sh[2] || pr->sh[3] || pr->sh[4] || g_queue_origin_ll || vp_origin_ll()) return 0;
    return feo_m6fb_projective(pr->sh[0]->rf.scr_locn, locn, S.vp_sw[0], S.vp[0], S.has_vp, w, h);
}
static inline int scr_proof(NvProg *pr, int locn, NSUInteger w, NSUInteger h) { return feo_m6fb_screen(pr, locn, w, h); }
uint64_t feo_m6fb_tag(const tex_t *t) { return tex_loc_tag(t); }
static int fb_tid_meta(int tid, uint64_t *serial, uint64_t *loc) {
    if (tid >= 0 && (*serial = tid_ser(tid))) *loc = tid_loc(tid);
    return tid;
}
int feo_m6fb_bound(int reg, uint64_t *serial, uint64_t *loc) { return fb_tid_meta(bound_tex_id(bound_tex(1, reg)), serial, loc); }
void *feo_m6fb_texture(int tid, uint64_t ser, int locked) {
    if (!locked) os_unfair_lock_lock(&g_rmu);
    void *tv = NULL;
    if (tid >= 0 && tid < g_ntreg && g_treg[tid].ok && (ser ? g_treg[tid].t.serial == ser : !g_treg[tid].gone))
        tex_fast_rid(tid, &tv);
    void *retained = (__bridge_retained void *)(__bridge id)tv;
    if (!locked) os_unfair_lock_unlock(&g_rmu);
    return retained;
}
int feo_m6fb_specialize(const feo_m6fb_draw *p, const fb_pinfo *pi, const int *fx, uint8_t mask, const uint8_t *lmap) {
    pso_fz_desc d = {0}; d.kind = 1; d.fbmask = mask;
    for (int i = 0; i < 32; i++) d.fx[i] = (int8_t)fx[i];
    id<MTLFunction> fn = bf_fn(p->fs, fx, mask, lmap);
    if (!fn) return -1;
    if (!fb_tile_ready(p->vs, p->fs, fn, lmap, &d, pi)) return 0;
    g_fb_tfn = fn; memcpy(g_fb_tlmap, lmap, 8); g_fb_tdesc = d;
    return 1;
}
extern int feo_m6fb_plan(const feo_m6fb_draw *, uint64_t *);
static int fb_tile_plan(NvProg *pr, uint32_t wm, uint64_t tile[4]) {
    __unsafe_unretained NvShader *vs = pr->sh[0], *fs = pr->sh[1];
    memset(tile, 0, 4 * sizeof *tile);
    int tiled = g_fb_tiled_bar && fb_tiled_on() && !pr->sh[2] && !pr->sh[3] && !pr->sh[4];
    if (g_fb_mode != 1 || !vs || !fs || !fs->rf.nfc || !fs->rf.bf || (!(fs->rf.fc_proj | fs->rf.fc_fpos) && !tiled) ||
        !fs->rf.color_known || !fs->rf.nfo || !fb_tile_on()) return 0;
    sh_lists(fs);
    feo_m6fb_draw plan = {pr, vs, fs, &R.rt, fs->rf.b, fs->rf.bf, S.ubo[1], fs->tex_idx, wm | g_fb_wmask,
        fs->rf.fc_proj, fs->rf.fc_fpos, g_enc != nil, tiled, fs->tex_n, fs->rf.nfc, fs->rf.color_mask};
    return feo_m6fb_plan(&plan, tile);
}
int feo_m6fb_sampler(int sid, samp_par *out) {
    os_unfair_lock_lock(&g_rmu);
    int ok = sid > 0 && sid < g_nsreg && g_sreg_ok[sid];
    if (ok) *out = g_sreg[sid];
    os_unfair_lock_unlock(&g_rmu);
    return ok;
}
extern int feo_m6fb_reach(const nvn_rbind *, int, unsigned, int, int, int *, int *, int *);
static int fb_reach(const NvShader *fs, unsigned reg, int sid, int n, int *lo, int *hs, int *hi) {
    return feo_m6fb_reach(fs->rf.b, fs->rf.nb, reg, sid, n, lo, hs, hi);
}
"#,
    )?;
    splice(
        src,
        "static uint32_t fb_depth_planes_ex(",
        "// ---- The depth attachment sampled in its own pass ----",
        r#"extern uint32_t feo_m6fb_planes(uint32_t, int);
uint32_t fb_depth_planes_ex(int tid, uint64_t ser, const nvn_rbind *b) {
    os_unfair_lock_lock(&g_rmu);
    void *view = NULL; uint32_t pf = 0; int dummy = 0;
    if (tid >= 0 && tid < g_ntreg && g_treg[tid].ok && g_treg[tid].t.serial == ser) {
        tex_fast_rid_meta(tid, &view, NULL, &pf);
        if (view && b && b->kind == NVN_RB_TEX)
            dummy = tex_fit_dummy_kind((__bridge id<MTLTexture>)view, (MTLTextureType)b->dtt, b->f1d);
    }
    os_unfair_lock_unlock(&g_rmu);
    return feo_m6fb_planes(view ? pf : 0, dummy);
}
static uint32_t fb_depth_planes(int tid, uint64_t ser) { return fb_depth_planes_ex(tid, ser, NULL); }
typedef struct { const uint64_t *serials; const uint32_t *words; uint32_t count; } feo_m6fb_table;
void feo_m6fb_table_lock(const nvn_rbind *b, feo_m6fb_table *out) {
    __unsafe_unretained id<MTLBuffer> pb = nil;
    os_unfair_lock_lock(&g_rmu); htab_gpu(1, b, &pb);
    *out = (feo_m6fb_table){g_htab_last->ser, (const uint32_t *)g_htab_last->copy, g_htab_last->n};
}
void feo_m6fb_table_unlock(void) { os_unfair_lock_unlock(&g_rmu); }
int feo_m6fb_table_id(uint32_t h, uint64_t loc) {
    int tid = ubo_tex_id(h); return tid >= 0 && tid_loc(tid) == loc ? tid : -1;
}
int feo_m6fb_local(ubo_local_rc *rc, const nvn_rbind *b, int k, uint64_t *ser, uint64_t *loc) {
    uint32_t h = b->n ? ubo_local_handle(rc, 1, b->reg, b->off + 8 * k) : ubo_local_bind_handle(rc, 1, b);
    return fb_tid_meta(ubo_tex_id(h), ser, loc);
}
typedef struct {
    ubo_local_rc *rc; const nvn_rbind *bindings; const uint8_t *indices;
    const tex_t *target; uint64_t loc; const void **root; int count, arrays;
} feo_m6fb_handles;
extern uint32_t feo_m6fb_read_planes(const feo_m6fb_handles *);
static uint32_t fb_texu_reads(ubo_local_rc *rc, NvShader *fs, const tex_t *rt, uint64_t loc, const void **root, int texa) {
    sh_lists(fs);
    feo_m6fb_handles h = {rc, fs->rf.b, fs->tex_idx, rt, loc, root, fs->tex_n, texa};
    return feo_m6fb_read_planes(&h);
}
"#,
    )?;
    splice(
        src,
        "// One draw of the later pass: verify",
        "// Same-pass feedback sampling: a texture view",
        r#"typedef struct { int reg, sid; samp_par sp; } ks_samp_ent;
static ks_samp_ent g_ks_samp[16];
static int g_ks_seq_cur, g_kd_left = -1;
static uint64_t g_ks_frame, g_ks_pass;
const struct {
    int *left, *watch, *armed, *count, *sequence, *dump;
    uint64_t *frame, *pass; ks_samp_ent *samplers; const p_set_rt *targets;
    const va_st *attr; const int *nattr; const vs_st *streams; const int *nstream;
    const NVNbufferRange *buffers; const p_bind_buf (*uniforms)[16];
    const float *vp; const int *has_vp; const MTLScissorRect *sc;
} feo_m6fb_diagnostics = {&g_ks_left, &g_ks_watch, &g_ks_armed, &g_ks_pass_natt, &g_ks_seq_cur, &g_kd_left,
    &g_ks_frame, &g_ks_pass, g_ks_samp, &R.rt, S.attr, &S.nattr, S.stream, &S.nstream,
    S.vbuf, S.ubo, S.vp[0], &S.has_vp, &g_ed.sc};
typedef struct {
    const char *keys[2]; const nvn_rbind *bindings[2]; int counts[2];
    int prim, vertices, instances, first, vertex, instance, indexed; uint64_t frame, pass;
} feo_m6fb_log;
_Static_assert(sizeof(feo_m6fb_log) == 88 && sizeof(feo_m6fb_diagnostics) == 152 &&
    sizeof(va_st) == 4 && sizeof(vs_st) == 8 && sizeof(NVNbufferRange) == 16 && sizeof(ks_samp_ent) == 48, "feedback capture state");
_Static_assert(MTLTextureType3D == 7 && MTLTextureTypeTextureBuffer == 9 && MTLStorageModeMemoryless == 3 &&
    MTLTextureTypeCube == 5 && MTLTextureTypeCubeArray == 6 && MTLBlitOptionDepthFromDepthStencil == 1, "readback shapes");
extern int feo_m6fb_wanted(const char *), feo_m6fb_begin(const char *), feo_m6fb_record(const feo_m6fb_log *, int);
extern void feo_m6fb_clear(int), feo_m6fb_note(MTL4RenderPassDescriptor *, NSUInteger), ks_finish(void), ks_clear_draw(void);
extern void feo_m6fb_source(id<MTLTexture>, int, uint64_t, int), feo_m6fb_samp(int, int, const samp_par *);
int feo_m6fb_hits(uint64_t addr, uint64_t size) { return pend_hits(addr, size); }
uint64_t feo_m6fb_frame(void) { return atomic_load(&g_cur_frame); }
static int ks_record_draw(NvProg *pr, const p_draw *dw, const p_draw_idx *di, int snapshot) {
    feo_m6fb_log d = {.prim = dw ? dw->prim : di->prim, .vertices = dw ? dw->count : di->count,
        .instances = dw ? dw->instances : di->instances, .first = dw ? dw->first : 0, .vertex = di ? di->base_vertex : 0,
        .instance = dw ? dw->base_instance : di->base_instance, .indexed = di != NULL, .frame = feo_m6fb_frame(), .pass = g_stat_pass};
    for (int i = 0; i < 2; i++) {
        __unsafe_unretained NvShader *sh = pr->sh[i];
        d.keys[i] = sh ? sh->key : "-";
        if (sh) { d.bindings[i] = sh->rf.b; d.counts[i] = sh->rf.nb; }
    }
    return feo_m6fb_record(&d, snapshot);
}
static int kd_draw(NvProg *pr, const p_draw *dw, const p_draw_idx *di) {
    return g_kd_left && feo_m6fb_wanted(pr->sh[1] ? pr->sh[1]->key : NULL) && ks_record_draw(pr, dw, di, 0);
}
static void ks_pass_clear(void) { feo_m6fb_clear(0); }
static void ks_reset(void) { feo_m6fb_clear(1); }
static void ks_note(MTL4RenderPassDescriptor *pd, NSUInteger nc) { feo_m6fb_note(pd, nc); }
static void ks_record_tex(id<MTLTexture> t, int reg, int tid, uint64_t ser, int img) { feo_m6fb_source(t, reg, ser, img); }
static void ks_record_samp(int reg, int sid, const samp_par *sp) { feo_m6fb_samp(reg, sid, sp); }
static int ks_begin_draw(NvShader *fs) { return feo_m6fb_begin(fs ? fs->key : NULL); }
static int ks_check_match(NvProg *pr, const p_draw *dw, const p_draw_idx *di) { return ks_record_draw(pr, dw, di, 1); }
void feo_m6fb_end(void) { rp_end(); }
int feo_m6fb_block(MTLPixelFormat pf) { return mtl_fmt_block(pf); }
void *feo_m6fb_encode(id<MTLTexture> src, NSUInteger sl, NSUInteger lv, NSUInteger z, NSUInteger w, NSUInteger h,
                       size_t row, size_t size, MTLBlitOption opt) {
    id<MTLBuffer> b = [g_dev newBufferWithLength:size options:MTLResourceStorageModeShared];
    if (!b) return NULL;
    res_add(b);
    MTLOrigin origin = MTLOriginMake(0, 0, z); MTLSize extent = MTLSizeMake(w, h, 1);
    if (opt) enc_b_copy_texture_buffer_opt(blit(), src, sl, lv, origin, extent, b, 0, row, size, opt);
    else enc_b_copy_texture_buffer(blit(), src, sl, lv, origin, extent, b, 0, row, size);
    return (__bridge_retained void *)b;
}
int feo_m6fb_wait(int n) { enc_close_blit(); return !n || gpu_read_wait(WS_DIAG); }
void feo_m6fb_return(id<MTLBuffer> b, int ok) { if (ok) res_remove(b); else defer_obj_release(b); }
"#,
    )?;
    Ok(())
}
