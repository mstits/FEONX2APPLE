//! Rust schedules texture copies, alias propagation and shader binding walks.
//! Keep the ARC roots and counters in their existing teardown slots. Function
//! addresses let the Rust code call the same encoders as the rest of replay.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// The host texture a side already has",
        "// ---------- Demand-driven uncompressed storage aliases:",
        COMPRESSED,
    )?;
    splice(
        src,
        "@interface NvUaStamp :",
        "typedef struct {\n    const void *mem, *pool;\n    tex_t t;\n    void *root;",
        "",
    )?;
    splice(
        src,
        "extern int ua_bit_test(const void *);",
        "extern void feo_ua_reg_idx(",
        "",
    )?;
    splice(
        src,
        "extern int feo_ua_candidates(",
        "static void rp_defer_clears_or_flush(void) {",
        SCAN,
    )?;
    let mut copy = String::from(COPY);
    // Mirror Api in native/metal_m7_alias.rs. Type each borrowed address
    // from the declaration, including ARC-qualified storage and callbacks.
    copy.push_str("const struct {\n");
    let mut init = Vec::new();
    for name in API.split_ascii_whitespace() {
        let member = name.replace('.', "_");
        copy.push_str(&format!("    __typeof__(&{name}) {member};\n"));
        init.push(format!("&{name}"));
    }
    copy.push_str("} feo_m7_alias_api = {\n");
    for chunk in init.chunks(5) {
        copy.push_str(&format!("    {},\n", chunk.join(", ")));
    }
    copy.push_str("};\n_Static_assert(sizeof(feo_m7_alias_api) == 103 * sizeof(void *), \"alias replay API\");\n\n");
    splice(
        src,
        "static id<MTLTexture> copy_t2t_enc(const p_copy_t2t *c) {",
        "// NVN2's DLSS on MetalFX's temporal scaler,",
        &copy,
    )
}

const COMPRESSED: &str = r#"
static id<MTLBuffer> g_bc_alias_st;
static uint64_t g_bc_alias_n, g_bc_alias_tail_n, g_bcp_copies, g_bcp_fills, g_bcp_ups;
static id<MTLTexture> m7_alias_packaged(const tex_t *t) {
    NvPkg *pk = pkg_shared(t);
    return pk ? pk->tex : nil;
}
enum { BCP_PEND = 16 };
typedef struct { tex_t written, other; uint32_t levels; } feo_m7_alias_pair_pending;
static feo_m7_alias_pair_pending g_bcp_pend[BCP_PEND];
extern int feo_m7_alias_before(const tex_t *, id, tex_t *);
extern void feo_m7_alias_after(const tex_t *, const tex_t *, unsigned, unsigned, const NVNcopyRegion *);
extern int feo_m7_alias_upload(const tex_t *, id, int);
extern void feo_m7_alias_wrote(const tex_t *, id, unsigned), feo_m7_alias_flush(void);
extern void feo_m7_alias_seen(const tex_t *, int);
static int bcp_before(const tex_t *t, id<MTLTexture> mt, tex_t *o) { return feo_m7_alias_before(t, mt, o); }
static void bcp_after_to(const tex_t *t, const tex_t *o, unsigned l, unsigned s, const NVNcopyRegion *r) {
    feo_m7_alias_after(t, o, l, s, r);
}
static void bcp_after(const tex_t *t, unsigned l, unsigned s, const NVNcopyRegion *r) { feo_m7_alias_after(t, NULL, l, s, r); }
static int bcp_up_fill(const tex_t *t, id<MTLTexture> mt) { return feo_m7_alias_upload(t, mt, 0); }
static void bcp_up_follow(const tex_t *t, id<MTLTexture> mt) { feo_m7_alias_upload(t, mt, 1); }
static void bcp_wrote(const tex_t *t, id<MTLTexture> m, unsigned level) { feo_m7_alias_wrote(t, m, level); }
static void bcp_flush(void) { feo_m7_alias_flush(); }
static void bcp_img_seen_scan(void) {
    if (!g_img_seen_buf || !feo_bcp_active() || g_enc || !g_cb || !bcp_on()) return;
    tex_t hits[16];
    int n = feo_bcp_seen(g_img_seen_buf.contents, POOL_SEEN_WORDS, hits);
    feo_m7_alias_seen(hits, n);
}
static void m7_alias_up_barrier(id<MTLTexture> dst) {
    g_up_blits[g_nup_blits - 1].bar = 1;
    [g_up_texs addObject:dst];
}
"#;
const SCAN: &str = r#"
static void ua_reg_idx(int id_, const tex_t *t, int add) { feo_ua_reg_idx(id_, t, add); }
static void ua_drop_pool(const void *pool) { feo_ua_drop_pool(pool); }
static void ua_drain_drops(void) {
    if (atomic_load_explicit(&g_ua_drop_n, memory_order_acquire)) feo_ua_drain_drops();
}
enum { UA_PEND = 64 };
typedef struct { tex_t t; uint64_t bar; uint8_t from_rt, cleared, zero_clear; } ua_pend_ent;
static ua_pend_ent g_ua_pend[UA_PEND];
extern void feo_m7_alias_read(const tex_t *, id, int);
extern void feo_m7_alias_record(const tex_t *, id, int, int, uint64_t);
extern void feo_m7_alias_upgrade(id, id);
static void ua_upgrade(id<MTLTexture> a, id<MTLTexture> b) { feo_m7_alias_upgrade(a, b); }
static void ua_before_read(const tex_t *t, id<MTLTexture> m) { feo_m7_alias_read(t, m, UA_RSN_DIRECT); }
static void ua_before_write_only(const tex_t *t, id<MTLTexture> m) { feo_m7_alias_read(t, m, UA_RSN_CLEAR); }
static void ua_note_write(const tex_t *t, id<MTLTexture> m, int clear, int zero) { feo_m7_alias_record(t, m, clear, zero, g_fb_bar); }
static void ua_note_cpu_write(const tex_t *t, id<MTLTexture> m) { feo_m7_alias_record(t, m, 0, 0, UINT64_MAX); }
extern void feo_m7_alias_pend(const tex_t *, id, int, int, int, uint64_t);
extern void feo_m7_alias_publish(int);
static void ua_pend_add(const tex_t *t, id<MTLTexture> mt, int rt, int clear, int zero, uint64_t bar) {
    feo_m7_alias_pend(t, mt, rt, clear, zero, bar);
}
static void ua_flush(int from_pass) { feo_m7_alias_publish(from_pass); }
typedef struct {
    const nvn_rbind *bindings;
    const uint8_t *indices;
    const p_bind_buf *buffers;
    const uint64_t *textures;
    int count, stage;
} feo_m7_alias_stage;
extern void feo_m7_alias_prepare(const feo_m7_alias_stage *, int, int);
static void m7_alias_prepare(NvProg *pr, NvShader *one, unsigned stages) {
    if (!bcp_on() || (!pr && !one)) return;
    ua_drain_drops();
    if (!g_ua_wr.n) return;
    if (atomic_load_explicit(&g_ua_reg_gen, memory_order_acquire) != g_ua_reg_seen) feo_ua_refresh();
    if (!g_ua_hot_n) return;
    feo_m7_alias_stage rows[6];
    int n = 0;
    for (int i = 0; i < 6; i++) if (stages & (1u << i)) {
        __unsafe_unretained NvShader *sh = one ?: pr->sh[i];
        if (!sh) continue;
        const uint8_t *idx;
        int count = sh_tex_list(sh, &idx);
        rows[n++] = (feo_m7_alias_stage){sh->rf.b, idx, S.ubo[i], S.tex[i], count, i};
    }
    feo_m7_alias_prepare(rows, n, pr != nil);
}
static void ua_prepare_shader(NvShader *sh, int st) { m7_alias_prepare(nil, sh, 1u << st); }
static void ua_prepare_prog(NvProg *pr, unsigned stages) { m7_alias_prepare(pr, nil, stages); }
static int m7_alias_seen(int id_) { return !g_seen_buf || pool_seen_t(id_, MTLTextureType2D); }
static void m7_alias_scan(void) {
    if (!g_seen_buf) return;
    int prev = g_pool_walk;
    g_pool_walk = 1;
    pool_seen_scan();
    g_pool_walk = prev;
}
"#;
const COPY: &str = r#"
extern void feo_m7_alias_copy(const p_copy_t2t *);
static void copy_t2t(const p_copy_t2t *c) { feo_m7_alias_copy(c); }
static void m7_alias_end(void) { rp_end(); }
static void m7_alias_res(id obj) { res_add(obj); }
static void m7_alias_trace(const char *fmt, ...) {
    if (!passdump()) return;
    char line[512];
    va_list args;
    va_start(args, fmt);
    vsnprintf(line, sizeof line, fmt, args);
    va_end(args);
    PD("%s", line);
}
_Static_assert(sizeof(alias_key) == 56 && OBJC_ASSOCIATION_RETAIN_NONATOMIC == 1 &&
    sizeof(feo_m7_alias_pair_pending) == 264 && sizeof(ua_pend_ent) == 144 &&
    sizeof(feo_m7_alias_stage) == 40 && sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, atom) == 16 &&
    sizeof(treg_t) == 600 && offsetof(treg_t, retired) == 504 &&
    offsetof(treg_t, t) == 88 && offsetof(treg_t, has_v) == 232 && sizeof(p_bind_buf) == 24 &&
    sizeof(p_copy_t2t) == 104 && offsetof(p_copy_t2t, sr) == 52 && offsetof(p_copy_t2t, flags) == 100 &&
    sizeof(NVNcopyRegion) == 24 && offsetof(NVNcopyRegion, width) == 12, "alias copy ABI");
_Static_assert(NVN_RB_TEX == 3 && NVN_RB_IMG == 4 && NVN_RB_TEXU == 13 && NVN_RB_TEXD == 17 &&
    NVN_RB_TEXA == 19 && NVN_RB_TEXP == 22 && NVN_RB_TEXH == 24 && NVN_RB_IMGU == 30 &&
    NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 && NVN_SEPTEX_SLOT0 == 128 && MTLTextureType2D == 2 &&
    NVN_TEXTURE_FLAGS_IMAGE == 4 && NVN_TEXTURE_TARGET_3D == 2 && NVN_COPY_FLAGS_LINEAR_FILTER_BIT == 1 &&
    NVN_COPY_FLAGS_ENGINE_2D_BIT == 2 && NVN_COPY_FLAGS_MIRROR_X_BIT == 4 && NVN_COPY_FLAGS_MIRROR_Y_BIT == 8 &&
    DM_COPY_RESOLVE == 0x40000000 && SUB_HAZ_LC == 1 && SUB_HAZ_RTMD_TEX == 16 && SUB_HAZ_RTMD_ALIAS == 32 &&
    MTLTextureUsageRenderTarget == 4 && MTLTextureUsagePixelFormatView == 16 && MTLResourceStorageModePrivate == 32 &&
    MTLBlitOptionDepthFromDepthStencil == 1 && MTLPixelFormatDepth16Unorm == 250 && MTLPixelFormatDepth32Float == 252 &&
    MTLPixelFormatDepth32Float_Stencil8 == 260 && MTLLoadActionLoad == 1 &&
    MTLStoreActionStoreAndMultisampleResolve == 3 && MTLMultisampleDepthResolveFilterSample0 == 0 &&
    sizeof g_red_once / sizeof *g_red_once > 203, "alias copy constants");
"#;
const API: &str = "
g_dev g_cb g_enc g_red_once g_bc_alias_st g_t2t_depth_plane g_msaa_stage g_msaa_stage_n
g_bc_alias_n g_bc_alias_tail_n g_bcp_copies g_bcp_fills g_bcp_ups g_bcp_pend g_nbcp
g_ua_pend g_nua_pend g_ua_copies g_ua_zero_fills g_ua_copies_by g_blit_splits
g_stat_draw g_ua_rp_draws g_ua_rp_bar g_fb_bar g_sub_serial
g_ua_wr g_ua_hot g_ua_hot_words g_ua_bdirty g_nua_bdirty g_rmu g_treg g_ntreg S.tex_base
R.rt R.has_rt g_lc g_nlc
bcp_on feo_bcp_active bcp_find tex_made m7_alias_packaged bc_block_bytes mtl_fmt_depth tex_mtl_replay_ref
on_sub_thread tex_wf_note_tex up_begin up_alloc up_t2b_add up_blit_add_at m7_alias_up_barrier up_flush
defer_obj_release defer_obj_unref m7_alias_res blit enc_b_copy_texture_buffer enc_b_copy_buffer_texture
gsb_store sparse_gpu_wrote tu_wrote mtl_fmt_block m7_alias_trace
ua_drain_drops m7_alias_end zero_buf fam_is_valid fam_mark_valid
m7_alias_scan m7_alias_seen mtl_pf_dpf
bound_tex bound_img bound_handle bound_tex_id ubo_bind_handle ubo_handle ubo_tex_id
push_handle c2_handle ubo_read
rp_defer_clears_or_flush sub_haz_tex tex_mtl_all tex_level_ok lc_compact lc_land_tex
fam_clear_whole fam_prepare_write fam_owner tex_upgrade fmt_int_or_ds copy_t2t_draw
enc_close_blit enc_r_begin enc_r_end enc_b_copy_texture enc_b_copy_texture_buffer_opt
enc_b_copy_buffer_texture_opt fb_snap_invalidate";
