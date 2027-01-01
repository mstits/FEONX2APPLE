//! Transfer a reflected resource binding with its live replay context.
//! Keep the descriptor tables under g_rmu until the resource ID is stored.
use super::splice;
use anyhow::Result;

const BRIDGE: &str = r#"typedef struct {
    uint64_t *slots;
    ubo_local_rc *rc;
    uint32_t *bias, *mask;
    float (*border)[4];
    const uint8_t *classes;
    uint64_t *addr, *len;
    int *n, *over;
    int log, rect, has_border;
} feo_m5_samples;
typedef struct {
    const char *key;
    uint64_t *logged;
    const nvn_rbind *bindings;
    const uint64_t *textures, *samplers, *normal, *border, *both;
    void **normal_view, **border_view, **both_view;
    const float (*factor)[4];
    const uint64_t (*zero_tex)[4], (*zero_image)[4], *zero_buffer;
    const treg_t *registry;
    _Atomic int *rect, *reported;
    uint64_t pass;
    int n, nb, tex_base, samp_base, check, watch, feedback;
} feo_m5_views;
_Static_assert(sizeof(feo_m5_samples) == 96 && sizeof(feo_m5_views) == 184 &&
    sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, ptex) == 26 && sizeof(treg_t) == 600 &&
    offsetof(treg_t, t) == 88 && sizeof(tex_t) == 128 && offsetof(tex_t, mem) == 88 &&
    NVN_TEXTURE_TARGET_BUFFER == 10 && NVN_TEXTURE_FLAGS_LINEAR == 16 && NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET == 64 &&
    NVN_RB_SAMP == 2 && NVN_RB_TBUF == 5 && NVN_RB_SAMPT == 11 && NVN_RB_TEXU == 13 && NVN_RB_SAMPI == 15 &&
    NVN_RB_TEXD == 17 && NVN_RB_SAMPA == 20 && NVN_RB_TEXP == 22 && NVN_RB_SAMPH == 25 &&
    NVN_RB_IMGU == 30 && NVN_RB_TBUFU == 31 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 && NVN_RB_TEXMETA == 47 &&
    SAMP_POOL_ZERO == -1 && DMSH_RT_IMAGE_SLOTS == 8 && DMSH_POOL_ROW_WORDS == 5 && DMSH_TEX_QUERY_WORDS == 6 &&
    DMSH_BORDER_SAMPLERS == 32 && DMSH_TBIAS_SLOTS == 512 && NVN_SEPTEX_SLOT0 == 128, "Argument resource ABI");
extern int feo_m5_encode_resource(id, int, const nvn_rbind *, feo_m5_samples *, const feo_m5_views *);
int feo_m5_sample(__unsafe_unretained NvShader *sh, int st, const nvn_rbind *b, feo_m5_samples *io) {
    const feo_m5_views v = {
        sh->key, &sh->logged, sh->rf.b, S.tex[st], S.samp[st], g_srid_g, g_srid_w, g_srid_wg,
        g_sview_g, g_sview_w, g_sview_wg, g_sbk, g_dummy_tex_rid, g_dummy_img_rid, g_dummy_tbuf_rid,
        g_treg, &g_has_rect_tex, g_red_once, g_stat_pass, g_ntreg, sh->rf.nb, S.tex_base, S.samp_base,
        g_res_check_on, g_ks_watch, g_fb_n
    };
    return feo_m5_encode_resource(sh, st, b, io, &v);
}
void feo_m5_verify(id obj, const char *key, int reg) { res_check(obj, key, reg); }
int feo_m5_zero_id(void) { return tex_slot0_id(); }
uint64_t feo_m5_c2(int st, unsigned off) { return c2_handle(st, off); }
uint64_t feo_m5_bound(int st, int reg, int image) { return image ? bound_img(st, reg) : bound_tex(st, reg); }
uint32_t feo_m5_local(ubo_local_rc *rc, int st, int reg, int off) { return ubo_local_handle(rc, st, reg, off); }
uint32_t feo_m5_combined(ubo_local_rc *rc, int st, const nvn_rbind *b) { return ubo_local_bind_handle(rc, st, b); }
uint32_t feo_m5_pushed(int st, int off) { return push_handle(st, off); }
int feo_m5_sid(ubo_local_rc *rc, int st, const nvn_rbind *b, int k) {
    return k < 0 ? bind_sid_rc(rc, st, b) : sampu_id_rc(rc, st, b, k);
}
int feo_m5_sample_tid(NvShader *sh, int st, const nvn_rbind *b) { return samp_tex_id(sh, st, b); }
int feo_m5_known(int sid) { return samp_known(sid); }
void *feo_m5_sample_state(int sid) { return samp_fast(sid); }
uint64_t feo_m5_state_rid(int sid) { return sid ? samp_rid(sid) : dummy_samp_rid(); }
id feo_m5_missing_state(void) { return dummy_samp(); }
int feo_m5_rect(int tid) { return treg_is_rect(tid); }
id feo_m5_rect_view(int sid, int border, uint64_t *rid) { return samp_rect(sid, border, rid); }
int feo_m5_filtered(int tid) { return nvn_aniso_tex(treg_levels(tid)); }
void feo_m5_lone(NvShader *sh, int st, int sid) { aniso_lone_log(sh, st, sid); }
uint64_t feo_m5_texture(int tid, void **obj, uint8_t *tt, uint32_t *pf) { return tex_fast_rid_meta(tid, obj, tt, pf); }
int feo_m5_valid_view(int tid, __unsafe_unretained id t) { return treg_fam_valid(tid, t); }
void *feo_m5_rows(int tid, void *t, const nvn_rbind *b, int k, uint32_t *bias, uint64_t *rid, uint8_t *tt, uint32_t *pf) {
    return tbuf_rows_fast(tid, t, b, k, bias, rid, tt, pf);
}
id feo_m5_fit(int tid, id t, int tt, int pf, uint64_t *rid) {
    if (tt < 0) return tex_float_fit(tid, t, rid);
    return pf < 0 ? tex_fit_view(tid, t, tt, rid) : tex_fit(tid, t, tt, pf, rid);
}
int feo_m5_pixel_class(uint32_t pf) { return mtl_pf_dpf(pf); }
void feo_m5_mismatch(NvShader *sh, int st, int reg, int tid, id t, int tt, const char *why) { tex_mis_note(sh, st, reg, tid, t, tt, why); }
id feo_m5_missing_resource(int kind, int tt, int pf) {
    if (kind == 0) return dummy_tex(tt, pf);
    if (kind == 1) return dummy_img(tt, pf);
    if (kind == 2) return dummy_tbuf(pf);
    return dummy_img_atomic(tt, pf, kind == 4);
}
id feo_m5_copy_view(int tid, id t, uint64_t *rid) { return tbuf_shadow(tid, t, rid); }
id feo_m5_feedback(int st, int tid, const nvn_rbind *b, id t, int image, uint64_t *rid) {
    if (image && !fb_image_view(tid, b, t)) return nil;
    int slot = fb_snapshot_slot(st, t, b->dtt);
    if (slot < 0) return nil;
    *rid = g_fb_rid[slot];
    return g_fb_use[slot];
}
void *feo_m5_image_view(int tid, const nvn_rbind *b, uint64_t *rid, int *real, uint8_t *type) { return img_binding_tt(tid, b, rid, real, type); }
int feo_m5_supports_atomic(id t, const nvn_rbind *b) { return img_atomic_ok(t, b); }
void feo_m5_write_range(uint64_t addr, uint64_t len) { sbw_note(addr, len, SBW_GPU); }
uint64_t feo_m5_sample_pool(int sampler, int tt, int pf, int base, __unsafe_unretained id<MTLBuffer> *out) { return pool_gpu(sampler, tt, pf, base, out); }
id feo_m5_feedback_pool(const nvn_rbind *b) { return fb_pool_table(b); }
id feo_m5_query_table(int base) { return tex_query_table(base); }
void feo_m5_query_row(int tid, uint32_t *out) { tex_query_row(&g_treg[tid], out); }
uint64_t feo_m5_resource_table(int stage, const nvn_rbind *b, __unsafe_unretained id<MTLBuffer> *out) {
    if (b->kind != NVN_RB_IMGP) return htab_gpu(stage, b, out);
    img_pool_note_bound(stage);
    return img_pool_gpu(b, S.tex_base, out);
}
arena_at feo_m5_row_take(size_t n, __unsafe_unretained id<MTLBuffer> *out) { return arena_take_u(n, out); }
void feo_m5_record_tex(id obj, int reg, int tid, uint64_t ser, int img) { ks_record_tex(obj, reg, tid, ser, img); }
void feo_m5_record_sampler(int st, int reg, int sid, int log, int real) {
    if (log && sid == SAMP_POOL_ZERO) PD("B %llu st%d samp reg%d sid=0 (reserved pool sampler)", g_stat_pass, st, reg);
    if (sid <= 0 || sid >= g_nsreg || !g_sreg_ok[sid]) return;
    if (log) {
        samp_par sp = g_sreg[sid];
        PD("B %llu st%d samp reg%d sid=%d mag=%d min=%d (0 nearest / 1 linear; 2–5 with mips) wrap=%d,%d,%d border=%g,%g,%g,%g lod=%g..%g bias=%g aniso=%g cmp=%d/%d %s",
            g_stat_pass, st, reg, sid, sp.magf, sp.minf, sp.ws, sp.wt, sp.wr, sp.border[0], sp.border[1], sp.border[2], sp.border[3], sp.lod_min, sp.lod_max,
            sp.lod_bias, sp.aniso, sp.cmp_mode, sp.cmp_func, real ? "real" : "failed");
    }
    if (g_ks_watch && st == 1) ks_record_samp(reg, sid, &g_sreg[sid]);
}
int feo_m5_dumping(void) { return passdump(); }
void feo_m5_pass(const char *fmt, ...) {
    if (!passdump()) return;
    va_list args;
    va_start(args, fmt);
    flockfile(stderr);
    fprintf(stderr, "[pass] F%llu ", (unsigned long long)atomic_load(&g_cur_frame));
    vfprintf(stderr, fmt, args);
    fputc('\n', stderr);
    funlockfile(stderr);
    va_end(args);
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    let anchor = "static int encode_args_full(__unsafe_unretained id<MTLCommandEncoder> en, __unsafe_unretained NvShader *sh, int nvn_stage, int metal_vertex, const rt_argument_values *rt);";
    splice(src, anchor, anchor, BRIDGE)
}
