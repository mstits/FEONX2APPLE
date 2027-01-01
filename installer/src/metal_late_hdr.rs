// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the host's resettable globals, per-frame VI override and Metal calls.
//! The same cells are used by the front end, the present thread and teardown.
use super::splice;
use anyhow::Result;

const HDR: &str = r#"_Static_assert(MTL_HDR_PAPER_WHITE == 203 && PRESENT_UNIFORMS == 16 &&
    MTLPixelFormatRGBA8Unorm == 70 && MTLPixelFormatRGBA8Unorm_sRGB == 71 &&
    MTLPixelFormatBGRA8Unorm == 80 && MTLPixelFormatBGRA8Unorm_sRGB == 81 &&
    MTLPixelFormatRGB10A2Unorm == 90 && MTLPixelFormatBGR10A2Unorm == 94 &&
    MTLPixelFormatRGBA16Float == 115 && sizeof(MTLViewport) == 48, "Metal presentation ABI");
__attribute__((weak)) int dm_game_imports(const char *prefix) { (void)prefix; return 0; }
__attribute__((weak)) void front_layer_hdr(int mode) { (void)mode; }
__attribute__((weak)) void front_edr_poll(void) {}
static __thread int t_present_vi = -1;
static _Atomic int g_hdr_req = -1, g_hdr_game_native = -1, g_hdr_vi_on;
static pthread_mutex_t g_hdr_mu = PTHREAD_MUTEX_INITIALIZER;
static float g_edr_pot, g_edr_live;
static int g_edr_pushed, g_hdr_cap = -1, g_hdr_cap_raw;
static uint64_t g_hdr_cap_since, g_hdr_s_at;
static double g_hdr_s, g_hdr_test_peak;
const struct {
    _Atomic int *requested, *native, *answer;
    pthread_mutex_t *mu;
    float *potential, *live;
    int *pushed, *cap, *raw;
    uint64_t *since, *smoothed_at;
    double *smoothed, *test_peak;
} feo_metal_hdr = {
    &g_hdr_req, &g_hdr_game_native, &g_hdr_vi_on, &g_hdr_mu, &g_edr_pot, &g_edr_live,
    &g_edr_pushed, &g_hdr_cap, &g_hdr_cap_raw, &g_hdr_cap_since, &g_hdr_s_at, &g_hdr_s, &g_hdr_test_peak
};
void feo_hdr_unsupported(void) {
    RED_ONCE(179, "present: a RGBA16Float window (scRGB) is not supported by the HDR present; its values are shown as 8-bit ones");
}
#define hdr_mode mtl_hdr_requested
extern int feo_hdr_capable_locked(uint64_t);
extern double feo_hdr_headroom_locked(uint64_t);
extern double feo_hdr_itm_lhdr(void);
#define hdr_capable_locked feo_hdr_capable_locked
#define hdr_headroom_locked feo_hdr_headroom_locked
#define hdr_itm_lhdr feo_hdr_itm_lhdr
extern int feo_hdr_route(MTLPixelFormat, MTLPixelFormat, int);
extern void feo_hdr_layer(MTLPixelFormat, int);
extern void feo_hdr_uniforms(float *, NSUInteger, NSUInteger, const NSUInteger *, int, int);
static int present_route(MTLPixelFormat src, MTLPixelFormat dst) { return feo_hdr_route(src, dst, t_present_vi); }
static void hdr_layer_update(MTLPixelFormat src) { feo_hdr_layer(src, t_present_vi); }
static void present_uniforms(float *u, id<MTLTexture> t, const NSUInteger r[4], int flipped, int route) {
    feo_hdr_uniforms(u, t.width, t.height, r, flipped, route);
}
"#;

const VIEW: &str = r#"extern MTLViewport feo_present_viewport(double, double, double, double);
#define present_viewport feo_present_viewport
extern void feo_present_shape(double *, double *);
static void present_shape(double *w, double *h) { feo_present_shape(w, h); }
extern int feo_present_crop(NSUInteger, NSUInteger, const int *, NSUInteger *);
static int present_crop_rect(id<MTLTexture> src, const int crop[4], NSUInteger r[4]) {
    return feo_present_crop(src.width, src.height, crop, r);
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// DM_HDR as 0, 1 or 2",
        "// The present's pipelines, by drawable format",
        HDR,
    )?;
    splice(
        src,
        "static MTLPixelFormat present_raw_pf(",
        "// Present samples only the valid source",
        r#"extern MTLPixelFormat feo_present_raw_pf(MTLPixelFormat);
#define present_raw_pf feo_present_raw_pf
"#,
    )?;
    splice(
        src,
        "// The rectangle of the canvas (dw x dh)",
        "static int present_encode(id<MTLCommandBuffer> cb, id<MTLTexture> src,",
        VIEW,
    )?;
    splice(
        src,
        "static int fx_mode(void) {",
        "// A texture of the scaler's own",
        r#"int feo_fx_supported(void) { return g_q4 && [MTLFXSpatialScalerDescriptor supportsMetal4FX:g_dev]; }
int feo_fx_generated(void) { return fg_on() && fg_fixed_scale() > 0 && fg_fixed_scale() < 1.0; }
extern int feo_fx_mode(int *);
static int fx_mode(void) { return feo_fx_mode(&g_fx_mode); }
extern int feo_fx_wanted(MTLViewport, NSUInteger, NSUInteger);
#define fx_wanted feo_fx_wanted
"#,
    )?;
    splice(
        src,
        "static int up_mfx_on(void) {",
        "// The colour a variant of the network takes",
        r#"int feo_up_mfx_ab(void) { return sw_mode("DM_UPSCALER", 0); }
int feo_up_mfx_keys(void) { return up_mfx_key_count(); }
extern int feo_up_mfx_on(int *, int *);
static int up_mfx_on(void) { return feo_up_mfx_on(&g_up_mfx_on, &g_up_mfx_mode); }
"#,
    )?;
    splice(
        src,
        "static int up_mfx_uses(",
        "// Whether cs is one of the game's upscaler shaders (compile-time",
        r#"_Static_assert(UP_COLOR_LINEAR == 1 && UP_COLOR_SRGB == 2 && UP_COLOR_KEEP == 3 &&
    UP_COLOR_ROOT == 4 && UP_COLOR_SAME == 5, "MetalFX colour modes");
extern int feo_up_mfx_color(const void *, size_t);
#define up_mfx_color feo_up_mfx_color
"#,
    )?;
    splice(
        src,
        "static int up_mfx_1tex_1img(",
        "static void up_mfx_read_color(",
        r#"_Static_assert(sizeof(nvn_rbind) == 28 && __builtin_offsetof(nvn_rbind, kind) == 0 &&
    NVN_RB_TEX == 3 && NVN_RB_IMG == 4, "MetalFX reflection ABI");
extern int feo_up_mfx_bindings(const nvn_rbind *, int, int *, int *);
static int up_mfx_1tex_1img(NvShader *cs, int *ti, int *oi) {
    return feo_up_mfx_bindings(cs->rf.b, cs->rf.nb, ti, oi);
}
"#,
    )?;
    splice(
        src,
        "static int pf_unorm_color(",
        "// The dispatch of upscaler cs as MetalFX",
        r#"_Static_assert(sizeof(NVNcopyRegion) == 24 && __builtin_offsetof(NVNcopyRegion, width) == 12, "MetalFX rectangle ABI");
extern int feo_up_mfx_rect(const uint32_t *, NSUInteger, NSUInteger, NVNcopyRegion *);
extern int feo_pf_unorm_color(MTLPixelFormat);
#define up_mfx_rect feo_up_mfx_rect
#define pf_unorm_color feo_pf_unorm_color
"#,
    )
}
