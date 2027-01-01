// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Only the texture extents and scaler availability require ObjC test doubles.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <pthread.h>
#include <assert.h>
#include "nvn.h"
#include "nvn_refl.h"
#include "exports.h"
typedef struct { nvn_refl rf; } NvShader;
static int features, g_q4;
static id g_dev;
@interface MockScaler : NSObject
@end
@implementation MockScaler
+ (BOOL)supportsMetal4FX:(id)device { (void)device; return (features & 2) != 0; }
@end
#define MTLFXSpatialScalerDescriptor MockScaler
@interface Texture : NSObject
@property NSUInteger width, height;
@end
@implementation Texture
@end

void dm_log(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap); putchar('\n');
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define RED_ONCE(k, ...) do { static int seen; if (!seen++) MLOG("[RED] " __VA_ARGS__); } while (0)
static uint64_t clock_ns;
uint64_t now_ns(void) { return clock_ns; }
static int sw_mode(const char *name, int def) { assert(!strcmp(name, "DM_UPSCALER") && !def); return features >> 5; }
#include "routes.inc"
static int fg_on(void) { return features & 4; }
static double fg_fixed_scale(void) { return ((features >> 3) & 3) * 0.5; }
static int up_mfx_key_count(void) { return 5; }

void trace(uint64_t value) { printf("%llu ", value); }
void reset_modes(int f) {
    features = f; g_q4 = f & 1;
    g_fx_mode = g_up_mfx_on = -1; g_up_mfx_mode = 0;
    g_hdr_game_native = g_hdr_req = -1;
    trace(hdr_mode()); trace(mtl_hdr_game_native()); trace(mtl_hdr_game_native());
    trace(fx_mode()); trace(up_mfx_on()); trace(g_up_mfx_mode); trace(fx_mode()); trace(up_mfx_on());
}
void display(uint64_t now, float potential, float live, int answer, double peak, NSUInteger src, NSUInteger dst) {
    clock_ns = now; t_present_vi = answer; g_hdr_test_peak = peak;
    mtl_present_edr(potential, live);
    uint16_t nits;
    trace(mtl_hdr_vi(&nits)); trace(nits); trace(mtl_hdr_vi_answer());
    trace(present_route(src, dst)); trace(present_raw_pf(src)); trace(pf_unorm_color(src));
    hdr_layer_update(src);
    pthread_mutex_lock(&g_hdr_mu);
    trace(hdr_capable_locked(now));
    printf("%a ", hdr_headroom_locked(now));
    pthread_mutex_unlock(&g_hdr_mu);
    printf("%a\n", hdr_itm_lhdr());
}
void picture(uint32_t w, uint32_t h, const int *crop, const uint32_t *size, unsigned flags) { @autoreleasepool {
    Texture *t = [Texture new]; t.width = w; t.height = h;
    NSUInteger r[4]; float uniforms[PRESENT_UNIFORMS];
    trace(present_crop_rect((id<MTLTexture>)t, crop, r));
    for (unsigned i=0; i<4; ++i) trace(r[i]);
    present_uniforms(uniforms, (id<MTLTexture>)t, r, flags & 1, (flags >> 1) & 3);
    for (unsigned i=0; i<PRESENT_UNIFORMS; ++i) printf("%a ", uniforms[i]);
    mtl_present_layer(size[0], size[1]);
    double pw, ph; present_shape(&pw, &ph);
    MTLViewport v = present_viewport(pw, ph, size[2], size[3]);
    printf("%a %a %a %a %a %a ", v.originX, v.originY, v.width, v.height, v.znear, v.zfar);
    trace(fx_wanted(v, r[2], r[3]));
} }
void upscale(const void *code, size_t len, const uint8_t *kinds, int n, const uint32_t *rect, NSUInteger w, NSUInteger h) {
    NvShader cs = {0}; nvn_rbind bindings[32] = {0}; cs.rf.nb = n; cs.rf.b = bindings;
    for (int i = 0; i < n; ++i) bindings[i].kind = kinds[i];
    int t = -1, o = -1;
    trace(up_mfx_color(code, len)); trace(up_mfx_1tex_1img(&cs, &t, &o)); trace(t); trace(o);
    trace(up_mfx_1tex_1img(&cs, NULL, NULL));
    NVNcopyRegion r = {0};
    trace(up_mfx_rect(rect, w, h, &r));
    trace(r.xoffset); trace(r.yoffset); trace(r.zoffset); trace(r.width); trace(r.height); trace(r.depth);
    putchar('\n');
}
