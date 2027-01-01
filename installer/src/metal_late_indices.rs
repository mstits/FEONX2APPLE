// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the host's ARC ownership and Metal submission hooks. Rust fills
//! the argument records in the submission arena and manages cache validity.
use super::splice;
use anyhow::Result;

const INDIRECT: &str = r#"_Static_assert(IXC_MAX == 128 && IXC_CAP == 49152 && sizeof(ixc_ent) == 48 &&
    sizeof(p_draw) == 48 && sizeof(p_draw_idx) == 56 && sizeof(arena_at) == 24 &&
    __builtin_offsetof(p_draw, ind) == 24 && __builtin_offsetof(p_draw_idx, ibuf) == 24 &&
    __builtin_offsetof(p_draw_idx, ind) == 32, "Indirect index ABI");
typedef struct {
    __unsafe_unretained id<MTL4ComputeCommandEncoder> ce;
    __unsafe_unretained id<MTL4ArgumentTable> at;
    __unsafe_unretained id<MTLComputePipelineState> arrays, elements;
} feo_ix_encoder;
int feo_ix_big(uint64_t ib) { return big_ind_should_resolve(ib); }
int feo_ix_pending(uint64_t a, uint64_t n) { return pend_hits(a, n); }
arena_at feo_ix_arena(size_t n) {
    __unsafe_unretained id<MTLBuffer> b;
    return arena_take_u(n, &b);
}
void feo_ix_shared(ixc_ent *e) {
    if (e->prim == 7) quad_ib_make(); else fan_ib_make();
    e->ixb = e->prim == 7 ? g_quad_gpu : g_fan_gpu;
    e->ixlen = (uint32_t)(e->prim == 7 ? g_quad_ib.length : g_fan_ib.length);
}
int feo_ix_source(uint64_t addr, uint64_t *gpu, uint64_t *length) {
    void *mb; uint64_t off;
    if (!mtl_gpu_addr_why(addr, MTL_LEN_UNKNOWN, &mb, &off, gpu, "indirect index buffer (ixc)")) return 0;
    *length = ((__bridge id<MTLBuffer>)mb).length - off;
    return 1;
}
void feo_ix_encode(const feo_ix_encoder *e, uint64_t gpu, int kind, size_t groups, size_t width) {
    at_addr(e->at, gpu, 0, kind == 2 ? "wide index table slot" : "index conversion table slot", 0);
    if (kind != 2) [e->ce setComputePipelineState:kind ? e->elements : e->arrays];
    enc_c_dispatch(e->ce, MTLSizeMake(groups, 1, 1), MTLSizeMake(width, 1, 1));
}
void feo_ix_expanded(int prim, int width) {
    static int logged;
    if (logged) return;
    logged = 1;
    MLOG("indirect indexed draw (primitive %d, %d-byte indices) expanded to 32-bit indices on the GPU, at most %d", prim, width, IXC_CAP);
}
extern int ixc_wanted(const p_draw *, const p_draw_idx *);
extern const ixc_ent *feo_ix_lookup(ixc_ent *, int *, const p_draw *, const p_draw_idx *, int);
extern void feo_ix_indirect(ixc_ent *, int, arena_at, const feo_ix_encoder *);
static const ixc_ent *ixc_find(const p_draw *dw, const p_draw_idx *di) {
    if (g_ixc_epoch != g_wr_epoch || g_ixc_sub != g_sub_serial) return NULL;
    return feo_ix_lookup(g_ixc, &g_ixc_n, dw, di, 0);
}
static void ixc_take(const p_draw *dw, const p_draw_idx *di) { feo_ix_lookup(g_ixc, &g_ixc_n, dw, di, 1); }
"#;

const RESTART: &str = r#"typedef struct {
    uint64_t epoch, sub, pool, sparse;
} feo_restart_version;
typedef struct {
    trst_ent entries[TRST_MAX];
    int n, unknown;
    uint64_t lo, hi, writer;
    feo_restart_version version;
} feo_restart_cache;
_Static_assert(sizeof(trst_ent) == 72 && TRST_MAX == 256 && sizeof(feo_restart_cache) == 18496 &&
    sizeof(p_prim_restart) == 8 && OP_PRIM_RESTART == 48, "Restart cache ABI");
static feo_restart_cache restart_cache = {.writer = UINT64_MAX};
#define g_trst restart_cache.entries
#define g_trst_n restart_cache.n
#define g_trst_wr restart_cache.writer
static uint64_t g_trst_runs, g_trst_draws, g_trst_splits;
feo_restart_version feo_ix_version(void) {
    return (feo_restart_version){g_wr_epoch, g_sub_serial, pool_gen_cur(), nvn_sparse_gen()};
}
int feo_ix_cpu(const p_draw_idx *di) { return index_cpu_view_(di, 1) != NULL; }
int feo_ix_gpu(uint64_t addr, uint64_t size, uint64_t *gpu) { return ib_gpu_addr(addr, size, gpu, NULL); }
extern void feo_ix_write(feo_restart_cache *, uint64_t, uint64_t, int, uint64_t);
extern size_t trst_capacity(int, uint32_t);
extern int trst_active_for(const p_draw_idx *, p_prim_restart);
extern const trst_ent *feo_ix_find(const feo_restart_cache *, const p_draw_idx *, uint64_t);
extern int feo_ix_scan(feo_restart_cache *, const p_draw_idx *, p_prim_restart, const uint8_t *,
    const uint8_t *const *, int, const uint64_t *, int, uint32_t);
extern int feo_ix_restart_jobs(trst_ent *, int, uint64_t *);
static int trst_prepared(const trst_ent *e) {
    return e && e->ibuf && e->args && g_trst_n && restart_cache.version.epoch == g_wr_epoch &&
        restart_cache.version.sub == g_sub_serial && restart_cache.version.sparse == nvn_sparse_gen();
}
static void trst_note_write(uint64_t dst, uint64_t n, int advance) {
    if (g_trst_n) feo_ix_write(&restart_cache, dst, n, advance, g_vbuf_write_epoch);
}
static inline uint64_t trst_restart(p_prim_restart rst) { return rst.on ? rst.index : UINT64_MAX; }
static const trst_ent *trst_find(const p_draw_idx *di, uint64_t restart) {
    return feo_ix_find(&restart_cache, di, restart);
}
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int ixc_wanted(",
        "static void ixc_run(",
        INDIRECT,
    )?;
    splice(
        src,
        "    int n = g_ixc_n - n0, na = 0;",
        "    if (__builtin_expect(atomic_load_explicit(&g_big_chunked_n,",
        "    int n = g_ixc_n - n0; if (n <= 0) return;\n",
    )?;
    splice(
        src,
        "    typedef struct { uint64_t rec, args; uint32_t prim, cap; } ajob;",
        "    enc_c_end(ce);",
        r#"    id<MTLBuffer> ab;
    arena_at args = arena_take((size_t)n * (32 + 24), &ab);
    size_t ao = args.off;
    id<MTL4ComputeCommandEncoder> ce = enc_c_begin(); [ce setArgumentTable:at];
    feo_ix_encoder encoder = {ce, at, ps[0], ps[1]};
    feo_ix_indirect(g_ixc + n0, n, args, &encoder);
"#,
    )?;
    splice(
        src,
        "static int wide_wanted(",
        "// The face-split pass's draw",
        r#"_Static_assert(sizeof(wide_ent) == 24 && WIDE_MAX == 256, "Wide index ABI");
extern int feo_ix_wide_wanted(const p_draw_idx *, p_prim_restart);
extern const wide_ent *feo_ix_wide_lookup(wide_ent *, int *, const p_draw_idx *, int);
extern void feo_ix_wide(wide_ent *, int, arena_at, const feo_ix_encoder *);
static int wide_wanted(const p_draw_idx *di) { return feo_ix_wide_wanted(di, S.restart); }
static const wide_ent *wide_find(const p_draw_idx *di) {
    if (g_wide_epoch != g_wr_epoch || g_wide_sub != g_sub_serial) return NULL;
    return feo_ix_wide_lookup(g_wide, &g_wide_n, di, 0);
}
static void wide_take(const p_draw_idx *di) { feo_ix_wide_lookup(g_wide, &g_wide_n, di, 1); }
"#,
    )?;
    splice(
        src,
        "    typedef struct { uint64_t src, dst; uint32_t n, shift; } wjob;",
        "    enc_c_end(ce);",
        r#"    arena_at jobs = feo_ix_arena((size_t)n * 24);
    id<MTL4ComputeCommandEncoder> ce = enc_c_begin(); [ce setArgumentTable:at]; [ce setComputePipelineState:ps];
    feo_ix_encoder encoder = {ce, at, nil, nil};
    feo_ix_wide(g_wide + n0, n, jobs, &encoder);
"#,
    )?;
    splice(
        src,
        "static trst_ent g_trst[",
        "extern int ix_has_index(",
        RESTART,
    )?;
    splice(
        src,
        "    if (!trst_live() || g_trst_n >",
        "    id<MTL4ComputeCommandEncoder> ce = dispatch_enc();",
        r#"    int n0 = feo_ix_scan(&restart_cache, di, S.restart, g_exec_next, g_ret, g_ret_n, g_rest, g_nrest, GAME_BARRIER_FULL);
    if (n0 < 0) return &g_trst[-1 - n0];
    int n = g_trst_n - n0;
    if (!n) return di ? trst_find(di, trst_restart(S.restart)) : NULL;
    if (!di && g_nubd) {
        ubd_land();
        restart_cache.version.epoch = g_wr_epoch;
        restart_cache.version.pool = pool_gen_cur();
        restart_cache.version.sparse = nvn_sparse_gen();
    }
    uint64_t jobs;
    int nj = feo_ix_restart_jobs(g_trst + n0, n, &jobs);
    if (!nj) return NULL;
"#,
    )?;
    splice(
        src,
        "    at_addr(at, jb.gpuAddress + jo, 0, \"triangle-list restart table slot\"",
        "    enc_c_dispatch(ce,",
        "    at_addr(at, jobs, 0, \"triangle-list restart table slot\", 0);\n",
    )?;
    splice(
        src,
        "    uint32_t a[5] = {0};\n    memcpy(a, (const void *)(uintptr_t)di->ind, 20);",
        "    static uint64_t n_res;",
        r#"    extern int feo_ix_resolve(const p_draw_idx *, p_draw_idx *, uint32_t *);
    uint32_t a[5];
    int result = feo_ix_resolve(di, out, a);
    if (result != 1) return result;
"#,
    )?;
    splice(
        src,
        "static int ib_is_sparse(uint64_t ibuf) {",
        "enum { SIB_MAPS",
        r#"typedef struct { uint64_t address, sparse, pool; int value; } feo_sparse_memo;
int feo_ix_contiguous(uint64_t addr, uint64_t *length) {
    uint64_t gpu;
    return ib_gpu_addr_why(addr, MTL_LEN_UNKNOWN, &gpu, length, NULL);
}
extern int feo_ix_sparse(feo_sparse_memo *, unsigned *, uint64_t, uint64_t, uint64_t);
static int ib_is_sparse(uint64_t ibuf) {
    static feo_sparse_memo memo[8]; static unsigned next;
    return ibuf && nvn_sparse_gen() && feo_ix_sparse(memo, &next, ibuf, nvn_sparse_gen(), pool_gen_cur());
}
extern void feo_ix_pages(uint64_t *, const uint8_t *const *, uint32_t);
"#,
    )?;
    splice(
        src,
        "                    uint64_t *page = table.contents;",
        "                    res_add(table); res_commit();",
        "                    feo_ix_pages(table.contents, source, count);\n",
    )
}
