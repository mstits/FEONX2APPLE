// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep encoder ownership, registry locking and shader object access in Metal.
//! The replay queue and dependency scans use the renderer's existing storage.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void lc_fixup_ptrs(lc_group *g) {",
        "    if (g_enc) rp_end();\n    typeof(R) save = R;",
        r#"_Static_assert(LC_MAX == 64 && sizeof(lc_group) == 1752 && offsetof(lc_group, clear_c) == 1392 && offsetof(lc_group, bar) == 1744, "deferred clear group");
_Static_assert(sizeof(R) == 624 && offsetof(typeof(R), clear_c) == 244 && offsetof(typeof(R), dup_prefer) == 616, "pending clear state");
_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, L) == 48 && offsetof(tex_t, mem) == 88 && offsetof(tex_t, serial) == 120, "texture snapshot");
_Static_assert(sizeof(p_set_rt) == 240 && offsetof(p_set_rt, depth) == 208 && sizeof(view_t) == 16, "deferred targets");
_Static_assert(NVN_TEXTURE_TARGET_3D == 2 && NVN_TEXTURE_TARGET_1D_ARRAY == 3 && NVN_TEXTURE_TARGET_2D_ARRAY == 4 &&
    NVN_TEXTURE_TARGET_CUBEMAP == 8 && NVN_TEXTURE_TARGET_CUBEMAP_ARRAY == 9 && (NVN_TEXTURE_FLAGS_LINEAR | NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET) == 0x50, "clear views");
const struct { lc_group *groups; int *count; typeof(R) *live; const uint64_t *barrier; uint64_t *taken; }
    feo_lc_queue = { g_lc, &g_nlc, &R, &g_fb_bar, &g_lc_taken };
extern uint32_t rt_view_layers(const tex_t *, const view_t *, int, int, int);
extern int feo_lc_clean(const lc_group *);
extern void feo_lc_compact(void), feo_lc_push(void), feo_lc_land(void), feo_lc_storage_all(void);
extern int feo_lc_texture(const tex_t *, int);
extern void feo_lc_range(uint64_t, uint64_t), feo_lc_take(uint8_t), feo_lc_open(uint32_t, int);
static void lc_compact(void) { feo_lc_compact(); }
static void lc_land(void) { feo_lc_land(); }
static void lc_push(void) { feo_lc_push(); }
static void lc_land_tex(const tex_t *t) { feo_lc_texture(t, 0); }
static int lc_overlaps_tex(const tex_t *t) { return feo_lc_texture(t, 1); }
static void lc_land_storage_backed(void) { feo_lc_storage_all(); }
static void lc_land_storage_range(uint64_t lo, uint64_t hi) { feo_lc_range(lo, hi); }
static void lc_take_rt(uint8_t cmask) { feo_lc_take(cmask); }
int feo_lc_storage(const tex_t *t) { return tex_from_storage(t) || gsb_target(t); }
_Static_assert(sizeof(ds_cc_ent) == 40 && offsetof(ds_cc_ent, d_dw) == 24 && sizeof(col_cc_ent) == 48 && offsetof(col_cc_ent, ok) == 40, "clear caches");
// Both tables are submit-thread storage. Rust borrows an entry only until the next lookup.
const void *feo_lc_cached(uint64_t serial, int ds) {
    id<MTLTexture> mt = tex_get(serial);
    if (!obj_is_tex(mt)) return NULL;
    if (ds) return ds_cc_elig(mt) && fam_is_valid(mt) ? ds_cc_find(mt, 0) : NULL;
    return !bcrt_is(mt) && col_cc_elig(mt) && fam_is_valid(mt) ? col_cc_find(mt, 0) : NULL;
}
void feo_lc_encode(const lc_group *g) {
    if (!g_cb || feo_lc_clean(g)) return;
"#,
    )?;
    splice(
        src,
        "static void lc_land_sub(int gi,",
        "static void lc_resolve_stage(NvShader *sh, int st) {",
        r#"_Static_assert(sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, off) == 8 && sizeof(p_bind_buf) == 24, "reflected bindings");
_Static_assert(NVN_RB_CBUF == 1 && NVN_RB_TEX == 3 && NVN_RB_IMG == 4 && NVN_RB_TBUF == 5 && NVN_RB_SBUFP == 6 &&
    NVN_RB_UBOP == 12 && NVN_RB_TEXU == 13 && NVN_RB_SBUFU == 16 && NVN_RB_TEXD == 17 && NVN_RB_TEXA == 19 &&
    NVN_RB_TEXP == 22 && NVN_RB_TEXH == 24 && NVN_RB_GMEM == 28 && NVN_RB_IMGU == 30 && NVN_RB_TBUFU == 31 &&
    NVN_RB_SBUFQ == 33 && NVN_RB_IMGP == 43 && NVN_RB_IMGQ == 45 && MTLTextureTypeTextureBuffer == 9, "clear binding kinds");
typedef struct {
    const nvn_rbind *b;
    const p_bind_buf *ubo, *ssbo;
    int count, slot, stage;
    uint32_t read_only;
    int unknown, dynamic;
} feo_lc_stage;
_Static_assert(sizeof(feo_lc_stage) == 48, "clear stage");
static feo_lc_stage lc_reflect(NvShader *sh, int st) {
    if (!sh) return (feo_lc_stage){0};
    return (feo_lc_stage){sh->rf.b, S.ubo[st], S.ssbo[st], sh->rf.nb, st, sh->stage, sh->sb_ro,
        sh->rf.dyn || sh->rf.pool || (sh->rf.bindless && !sh->rf.nb), sh->rf.bindless || sh->rf.dyn};
}
// A negative result distinguishes an unavailable registry entry from an unbound slot.
int feo_lc_fetch(int st, int stage, const nvn_rbind *b, int k, tex_t *out) {
    int tid;
    if (b->kind == NVN_RB_IMGQ) tid = ubo_tex_id(push_handle(st, b->off));
    else if (b->kind == NVN_RB_TEXU && !b->n) tid = ubo_tex_id(ubo_bind_handle(st, b));
    else if (b->kind == NVN_RB_IMGU || b->kind == NVN_RB_TEXU) tid = ubo_tex_id(ubo_handle(st, b->reg, b->off + 8 * k));
    else tid = bound_tex_id(b->kind == NVN_RB_IMG ? (b->reg < 32 ? bound_img(stage, b->reg) : 0) : bound_tex(stage, b->reg));
    if (tid < 0) return 0;
    os_unfair_lock_lock(&g_rmu);
    *out = tid < g_ntreg && g_treg[tid].ok ? g_treg[tid].t : (tex_t){0};
    os_unfair_lock_unlock(&g_rmu);
    return out->serial ? 1 : -1;
}
uint64_t feo_lc_address(int st, const nvn_rbind *b) {
    uint64_t addr = 0;
    if (b->kind == NVN_RB_SBUFQ) {
        if (b->off + 8u <= sizeof S.push[0]) memcpy(&addr, S.push[st == 5] + b->off, 8);
    } else ubo_read(st, b->reg, b->off, 8, &addr);
    return ucb_handle_addr(addr);
}
int feo_lc_hits(int st, const nvn_rbind *b, tex_t *hits) {
    int n = 0;
    os_unfair_lock_lock(&g_rmu);
    __unsafe_unretained id<MTLBuffer> pb = nil;
    htab_gpu(st, b, &pb);
    const htab_snap *ht = g_htab_last;
    if (ht && ht->copy) for (uint32_t k = 0; k < ht->n; k++) {
        if (!ht->ser[k]) continue;
        int tid = ubo_tex_id(((const uint32_t *)ht->copy)[k * 2]);
        if (tid < 0 || tid >= g_ntreg || !g_treg[tid].ok || !lc_overlaps_tex(&g_treg[tid].t)) continue;
        if (n == 16) { n = -1; break; }
        hits[n++] = g_treg[tid].t;
    }
    os_unfair_lock_unlock(&g_rmu);
    return n;
}
extern int feo_lc_resolve(const feo_lc_stage *, int, int);
static int lc_stage_conflicts(NvShader *sh, int st) {
    if (!g_nlc || !sh || sh->stage >= 6) return 0;
    feo_lc_stage stage = lc_reflect(sh, st);
    return feo_lc_resolve(&stage, 1, 0);
}
static int lc_resolve_stage_ex(NvShader *sh, int st, int defer) {
    if (!g_nlc || !sh || sh->stage >= 6) return 0;
    feo_lc_stage stage = lc_reflect(sh, st);
    return feo_lc_resolve(&stage, 0, defer);
}
"#,
    )?;
    splice(
        src,
        "// A pass about to open: its attachments take",
        "// The draw about to open a pass: land any waiting",
        "",
    )?;
    splice(
        src,
        "    uint8_t cmask = 0xff;\n    if (deferred_unknown)",
        "// The operations a waiting clear can wait",
        "    feo_lc_open(S.chmask.mask, deferred_unknown);\n}\n",
    )?;
    splice(
        src,
        "static int csh_add(csh_rng *r,",
        "// Whether a dispatch comes before the first op",
        r#"_Static_assert(sizeof(csh_rng) == 16 && CSH_RN == 1024 && sizeof(NVNbufferRange) == 16, "hoist ranges");
_Static_assert(offsetof(p_draw, ind) == 24 && offsetof(p_draw, mdi_cnt) == 32 && offsetof(p_draw_idx, ibuf) == 24 &&
    offsetof(p_draw_idx, count) == 8 && offsetof(p_draw_idx, mdi_cnt) == 40, "hoist draws");
extern int csh_hit(const csh_rng *, int, const csh_rng *, int);
extern int feo_csh_draw(const feo_lc_stage *, const NVNbufferRange *, const p_draw *, const p_draw_idx *, csh_rng *, int *);
extern int feo_csh_compute(const feo_lc_stage *, csh_rng *, int *, int *);
static int csh_draw_reads(NvProg *pr, const p_draw *dw, const p_draw_idx *di, csh_rng *r, int *n) {
    if (!pr || pr->sh[2] || pr->sh[3] || pr->sh[4] || S.rast_discard || S.tf_on) return 0;
    feo_lc_stage stages[] = {lc_reflect(pr->sh[0], 0), lc_reflect(pr->sh[1], 1)};
    return feo_csh_draw(stages, S.vbuf, dw, di, r, n);
}
static int csh_cs(NvShader *cs, const p_dispatch *dp, csh_rng *w, int *nw, int *depth) {
    if (!cs || cs->builtin || dp->ind) return 0;
    feo_lc_stage stage = lc_reflect(cs, 5);
    return feo_csh_compute(&stage, w, nw, depth);
}
"#,
    )?;
    Ok(())
}
