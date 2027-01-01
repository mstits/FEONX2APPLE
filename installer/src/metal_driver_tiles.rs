//! Move NVN texture planning and placement heap bookkeeping to Rust. Metal
//! object creation, driver diagnostics and the existing teardown remain here.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "typedef struct { MTLPixelFormat a, b; } pfv_pair;",
        "// Cache tables on the replay hot path",
        r#"_Static_assert(sizeof(tex_t) == 128 && __builtin_offsetof(tex_t, L) == 48 &&
    __builtin_offsetof(tex_t, mem) == 88 && __builtin_offsetof(tex_t, serial) == 120 &&
    sizeof(MTLPixelFormat) == 8 && MTLPixelFormatBC1_RGBA_sRGB == 131 &&
    MTLPixelFormatASTC_4x4_LDR == 204 && MTLPixelFormatASTC_12x12_sRGB == 200, "Unexpected Metal texture ABI");
extern MTLPixelFormat pf_srgb_linear(MTLPixelFormat);
extern int tex_need_pfv(MTLPixelFormat, MTLPixelFormat);
"#,
    )?;
    // This table already skips equal formats, so the only compatible pair
    // remaining is a linear/sRGB twin.
    splice(
        src,
        "                for (size_t i = 0; i < sizeof g_pfv_srgb",
        "            }\n        }\n    });",
        "                if (!tex_need_pfv(pa, pb)) tw[a][n++] = (uint8_t)b;\n",
    )?;
    splice(
        src,
        "static _Atomic uint32_t g_pfv_latch_key[",
        "static MTLTextureDescriptor *tex_desc(",
        r#"typedef struct { _Atomic uint32_t keys[PFV_LATCH_MAX], count; } feo_latches;
typedef struct { uint32_t kind, width, height, depth, layers, levels, samples; } feo_desc;
_Static_assert(sizeof(feo_latches) == 132 && sizeof(feo_desc) == 28 &&
    MTLTextureType2D == 2 && MTLTextureType2DArray == 3 && MTLTextureType3D == 7 &&
    MTLTextureType2DMultisample == 4 && MTLTextureType2DMultisampleArray == 8 &&
    MTLTextureUsageShaderRead == 1 && MTLTextureUsageRenderTarget == 4 &&
    MTLTextureUsagePixelFormatView == 16 && MTLPixelFormatDepth32Float_Stencil8 == 260, "Unexpected Metal descriptor ABI");
static feo_latches g_pfv;
#define g_pfv_latch_key g_pfv.keys
#define g_pfv_latch_n g_pfv.count
extern void feo_tile_latch(feo_latches *, MTLPixelFormat, MTLTextureType);
extern int feo_tile_desc(const nvn_texdesc *, feo_desc *);
extern MTLTextureUsage feo_tile_usage(const feo_latches *, MTLTextureType, MTLPixelFormat, int, int, MTLTextureUsage);
static void pfv_latch_add(MTLPixelFormat pf, MTLTextureType tt) { feo_tile_latch(&g_pfv, pf, tt); }
"#,
    )?;
    splice(
        src,
        "    MTLTextureDescriptor *d = [MTLTextureDescriptor new];\n    d.pixelFormat = (MTLPixelFormat)pf;\n    d.width = t->d.width ?",
        "    if (d.textureType == MTLTextureType2DMultisample || d.textureType == MTLTextureType2DMultisampleArray)",
        r#"    feo_desc plan = {0};
    int warning = feo_tile_desc(&t->d, &plan);
    if (warning == 1) { RED_ONCE(1, "buffer textures (TARGET_BUFFER) not implemented"); return nil; }
    if (warning == 113) { RED_ONCE(113, "texture of %lu layers exceeds Metal's 2048: not made (format %#x target %d, first case ser=%llu)", (unsigned long)plan.layers, t->d.format, t->d.target, (unsigned long long)t->serial); return nil; }
    if (warning == 114) RED_ONCE(114, "texture %u×%u×%u declares %lu levels, its size holds %lu: made with %lu, the others are not kept (format %#x, first case ser=%llu)", t->d.width, t->d.height, t->d.depth,
        (unsigned long)t->d.levels, (unsigned long)plan.levels, (unsigned long)plan.levels, t->d.format, (unsigned long long)t->serial);
    MTLTextureDescriptor *d = [MTLTextureDescriptor new];
    d.pixelFormat = (MTLPixelFormat)pf; d.textureType = (MTLTextureType)plan.kind;
    d.width = plan.width; d.height = plan.height; d.depth = plan.depth;
    d.arrayLength = plan.layers; d.mipmapLevelCount = plan.levels;
"#,
    )?;
    splice(
        src,
        "    if (d.textureType == MTLTextureType2DMultisample || d.textureType == MTLTextureType2DMultisampleArray) {\n        uint32_t have = gpu_samples",
        "        uint32_t have = gpu_samples",
        r#"    if (plan.kind == MTLTextureType2DMultisample || plan.kind == MTLTextureType2DMultisampleArray) {
        d.sampleCount = plan.samples;
"#,
    )?;
    splice(
        src,
        "    d.usage = MTLTextureUsageShaderRead | (fmt_compressed(t->d.format) || packaged",
        "// In-place upgrade:",
        r#"    d.usage = feo_tile_usage(&g_pfv, plan.kind, pf, t->d.format, packaged, img_usage(t, pf));
    return d;
}
extern void tex_lsize(const tex_t *, unsigned, uint32_t *, uint32_t *, uint32_t *);
"#,
    )?;
    splice(
        src,
        "static size_t mtl_pf_bytes(MTLPixelFormat pf) {",
        "// Shared all-zero buffer",
        "extern size_t mtl_pf_bytes(MTLPixelFormat);\n",
    )?;
    splice(
        src,
        "static int mem_any(const uint8_t *p, uint64_t n) {",
        "static int tex_init_fill(",
        r#"extern int mem_any(const uint8_t *, uint64_t);
extern int feo_tile_nonfinite(const tex_t *, MTLPixelFormat, unsigned, const uint8_t *);
static int storage_has_nonfinite(const tex_t *t, id<MTLTexture> mt, const uint8_t *storage) {
    return feo_tile_nonfinite(t, mt.pixelFormat, (unsigned)mt.mipmapLevelCount, storage);
}
"#,
    )?;
    splice(
        src,
        "    nvn_texlayout L; nvn_tex_layout(&t->d, &L);\n    if (!span || !levels",
        "// CPU snapshots of whole textures",
        r#"    extern uint8_t *feo_tile_written(const tex_t *, const void *, uint64_t, unsigned, unsigned, unsigned *);
    return feo_tile_written(t, span, since, levels, layers, nup);
}
"#,
    )?;
    splice(
        src,
        "static void linear_copy_row(uint8_t *dst,",
        "static id<MTLTexture> pkg_upload_(",
        "extern void linear_copy_row(uint8_t *, const uint8_t *, size_t, size_t, size_t);\n",
    )?;
    splice(
        src,
        "static struct { uint64_t lo, hi, fence; } g_sps[SPS_N];",
        "static unsigned g_nsps;",
        "typedef struct { uint64_t lo, hi, fence; } feo_store;\nstatic feo_store g_sps[SPS_N]; ",
    )?;
    splice(
        src,
        "typedef struct { uint64_t p, k; } sp_pg;",
        "    if (!ok) RED_ONCE(171,",
        r#"typedef int (*feo_resolve_gpu)(uint64_t, uint64_t, uint64_t *);
extern int feo_tile_pages(const void *, uint64_t, uint64_t, uint64_t *, feo_resolve_gpu, void (*)(uint64_t, uint64_t));
extern uint64_t feo_tile_wait(const tex_t *, const feo_store *, unsigned, uint64_t, uint64_t);
static int feo_store_gpu(uint64_t addr, uint64_t len, uint64_t *gpu) {
    void *b; uint64_t off;
    return mtl_gpu_addr(addr, len, &b, &off, gpu);
}
static void feo_store_note(uint64_t addr, uint64_t len) {
    sbw_note(addr, len, SBW_GPU); sps_note(addr, len);
}
static int sp_pages_gpu(const void *pool, uint64_t va, uint64_t n, uint64_t *pt, int wrote) {
    int ok = feo_tile_pages(pool, va, n, pt, wrote ? feo_store_gpu : sp_src_gpu, wrote ? feo_store_note : NULL);
"#,
    )?;
    splice(
        src,
        "    uint64_t done = g_done, f = g_sps_lost",
        "    if (f <= done) return;",
        "    uint64_t done = g_done, f = feo_tile_wait(t, g_sps, g_nsps, g_sps_lost, done);\n",
    )?;
    slots(src)?;
    geometry(src)?;
    images(src)
}

fn slots(src: &mut String) -> Result<()> {
    splice(
        src,
        "static uint32_t *g_sp_free;",
        "// Per-NvSparse 64 KB physical-block",
        r#"#define SP16_PAGE 0x4000u
#define SP16_UNIT 16u
#define SP16_HEAP_UNITS 256u
static NSMutableArray *g_sp16_heaps;
typedef struct sp_late { uint32_t slot; uint64_t fence; } sp_late;
typedef struct sp_tl { uintptr_t p; uint64_t stamp; uint32_t rc; int fmt; uint8_t drawn; } sp_tl;
typedef struct { uint32_t *free; size_t nfree, capacity; sp_late *late; size_t pending, late_capacity; uint64_t live, peak; } feo_slots;
typedef struct { sp_tl *tiles; size_t len; uint32_t *buckets; size_t capacity, used; uint64_t shared; } feo_shared;
_Static_assert(sizeof(sp_late) == 16 && sizeof(sp_tl) == 32 && sizeof(feo_slots) == 64 && sizeof(feo_shared) == 48 &&
    SP_HEAP_TILES == 1024 && SP16_HEAP_UNITS == 256, "Unexpected Metal sparse slot ABI");
static feo_slots g_tiles, g_slabs;
static feo_shared g_shared_tiles;
// Existing teardown and diagnostics use these names directly.
#define g_sp_free g_tiles.free
#define g_sp_nfree g_tiles.nfree
#define g_sp_freecap g_tiles.capacity
#define g_sp_late g_tiles.late
#define g_sp_nlate g_tiles.pending
#define g_sp_latecap g_tiles.late_capacity
#define g_sp_live g_tiles.live
#define g_sp_peak g_tiles.peak
#define g_sp16_free g_slabs.free
#define g_sp16_nfree g_slabs.nfree
#define g_sp16_freecap g_slabs.capacity
#define g_sp16_late g_slabs.late
#define g_sp16_nlate g_slabs.pending
#define g_sp16_latecap g_slabs.late_capacity
#define g_sp16_live g_slabs.live
#define g_sp16_peak g_slabs.peak
#define g_sp_tl g_shared_tiles.tiles
#define g_sp_ntl g_shared_tiles.len
#define g_sp_ph g_shared_tiles.buckets
#define g_sp_phcap g_shared_tiles.capacity
#define g_sp_phn g_shared_tiles.used
#define g_sp_shared g_shared_tiles.shared
extern int feo_tile_alloc(feo_slots *, feo_shared *, uint64_t, int (*)(int, uint64_t, uint32_t *), uint32_t *);
extern void feo_tile_release(feo_slots *, feo_shared *, uint32_t, const _Atomic uint64_t *);
extern uint32_t feo_tile_find(const feo_shared *, uintptr_t, int);
extern void feo_tile_put(feo_shared *, uint32_t);
extern void feo_tile_gone(feo_slots *, feo_shared *, uintptr_t, uint64_t, const _Atomic uint64_t *);
static int feo_new_heap(int slab, uint64_t live, uint32_t *base) {
    MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
    hd.type = MTLHeapTypePlacement; hd.storageMode = MTLStorageModePrivate; hd.size = 64u << 20;
    hd.maxCompatiblePlacementSparsePageSize = slab ? MTLSparsePageSize16 : MTLSparsePageSize64;
    id<MTLHeap> h = [g_dev newHeapWithDescriptor:hd];
    if (!h) {
        if (slab) RED_ONCE(144, "cannot make a 64 MB 16 KB placement heap for 3D sparse tiles (%llu MB mapped)", (unsigned long long)(live * SP16_UNIT * SP16_PAGE >> 20));
        else RED_ONCE(144, "cannot make a 64 MB placement heap for sparse tiles (%llu tiles mapped)", (unsigned long long)live);
        return 0;
    }
    NSMutableArray *__strong *heaps = slab ? &g_sp16_heaps : &g_sp_heaps;
    if (!*heaps) *heaps = [NSMutableArray array];
    *base = (uint32_t)(*heaps).count * (slab ? SP16_HEAP_UNITS : SP_HEAP_TILES);
    [*heaps addObject:h]; res_add(h);
    if (slab) MLOG("sparse tiles (3D): placement heap %lu (64 MB), %llu MB mapped", (unsigned long)(*heaps).count, (unsigned long long)(live * SP16_UNIT * SP16_PAGE >> 20));
    else MLOG("sparse tiles: placement heap %lu (64 MB), %llu tiles mapped", (unsigned long)(*heaps).count, (unsigned long long)live);
    return 1;
}
static int sp_slot(uint32_t *out) { return feo_tile_alloc(&g_tiles, &g_shared_tiles, g_done, feo_new_heap, out); }
static int sp16_slot(uint32_t *out) { return feo_tile_alloc(&g_slabs, NULL, g_done, feo_new_heap, out); }
static void sp16_slot_free(uint32_t unit) { feo_tile_release(&g_slabs, NULL, unit, &g_fence); }
static void sp_release(uint32_t slot) { feo_tile_release(&g_tiles, &g_shared_tiles, slot, &g_fence); }
static sp_tl *sp_tl_of(uint32_t slot) { return &g_sp_tl[slot]; }
static uint32_t sp_ph_find(uintptr_t p, int fmt) { return feo_tile_find(&g_shared_tiles, p, fmt); }
static void sp_ph_put(uint32_t slot) { feo_tile_put(&g_shared_tiles, slot); }
void mtl_sp_phys_gone(const void *mem, uint64_t size) {
    pthread_mutex_lock(&g_sp_mu);
    feo_tile_gone(&g_tiles, &g_shared_tiles, (uintptr_t)mem, size, &g_fence);
    pthread_mutex_unlock(&g_sp_mu);
}

"#,
    )
}

fn geometry(src: &mut String) -> Result<()> {
    splice(
        src,
        "static NvSparse *sparse_make(const tex_t *t, int gpu, __strong id<MTLTexture> *made) {",
        "    static int on = -1; if (on < 0) { const char *e = getenv(\"DM_NVN_SPARSE_TILES\");",
        r#"typedef struct {
    uint32_t *x, *y, *z, *tile; uint64_t *offset;
    uint32_t *mx, *my, *column, tw, th, td, mw, mh, tiled, levels, layers;
    uint64_t stride, tail_offset;
    uint32_t tail, per_layer, columns;
} feo_grid;
_Static_assert(sizeof(feo_grid) == 128 && SP16_UNIT == 16, "Unexpected Metal sparse geometry ABI");
static feo_grid feo_grid_of(NvSparse *s) {
    return (feo_grid){s->tiles_x, s->tiles_y, s->tiles_z, s->loff_t, s->loff, s->mtiles_x, s->mtiles_y, s->mloff,
        s->tw, s->th, s->td, s->mtw, s->mth, s->ntiled, s->levels, s->layers, s->layer_size, s->tail_off, s->tail_at, s->per_layer, s->ncols};
}
extern int feo_tile_grid(feo_grid *, const nvn_texdesc *, uint64_t *);
static NvSparse *sparse_make(const tex_t *t, int gpu, __strong id<MTLTexture> *made) {
"#,
    )?;
    splice(
        src,
        "    uint32_t k = 0, mk = 0;\n    for (uint32_t l = 0; l < s->ntiled;",
        "    // Every usage a later view",
        r#"    feo_grid grid = feo_grid_of(s);
    uint64_t bytes = 0;
    int bad = feo_tile_grid(&grid, &t->d, &bytes);
    if (bad >= 0) { static int nl; if (nl++ < 4) MLOG("sparse texture ser=%llu: level %u is not whole tiles (%#llx bytes), made whole", (unsigned long long)t->serial, (unsigned)bad, (unsigned long long)bytes); return nil; }
    s->tail_at = grid.tail; s->per_layer = grid.per_layer; s->ncols = grid.columns; s->tail_off = grid.tail_offset;
"#,
    )?;
    splice(
        src,
        "// The tiles of the guest range [lo, hi) of the texture",
        "// The game's mappings into the texture",
        r#"typedef struct {
    sp_look *ctx; const tex_t *t; const uint32_t *slots; const uint8_t *mapped; const uint16_t *refs;
    void (*visit)(sp_look *, uint32_t, uint32_t);
    void (*clear)(sp_look *, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t);
} feo_walk;
extern void feo_tile_walk(const feo_grid *, const feo_walk *, int, const uint32_t *, size_t, uint64_t (*)[2], int);
static void feo_visit_3d(sp_look *c, uint32_t layer, uint32_t i) { (void)layer; sp_tile_3d(c, i); }
static void feo_clear_column(sp_look *c, uint32_t l, uint32_t x, uint32_t y, uint32_t z, uint32_t w, uint32_t h, uint32_t d) {
    sp_zero_3d(c, l, x, y, z, w, h, d);
    c->need_bar = 1;
}
"#,
    )?;
    splice(
        src,
        "    if (s->is3d && whole == 3) {",
        "    pthread_mutex_unlock(&g_sp_mu);",
        r#"    feo_grid grid = feo_grid_of(s);
    feo_walk walk = {&c, t, s->slot, s->mapped3d, s->col_rc, s->is3d ? feo_visit_3d : sp_tile, feo_clear_column};
    feo_tile_walk(&grid, &walk, whole, tiles, ntiles, ranges, nr);
"#,
    )
}

fn images(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int image_shape(const tex_t *t) {",
        "// On memory pool Finalize,",
        r#"typedef struct { nvn_hmap *serial, *pool, *location; } feo_images;
_Static_assert(sizeof(image_desc_ent) == 160 && __builtin_offsetof(image_desc_ent, loc_prev) == 144 &&
    IMAGE_NOT_SHARED == 0x73 && NVN_TEXTURE_FLAGS_IMAGE == 4 && NVN_TEXTURE_FLAGS_COMPRESSIBLE == 8, "Unexpected Metal image ABI");
static const feo_images g_images = {&g_image_desc, &g_image_desc_pool, &g_image_desc_loc};
extern int image_shape(const tex_t *);
extern int family_shape(const tex_t *);
extern void feo_tile_image_put(const feo_images *, image_desc_ent *);
extern void feo_tile_image_del(const feo_images *, uint64_t);
extern void feo_tile_image_drop(const feo_images *, const void *);
static void image_desc_put_locked(image_desc_ent *e) { feo_tile_image_put(&g_images, e); }
static void image_desc_del_locked(uint64_t serial) { feo_tile_image_del(&g_images, serial); }
static void image_desc_drop_pool(const void *pool) { feo_tile_image_drop(&g_images, pool); }
"#,
    )?;
    splice(
        src,
        "static alias_key tex_alias_key(const tex_t *t) {",
        "static NvPkg *pkg_shared_locked(",
        r#"_Static_assert(sizeof(alias_key) == 56 && __builtin_offsetof(alias_key, d) == 16, "Unexpected texture alias ABI");
extern alias_key tex_alias_key(const tex_t *);
extern alias_key pkg_share_key_from(const alias_key *);
"#,
    )
}
