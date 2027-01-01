// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the submit-thread ARC roots and completion blocks in the renderer.
//! Rust handles the upload and sparse tile decisions under the original locks.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    sparse(src)?;
    upload(src)?;
    staging(src)?;
    Ok(())
}

fn sparse(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "typedef struct { id<MTLHeap> heap; MTL4UpdateSparseTextureMappingOperation *op;",
        "static char g_sp_key;",
        r#"_Static_assert(sizeof(tex_t) == 128 && offsetof(tex_t, d) == 4 && offsetof(tex_t, L) == 48 &&
    offsetof(tex_t, mem) == 88 && offsetof(tex_t, serial) == 120, "sparse upload scan ABI");
_Static_assert(sizeof(MTL4UpdateSparseTextureMappingOperation) == 80 && MTLSparseTextureMappingModeMap == 0 &&
    MTLSparseTextureMappingModeUnmap == 1 && SP16_UNIT == 16, "sparse mapping ABI");
const struct {
    int (*alloc)(uint32_t *), (*group)(uint32_t *);
    void (*release)(uint32_t), (*release_group)(uint32_t);
    sp_tl *(*entry)(uint32_t);
    uint32_t (*find)(uintptr_t, int);
    void (*put)(uint32_t), (*clear)(NvSparse *, uint32_t), (*contig)(NvSparse *, uint32_t, uintptr_t);
    void (*range)(NvSparse *, uint32_t, const void *, uint64_t, uint64_t);
    typeof(&feo_grid_of) grid; typeof(&zero_buf) zero; typeof(&up_lost_take) lost; typeof(&sp_pidx_collect) collect;
    pthread_mutex_t *lock; NSMutableArray *__strong *heaps, *__strong *slabs; _Atomic int *lost_count;
    _Atomic uint64_t *frame; const uint64_t *live, *peak, *slab_live, *slab_peak, *shared;
} feo_m2_tiles = {sp_slot, sp16_slot, sp_release, sp16_slot_free, sp_tl_of, sp_ph_find, sp_ph_put,
    sp_pidx_clear, sp_pidx_set_contig, sp_pidx_set_vrange, feo_grid_of, zero_buf, up_lost_take, sp_pidx_collect,
    &g_sp_mu, &g_sp_heaps, &g_sp16_heaps, &g_up_lost_n, &g_cur_frame, &g_sp_live, &g_sp_peak, &g_sp16_live, &g_sp16_peak, &g_sp_shared};
_Static_assert(sizeof(feo_m2_tiles) == 24 * sizeof(void *), "sparse tile bindings");
void feo_m2_queue_tiles(id<MTLTexture> tex, id<MTLHeap> heap, MTL4UpdateSparseTextureMappingOperation *op, size_t n) {
    rec_queue_block(^{ [g_q4 updateTextureMappings:tex heap:heap operations:op count:n]; free(op); });
}
void feo_m2_sparse_error(int code, uint32_t level, int fmt) {
    if (code == 146) RED_ONCE(146, "sparse tiles: more than 64 heaps made in one look");
    else if (code == 147) RED_ONCE(147, "sparse tail level %u of format %#x not decoded", level, fmt);
    else if (code == 148) RED_ONCE(148, "sparse tile of format %#x not decoded", fmt);
    else MDIE("the sparse tail copy");
}
extern void sparse_sync(NvSparse *, const tex_t *, int);
extern void sparse_look(NvSparse *, const tex_t *);
"#,
    )
}

fn upload(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "extern void linear_copy_row(uint8_t *",
        "static id<MTLTexture> pkg_upload_(",
        r#"extern void linear_copy_row(uint8_t *, const uint8_t *, size_t, size_t, size_t);
const struct {
    const int *gpu; int *dispatched, *untracked, *blits; const unsigned *seq;
    __strong id<MTL4ComputeCommandEncoder> *encoder; __strong id<MTL4ArgumentTable> *table;
    uint64_t *bytes, *cpu, *dispatches, *uploads, *zero_serial;
    int *zero_levels; uint32_t *zero, *blocks;
    typeof(&up_begin) begin; typeof(&up_flush) flush;
    typeof(&up_alloc) staged; typeof(&up_shared_alloc) shared; typeof(&up_big_src) big;
    typeof(&sp_pages_gpu) pages; typeof(&tex_cpu_wait) cpu_wait; typeof(&sp_store_wait) store_wait;
    up_blit **queue; int *capacity; NSMutableArray *__strong *views; typeof(&pkg_written) written; typeof(&zblock_on) zblock;
} feo_m2_upload_api = {
    &g_nvn_deswz_gpu, &g_up_dispatched, &g_up_sparse_untracked, &g_nup_blits, &g_up_seq, &g_up_ce, &g_up_ct,
    &g_bp_up_bytes, &g_up_cpu_count, &g_direct_dispatches, &g_direct_uploads, &g_zb_ser, &g_zb_n, g_zb, g_zb_tot,
    up_begin, up_flush, up_alloc, up_shared_alloc, up_big_src, sp_pages_gpu, tex_cpu_wait, sp_store_wait,
    &g_up_blits, &g_up_blitcap, &g_up_views, pkg_written, zblock_on
};
_Static_assert(sizeof(feo_m2_upload_api) == 28 * sizeof(void *) &&
    (NVN_TEXTURE_FLAGS_LINEAR | NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET) == 0x50, "Metal upload ABI");
void feo_m2_upload_error(int code, const tex_t *t, uint64_t n) {
    switch (code) {
        case 40: RED_ONCE(40, "swizzled texture storage is not in a memory pool; falling back to the CPU"); break;
        case 41: RED_ONCE(41, "GPU deswizzle does not support format %#x target %d; falling back to the CPU", t->d.format, t->d.target); break;
        case 196: RED_ONCE(196, "could not retain a texture source in the new upload batch; falling back to the CPU"); break;
        case 153: RED_ONCE(153, "linear texture upload: %ux%u format %#x target %d levels %u is not one 2D level of rows (stride %zu)", t->d.width, t->d.height, t->d.format, t->d.target, t->d.levels, (size_t)n); break;
        case 9: RED_ONCE(9, "deswizzle failed format %#x target %d", t->d.format, t->d.target); break;
        case 0: MDIE("sparse page table of %llu pages", (unsigned long long)n); break;
        default: MDIE("sparse texture copy of %llu bytes failed", (unsigned long long)n);
    }
}
void feo_m2_upload_end(id<MTLTexture> mt, int direct) {
    if (direct < 0) {
        [g_up_ce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
        return;
    }
    if (direct) { fbd_written(mt); ds_cc_inv(mt); col_cc_inv(mt); }
    if (mt) [g_up_texs addObject:mt];
    if (!g_cb) up_flush();
}
extern void feo_m2_upload(const tex_t *, id<MTLTexture>, id<MTLTexture>, uint64_t *, const void *, uint64_t, unsigned *, unsigned, int, int *);
"#,
    )?;
    splice(
        src,
        "    int sparse = t->pool && nvn_sparse_pool(t->pool);\n    g_up_sparse_untracked = 0;",
        "// ---------- Placement sparse textures ----------",
        r#"    int compatible = prev && prev != mt && stamp && !linear && d.sampleCount <= 1 &&
        prev.pixelFormat == mt.pixelFormat && prev.textureType == mt.textureType && prev.sampleCount == mt.sampleCount &&
        prev.width == mt.width && prev.height == mt.height && prev.depth == mt.depth &&
        prev.arrayLength == mt.arrayLength && prev.mipmapLevelCount == mt.mipmapLevelCount;
    feo_m2_upload(t, mt, compatible ? prev : nil, stamp, span, since, taken, (unsigned)d.mipmapLevelCount, direct, &t_tex_upload_lookup);
    return mt;
}
"#,
    )?;
    Ok(())
}

fn staging(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static void up_wake(void) {",
        "static dispatch_queue_t res_commit_q(void) {",
        "extern void up_complete(unsigned);\n",
    )?;
    splice(
        src,
        "static void up_wait_zero(_Atomic int *v, int site) {",
        "typedef struct {\n    __unsafe_unretained id<MTLBuffer> src;",
        r#"// Strong slots are shared with teardown. Rust uses objc_storeStrong when replacing them.
static unsigned g_up_seq, g_up_cur_slot;
static __strong id<MTLBuffer> g_up_slot_blk[3], g_up_slot_over[3], g_up_block, g_up_pblock;
static NSMutableArray *g_up_keep;
static NSHashTable *g_up_old;
static _Atomic uint64_t g_up_slot_held_bytes;
static size_t g_up_block_off, g_up_block_size, g_up_pblock_off, g_up_batch_bytes, g_up_staging_bytes;
static size_t g_up_slot_want[3], g_up_src_bytes, g_up_src_budget = SIZE_MAX;
typedef struct { uint64_t used_ns, overflow_ns, window_ns; size_t peak; } up_idle_slot;
static up_idle_slot g_up_idle_slot[3];
static int64_t g_up_idle_ns = -1;
static int g_up_idle_report, g_up_over_used;
static uint64_t g_up_idle_n, g_up_idle_bytes, g_up_blocks_new, g_up_idle_said_ns;
static uint64_t g_up_swaps, g_up_swap_bytes, g_up_src_made;
const struct {
    __strong id<MTLDevice> *device;
    __strong id<MTLBuffer> *primary, *overflow, *current, *parameters;
    NSMutableArray *__strong *keep; NSHashTable *__strong *old; __strong id<MTL4CommandBuffer> *cb;
    size_t *off, *capacity, *parameter_off, *demand, *staging, *want, *src_bytes, *src_budget;
    up_idle_slot *age; int64_t *idle; int *report; uint64_t *said, *trimmed, *bytes, *made; _Atomic uint64_t *held;
    uint64_t *swaps, *swapped, *sources; unsigned *slot; int *over_used;
    _Atomic int *busy, *pending; pthread_mutex_t *lock; pthread_cond_t *cond;
    typeof(&defer_obj_release) defer; typeof(&res_remove) remove; typeof(&res_commit) commit;
    typeof(&rec_publish) publish; typeof(&ws_on) track; typeof(&ws_put) wait_stat;
} feo_m2_staging = {
    &g_dev, g_up_slot_blk, g_up_slot_over, &g_up_block, &g_up_pblock, &g_up_keep, &g_up_old, &g_up_cb,
    &g_up_block_off, &g_up_block_size, &g_up_pblock_off, &g_up_batch_bytes, &g_up_staging_bytes,
    g_up_slot_want, &g_up_src_bytes, &g_up_src_budget, g_up_idle_slot, &g_up_idle_ns, &g_up_idle_report,
    &g_up_idle_said_ns, &g_up_idle_n, &g_up_idle_bytes, &g_up_blocks_new, &g_up_slot_held_bytes,
    &g_up_swaps, &g_up_swap_bytes, &g_up_src_made, &g_up_cur_slot, &g_up_over_used, g_up_alloc_busy,
    &g_up_pending, &g_up_wmu, &g_up_wcv, defer_obj_release, res_remove, res_commit, rec_publish, ws_on, ws_put
};
_Static_assert(sizeof(feo_m2_staging) == 39 * sizeof(void *) && sizeof(up_idle_slot) == 32 &&
    MTLResourceStorageModePrivate == 32 && MTLResourceStorageModeShared == 0 &&
    CLOCK_MONOTONIC == 6 && CLOCK_UPTIME_RAW == 8, "upload staging ABI");
void feo_m2_reside(id<MTLBuffer> b, int temporary) {
    if (temporary) tmp_res_add(b); else res_add(b);
}
extern void feo_m2_wait(_Atomic int *, int), feo_m2_acquire(unsigned, int), feo_m2_idle(void), feo_m2_mark(unsigned);
extern uint64_t feo_m2_pressure(unsigned *);
extern void *feo_m2_stage(size_t, size_t *), *feo_m2_shared_stage(size_t, size_t *), *feo_m2_source(uint64_t, uint64_t, uint64_t *, int);
static void up_wait_zero(_Atomic int *v, int site) { feo_m2_wait(v, site); }
static void up_idle_release(void) { feo_m2_idle(); }
static int up_retained(id<MTLBuffer> b, unsigned slot) { return b && (b == g_up_slot_blk[slot] || b == g_up_slot_over[slot]); }
"#,
    )?;
    splice(
        src,
        "static id<MTLBuffer> g_up_block;\nstatic size_t g_up_block_off,",
        "// The upload command buffer was discarded",
        "",
    )?;
    splice(
        src,
        "    if (up_reuse()) g_up_slot_want[slot]",
        "    g_up_cb = nil;",
        "    feo_m2_mark(slot);\n",
    )?;
    splice(
        src,
        "    // The slot's last batch may still",
        "    [g_up_alloc4[slot] reset];",
        "    feo_m2_acquire(slot, WS_UPALLOC);\n",
    )?;
    splice(
        src,
        "static uint64_t g_up_swaps, g_up_swap_bytes; static NSHashTable",
        "static void up_diag(void) {",
        "",
    )?;
    splice(
        src,
        "static id<MTLBuffer> up_alloc(size_t n, size_t *off) {",
        "// Memory pressure asked for a trim",
        "static id<MTLBuffer> up_alloc(size_t n, size_t *off) { return (__bridge id<MTLBuffer>)feo_m2_stage(n, off); }\n",
    )?;
    splice(
        src,
        "    unsigned un = 0; uint64_t ub = 0;\n    for (unsigned s = 0; s < 3;",
        "    uint32_t pn = lv >= 2",
        "    unsigned un; uint64_t ub = feo_m2_pressure(&un);\n",
    )?;
    splice(
        src,
        "static id<MTLBuffer> g_up_pblock; static size_t g_up_pblock_off;",
        "static void up_blit_add_at(",
        "static id<MTLBuffer> up_shared_alloc(size_t n, size_t *off) { return (__bridge id<MTLBuffer>)feo_m2_shared_stage(n, off); }\n",
    )?;
    splice(
        src,
        "static void up_blit_add_at(id<MTLBuffer> src,",
        "static id<MTLTexture> pkg_upload_(",
        r#"_Static_assert(sizeof(up_blit) == 120 && offsetof(up_blit, tsrc) == 104 && offsetof(up_blit, bar) == 113 &&
    MTLPixelFormatRGBA16Uint == 113 && MTLTextureType2DArray == 3, "upload blit ABI");
extern void up_blit_add_at(id<MTLBuffer>, size_t, size_t, size_t, MTLSize, id<MTLTexture>, NSUInteger, NSUInteger, MTLOrigin);
extern void up_blit_add(id<MTLBuffer>, size_t, size_t, size_t, MTLSize, id<MTLTexture>, NSUInteger, NSUInteger);
extern void up_t2b_add(id<MTLTexture>, NSUInteger, NSUInteger, MTLOrigin, MTLSize, id<MTLBuffer>, size_t, size_t, size_t);
"#,
    )?;
    splice(
        src,
        "static uint64_t g_up_src_made;   // source buffers",
        "static id<MTLBuffer> up_big_src(",
        "",
    )?;
    splice(
        src,
        "    if (!in || !len) return nil;\n    uintptr_t pg",
        "// A re-upload read every layer",
        "    return in && len ? (__bridge id<MTLBuffer>)feo_m2_source(addr, len, off, may_split) : nil;\n}\n",
    )?;
    Ok(())
}
