// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Publish the live descriptor registry and renderer callbacks to Rust.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void shmap_read(void);",
        "// c1_full.tsv / cb_extent.tsv header",
        r#"static void warm_start(void);
extern void shmap_read(void);
extern void shmap_read_once(void);
extern void feo_shader_warm(void);
static void shmap_load(void) { feo_shader_warm(); }
"#,
    )?;
    splice(
        src,
        "static void shmap_read(void) {",
        "typedef struct {\n    uint64_t sbufu_addr",
        r#"static const char *feo_shader_game_id(void) { return DM_GAME_ID; }
const struct {
    void *map;
    const feo_m3_routes *routes;
    const char *(*game)(void), *(*chain)(void);
    void (*warm)(void);
} feo_shader_startup = {&g_shmap, &feo_routes, feo_shader_game_id, feo_shader_chain, warm_start};
_Static_assert(sizeof(feo_shader_startup) == 40 && sizeof(os_unfair_lock) == 4, "Unexpected shader startup ABI");

"#,
    )?;
    splice(
        src,
        "// Only the physical backing check needs access",
        "static int *g_treg_transient;",
        "",
    )?;
    splice(
        src,
        "static uint64_t g_retired_used_sub;",
        "// Lock-free copy of texture ID",
        REGISTRY,
    )?;
    splice(
        src,
        "static vc_set **vc_package_set(",
        "static void vc_put(",
        r#"extern id<MTLTexture> vc_get_registered(id<MTLTexture>, const vc_key *, uint64_t, NvPkg **);
extern int vc_put_registered(id<MTLTexture>, const void *, const vc_key *, id<MTLTexture>, NvPkg *);
extern int feo_m3_put(uint64_t, const void *, const vc_key *, id<MTLTexture>, vc_set **);
"#,
    )?;
    splice(
        src,
        "static NSUInteger tbuf_align(NSUInteger al) {",
        "static int big_can_drain_now(",
        r#"extern NSUInteger feo_shader_alignment(NSUInteger);
static NSUInteger tbuf_align(NSUInteger al) { return feo_shader_alignment(al); }
"#,
    )?;
    splice(
        src,
        "static int treg_log_want(void) {",
        "_Static_assert(sizeof(treg_t) == 600 && sizeof(tex_t)",
        "extern int treg_log_want(void);\n",
    )?;
    splice(
        src,
        "static MTLTextureType ttype(int target, int fallback) {",
        "static _Atomic int g_tpool_n",
        r#"_Static_assert(MTLTextureType2D == 2 && MTLTextureType2DArray == 3 && MTLTextureType2DMultisample == 4 &&
    MTLTextureTypeCube == 5 && MTLTextureTypeCubeArray == 6 && MTLTextureType3D == 7 &&
    MTLTextureType2DMultisampleArray == 8, "Unexpected Metal texture types");
extern MTLTextureType ttype(int, int);
"#,
    )?;
    splice(
        src,
        "static void treg_pkg_stamp(",
        "extern int treg_swizzle(",
        "extern void treg_pkg_stamp(treg_t *, id<MTLTexture>);\n",
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) int treg_view_fresh(",
        "#define DMY_NT",
        r#"extern int treg_view_fresh(const treg_t *);
#define tex_by_id(tid) ((__bridge id<MTLTexture>)tex_by_id_ref(tid))
extern void *tex_fast(int);
"#,
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) uint64_t tex_fast_rid_meta(",
        "enum { SAMP_POOL_ZERO",
        r#"extern uint64_t tex_fast_rid_meta(int, void **, uint8_t *, uint32_t *);
static inline uint64_t tex_fast_rid(int tid, void **out) { return tex_fast_rid_meta(tid, out, NULL, NULL); }
extern int treg_fam_valid(int, id<MTLTexture>);
extern int treg_fam_pool_ok(int, id<MTLTexture>, uint64_t);
"#,
    )?;
    splice(
        src,
        "extern id<MTLSamplerState> feo_default_sampler(",
        "static inline int treg_is_rect(",
        r#"const struct {
    void *device, *states[2];
    uint64_t *ids[2];
    void **view;
} feo_shader_defaults = {&g_dev, {&g_samp_zero, &g_samp_zero_u}, {&g_samp_zero_rid, &g_samp_zero_u_rid}, &g_samp_zero_v};
_Static_assert(sizeof(feo_shader_defaults) == 48, "Unexpected default sampler ABI");
extern id<MTLSamplerState> samp_pool_zero(void);
extern id<MTLSamplerState> samp_pool_zero_u(void);
"#,
    )?;
    splice(
        src,
        "static feo_arena feo_arena_create(",
        "static const feo_arena_device feo_scratch",
        r#"const struct {
    void *device;
    _Atomic uint64_t *made, *live, *bytes, *freed, *freed_bytes;
    uint64_t *private_made;
    _Atomic uint64_t *private_bytes;
    int line;
} feo_shader_scratch = {&g_dev, &g_arena_made, &g_arena_live, &g_arena_live_bytes, &g_arena_freed,
    &g_arena_freed_bytes, &g_gb_made, &g_gb_live_bytes, __LINE__};
_Static_assert(sizeof(feo_shader_scratch) == 72 && sizeof(feo_arena) == 48 &&
    MTLResourceStorageModeShared == 0 && MTLResourceStorageModePrivate == 32, "Unexpected scratch arena ABI");
extern feo_arena feo_arena_create(size_t, size_t, int);
extern void feo_arena_retire(void *, size_t, int, int);
"#,
    )?;
    Ok(())
}

const REGISTRY: &str = r#"static uint64_t g_retired_used_sub;
extern void *tex_by_id_ref(int);
extern int feo_registry_physical(const treg_t *, int, const uint64_t *, int);
const struct {
    treg_t **entries;
    int *count, *walking;
    uint32_t *now;
    uint64_t *submission, *retired, *clean;
    _Atomic unsigned *compressed;
    const void *sparse_key;
    uint64_t (*epoch)(void);
    void *(*resolve)(int);
    int (*indexed)(const NvSparse *, const uint64_t *, int);
    int (*valid)(id<MTLTexture>);
    NvImageHeap *(*owner)(id<MTLTexture>, uint64_t *);
    void (*track)(NvImageHeap *, uint64_t, uint64_t);
} feo_shader_registry = {
    &g_treg, &g_ntreg, &g_pool_walk, &g_tu_now, &g_sub_serial, &g_retired_used_sub,
    &g_stat_sparse_clean_reuse, &g_image_heap_comp_n, &g_tbuf_sparse_key, treg_ep, tex_by_id_ref,
    sp_pidx_has_any, fam_is_valid, fam_owner, fam_track_pool_serial
};
_Static_assert(sizeof(feo_shader_registry) == 120 && NVN_TEXTURE_TARGET_BUFFER == 10 &&
    offsetof(tex_t, L.size) == 48 && offsetof(tex_t, mem) == 88 && offsetof(tex_t, pool) == 96 &&
    offsetof(treg_t, view_rid) == 32 && offsetof(treg_t, view_ser) == 48 && offsetof(treg_t, used) == 76 &&
    offsetof(treg_t, view_tt) == 80 && offsetof(treg_t, view_stamp) == 256 &&
    offsetof(treg_t, im_of) == 424 && offsetof(treg_t, retired) == 504 && offsetof(treg_t, sampled_pkg) == 562 &&
    offsetof(treg_t, used_sub) == 592, "Unexpected shader texture lookup ABI");
"#;
