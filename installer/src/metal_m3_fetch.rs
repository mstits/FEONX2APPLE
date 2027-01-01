//! Share the renderer's translation cache with the Rust stream resolver.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// A vertex stream can bind from an offset inside a memory pool",
        "static id<MTLBuffer> vertex_constants(void) {",
        r#""#,
    )?;
    splice(
        src,
        "static inline unsigned pc_tlb_set(uint64_t addr)",
        "static __attribute__((noinline)) int ib_gpu_addr_miss(",
        r#"_Static_assert(sizeof(pc_ent) == 80 && __builtin_offsetof(pc_ent, end) == 56 &&
    __builtin_offsetof(pc_ent, reach) == 64 && sizeof(g_vbm[0]) == 112 && sizeof(pc_tlb_way) == 88 &&
    PC_TLB_SETS == 256 && REACH_SHORT == 2 && REACH_SPAN == 3 && MTL_LEN_UNKNOWN == UINT64_MAX &&
    ZA_LOW == 0x100000 && VB_SLOT(0) == 16 && VB_SLOT(14) == 14, "Unexpected fetch ABI");
typedef struct { pc_tlb_way (*ways)[2]; uint8_t *rr; const _Atomic uint64_t *generation; } feo_fetch_cache;
static const feo_fetch_cache feo_tlb = {g_pc_tlb, g_pc_tlb_rr, &g_vbuf_gen};
extern const pc_ent *feo_fetch_lookup(const feo_fetch_cache *, uint64_t, uint64_t, uint64_t, uint64_t *);
extern void feo_fetch_insert(const feo_fetch_cache *, uint64_t, uint64_t, const pc_ent *);
static inline const pc_ent *vbp_lookup_ref(uint64_t gen, uint64_t addr, uint64_t size, uint64_t *gpu) {
    return feo_fetch_lookup(&feo_tlb, gen, addr, size, gpu);
}
static inline int vbp_lookup(uint64_t gen, uint64_t addr, uint64_t size, pc_ent *out, uint64_t *gpu) {
    const pc_ent *pc = vbp_lookup_ref(gen, addr, size, gpu);
    if (pc) *out = *pc;
    return pc != NULL;
}
static inline void vbp_insert_addr(uint64_t gen, uint64_t addr, const pc_ent *c) {
    feo_fetch_insert(&feo_tlb, gen, addr, c);
}
"#,
    )?;
    splice(
        src,
        "static int bind_vbufs_ex(__unsafe_unretained id<MTL4RenderCommandEncoder> en,",
        "static int bind_vbufs_(__unsafe_unretained id<MTL4RenderCommandEncoder> en,",
        r#"static void feo_fetch_prefix(int stream, uint64_t addr, uint64_t bytes, uint64_t len, int pool) {
    if (pool) PD("v %llu stream %d at %#llx: mapped pool prefix %llu of %llu declared bytes", g_stat_pass, stream, (unsigned long long)addr, (unsigned long long)bytes, (unsigned long long)len);
    else PD("v %llu stream %d at %#llx: mapped %llu of %llu declared bytes for this draw", g_stat_pass, stream, (unsigned long long)addr, (unsigned long long)bytes, (unsigned long long)len);
}
static void feo_fetch_commit(uint64_t *gpu, uint64_t *slots, uint32_t n) {
    if (n == 1) rec_table_addr_stride(g_vt, gpu[0], (uint32_t)slots[0], (NSUInteger)(slots[0] >> 32));
    else rec_table_addr_stride_n(g_vt, gpu, slots, n);
}
static uint64_t feo_fetch_constants(void) { return vertex_constants().gpuAddress; }
typedef struct {
    const feo_fetch_cache *cache; typeof(g_vbm[0]) *memo;
    const NVNbufferRange *buffers; const vs_st *streams;
    const uint64_t *need; const uint32_t *need_mask, *unaligned;
    uint32_t *prefix_mask; uint64_t *prefix, *clean; uint32_t *dirty;
    uint64_t *zero_gpu, *resolve, *reuse, *set, *skip, *table;
    uint32_t *strides, *valid, *stride_valid;
    typeof(vbuf_unaligned) *copy; typeof(mtl_gpu_addr) *address;
    typeof(pc_get) *page; typeof(mtl_pool_span) *span; typeof(vbuf_draw_bytes) *bytes;
    typeof(feo_fetch_prefix) *note;
    typeof(enc_r_vbuf_vb_s) *bind; typeof(enc_r_vbuf_vb) *zero;
    typeof(feo_fetch_commit) *commit; typeof(feo_fetch_constants) *constants; typeof(za_check) *check;
} feo_fetch_state;
static const feo_fetch_state feo_fetch = {
    &feo_tlb, g_vbm, S.vbuf, S.stream, g_vbuf_need, &g_vbuf_need_mask, &g_vbuf_unaligned_mask,
    &g_vbuf_prefix_mask, g_vbuf_prefix_bytes, &g_vbuf_clean_pgen, &g_vbuf_dirty, &g_vbuf_zero_gpu,
    &g_vbuf_resolve, &g_vbuf_reuse, &g_vbuf_set, &g_vbuf_skip,
    g_vt_addr, g_vt_stride, &g_vt_valid, &g_vt_stride_valid,
    vbuf_unaligned, mtl_gpu_addr, pc_get, mtl_pool_span, vbuf_draw_bytes, feo_fetch_prefix,
    enc_r_vbuf_vb_s, enc_r_vbuf_vb, feo_fetch_commit, feo_fetch_constants, za_check
};
extern int feo_fetch_bind(const feo_fetch_state *, void *, const nvn_refl *, unsigned, uint64_t, int,
    const p_draw *, const p_draw_idx *, uint32_t, int);
static int bind_vbufs_ex(__unsafe_unretained id<MTL4RenderCommandEncoder> en, const nvn_refl *rf,
    unsigned used, uint64_t gen, int rng, const p_draw *dw, const p_draw_idx *di, uint32_t bias) {
    return feo_fetch_bind(&feo_fetch, (__bridge void *)en, rf, used, gen, rng, dw, di, bias, rec_on() != 0);
}
"#,
    )?;
    splice(
        src,
        "static void pull_layout_fill(pull_layout *Lp,",
        "static void pull_bind(__unsafe_unretained id<MTL4RenderCommandEncoder> en,",
        r#"typedef struct { uint32_t low[16], nonzero, invalid; } feo_pull_plan;
extern void feo_fetch_pull(const feo_fetch_state *, pull_stream *, const nvn_refl *, unsigned, uint64_t,
    int, const p_draw *, const p_draw_idx *, feo_pull_plan *);
static void pull_layout_fill(pull_layout *Lp, const nvn_refl *rf, const p_draw *dw, const p_draw_idx *di) {
    uint64_t gen = pool_gen_cur();
    int rng = pc_tp() == g_pc_rep_tp;
    unsigned want = rf ? vs_streams(rf) : 0xffffu;
    feo_pull_plan plan;
    feo_fetch_pull(&feo_fetch, Lp->s, rf, want, gen, rng, dw, di, &plan);
    int can_cache = !plan.invalid && pc_tp() == g_pc_rep_tp;
    static feo_pull_cache cache;
    feo_vertex_pull(&feo_vertex, can_cache ? &cache : NULL, can_cache ? g_vattr_gen : 0,
        plan.nonzero, want, plan.low, Lp->attr, feo_pull_missing);
}
"#,
    )
}
