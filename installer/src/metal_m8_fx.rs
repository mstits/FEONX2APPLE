// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep ARC slots visible to nvn_teardown.inc and the driver's diagnostics.
//! Bind the two command buffer blocks here so Clang retains their captures.
use super::splice;
use anyhow::Result;

const PIPELINES: &str = r#"extern id<MTLRenderPipelineState> present_pipeline(MTLPixelFormat, int);
extern id<MTLTexture> present_raw_src(id<MTLTexture>) NS_RETURNS_RETAINED;
extern MTLPixelFormat feo_present_raw_pf(MTLPixelFormat);
#define present_raw_pf feo_present_raw_pf
extern int feo_m8_present(id, id, id, const int *, id, void *, int, int, int);
"#;

const CLASSIC: &str = r#"static int present_encode(id<MTLCommandBuffer> cb, id<MTLTexture> src, id<MTLTexture> dst, const int crop[4]) {
    return feo_m8_present(cb, src, dst, crop, nil, NULL, 0, t_present_vi, t_present_origin_ll);
}
"#;

const KEYS: &str = r#"// Whether cs is one of the game's upscaler shaders (compile-time or live keys).
extern int feo_m8_key_count(const char *, id);
static int up_mfx_key_count(void) { return feo_m8_key_count(DM_GAME_UPSCALER_KEYS, g_up_keys); }
extern uint8_t feo_m8_classify(const char *, int, id, const char *, const nvn_rbind *, int, const prog_t *, unsigned);
extern int feo_m8_select(const char *, int, id, const char *, uint8_t *, uint8_t);
uint32_t feo_m8_code(const prog_t *p, unsigned st, const void **code) {
    *code = (const void *)(uintptr_t)p->sd[st].data;
    return prog_code_len(p, st);
}
"#;

const CLASSIFY: &str = r#"static void up_mfx_read_color(NvShader *cs, const prog_t *p, unsigned st) {
    if (!cs->up_color) cs->up_color = feo_m8_classify(DM_GAME_UPSCALER_KEYS, DM_GAME_UPSCALER_N, g_up_keys,
                                                     cs->key, cs->rf.b, cs->rf.nb, p, st);
}
static int up_mfx_wanted(NvShader *cs) {
    if (cs->up_mfx) return cs->up_mfx == 1;
    return feo_m8_select(DM_GAME_UPSCALER_KEYS, DM_GAME_UPSCALER_N, g_up_keys, cs->key, &cs->up_mfx, cs->up_color);
}
extern up_mfx_scaler *up_mfx_scaler_for(NSUInteger, NSUInteger, NSUInteger, NSUInteger, int, MTLPixelFormat, MTLPixelFormat);
extern int feo_m8_upscale(const char *, int, id, id, const void *);
"#;

// The sampled texture and the writable image may be different views of the
// same allocation. Hold both from the locked lookup until Rust has encoded.
const DISPATCH: &str = r#"// The dispatch of upscaler cs as MetalFX's spatial scaler.
static int up_mfx_encode(NvShader *cs) {
    int ti, oi;
    if (!up_mfx_1tex_1img(cs, &ti, &oi)) return 0;
    int tin = bound_tex_id(bound_tex(5, cs->rf.b[ti].reg));
    int tout = cs->rf.b[oi].reg < 32 ? bound_tex_id(bound_img(5, cs->rf.b[oi].reg)) : -1;
    uint64_t rid = 0; int real = 0;
    os_unfair_lock_lock(&g_rmu);
    int ok = tin >= 0 && tin < g_ntreg && g_treg[tin].ok && tout >= 0 && tout < g_ntreg && g_treg[tout].ok;
    id in = ok ? tex_by_id(tin) : nil;
    id out = ok ? img_binding(tout, &cs->rf.b[oi], &rid, &real) : nil;
    os_unfair_lock_unlock(&g_rmu);
    return feo_m8_upscale(cs->key, cs->up_color, in, real ? out : nil, S.push[1]);
}
static int present_encode_m4(id<MTL4CommandBuffer> cb, id<MTLTexture> src, id<MTLTexture> dst, const int crop[4], id<MTLBuffer> uvb, fx_state *fx) {
    return feo_m8_present(cb, src, dst, crop, uvb, fx, 1, t_present_vi, t_present_origin_ll);
}
"#;

const BRIDGE: &str = r#"_Static_assert(sizeof(fx_state) == 104 && offsetof(fx_state, refused) == 56 &&
    sizeof(up_mfx_scaler) == 104 && offsetof(up_mfx_scaler, key) == 32 &&
    UP_MFX_SCALERS == 8 && UP_MFX_EDGE == 2 && COPY_T2T_EDGE == 1<<29 && COPY_T2T_SQUARE == 1<<30, "MetalFX storage");
_Static_assert(MTLLoadActionDontCare == 0 && MTLLoadActionClear == 2 && MTLStoreActionStore == 1 &&
    MTLSamplerMinMagFilterLinear == 1 && MTLPrimitiveTypeTriangle == 3 && MTLTextureType2D == 2, "Metal present SDK");
_Static_assert(sizeof(MTLResourceID) == 8 && MTLStageAll == INT64_MAX && MTLRenderStageFragment == 2 && MTLStorageModePrivate == 2 &&
    MTLTextureUsagePixelFormatView == 16 && MTLTextureUsageRenderTarget == 4 && MTLTextureUsageShaderRead == 1 &&
    MTLFXSpatialScalerColorProcessingModePerceptual == 0 && MTLFXSpatialScalerColorProcessingModeHDR == 2, "MetalFX SDK");
const struct {
    void *device, *args, *compiler, *pso_mu, *pso, *sampler;
    int *mode, *game_on, *game_mode;
    uint64_t *made, *present_n;
    const char *const *routes;
    fx_state *present;
    up_mfx_scaler *cache;
    uint64_t *clock, *drawn, *kept, *straight;
} feo_m8_fx = {
    &g_dev, &g_present_args, &g_fx_comp, &g_present_pso_mu, &g_present_pso, &g_blit_samp,
    &g_fx_mode, &g_up_mfx_on, &g_up_mfx_mode, &g_present_pso_made, &g_present_n, k_route_fn, &g_fx_present, g_up_mfx,
    &g_up_mfx_use, &g_up_mfx_n, &g_up_mfx_kept, g_up_mfx_straight
};
void feo_m8_raw_error(NSUInteger pf) {
    RED_ONCE(69, "present: cannot create a non-sRGB view of the sRGB swapchain texture (format %lu); presenting the decoded values", pf);
}
id feo_m8_library(NSError **e) { return host_lib("present", e); }
id feo_m8_pipeline(MTLRenderPipelineDescriptor *d, NSError **e) { return dev_rps(d, e); }
void feo_m8_fx_drain(void) { present_drain_inflight(); }
void feo_m8_fx_add(id t) { res_add(t); res_commit(); }
void feo_m8_fx_remove(id t) { res_remove(t); }
void feo_m8_fx_defer(id t, int view) { if (view) defer_obj_unref(t); else defer_obj_release(t); }
id feo_m8_fx_try(MTLFXSpatialScalerDescriptor *d) NS_RETURNS_RETAINED {
    @try { return [d newSpatialScalerWithDevice:g_dev compiler:g_fx_comp]; }
    @catch (NSException *x) { return nil; }
}
void feo_m8_order(id cb, id t, MTLOrigin o, MTLSize z, id dst) { mfx_order(cb, t, o, z, dst); }
NSUInteger feo_m8_visibility(void) { return resource_vis(); }
void feo_m8_uv(uint64_t gpu) { at_addr(g_present_args, gpu, 0, "present table slot", 1); }
void feo_m8_present_end(id e) { m4_end_local(e); }
int feo_m8_block(NSUInteger f) { return mtl_fmt_block(f); }
int feo_m8_int_ds(NSUInteger f) { return fmt_int_or_ds(f); }
void feo_m8_up_begin(void) { rp_end(); enc_close_blit(); ubd_land_compute(); }
void feo_m8_up_dirty(void) { args_dirty_all(); }
int feo_m8_up_copy(id s, id d, const NVNcopyRegion *sr, const NVNcopyRegion *dr, int flags) {
    return copy_t2t_draw(s,d,0,0,0,0,sr,dr,0,flags);
}
extern void feo_m8_scale(id, id, id, id, NSUInteger, NSUInteger);
void feo_m8_record(id sc, id color, id result, id out, NSUInteger w, NSUInteger h) {
    mfx_order(g_cb, nil, MTLOriginMake(0,0,0), MTLSizeMake(0,0,0), nil);
    col_cc_inv(out);
    rec_cb_block(g_cb, ^(id<MTL4CommandBuffer> cb) { feo_m8_scale(sc, cb, color, result, w, h); });
}
"#;

const OFFSCREEN: &str = r#"extern int feo_m8_offscreen(id, const int *, id, int, void (^)(int), int, int);
static int present_offscreen_m4_ex(id<MTLTexture> src, const int crop[4], id<MTLTexture> out, int fx, void (^done)(int)) {
    return feo_m8_offscreen(src, crop, out, fx, done, t_present_vi, t_present_origin_ll);
}
void feo_m8_resident(id out, id uvb) { res_add(out); res_add(uvb); res_commit(); }
void feo_m8_cb_end(id cb) { cb_end(cb, nil); }
void feo_m8_submit(id<MTL4CommandBuffer> cb, id al, id raw, id out, id uvb, const fx_state *state, int kind, void (^done)(int)) {
    fx_state fx = *state;
    MTL4CommitOptions *options = [MTL4CommitOptions new];
    [options addFeedbackHandler:^(id<MTL4CommitFeedback> f) {
        (void)al; (void)cb; (void)raw; (void)fx.sc;   // keep all Metal 4 resources alive until feedback
        res_remove(out); res_remove(uvb); res_remove(fx.in); res_remove(fx.out);
        if (f.error) { MLOG("[RED] offscreen present: %s", f.error.description.UTF8String); gpu_lost_check(f.error, "offscreen present"); }
        done(f.error ? PRESENT_FAILED : kind);
    }];
    os_unfair_lock_lock(&g_res_commit_mu);
    [g_q4 commit:&cb count:1 options:options];
    os_unfair_lock_unlock(&g_res_commit_mu);
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static id<MTLRenderPipelineState> present_pipeline(",
        "extern MTLViewport feo_present_viewport(",
        PIPELINES,
    )?;
    splice(
        src,
        "static int present_encode(id<MTLCommandBuffer> cb, id<MTLTexture> src, id<MTLTexture> dst, const int crop[4]) {",
        "typedef struct { id<MTL4FXSpatialScaler> sc;",
        CLASSIC,
    )?;
    splice(
        src,
        "// A texture of the scaler's own (private,",
        "typedef struct { id<MTL4FXSpatialScaler> sc; id<MTLTexture> in, out, read;",
        "// A texture of the scaler's own is allocated only for copies.\n",
    )?;
    splice(
        src,
        "// The colour a variant of the network takes",
        "enum { UP_COLOR_UNREAD,",
        "// The colour a variant of the network takes selects the scaler mode.\n",
    )?;
    splice(
        src,
        "// Whether cs is one of the game's upscaler shaders (compile-time",
        "// Whether cs binds exactly one texture",
        KEYS,
    )?;
    splice(
        src,
        "static void up_mfx_read_color(NvShader *cs, const prog_t *p, unsigned st) {",
        "_Static_assert(sizeof(NVNcopyRegion) == 24 && __builtin_offsetof(NVNcopyRegion, width)",
        CLASSIFY,
    )?;
    splice(
        src,
        "// The dispatch of upscaler cs as MetalFX's spatial scaler",
        "static int present_offscreen_m4(id<MTLTexture> src, const int crop[4], id<MTLTexture> out, void (^done)(int)) {",
        &format!("{DISPATCH}{BRIDGE}{OFFSCREEN}"),
    )
}
