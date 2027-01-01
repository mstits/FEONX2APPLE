// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The renderer still owns the globals reset by nvn_teardown and the Metal
//! submission helpers. Pass their addresses through one read-only ABI table.
use super::splice;
use anyhow::Result;

const CAPTURE: &str = r#"static void (^g_grab_cb)(CGImageRef);
static uint64_t g_cap_id;
static _Atomic int g_cap_pending;
static long g_td_frame = -2, g_td_lframe = -1;
static const char *g_td_path;
static NSMutableArray *g_td_list;
static int g_td_done, g_td_layers, g_td_lcount, g_ts_na;
static unsigned g_td_w, g_td_h;
static __strong id<MTLTexture> g_ts_att[8];
_Static_assert(sizeof(mtl_res_count) == 72 && sizeof(treg_t) == 600 &&
    offsetof(treg_t, t.d.width) == 108 && offsetof(treg_t, t.L.tileH) == 164 &&
    offsetof(treg_t, t.serial) == 208 && offsetof(tex_t, serial) == 120 &&
    DMSH_GMEM_MAP_ENTRIES == 16384 && DMSH_GMEM_MAP_ENTRY == 32, "Metal capture ABI");
const struct {
    const void *dev, *q4, *readbacks, *suspended, *present, *frame, *pass;
    void *mu, *shots, *nshot, *cap_id, *pending;
    void *target, *lframe, *path, *list, *done, *layers, *count, *width, *height;
    void *snap, *nsnap, *colors, *ncolors, *info, *ninfo;
    const void *pso, *warm, *cps, *cwarm, *dss, *shaders;
    void *c1_lock, *banks, *allocated, *used, *smu, *pool_mu, *pools, *npool, *adds;
    void *rmu, *reg, *nreg, *views, *nview, *pages, *updates, *writes, *write_lock, *completed, *gmem, *window;
} feo_m8_capture = {
    &g_dev, &g_q4, &g_present_readbacks, &g_present_suspended, &g_present_n, &g_cur_frame, &g_stat_pass,
    &g_shotq_mu, g_shotq, &g_nshotq, &g_cap_id, &g_cap_pending,
    &g_td_frame, &g_td_lframe, &g_td_path, &g_td_list, &g_td_done, &g_td_layers, &g_td_lcount, &g_td_w, &g_td_h,
    g_ts_att, &g_ts_na, R.rt.color, &R.rt.n, g_texinfo_ser, &g_texinfo_n,
    &g_pso.n, &g_pso_warm.n, &g_cps.n, &g_cps_warm.n, &g_dss.n, &g_shcache,
    &g_c1_lock, &g_c1_banks, &g_c1_alloc_bytes, &g_c1_data_bytes, &g_smu, &g_mu, &g_pools, &g_npool, &g_pool_adds,
    &g_rmu, &g_treg, &g_ntreg, &g_sview, &g_nsreg, g_gwx, &g_um, &g_gww, &g_gww_lk, &g_done, &g_gmem_buf, &g_grab_cb
};
_Static_assert(sizeof(feo_m8_capture) == 432 && sizeof(CGSize) == 16, "Metal capture slots");
extern void td_dump(void);
extern int present_capture_size(id<MTLTexture>, const int *, size_t *, size_t *);
extern void grab_capture(id<MTLTexture>, const int *);
extern void feo_m8_shot(id<MTLTexture>, const char *, int, const int *, int);
static void shot(id<MTLTexture> src, const char *path, int screen, const int *crop) {
    feo_m8_shot(src, path, screen, crop, t_present_origin_ll);
}
extern void mtl_grab_next_present(void (^)(CGImageRef));
extern void grab_present(id<MTLTexture>, const int *, CGSize);
void feo_window_image(void *image, void *ctx) {
    void (^cb)(CGImageRef) = (__bridge_transfer id)ctx;
    cb(image);
}
int feo_capture_m4(id<MTLTexture> src, const int *crop, id<MTLTexture> out, int fx, void (*done)(void *, int), void *ctx) {
    return present_offscreen_m4_ex(src, crop, out, fx, ^(int ok) { done(ctx, ok); });
}
void feo_capture_commit(id<MTLCommandBuffer> cb, void (*done)(void *, int), void *ctx) {
    [cb addCompletedHandler:^(id<MTLCommandBuffer> c) { done(ctx, c.status == MTLCommandBufferStatusCompleted); }];
    [cb commit];
}
__attribute__((ns_returns_retained)) id feo_capture_cb(void) { return q_cb(); }
int feo_capture_encode(id cb, id src, id out, const int *crop) { return present_encode(cb, src, out, crop); }
int feo_capture_wait(id src, const int *crop, id out) { return present_offscreen_wait(src, crop, out); }
unsigned feo_capture_live(void) { return own_stats_locked().live; }
int feo_capture_meets(uintptr_t a) { return addr_meets(a, a + 1); }
__attribute__((ns_returns_retained)) id feo_capture_tex(uint64_t serial) {
    id o = tex_get(serial);
    if ([o isKindOfClass:[NvPkg class]]) o = ((NvPkg *)o)->tex;
    return [o conformsToProtocol:@protocol(MTLTexture)] ? o : nil;
}
void feo_capture_finish(void) { mtl_finish_gpu(); }
void feo_capture_end(void) { rp_end(); enc_close_blit(); }
__attribute__((ns_returns_retained)) id feo_capture_lib(NSString *src, NSError **error) { return dev_lib(src, error); }
__attribute__((ns_returns_retained)) id feo_capture_pipeline(MTLRenderPipelineDescriptor *d, NSError **error) { return dev_rps(d, error); }
void feo_capture_copy(id src, id dst, NSUInteger level, MTLSize size) {
    res_add(dst);
    enc_b_copy_texture(blit(), src, 0, level, MTLOriginMake(0, 0, 0), size, dst, 0, level, MTLOriginMake(0, 0, 0));
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// A window of 8-bit channels:",
        "#define SHOTQ_MAX 8",
        "",
    )?;
    splice(
        src,
        "// Native game picture size for a clean screenshot:",
        "// Ring of actual presentation times:",
        CAPTURE,
    )
}
