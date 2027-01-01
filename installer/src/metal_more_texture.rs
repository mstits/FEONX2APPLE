// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the original NvSparse class, queue mutex, ARC owner and TLS lookup.
//! Rust initializes the class through its exported Objective-C ivars.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "extern void feo_m2_upload(const tex_t *,",
        "// ---------- Placement sparse textures",
        r#"extern id<MTLTexture> feo_placement_upload(const tex_t *, uint64_t *, id<MTLTexture>, MTLTextureUsage, id<MTLTexture>,
    const void *, uint64_t, unsigned *, int, int, int *) NS_RETURNS_RETAINED;
static id<MTLTexture> pkg_upload_(const tex_t *t, uint64_t *stamp, id<MTLTexture> reuse, MTLTextureUsage keep, id<MTLTexture> prev, const void *span, uint64_t since, unsigned *taken) {
    return feo_placement_upload(t, stamp, reuse, keep, prev, span, since, taken, g_nvn_deswz_gpu, g_allocprof, &t_tex_upload_lookup);
}
"#,
    )?;
    splice(
        src,
        "@implementation NvSparse\n- (void)dealloc {",
        "@end",
        r#"extern void feo_placement_drop(__unsafe_unretained NvSparse *);
@implementation NvSparse
- (void)dealloc { feo_placement_drop(self); }
"#,
    )?;
    splice(
        src,
        "extern int feo_tile_grid(feo_grid *",
        "_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, d) == 4",
        r#"_Static_assert(MTLSparsePageSize16 == 101 && MTLSparsePageSize64 == 102 && SP_MIN == (64ull << 20) &&
    SP_TILE == 65536 && SP16_PAGE == 16384 && SP16_UNIT == 16 && MTLTextureUsageRenderTarget == 4 &&
    MTLTextureUsagePixelFormatView == 16 && MTLTextureUsageShaderWrite == 2 && MTLTextureUsageShaderAtomic == 32 &&
    NVN_TEXTURE_FLAGS_VIDEO_DECODE == 2 && NVN_MEMORY_POOL_FLAGS_VIRTUAL == 0x200 &&
    TEX_META_PACKAGED == 2 && TEX_META_SPARSE_PLACED == 3, "Sparse texture placement ABI");
extern NvSparse *sparse_make(const tex_t *, int, __strong id<MTLTexture> *) NS_RETURNS_RETAINED;

"#,
    )?;
    splice(
        src,
        "static NvSparse *sparse_gpu_of(id have) {",
        "// Zero newly created non-packaged textures:",
        r#"const struct {
    pthread_mutex_t *lock;
    typeof(&sp_release) release;
    typeof(&sp16_slot_free) release_group;
    typeof(&sp_tl_of) entry;
    const void *key;
    _Atomic uint64_t *gpu_count;
} feo_placement = { &g_sp_mu, sp_release, sp16_slot_free, sp_tl_of, &g_sp_key, &g_sp_gpu_n };
_Static_assert(sizeof(feo_placement) == 48 && sizeof(sp_tl) == 32 && offsetof(sp_tl, drawn) == 24 &&
    OBJC_ASSOCIATION_RETAIN_NONATOMIC == 1, "Sparse ownership ABI");
id feo_placement_owner(uint64_t serial, int *package) NS_RETURNS_RETAINED {
    id have = tex_get(serial);
    *package = [have isKindOfClass:[NvPkg class]];
    return *package ? ((NvPkg *)have)->ps : have;
}
extern void sparse_gpu_look(const tex_t *, id), sparse_gpu_wrote(const tex_t *);
extern id<MTLTexture> sparse_gpu_make(const tex_t *) NS_RETURNS_RETAINED;
"#,
    )
}
