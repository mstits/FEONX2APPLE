//! NvSparse owns one Rust reverse index per CPU-uploaded texture. A GPU
//! texture or a partially constructed texture has a null index.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "typedef struct { uint64_t blk; uint32_t tidx;",
        "@interface NvSparse : NSObject",
        r#"typedef struct feo_sparse_index feo_sparse_index;
extern feo_sparse_index *feo_sp_pidx_new(size_t);
extern void feo_sp_pidx_drop(feo_sparse_index *);
"#,
    )?;
    // Keep the renderer's active link count visible to t_sparse_tiles.
    splice(
        src,
        "    int32_t *tile_phead;",
        "    uint64_t gen, stamp;",
        "    feo_sparse_index *pidx;\n    uint32_t pnode_n;\n",
    )?;
    splice(
        src,
        "    free(tile_phead); free(pnodes); free(pbuckets);",
        "\n}",
        "    feo_sp_pidx_drop(pidx);",
    )?;
    // sp_cmp also orders sparse notes and ranges outside the reverse index.
    splice(
        src,
        "static int sp_u32_cmp(",
        "static id<MTLBuffer> zero_buf(size_t need);",
        r#"_Static_assert(SP_TILE == 65536 && sizeof(uintptr_t) == 8, "Unexpected sparse tile ABI");
extern uint32_t feo_sp_pidx_clear(feo_sparse_index *, uint32_t);
extern uint32_t feo_sp_pidx_set_contig(feo_sparse_index *, uint32_t, uintptr_t);
extern uint32_t feo_sp_pidx_set_vrange(feo_sparse_index *, uint32_t, const void *, uint64_t, uint64_t);
extern int sp_dedup_blks(const uintptr_t *, int, uint64_t *);
extern int feo_sp_pidx_has_any(const feo_sparse_index *, const uint64_t *, int);
extern size_t feo_sp_pidx_collect(const feo_sparse_index *, const uint64_t *, int, uint32_t *, size_t, uint32_t **);

static void sp_pidx_clear(NvSparse *s, uint32_t tile) {
    s->pnode_n = feo_sp_pidx_clear(s->pidx, tile);
}
static void sp_pidx_set_contig(NvSparse *s, uint32_t tile, uintptr_t p) {
    s->pnode_n = feo_sp_pidx_set_contig(s->pidx, tile, p);
}
static void sp_pidx_set_vrange(NvSparse *s, uint32_t tile, const void *pool, uint64_t a, uint64_t n) {
    s->pnode_n = feo_sp_pidx_set_vrange(s->pidx, tile, pool, a, n);
}
static int sp_pidx_has_any(const NvSparse *s, const uint64_t *blocks, int n) {
    return feo_sp_pidx_has_any(s ? s->pidx : NULL, blocks, n);
}
static size_t sp_pidx_collect(const NvSparse *s, const uint64_t *blocks, int n, uint32_t *stk, size_t cap, uint32_t **out) {
    return feo_sp_pidx_collect(s ? s->pidx : NULL, blocks, n, stk, cap, out);
}

"#,
    )?;
    splice(
        src,
        "    s->pfree = -1;",
        "    s->gen = 0; s->stamp = 0;",
        "    if (!gpu) s->pidx = feo_sp_pidx_new((size_t)s->layers * s->per_layer);\n",
    )
}
