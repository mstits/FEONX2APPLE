// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the zero-cost cache probes in the renderer. Rust owns slow lookup,
//! view construction, sampler state and invalidation under the same lock.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// An emptied ID has not been read:",
        "static _Atomic uint64_t g_pm_on_until",
        r#"extern void feo_texture_forget(int, int, uint32_t *, uint32_t *, uint32_t *, void *);
static void pool_seen_clear(int i) {
    feo_texture_forget(i, 1, g_seen_done, g_seen_todo, g_seen_typed[0], g_seen_buf.contents);
}
static void pool_seen_retype(int i) {
    feo_texture_forget(i, 0, g_seen_done, g_seen_todo, g_seen_typed[0], g_seen_buf.contents);
}
"#,
    )?;
    splice(
        src,
        "static void pool_mark_warm(uint64_t frames) {",
        "// The NVN target a registration",
        r#"extern void feo_texture_warm(uint64_t, uint64_t, uint64_t *, uint64_t *, uint64_t *, _Atomic uint64_t *);
static void pool_mark_warm(uint64_t frames) {
    feo_texture_warm(g_cur_frame, frames, &g_pm_warm_streak, &g_pm_warm_last, &g_pm_warm_cool_until, &g_pm_on_until);
}
"#,
    )?;
    splice(
        src,
        "void mtl_reg_tex(int tid, const tex_t *t, const view_t *v) {",
        "typedef struct { void ***views; uint64_t **ids; } feo_sampler_variant;",
        "",
    )?;
    splice(
        src,
        "// Out-of-pool texture ID = empty slot",
        "static id<MTLTexture> treg_tex(",
        r#"static _Atomic int g_tpool_n, g_spool_n, g_origin_ll;
static uint64_t g_stat_tex_oob, g_stat_samp_oob;
static int g_queue_origin_ll;
"#,
    )?;
    splice(
        src,
        "// The channel swizzle of an ID's view",
        "static inline __attribute__((always_inline)) int treg_view_fresh",
        r#"extern int treg_swizzle(const treg_t *, MTLPixelFormat, int, uint8_t *, uint32_t *);
"#,
    )?;
    splice(
        src,
        "// Sync g_ser_synced past serial notes",
        "// Hot-path object fetch:",
        r#"#define tex_by_id(tid) ((__bridge id<MTLTexture>)tex_by_id_ref(tid))
extern void *tex_by_id_ref(int);
"#,
    )?;
    splice(
        src,
        "// The texture type the shader declares differs",
        "// A texture a shader read through a table",
        r#"#define DMY_NT 10
static id<MTLTexture> dummy_tex(int dtt, int dpf);
static uint64_t g_dummy_tex_rid[DMY_NT][4];
extern NSUInteger fit_layers(id<MTLTexture>, MTLTextureType);
extern id<MTLTexture> tex_fit_view(int, id<MTLTexture>, MTLTextureType, uint64_t *);
extern int tex_fit_dummy_kind(id<MTLTexture>, MTLTextureType, int);
extern id<MTLTexture> tex_fit(int, id<MTLTexture>, MTLTextureType, int, uint64_t *);
extern int pool_lk(int);
static int pool_bridge_pair(int have, int want) { return have != want && pool_lk(have) >= 0 && pool_lk(want) >= 0; }
extern uint64_t pool_fit(int, id<MTLTexture>, int);
"#,
    )?;
    splice(
        src,
        "// A texture a shader read through a table",
        "// Pixel class of a Metal format as a shader",
        r#"static uint32_t g_pool_tlog[POOL_SEEN_WORDS];
static unsigned g_pool_tlog_n;
extern void pool_type_note(int, int, int);
extern uint64_t mtl_tex_mis_count(void);
extern void feo_texture_mismatch(uint64_t *, const char *, int, int, int, id<MTLTexture>, MTLTextureType, const char *);
static void tex_mis_note(NvShader *sh, int stage, int slot, int tid, id<MTLTexture> t, MTLTextureType want, const char *outcome) {
    feo_texture_mismatch(sh->mis, sh->key, stage, slot, tid, t, want, outcome);
}
"#,
    )?;
    splice(
        src,
        "// Pixel class of a Metal format as a shader",
        "static inline __attribute__((always_inline)) uint64_t tex_fast_rid_meta",
        r#"extern int feo_texture_class(MTLPixelFormat);
static int mtl_pf_dpf(MTLPixelFormat pf) { return feo_texture_class(pf); }
extern int img_needs_class_view_pf(MTLTextureType, MTLPixelFormat, int);
static int g_imfit_pend[16];
extern void feo_texture_upgrade(void);
static void img_fit_upgrade(void) { feo_texture_upgrade(); }
extern MTLPixelFormat img_atomic_pf(int, int);
extern id<MTLTexture> tbuf_format_view(id<MTLTexture>, MTLPixelFormat) __attribute__((ns_returns_retained));
extern id<MTLTexture> img_fit_for(int, id<MTLTexture>, int, MTLTextureType, int, uint64_t *);
static id<MTLTexture> img_fit(int tid, id<MTLTexture> t, int dpf, MTLTextureType want, uint64_t *rid) { return img_fit_for(tid, t, dpf, want, 0, rid); }
extern id<MTLTexture> tex_float_fit(int, id<MTLTexture>, uint64_t *);
"#,
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) uint64_t tex_fast_rid_meta",
        "// Hot-path compressed resolution-family checks",
        r#"static inline __attribute__((always_inline)) uint64_t tex_fast_rid_meta(int tid, void **out, uint8_t *tt, uint32_t *pf) {
    void *view = tex_fast(tid);
    if (out) *out = view;
    if (!view) return 0;
    const treg_t *r = &g_treg[tid];
    if (tt) *tt = r->view_tt;
    if (pf) *pf = r->view_pf;
    return r->view_rid;
}
static inline uint64_t tex_fast_rid(int tid, void **out) { return tex_fast_rid_meta(tid, out, NULL, NULL); }
"#,
    )?;
    splice(
        src,
        "static MTLSamplerAddressMode wrapm(int w)",
        "static inline int treg_is_rect(int tid)",
        r#"enum { SAMP_POOL_ZERO = -1 };
static uint64_t g_samp_zero_rid, g_samp_zero_u_rid;
static void *g_samp_zero_v;
static id<MTLSamplerState> g_samp_zero, g_samp_zero_u;
extern id<MTLSamplerState> feo_default_sampler(id<MTLDevice>, int, uint64_t *) __attribute__((ns_returns_retained));
static id<MTLSamplerState> samp_pool_zero(void) {
    if (!g_samp_zero) {
        g_samp_zero = feo_default_sampler(g_dev, 0, &g_samp_zero_rid);
        g_samp_zero_v = (__bridge void *)g_samp_zero;
    }
    return g_samp_zero;
}
static id<MTLSamplerState> samp_pool_zero_u(void) {
    if (!g_samp_zero_u) g_samp_zero_u = feo_default_sampler(g_dev, 1, &g_samp_zero_u_rid);
    return g_samp_zero_u;
}
"#,
    )?;
    splice(
        src,
        "// Maxwell / D3D11–12 clamps LOD",
        "static inline __attribute__((always_inline)) void *samp_fast",
        r#"extern void samp_lod_clamp(float, float, float *, float *);
extern id<MTLSamplerState> samp_rect(int, int, uint64_t *);
extern id<MTLSamplerState> samp_by_id(int);
static int g_aniso_floor = -1;
"#,
    )?;
    splice(
        src,
        "// ---------- Argument buffer blocks: written",
        "written by the CPU as a submission",
        r#"_Static_assert(POOL_SEEN_WORDS == 32768 && POOL_SEEN_TYPES == 10 && sizeof(vc_key) == 28 &&
    offsetof(tex_t, swz) == 46 && offsetof(view_t, swz) == 10 && offsetof(treg_t, palt) == 264 &&
    offsetof(treg_t, alt) == 384 && offsetof(treg_t, im) == 416 && offsetof(treg_t, stand) == 528 &&
    sizeof(MTLTextureSwizzleChannels) == 4 && MTLTextureUsagePixelFormatView == 16 &&
    NVN_TEXTURE_DEPTH_STENCIL_MODE_STENCIL == 1 && NVN_DPF_FLOAT == 0 && NVN_DPF_UINT == 1 &&
    NVN_DPF_SINT == 2 && sizeof(g_red_once)/sizeof(*g_red_once) > 207, "Rust view layout");
static void *feo_texture_family(id<MTLTexture> t, uint64_t *wh) {
    NvImageHeap *owner = fam_owner(t, wh);
    return owner && owner->compressed ? (__bridge void *)owner : NULL;
}
const struct {
    id<MTLDevice> __strong *device; os_unfair_lock *lock; treg_t **textures; int *count;
    _Atomic int *tex_capacity, *samp_capacity, *red;
    uint64_t *tex_oob, *samp_oob; int *walking; uint32_t *now;
    uint64_t *submission, *retired, *synced, *stand_done;
    int **transient; size_t *n_transient, *cap_transient; int *any_transient;
    int *pending, *n_pending, *floor; uint64_t *zero_u_rid; uint64_t (*dummy_ids)[4];
    uint64_t (*epoch)(void); id<MTLTexture> (*resolve)(const treg_t *);
    void (*stamp)(treg_t *, id<MTLTexture>); void (*defer)(id);
    id<MTLTexture> (*upgrade)(const tex_t *, id<MTLTexture>, MTLPixelFormat);
    unsigned (*shift)(const tex_t *, id<MTLTexture>);
    id<MTLTexture> (*lookup)(id<MTLTexture>, const vc_key *, uint64_t, NvPkg **);
    int (*insert)(id<MTLTexture>, const void *, const vc_key *, id<MTLTexture>, NvPkg *);
    int (*owned)(const tex_t *); void *(*grow)(void *, size_t, const char *);
    void *(*family)(id<MTLTexture>, uint64_t *); void (*drop_stand)(treg_t *);
    id<MTLTexture> (*dummy)(int,int); void *(*replay)(const tex_t *);
    void (*latch)(MTLPixelFormat, MTLTextureType);
    int (*atomic64)(void); NSUInteger (*alignment)(MTLPixelFormat);
    MTLTextureUsage (*usage)(MTLPixelFormat);
    id<MTLTexture> (*get)(id<MTLTexture>, const vc_key *);
    void (*put)(id<MTLTexture>, const void *, const vc_key *, id<MTLTexture>);
    id<MTLSamplerState> (*zero)(void), (*zero_u)(void);
    MTLTextureType (*type)(int, int); MTLPixelFormat (*buffer_format)(MTLPixelFormat, int);
    _Atomic int *origin; int *queue_origin; _Atomic uint64_t *frame; int (*log_want)(void);
    uint32_t *pool_log; unsigned *pool_log_count; int (*seen)(int, int);
} feo_texture_api = {
    &g_dev, &g_rmu, &g_treg, &g_ntreg, &g_tpool_n, &g_spool_n, g_red_once,
    &g_stat_tex_oob, &g_stat_samp_oob, &g_pool_walk, &g_tu_now, &g_sub_serial, &g_retired_used_sub,
    &g_ser_synced, &g_stand_done, &g_treg_transient, &g_ntreg_transient, &g_treg_transient_cap,
    &g_treg_sub_transient_any, g_imfit_pend, &g_imfit_npend, &g_aniso_floor, &g_samp_zero_u_rid,
    g_dummy_tex_rid, treg_ep, treg_tex, treg_pkg_stamp, defer_obj_unref, tex_upgrade_pfv, tex_level_shift,
    vc_get_registered, vc_put_registered, treg_retired_owned, realloc_or_die, feo_texture_family,
    treg_drop_stand, dummy_tex, tex_mtl_replay_ref, pfv_latch_add, dev_atomic64, tbuf_view_align,
    tbuf_usage, vc_get, vc_put, samp_pool_zero, samp_pool_zero_u, ttype, tbuf_view_format,
    &g_origin_ll, &g_queue_origin_ll, &g_cur_frame, treg_log_want, g_pool_tlog, &g_pool_tlog_n, pool_seen_t
};

// ---------- Argument buffer blocks: "#,
    )?;
    Ok(())
}
