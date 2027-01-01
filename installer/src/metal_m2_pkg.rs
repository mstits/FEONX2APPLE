// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Bridge only ownership-sensitive Objective-C fields, block APIs and the
//! driver's private encoders. Rust controls the texture lifecycle and planning.
use super::splice;

pub(crate) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "// Texture lookups run on the submit thread",
        "static _Atomic int g_red_once[",
        r#"extern BOOL obj_is_tex(id);
Protocol *feo_pkg_protocol(void) { return @protocol(MTLTexture); }
void *feo_pkg_device(void) { return (__bridge void *)g_dev; }
void feo_pkg_resident(id<MTLAllocation> o) { res_add(o); }
void feo_pkg_unref(id o) { defer_obj_unref(o); }
void feo_pkg_release(id o) { defer_obj_release(o); }
"#,
    )?;
    splice(
        src,
        "// The serial tables' change generation",
        "// Live image descriptions eligible",
        r#"nvn_hmap g_pkg_share = {.klen = 8};  // weak package tables by pool, protected by g_smu
int feo_pkg_once(unsigned key) {
    return key < sizeof g_red_once / sizeof *g_red_once && !atomic_fetch_add_explicit(&g_red_once[key], 1, memory_order_relaxed);
}
"#,
    )?;
    splice(
        src,
        "static const feo_images g_images =",
        "static void ua_drop_pool(const void *pool);",
        r#"const feo_images g_images = {&g_image_desc, &g_image_desc_pool, &g_image_desc_loc};
extern int image_shape(const tex_t *);
extern int family_shape(const tex_t *);
extern void feo_tile_image_del(const feo_images *, uint64_t);
static void image_desc_del_locked(uint64_t serial) { feo_tile_image_del(&g_images, serial); }
static void treg_finalize_pool(const void *pool, void (^drop_owner)(const uint64_t *, size_t));
extern void movie_tex_retire(const tex_t *);
"#,
    )?;
    splice(
        src,
        "static void pkg_mark_retired_locked(id o);",
        "uint64_t own_hook_submission(void) {",
        "",
    )?;
    splice(
        src,
        "void mtl_tex_init(const tex_t *t) {",
        "__attribute__((weak)) void *dm_gl_retain_texture_2d(",
        r#"_Static_assert(offsetof(pool_t, flags) == 4 && NVN_MEMORY_POOL_FLAGS_PHYSICAL == 0x100 &&
    NVN_TEXTURE_TARGET_BUFFER == 10 && NVN_TEXTURE_TARGET_2D == 1 && NVN_TEXTURE_FLAGS_VIDEO_DECODE == 2 &&
    (NVN_TEXTURE_FLAGS_LINEAR | NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET) == 0x50 &&
    NVN_FORMAT_RGBA8 == 0x25 && NVN_FORMAT_RGBA8_SRGB == 0x38 && NVN_FORMAT_R8 == 1 && NVN_FORMAT_RG8 == 13, "Metal package layout");
uint64_t feo_pkg_submission(void) { return g_sub_serial; }
void feo_pkg_virtual(uint64_t serial, const void *pool, uintptr_t lo, uintptr_t hi) { vtex_add(serial, pool, lo, hi); }
"#,
    )?;
    splice(
        src,
        "int mtl_tex_init_gl(tex_t *t, uint32_t name) {",
        "typedef struct vc_set vc_set;",
        "",
    )?;
    splice(
        src,
        "// sparse: in a sparse virtual pool, read through its page table",
        "static inline id<MTLTexture> pkg_tex_for(NvPkg *pk,",
        r#"_Atomic uint64_t g_pkg_edge_allocs, g_pkg_edge_bytes, g_pkg_edge_peak_bytes, g_pkg_edge_fails, g_pkg_edge_fail_bytes;
void feo_pkg_views_free(void *v) { vc_set_free(v); }
extern void feo_pkg_destroy(__unsafe_unretained NvPkg *);
@implementation NvPkg
- (void)dealloc { feo_pkg_destroy(self); }
@end
extern void pkg_replace_texture(NvPkg *, id<MTLTexture>);
extern id<MTLTexture> pkg_tex_for_fmt(NvPkg *, int, int, int);
"#,
    )?;
    splice(
        src,
        "// Spares that waited for good.",
        "@interface NvPkgRef : NSObject",
        r#"static uint64_t g_spare_idle_ns = 3000000000ull;
NSHashTable *g_spare_pkgs;
_Atomic uint64_t g_spare_last, g_spare_trimmed, g_spare_trimmed_bytes, g_spare_held;
extern uint64_t feo_pkg_trim(NSHashTable *, uint64_t, int, unsigned *);
static uint64_t spare_trim(int all, unsigned *n_out) { return feo_pkg_trim(g_spare_pkgs, g_spare_idle_ns, all, n_out); }
extern void spare_note(NvPkg *);
"#,
    )?;
    splice(
        src,
        "static void pkg_share_compact(nvn_hmap *pm) {",
        "// A packaged texture's entries hold the package",
        r#"extern void feo_pkg_finalize_locked(const void *, const uint64_t *, size_t);
void feo_pkg_finalize(const void *pool) {
    treg_finalize_pool(pool, ^(const uint64_t *serials, size_t n) { feo_pkg_finalize_locked(pool, serials, n); });
}
void feo_pkg_ghosts(const void *pool, NSMutableSet *set) {
    Class cls = [NvPkg class];
    own_ghost_each_locked(^(uint64_t serial, id o) {
        (void)serial;
        if (object_getClass(o) == cls && ((NvPkg *)o)->pool == pool) [set addObject:o];
    });
}
void feo_pkg_wt_drop(const void *pool) { wt_drop_pool(pool); }
void feo_pkg_ua_drop(const void *pool) { ua_drop_pool(pool); }
"#,
    )?;
    splice(
        src,
        "static NvPkg *pkg_shared_locked(const tex_t *t, const alias_key *ak) {",
        "// Creation-time NVN origin metadata attached",
        r#"extern NvPkg *pkg_shared_locked(const tex_t *, const alias_key *) __attribute__((ns_returns_retained));
extern NvPkg *pkg_shared(const tex_t *) __attribute__((ns_returns_retained));
extern void pkg_share_put(const tex_t *, NvPkg *);
static inline int sparse_checked(const NvPkg *pk) { return pk->sub == g_sub_serial && pk->own == nvn_dirty_own_writes(); }
static uint64_t g_pkg_uploads, g_pkg_reuploads, g_pkg_miss;
uint64_t g_pkg_edge_skips;
extern int dirtycheck(void);
extern uint64_t full_hash(const uint8_t *, uint64_t);
extern void pkg_hash_take(NvPkg *, const tex_t *);
extern void pkg_miss_report(NvPkg *, const tex_t *, uint64_t);
extern void pkg_edges_drop(NvPkg *);
extern void pkg_edges_take(NvPkg *, const tex_t *);
extern int pkg_edges_clean(NvPkg *, const tex_t *);
extern int pkg_inner_written(const NvPkg *, const tex_t *);
extern id<MTLBuffer> pkg_edges_gpu(NvPkg *, const tex_t *, uint64_t *, uint64_t *, uint64_t *);
int feo_pkg_pending(const tex_t *t, uintptr_t lo, uintptr_t hi) {
    return b2b_texture_dep(t) || pend_hits(lo, t->L.size) || g_sbw_over || sbw_hits_exact(lo, hi) || gw_live_exact(lo, hi);
}
_Static_assert(MTLGPUFamilyApple9 == 1009 && MTLGPUFamilyApple10 == 1010 && MTLStorageModePrivate == 2 &&
    MTLTextureUsageShaderWrite == 2 && MTLTextureUsageShaderAtomic == 32 && MTLTextureTypeTextureBuffer == 9 &&
    MTLPixelFormatR32Uint == 53 && MTLPixelFormatR32Sint == 54 && MTLPixelFormatRG32Uint == 103 &&
    MTLPixelFormatRGB9E5Float == 93 && NVN_DPF_FLOAT == 0 && NVN_DPF_UINT == 1 && NVN_DPF_SINT == 2, "package usage ABI");
extern int pf_r32i(MTLPixelFormat), dev_atomic64(void), pf_atomic(MTLPixelFormat);
int dm_sdk_ounce(void);
static int img_pool_writable_format(MTLPixelFormat pf, int target);
int feo_pkg_writable(MTLPixelFormat pf, int target) { return img_pool_writable_format(pf, target); }
extern int lazy_sw_on(void);
_Atomic uint64_t g_nvn2_sw_latched_mask;
_Atomic int g_nvn2_sw_unlatched_made;
extern int nvn2_sw_class_bit(int, int, int);
extern MTLTextureUsage img_usage(const tex_t *, MTLPixelFormat);
extern int tex_atomic_capable(id<MTLTexture>), tex_atomic_alias(id<MTLTexture>);
"#,
    )?;
    splice(
        src,
        "static char g_tex_meta_key;",
        "enum { PFV_LATCH_MAX = 32 };",
        r#"char g_tex_meta_key;
extern void tex_meta_set(id<MTLTexture>, const tex_t *, tex_meta_kind, int);
extern int tex_2d_size_exceeds_limit(const tex_t *);
extern uint32_t gpu_samples(uint32_t);
"#,
    )?;
    splice(
        src,
        "static feo_latches g_pfv;",
        "static void tex_zero_fill(id<MTLTexture> mt);",
        r#"feo_latches g_pfv;
#define g_pfv_latch_key g_pfv.keys
#define g_pfv_latch_n g_pfv.count
extern void feo_tile_latch(feo_latches *, MTLPixelFormat, MTLTextureType);
static void pfv_latch_add(MTLPixelFormat pf, MTLTextureType tt) { feo_tile_latch(&g_pfv, pf, tt); }
extern MTLTextureDescriptor *tex_desc(const tex_t *, int) __attribute__((ns_returns_retained));
extern void tex_lsize(const tex_t *, unsigned, uint32_t *, uint32_t *, uint32_t *);
"#,
    )?;
    splice(
        src,
        "static id<MTLTexture> tex_upgrade(const tex_t *t, id<MTLTexture> asked,",
        "static id<MTLTexture> tex_upgrade_pfv(",
        r#"_Static_assert(sizeof(MTLTextureSwizzleChannels) == 4 && sizeof(NSRange) == 16 && sizeof(MTLSize) == 24, "Metal upgrade ABI");
extern id<MTLTexture> tex_upgrade(const tex_t *, id<MTLTexture>, MTLTextureUsage, MTLPixelFormat) __attribute__((ns_returns_retained));
void feo_pkg_hazard(const tex_t *t) { sub_haz_tex(t, SUB_HAZ_RTMD_TEX); }
__attribute__((ns_returns_retained)) id<MTLTexture> feo_pkg_migrate(const tex_t *t, id<MTLTexture> base, MTLTextureUsage add) {
    return fam_owner(base, NULL) ? fam_decompress(t, base, add) : nil;
}
void feo_pkg_keep_raw(id<MTLTexture> view, id<MTLTexture> raw) {
    NvAtomicRaw *own = [NvAtomicRaw new]; own->raw = raw;
    objc_setAssociatedObject(view, &g_atomic_raw_key, own, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}
int feo_pkg_take_zero(id<MTLTexture> base) { return zp_take(base) != nil; }
int feo_pkg_valid(id<MTLTexture> base) { return fam_is_valid(base); }
void feo_pkg_fill(const tex_t *t, id<MTLTexture> mt, int rt) {
    if (rt) tex_zero_fill_rt(t, mt); else tex_zero_fill(mt);
}
__attribute__((ns_returns_retained)) id feo_pkg_blit(void) { return blit(); }
void feo_pkg_copy(id enc, id<MTLTexture> src, id<MTLTexture> dst, NSUInteger s, NSUInteger l, MTLSize size) {
    MTLOrigin zero = {0};
    enc_b_copy_texture(enc, src, s, l, zero, size, dst, s, l, zero);
}
void feo_pkg_note(id<MTLTexture> t) { tex_wf_note_id(t); }
void feo_pkg_rename(id<MTLTexture> old, id<MTLTexture> mt, int package) {
    ua_upgrade(old, mt); if (!package) tu_upgrade(old, mt);
}
"#,
    )
}
