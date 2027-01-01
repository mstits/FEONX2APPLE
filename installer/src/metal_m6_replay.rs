//! Render pass lookahead. The renderer owns the replay state and shader objects.
//! Only registry snapshots, property reads and cache callbacks cross into Metal.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void sd_need(",
        "        PD(\"Z %llu %s ser=",
        STORES,
    )?;
    splice(
        src,
        "\n    }\n    g_nsd = 0; g_sd_pend = 0; g_sd_dup_mask = 0;",
        "// Continue scanning in real replay order",
        END_STORES,
    )?;
    splice(
        src,
        "static int dsr_sbuf_hits_rt(",
        "// The whole render pass's need for depth",
        DSR,
    )?;
    splice(
        src,
        "static inline void state_bind_vbuf1(",
        "static inline void state_bind_tex1(",
        COMPACT,
    )?;
    splice(
        src,
        "static int state_op(uint32_t op,",
        "extern void rt_sub(const p_set_rt *,",
        STATE,
    )?;
    splice(
        src,
        "// Prediction for parallel precompilation",
        "// The pipeline of k needs no compile",
        PREFETCH,
    )?;
    splice(
        src,
        "// state_op also sets the scissor",
        "static void pso_predict_rest_(void) {",
        PREDICTION,
    )?;
    splice(
        src,
        "    uint32_t cf[8], cf_all[8];",
        "    memcpy(&S, &Ssave, sizeof S); R.sc = sc0;",
        REST,
    )?;
    splice(
        src,
        "// The bases of predicted keys, looked up in the background.",
        "static uint8_t bias_clamp_mode_for(",
        BACKGROUND,
    )?;
    Ok(())
}

const DSR: &str = r#"static inline void sh_lists(NvShader *sh);
typedef struct {
    uint64_t sgen, ver, ser[9], mem[9], sz[9], lo[9], hi[9], min_lo, max_hi, min_ser, max_ser;
    int n, bad, has_mem; uint16_t sa, sra;
} feo_dsr_ranges;
static feo_dsr_ranges g_dsr_ranges = {.sgen = UINT64_MAX, .n = -1};
// Keep the device-reset invalidations on the same cache.
#define g_tso_sgen g_dsr_ranges.sgen
#define g_tso_rt_ver g_dsr_ranges.ver
#define g_tso_has_mem g_dsr_ranges.has_mem
#define g_tso_any_bad g_dsr_ranges.bad
#define g_tso_lo g_dsr_ranges.lo
#define g_tso_hi g_dsr_ranges.hi
#define g_tso_min_lo g_dsr_ranges.min_lo
#define g_tso_max_hi g_dsr_ranges.max_hi
#define g_tso_ser_min g_dsr_ranges.min_ser
#define g_tso_ser_max g_dsr_ranges.max_ser
#define g_tso_ser g_dsr_ranges.ser
#define g_tso_mem g_dsr_ranges.mem
#define g_tso_sz g_dsr_ranges.sz
#define g_tso_n g_dsr_ranges.n
#define g_tso_sa g_dsr_ranges.sa
#define g_tso_sra g_dsr_ranges.sra
typedef struct { uint64_t pass, rtver, rg, sg, pg, pgen, rcg, ubdv, agen, ugen; int flags, tb, np, nu; } feo_dsr_memo;
typedef struct {
    const nvn_rbind *bindings; const uint8_t *indices; int stage, count, dyn, pool, bindless, bad, mask;
    feo_dsr_memo saved;
} feo_dsr_shader;
typedef struct { int id; uint8_t color, depth; } feo_dsr_id;
typedef struct { uint64_t serial, mem, size; } feo_dsr_tex;
_Static_assert(sizeof(feo_dsr_ranges) == 424 && sizeof(feo_dsr_shader) == 144 && sizeof(nvn_rbind) == 28 &&
    offsetof(nvn_rbind, off) == 8 && offsetof(nvn_rbind, raw_id) == 21 && offsetof(tex_t, L.size) == 48 &&
    offsetof(tex_t, mem) == 88 && offsetof(tex_t, serial) == 120 && sizeof S.push[0] == 2048 &&
    NVN_RB_TEX == 3 && NVN_RB_IMG == 4 && NVN_RB_TBUF == 5 && NVN_RB_SBUFP == 6 &&
    NVN_RB_TEXU == 13 && NVN_RB_SBUFU == 16 && NVN_RB_TEXD == 17 && NVN_RB_TEXA == 19 &&
    NVN_RB_TEXP == 22 && NVN_RB_TEXH == 24 && NVN_RB_GMEM == 28 && NVN_RB_IMGU == 30 &&
    NVN_RB_TBUFU == 31 && NVN_RB_SBUFQ == 33 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45, "Attachment scan ABI");
const struct {
    const uint64_t *args, *uniforms, (*slots)[16]; const p_bind_buf (*ssbo)[16]; const uint8_t *push;
} feo_dsr_input = {g_args_gen, g_args_ugen, g_ubo_sgen, S.ssbo, S.push[0]};
int feo_dsr_status(feo_dsr_memo *m) {
    int no_bar = g_samples_fb_left == 1 && g_enc && !g_rp.rt_sub_ever && g_fb_bar == g_pass_fb_bar &&
                 !g_pass_swrite && !g_nrtm && !g_nbcrt && !g_nbcp;
    m->flags = (g_samples_fb_left & 3) | no_bar << 2 | rt_texu_on() << 3 | (fb_mode() != 0) << 4 | (fb_depth_on() != 0) << 5;
    m->tb = S.tex_base; m->pass = g_pass.serial;
    if (!g_enc || !m->pass || g_pend_over || g_sbw_over) return 0;
    m->rg = atomic_load_explicit(&g_reg_gen, memory_order_acquire);
    m->sg = atomic_load_explicit(&g_ser_gen, memory_order_acquire);
    m->pg = atomic_load_explicit(&g_prog_ser_gen, memory_order_acquire);
    m->pgen = pool_gen_cur(); m->rcg = g_ubo_rc_gen; m->ubdv = g_ubd_ver; m->np = g_npend; m->nu = g_nubd;
    return 1;
}
int feo_dsr_stage(__unsafe_unretained NvProg *pr, int st, feo_dsr_shader *out) {
    __unsafe_unretained NvShader *s = pr->sh[st]; if (!s) return 0;
    sh_lists(s);
    *out = (feo_dsr_shader){s->rf.b, s->dsr_idx, s->stage, s->dsr_n, s->rf.dyn, s->rf.pool, s->rf.bindless, s->dsr_ubo_bad, s->dsr_ubo_mask,
        {s->dsr_c_pass, s->dsr_c_rtver, s->dsr_c_rg, s->dsr_c_sg, s->dsr_c_pg, s->dsr_c_pgen, s->dsr_c_rcg, s->dsr_c_ubdv,
         s->dsr_c_agen, s->dsr_c_ugen, s->dsr_c_flags, s->dsr_c_tb, s->dsr_c_np, s->dsr_c_nu}};
    return 1;
}
void feo_dsr_save(__unsafe_unretained NvProg *pr, int st, const feo_dsr_memo *m) {
    __unsafe_unretained NvShader *s = pr->sh[st]; if (!s || s->dsr_ubo_bad) return;
    s->dsr_c_ugen = g_args_ugen[st]; if (!m) return;
    s->dsr_c_pass = g_pass.serial; s->dsr_c_rtver = m->rtver; s->dsr_c_flags = m->flags; s->dsr_c_tb = S.tex_base;
    s->dsr_c_np = m->np; s->dsr_c_nu = m->nu; s->dsr_c_rcg = m->rcg; s->dsr_c_ubdv = m->ubdv;
    s->dsr_c_rg = m->rg; s->dsr_c_sg = m->sg; s->dsr_c_pg = m->pg; s->dsr_c_pgen = m->pgen; s->dsr_c_agen = g_args_gen[st];
}
int feo_dsr_over(void) { return g_pend_over || g_sbw_over; }
void feo_dsr_snapshot(const feo_dsr_id *ids, int n, feo_dsr_tex *out) {
    os_unfair_lock_lock(&g_rmu);
    for (int i = 0; i < n; i++) {
        int id = ids[i].id;
        const tex_t *t = id < g_ntreg && g_treg[id].ok ? &g_treg[id].t : NULL;
        out[i] = t ? (feo_dsr_tex){t->serial, (uint64_t)t->mem, t->L.size} : (feo_dsr_tex){0};
    }
    os_unfair_lock_unlock(&g_rmu);
}
int feo_dsr_slot0(void) { return tex_slot0_id(); }
int feo_dsr_bound(int st, int kind, int reg) {
    return bound_tex_id(kind == NVN_RB_TEXA ? c2_handle(st, reg) : kind == NVN_RB_IMG ? bound_img(st, reg) : bound_tex(st, reg));
}
int feo_dsr_span(uint64_t addr, uint64_t *hi) { uint64_t lo; return dsr_pool_span(addr, &lo, hi); }
const uint8_t *feo_dsr_base(int st, int reg, uint64_t *len) { return ubo_rc_base(st, reg, len); }
int feo_dsr_read(int st, int reg, int off, size_t len, void *out) { return ubo_read(st, reg, off, len, out); }
extern const char *feo_draw_samples_rt(NvProg *, const p_set_rt *, feo_dsr_ranges *, uint64_t);
static int draw_samples_rt(NvProg *pr) {
    g_dsr_why = NULL;
    g_dsr_why = pr ? feo_draw_samples_rt(pr, &R.rt, &g_dsr_ranges, nvn_sparse_gen_fast()) : "noprog";
    return g_dsr_why != NULL;
}
"#;

const STORES: &str = r#"_Static_assert(sizeof(sd_att) == 64 && offsetof(sd_att, depth) == 28 && offsetof(sd_att, fam_tex) == 56 &&
    offsetof(nvn_rp_state_t, ds_dw) == offsetof(nvn_rp_state_t, att_wrote) + 4 &&
    offsetof(nvn_rp_state_t, ds_cval_d) == offsetof(nvn_rp_state_t, att_wrote) + 24 &&
    offsetof(nvn_rp_state_t, col_cc_val) == offsetof(nvn_rp_state_t, att_wrote) + 40 &&
    offsetof(nvn_rp_state_t, col_cc_cl) == offsetof(nvn_rp_state_t, att_wrote) + 296 &&
    MTLStoreActionDontCare == 0 && MTLStoreActionStore == 1, "Store actions and clear state");
const struct { uint64_t *all, *dead, *bytes, *store, *saved; }
    feo_sd_stats = {&g_sd_n_all, &g_sd_n_dead, &g_sd_dead_bytes, &g_bw_store, &g_udc_saved_bytes};
void feo_sd_changed(uint64_t serial) { fb_snap_invalidate(serial); }
void feo_sd_valid(id<MTLTexture> t, int depth) {
    fam_mark_valid(t);
    if (depth) fb_pool_note_depth_write(t);
}
ds_cc_ent *feo_sd_depth(id<MTLTexture> t, int create) { return ds_cc_find(t, create); }
col_cc_ent *feo_sd_color(id<MTLTexture> t) { return col_cc_find(t, 1); }
void feo_sd_invalidate(id<MTLTexture> t) { col_cc_inv(t); }
void feo_sd_dump(const sd_att *t, int dead) {
"#;

const END_STORES: &str = r#"
}
extern void feo_sd_finish(id<MTL4RenderCommandEncoder>, sd_att *, int, const void *, int);
static void sd_finish(void) {
    if (!g_nsd) return;
    feo_sd_finish(g_enc, g_sd, g_nsd, &g_rp.att_wrote, g_stat_draw == g_ua_rp_draws);
    g_nsd = 0; g_sd_pend = 0; g_sd_dup_mask = 0;
}
"#;

const COMPACT: &str = r#"extern void state_bind_vbuf1(const void *), state_bind_ubo_small(const void *);
extern void state_bind_ubo(const void *), state_bind_ssbo(const void *);
"#;

const STATE: &str = r#"#define FEO_DYN_OFF(k) (offsetof(typeof(S), k) - offsetof(typeof(S), st_vmask))
_Static_assert(FEO_DYN_OFF(vp) == 36 && FEO_DYN_OFF(vp_origin) == 300 && FEO_DYN_OFF(blend_color) == 396 &&
    FEO_DYN_OFF(copy_stride) == 416 && FEO_DYN_OFF(dbnd) == 432 && FEO_DYN_OFF(push) == 444 &&
    FEO_DYN_OFF(tf) == 4544 && FEO_DYN_OFF(tex_base) == 4648 && offsetof(p_viewports, origin) == 24 &&
    offsetof(p_push_const, data) == 8 && sizeof(p_tf_bind) == 24 && sizeof(p_bind_ubo_small) == 16 &&
    OP_SCISSOR == 12 && OP_DEPTH_RANGE == 13 && OP_BIND_VATTR == 16 && OP_BIND_VSTREAM == 17 &&
    OP_BIND_SSBO == 20 && OP_POLY_OFFSET == 24 && OP_TF_STATE == 44 && OP_PRIM_RESTART == 48 &&
    OP_PATCH_SIZE == 58 && OP_LINE_WIDTH == 59 && ED_SREF == 1 && ED_VP == 2 && ED_SC == 4 &&
    ED_CULL == 8 && ED_BIAS == 64 && ED_CLIP == 128 && ED_BLEND == 256 && ED_DBND == 512, "Replay state ABI");
#undef FEO_DYN_OFF
static void replay_raster_dirty(void) { PSO_DIRTY(); }
const struct {
    void *dynamic; feo_bindings *bindings; uint64_t (*images)[32]; p_prim_restart *restart;
    unsigned *ed; int *dss; uint64_t *seq, *push, *args, *ngen;
    void (*scissor)(const void *), (*program)(const void *), (*state)(const void *), (*attr)(const void *), (*stream)(const void *), (*tex1)(const void *);
    void (*dirty)(int), (*dirty_all)(void), (*raster)(void);
} feo_replay_state = {
    S.st_vmask, &g_bindings, S.img, &S.restart, &g_ed_dirty, &g_dss_dirty, &g_args_seq, g_push_gen, g_args_gen, g_args_ngen,
    state_scissor, state_bind_program, state_bind_state, state_bind_vattr, state_bind_vstream, state_bind_tex1, args_dirty, args_dirty_all, replay_raster_dirty
};
void feo_replay_handles(const p_bind_handles *b, int error) {
    if (error == 1) {
        static int once;
        if (!once++) {
            const uint8_t *q = (const uint8_t *)b;
            char hx[3 * 96 + 1];
            for (int k = 0; k < 96; k++) snprintf(hx + 3 * k, 4, "%02x ", q[k - 32]);
            MLOG("[RED] bind record at %p (pass %llu) holds count %d: overwritten after recording; bytes from -0x20: %s", b, g_stat_pass + 1, b->n, hx);
        }
    } else if (error == 2) {
        RED_ONCE(31, "image slots out of range stage %d first %d count %d", b->stage, b->first, b->n);
    } else if (passdump()) for (int k = 0; k < b->n; k++) {
        int tid = bound_tex_id(bound_handle(b->h[k]));
        if (tid >= 0) PD("T %llu bind st%d slot%d tid=%d sid=%d ser=%llu%s", g_stat_pass + 1,
            b->stage, b->first + k, tid, (int)(b->h[k] >> 20), tid_ser(tid), b->defer ? " deferred" : "");
    }
}
extern int state_op(uint32_t, const void *);
"#;

const PREFETCH: &str = r#"static uint64_t g_pf_n, g_pf_ns;
int feo_pf_program(const prog_t *p, int *zero) {
    if (!p || (p->serial && serial_get(p->serial))) return 0;
    *zero = program_depth_zero(p);
    return p->nstage;
}
void feo_pf_key(const prog_t *p, unsigned i, uint8_t *key) {
    if (!prog_key(p, i, key)) MDIE("program stage %u has no shader key", i);
}
int feo_pf_stage(NSString *key) { NSString *s = shmap_stage_only(key); return s ? stage_of(s) : -1; }
int feo_pf_hybrid(void) { return hybrid_on(); }
void *feo_pf_load(NSString *key, int st, int zero, uint32_t gen, int hybrid) {
    @autoreleasepool {
        NvShader *o = shader_load_z(key, st, 0, zero, gen);
        if (o && hybrid && o->stage == 0 && o->has_pull && !o->layer_out) pull_load(o);
        return (__bridge_retained void *)o;
    }
}
void feo_pf_publish(NSString *key, NvShader *shader) { g_shcache[key] = shader; progpf_first(key); }
void feo_pf_stats(unsigned got, size_t n, uint64_t dt) {
    g_bp_lib_n += got; g_bp_lib_ns += dt; g_pf_n += got; g_pf_ns += dt;
    static int logged; if (logged++ < 8) MLOG("shader prefetch: %u of %lu shader libraries the rest of the submission binds loaded in parallel in %.1f ms", got, (unsigned long)n, dt / 1e6);
}
extern void feo_prefetch(const uint8_t *, const uint64_t *, int, NSMutableDictionary *, uint32_t);
static void shader_prefetch_rest(void) {
    if (!g_exec_next || !g_shmap) return;
    if (!g_shcache) g_shcache = [NSMutableDictionary dictionary];
    feo_prefetch(g_exec_next, g_rest, g_nrest, g_shcache, atomic_load(&g_depth_dev_gen));
}
"#;

const PREDICTION: &str = r#"typedef struct { uint32_t colors[8], depth, stencil, samples; } feo_formats;
typedef struct { pso_key key; void *vs, *fs; } feo_candidate;
_Static_assert(sizeof(feo_candidate) == 440 && sizeof(feo_formats) == 44 && PSO_PREDICT_BUDGET == 2 &&
    MTLPixelFormatStencil8 == 253 && MTLPixelFormatDepth32Float_Stencil8 == 260 && CLOCK_UPTIME_RAW == 8, "Prediction ABI");
uint32_t feo_predict_format(const p_set_rt *rt, int i, uint32_t *samples) {
    const tex_t *tex = i == 8 ? rt->depth : rt->color[i];
    if (!tex || (i != 8 && nvn_fmt_bc(tex->d.format))) return 0;
    id<MTLTexture> t = tex_made(tex);
    if (!t) return UINT32_MAX;
    uint32_t fmt = i == 8 ? (uint32_t)t.pixelFormat : (uint32_t)rt_view_fmt_predict(tex, t, &rt->cview[i], rt->has_cview[i]);
    if (samples && (i == 8 || fmt)) *samples = (uint32_t)t.sampleCount;
    return fmt;
}
void *feo_predict_program(void) {
    __unsafe_unretained NvProg *p = S.prog ? prog_get(S.prog) : nil;
    return p && p->sh[0] ? (__bridge void *)p : NULL;
}
uint8_t feo_predict_omit(const p_set_rt *rt, NvProg *p, uint8_t old) {
    return p ? rt_dup_next_omit(rt, old, rt_draw_write_slots(rt, p->sh[1])) : rt_dup_omit(rt, 0);
}
int feo_predict_key(NvProg *p, const feo_formats *f, int color, feo_candidate *out) {
    NvShader *vs = p->sh[0], *fs = p->sh[1];
    g_pso_bc = bias_clamp_mode_for(p, color, f->depth != 0, 0);
    g_pso_pred = 1;
    pso_key *k = &out->key;
    pso_key_fill(k, vs, fs, f->colors, f->depth, f->stencil, f->samples, 0);
    g_pso_pred = g_pso_bc = 0;
    if (k->bias_clamp) fs = nil;
    if ((!g_comp4 || (fs && fs->rf.reads_prim_id)) && pso_key_keeps_src1_mrt(k, fs)) pso_key_drop_mrt_for_dual(k);
    out->vs = (__bridge void *)vs; out->fs = (__bridge void *)fs;
    return !pso_gen_peek(&g_pso, &g_pso_warm, k) && !hm_get_id(&g_pp_easy, k) && !pso_gen_peek(&g_pso_hy, &g_pso_hy_warm, k);
}
void *feo_predict_budget(void) { return (__bridge_retained void *)[PsoPredictBudget new]; }
int feo_predict_submit(const feo_candidate *q, int hy, int guess, PsoPredictBudget *budget) {
    const pso_key *k = &q->key;
    if (pso_gen_peek(&g_pso, &g_pso_warm, k)) return 0;
    NvShader *vs = (__bridge NvShader *)q->vs, *fs = (__bridge NvShader *)q->fs;
    MTLRenderPipelineDescriptor *d = nil; pbase_key bk; int ok = 0;
    if (pso_base_made_d(k, vs, fs, &d, &bk, &ok)) { hm_put_id(&g_pp_easy, k, NSNull.null); return 0; }
    if (hy && d && ok) {
        if (hm_get_id(&g_pp_looked, &bk)) return 0;
        hm_put_id(&g_pp_looked, &bk, NSNull.null);
        pso_bg_look(k, d, vs->has_pull ? pso_desc_pull(k, vs, fs) : nil, pso_off(k, fs, 0),
            (k->border ? 0u : FN_OFF_BORDER) | (k->sparse ? 0u : FN_OFF_SPARSE) | (k->sb_checked ? 0u : FN_OFF_SB) |
            (k->gmem_wide ? FN_OFF_GMEM_WIDE : 0u), sb_pair_of(k, vs, fs), guess ? 1 : 2, budget);
        return 2;
    }
    if (hy && hybrid_get(k, vs, fs)) return 0;
    if (guess) return pso_pend_kick(k, vs, fs, budget);
    g_pp_admit += (uint64_t)pso_pend_kick_next(k, vs, fs);
    return 0;
}
typedef struct { const uint8_t *next; const uint64_t *rest; int nrest, has_rt; const p_set_rt *rt; feo_formats fmt; unsigned omit; } feo_prediction;
extern int feo_predict(const feo_prediction *, feo_candidate *, int *);
// The scissor in R is live replay state too. Restore it even after a partial scan.
"#;

const REST: &str = r#"    static feo_candidate queues[320];
    feo_prediction input = {g_exec_next, g_rest, g_nrest, R.has_rt, &R.rt,
        {{0}, g_pass.dfmt, g_pass.sfmt, g_pass.samples}, g_pass.dup_omit};
    memcpy(input.fmt.colors, g_pass.cfmt, sizeof input.fmt.colors);
    int kicked0 = (int)g_pp_kicked, admitted = 0;
    int draws = feo_predict(&input, queues, &admitted);
    g_pp_admit += (uint64_t)admitted;
"#;

const BACKGROUND: &str = r#"static nvn_hmap g_pp_looked = {.klen = sizeof(pbase_key)};
_Static_assert(sizeof(sb_pair) == 8 && QOS_CLASS_USER_INITIATED == 0x19, "Background prediction ABI");
const struct { _Atomic uint64_t *started, *done, *found, *ns, *admit; }
    feo_bg_stats = {&g_bgl_n, &g_bgl_done, &g_bgl_found, &g_bgl_ns, &g_pp_admit};
void *feo_bg_build(MTLRenderPipelineDescriptor *d, uint64_t off, sb_pair sb, NSError **e) {
    return (__bridge_retained void *)pso_build_ex_sb(d, off, sb, e, 0, NULL);
}
void feo_bg_pull(MTLRenderPipelineDescriptor *d, uint64_t off, sb_pair sb) { hy_base_kick_sb(d, off, sb); }
int feo_bg_admit(const pso_key *k, MTLRenderPipelineDescriptor *d, int spec, PsoPredictBudget *b) {
    return pso_pend_kick_d(k, d, spec, b);
}
extern void pso_bg_look(const pso_key *, MTLRenderPipelineDescriptor *, MTLRenderPipelineDescriptor *,
                        uint64_t, uint64_t, sb_pair, int, PsoPredictBudget *);
"#;
