// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Bridge the replay thread's texture snapshots and fragment argument state.
//! The renderer still owns these slots, including their teardown and ARC roots.
use super::splice;

const FEEDBACK: &str = r#"static int g_fbd_mode = -1, g_fbd_any;
static uint64_t g_fbd_snaps, g_fbd_whole, g_fbd_rects, g_fbd_none, g_fbd_bytes, g_fbd_bytes_whole;
static int *g_depth_tids, g_ndepth_tids, g_depth_tids_cap;
static uint8_t *g_depth_tids_in; static int g_depth_tids_incap;
static uint64_t g_depth_tids_rg;
static struct {
    const NvShader *fs;
    uint64_t agen, fgen, pass, setrt_n, dser, cser[8], ugen, rcg, ubdv, pgen;
    int n, np, tb;
    uint32_t cmask;
    uint8_t dup_omit;
} g_fbsc;
_Static_assert(sizeof(fb_cache_t)==400 && offsetof(fb_cache_t, snap)==64 && offsetof(fb_cache_t, r)==140 &&
    sizeof(g_pass)==152 && offsetof(typeof(g_pass), dsrc)==96 && sizeof(g_fbsc)==168 && sizeof(fb_shape_t)==48, "feedback cache ABI");
_Static_assert(sizeof(treg_t)==600 && offsetof(treg_t, palt)==264 && offsetof(treg_t, gone)==508 &&
    sizeof(tex_t)==128 && offsetof(tex_t, off)==104 && sizeof(view_t)==16 && sizeof(p_set_rt)==240 &&
    sizeof(nvn_rbind)==28 && offsetof(nvn_rbind, atom)==16 && sizeof(ubo_local_rc)==264 && sizeof(vc_key)==28, "feedback binding ABI");
_Static_assert(sizeof(MTLResourceID)==8 && sizeof(MTLTextureSwizzleChannels)==4 && MTLTextureSwizzleRed==2 && MTLTextureSwizzleAlpha==5 &&
    MTLTextureType2D==2 && MTLTextureType2DArray==3 && MTLTextureTypeCube==5 && MTLTextureTypeCubeArray==6 &&
    MTLTextureType2DMultisampleArray==8 && MTLPixelFormatDepth16Unorm==250 && MTLPixelFormatDepth32Float_Stencil8==260 &&
    MTLPixelFormatDepth32Float==252 && MTLPixelFormatStencil8==253 && MTLLoadActionClear==2 && MTLPrimitiveTypePoint==0, "feedback Metal ABI");
_Static_assert(REG_LOG==32768 && DMSH_POOL_HEAD==16 && FB_POOL_TABLES==8 && sizeof(g_fb_pool_table[0])==16 &&
    NVN_RB_TEX==3 && NVN_RB_IMG==4 && NVN_RB_TEXU==13 && NVN_RB_IMGP==43 && NVN_RB_TEXP==22 &&
    NVN_TEXTURE_TARGET_2D==1 && NTEX==256 && FB_DS_DEPTH==1 && FB_DS_STENCIL==2 && FB_DS_BOTH==3, "feedback constants");
const struct {
    fb_cache_t *cache; typeof(g_pass) *pass; p_set_rt *rt; typeof(g_fbsc) *negative;
    const void *encoder; uint8_t *clear_d, *clear_s, *prefer;
    int *n, *rebind, *mode, *on, *rect, *any, *pool_read, *tiled, *base, *nlc, *pending, *over, *storage_over;
    uint32_t *written, *read, *dread, *dwrote;
    uint64_t *draw, *seq, *copies, *reuse, *splits, *pass_num, *stat_pass, *setrt, *bar, *tex_bar, *sub;
    uint64_t *agen, *ugen, *slots, *rcg, *ubdv, *tile_seq, *tiles, *wait, *dcopies, *dreuse, *dsplits;
    uint64_t *split_ser, *split_bar, *split_sub; const void **split_root;
    uint64_t *snaps, *whole, *rects, *none, *bytes, *would_copy;
    const void *sources, *uses; uint64_t *rid; uint8_t *types;
    _Atomic uint64_t *frame, *fgen, *sers, *locs, *reg, *storage; _Atomic int *red;
    uint64_t *sub_reg, *tex_gen, *pool_seq, *pool_ser, *pool_bar, *pool_sub, *pool_reg, *pool_storage, *pool_gen, *dw_seq, *snap_seq;
    int *nt, *pool_base, *copied; typeof(g_fb_pool_table[0]) *tables;
    const void *snapshot, *root, *views;
    int **ids, *count, *capacity; uint8_t **membership; int *size; uint64_t *generation;
    treg_t **registry; int *registered; os_unfair_lock *lock;
} feo_feedback = {
    g_fbc, &g_pass, &R.rt, &g_fbsc, &g_enc, &R.clear_d, &R.clear_s, &R.dup_prefer,
    &g_fb_n, &g_fb_rebind, &g_fb_mode, &g_fb_depth_m, &g_fbd_mode, &g_fbd_any, &g_fb_dread_pool, &g_fb_tiled_bar,
    &S.tex_base, &g_nlc, &g_npend, &g_pend_over, &g_sbw_over,
    &g_fb_wmask, &g_fb_rmask, &g_fb_dread, &g_fb_dwrote,
    &g_draw_seq, &g_fb_seq, &g_fb_count, &g_fb_reuse, &g_fb_split, &g_fb_pass, &g_stat_pass, &g_setrt_n, &g_fb_bar, &g_fb_tex_bar, &g_sub_serial,
    &g_args_gen[1], &g_args_ugen[1], g_ubo_sgen[1], &g_ubo_rc_gen, &g_ubd_ver, &g_fb_tseq, &g_fb_tile_draws, &g_fb_tile_wait,
    &g_fb_dsnaps, &g_fb_dsnap_reuse, &g_fb_dsplit, &g_fb_dsplit_ser, &g_fb_dsplit_bar, &g_fb_dsplit_sub, &g_fb_dsplit_root,
    &g_fbd_snaps, &g_fbd_whole, &g_fbd_rects, &g_fbd_none, &g_fbd_bytes, &g_fbd_bytes_whole,
    g_fb_src, g_fb_use, g_fb_rid, g_fb_dtt, &g_cur_frame, &g_fbc_gen, g_tser, g_tloc, &g_reg_gen, &g_ser_gen, g_red_once,
    &g_sub_reg_gen, &g_tex_snap_gen, &g_fb_pool_seq, &g_fb_pool_ser, &g_fb_pool_bar, &g_fb_pool_sub, &g_fb_pool_reg, &g_fb_pool_storage,
    &g_fb_pool_gen, &g_fb_pool_dw_seq, &g_fb_pool_snap_dw_seq, &g_fb_pool_nt, &g_fb_pool_base, &g_fb_pool_copied, g_fb_pool_table,
    &g_fb_pool_snapshot, &g_fb_pool_root, &g_fb_pool_views,
    &g_depth_tids, &g_ndepth_tids, &g_depth_tids_cap, &g_depth_tids_in, &g_depth_tids_incap, &g_depth_tids_rg, &g_treg, &g_ntreg, &g_rmu
};
_Static_assert(sizeof(feo_feedback)==760 && offsetof(typeof(feo_feedback), views)==680, "feedback state bindings");
extern void feo_fbd_written(id), feo_fbd_begin(id,int), feo_fbd_add(long,long,long,long);
extern void feo_fbd_draw(MTLScissorRect, const float *, int);
static void fbd_written(id t) { if (g_fbd_any || g_fb_pool_root) feo_fbd_written(t); }
static void fbd_pass_begin(MTL4RenderPassDescriptor *d, int main_pass) { feo_fbd_begin(d, main_pass); }
#define fbd_add feo_fbd_add
static void fbd_draw_note(NvProg *pr, MTLPrimitiveType mp, MTLScissorRect sc, int unbounded) {
    if (!g_fbd_any || !g_pass.dsrc || S.rast_discard || !R.rt.depth) return;
    if ((g_pass.hd && S.ds.dt && S.ds.dw) || (g_pass.hs && S.ds.st && (S.st_wmask[0] || S.st_wmask[1])))
        feo_fbd_draw(sc, mp != MTLPrimitiveTypePoint && S.has_vp ? S.vp[0] : NULL,
                     unbounded || g_pass.layered || (pr && pr->sh[0] && (pr->sh[0]->layer_out || pr->sh[0]->viewport_mask)));
}
void feo_fbd_inv(id t, int color) { if (color) col_cc_inv(t); else ds_cc_inv(t); }
void feo_fbd_pool_write(id t) { fb_pool_note_depth_write(t); }
int feo_fbd_rect(int *mode) { if (*mode < 0) *mode = sw_mode("DM_NVN_FB_DEPTH_RECT", 1); return sw_on(*mode); }
void feo_fb_flush(int end) { if (end) rp_end(); else rp_flush(); }
void feo_fb_sync(void) { fb_pass_sync(); }
void feo_fb_dirty(int all) { if (all) args_dirty_all(); else args_dirty(1); }
void feo_fb_before_write(uint32_t planes) { fb_ds_before_write(planes); }
int feo_fb_stencil(void) { return stencil_draw_may_write(); }
int feo_fb_enabled(void) { return fb_mode(); }
int feo_fb_dump(void) { return passdump(); }
uint64_t feo_fb_pool_gen(void) { return pool_gen_cur(); }
int feo_fb_clear(const tex_t *t, int land) { if (!lc_overlaps_tex(t)) return 0; if (land) lc_land_tex(t); return 1; }
void feo_fb_defer(id t, int release) { if (release) defer_obj_release(t); else defer_obj_unref(t); }
void *feo_fb_blit(void) { return (__bridge void *)blit(); }
void feo_fb_copy(id encoder, id base, id snap, NSUInteger sl, NSUInteger lv, NSUInteger ds, NSUInteger dl, MTLOrigin origin, MTLSize size) {
    enc_b_copy_texture(encoder, base, sl, lv, origin, size, snap, ds, dl, origin);
}
int feo_fb_valid(id base, id snap) { if (fam_is_valid(base)) return 1; fam_clear_whole(snap); return 0; }
fb_cache_t *feo_fb_snap(uint64_t ser, const void *root, int lv, int sl, const fb_shape_t *shape, int force, int image, int *fresh) {
    return fresh ? fb_snap_shape(ser, root, lv, sl, shape, force, image, fresh) : fb_snap_live(ser, root, lv, sl, shape);
}
const void *feo_fb_root(const tex_t *t, const void **cache) { return fb_rt_root(t, cache); }
int feo_fb_alias(int tid, const tex_t *t, const void **cache) { return fb_tid_aliases_rt(tid,t,cache); }
uint32_t feo_fb_planes(int tid, uint64_t ser, const nvn_rbind *b) { return fb_depth_planes_ex(tid,ser,b); }
uint32_t feo_fb_direct(ubo_local_rc *u, NvShader *fs, const tex_t *t, uint64_t loc, const void **root, int colors) {
    return fb_texu_reads(u,fs,t,loc,root,colors);
}
int feo_fb_tid(ubo_local_rc *u, const nvn_rbind *b, uint64_t *h) {
    *h = b->kind==NVN_RB_IMG ? bound_img(1,b->reg) : b->kind==NVN_RB_TEXU ? ubo_local_bind_handle(u,1,b) : bound_tex(1,b->reg);
    return b->kind==NVN_RB_TEXU ? ubo_tex_id((uint32_t)*h) : bound_tex_id(*h);
}
void *feo_fb_texture(int tid, const nvn_rbind *image) {
    os_unfair_lock_lock(&g_rmu);
    id<MTLTexture> t;
    if (image) {
        int real; uint64_t rid;
        t = img_binding(tid, image, &rid, &real);
        if (!real || !fb_image_view(tid, image, t)) t = nil;
    } else { void *v = NULL; tex_fast_rid(tid, &v); t = (__bridge id)v; }
    os_unfair_lock_unlock(&g_rmu);
    return (__bridge_retained void *)t;
}
void *feo_fb_view(id base, vc_key *k, id put, void *pool) {
    if (put) { vc_put(base, pool, k, put); return NULL; }
    return (__bridge_retained void *)vc_get(base, k);
}
int feo_fb_reach(NvShader *fs, unsigned reg, int sid, int levels, int *lo, int *hs, int *hi) {
    return fb_reach(fs, reg, sid, levels, lo, hs, hi);
}
int feo_fb_tile(NvProg *pr, uint32_t wm, uint64_t *tile) { return fb_tile_plan(pr,wm,tile); }
int feo_fb_tile_mask(void) { return g_fb_tdesc.fbmask; }
void feo_fb_want(NvShader *fs, unsigned reg) {
    for (int i=0; fs->rf.bf && i<fs->rf.nfc; i++) if (fs->rf.bf->fc_reg[i]==reg) return;
    bf_want_note(fs->key);
}
int feo_fb_pool_read(const tex_t *t) { return pool_ds_read(t); }
int feo_fb_reg(uint64_t g, int *tid, int *samp) { return reg_read(g,tid,samp); }
void *feo_fb_table(int dtt, int dpf, int base, uint64_t *reg, uint64_t *storage) {
    __unsafe_unretained id<MTLBuffer> b = nil;
    pool_gpu(0,dtt,dpf,base,&b);
    for (int i=0; i<POOL_SNAPS; i++) if (g_psnap[i].buf==b) {
        *reg = g_psnap[i].reg; *storage = g_psnap[i].ser; return b.contents;
    }
    return NULL;
}
void *feo_fb_take(size_t n) { return (__bridge_retained void *)pool_table_take(n); }
void feo_fb_give(id b) { pool_table_give(b,-1,0); }
void *feo_fb_allocate(NSUInteger w, NSUInteger h, MTLPixelFormat pf) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:pf width:w height:h mipmapped:NO];
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsagePixelFormatView;
    d.storageMode = MTLStorageModePrivate;
    return (__bridge_retained void *)(rh_place(d) ?: [g_dev newTextureWithDescriptor:d]);
}
void feo_fb_res_add(id t) { res_add(t); }
typedef struct {
    __unsafe_unretained NvShader *fs;
    const char *key;
    const nvn_rbind *bindings;
    const uint8_t *indices;
    uint64_t *depth, *fast;
    uint8_t *mask, *has_depth;
    int count, texu_mask, texu_ok, bindless, pool, dyn, colors;
} feo_fb_shader;
_Static_assert(sizeof(feo_fb_shader)==96, "fragment state");
void feo_fb_lists(NvShader *fs, feo_fb_shader *s) {
    const uint8_t *indices; int n = sh_tex_list(fs,&indices);
    *s = (feo_fb_shader){fs, fs->key, fs->rf.b, indices, &fs->fbd_agen, &fs->fb_c_pass, &fs->fb_c_cmask, &fs->fb_c_has_depth,
        n, fs->fb_texu_mask, fs->fb_texu_ok, fs->rf.bindless, fs->rf.pool, fs->rf.dyn, fs->rf.color_known ? fs->rf.color_mask : 255};
}
extern int feo_fb_depth_on(void);
static int fb_depth_on(void) { return feo_fb_depth_on(); }
uint8_t feo_fb_dup_omit(const p_set_rt *rt, uint8_t prefer) { return rt_dup_omit(rt, prefer); }
extern void feo_fb_prepare(NvProg *, NvShader *, uint64_t *, uint32_t, uint32_t, uint32_t, uint32_t);
static inline void fb_prepare(__unsafe_unretained NvProg *pr) {
    __unsafe_unretained NvShader *fs = pr ? pr->sh[1] : nil;
    uint32_t state = !!S.rast_discard | ((S.ds.dt && S.ds.dw) << 1) | (!!S.ds.st << 2);
    feo_fb_prepare(pr,fs,fs ? &fs->fb_c_pass : NULL,state,S.chmask.mask,
        fs ? fs->fb_texu_mask | ((uint32_t)fs->fb_c_cmask << 16) | ((uint32_t)fs->fb_c_has_depth << 24) : 0,
        fs && fs->rf.color_known ? fs->rf.color_mask : 255);
}
"#;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int fb_depth_on(void) {",
        "// ---------- Indirect draws Metal cannot take as they are",
        FEEDBACK,
    )
}
