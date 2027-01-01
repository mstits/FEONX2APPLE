//! CPU vertex fetch, descriptor format selection and pull-layout packing.
//! Keep residency queries, Metal object lifetimes and the renderer's
//! per-thread generation guards on the driver side.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int vattr_bytes(",
        "static const nvn_refl *g_vss_rf;",
        r#"typedef struct {
    const va_st *attr;
    const int *nattr;
    const vs_st *stream;
    const NVNbufferRange *vbuf;
    const p_prim_restart *restart;
} feo_vertex_state;
_Static_assert(sizeof(feo_vertex_state) == 40 && sizeof(va_st) == 4 && sizeof(vs_st) == 8 &&
    sizeof(NVNbufferRange) == 16 && sizeof(p_prim_restart) == 8 && sizeof(p_draw) == 48 &&
    sizeof(p_draw_idx) == 56 && sizeof(((nvn_refl *)0)->v[0]) == 6 &&
    NVN_CT_FLOAT == 0 && NVN_CT_UINT == 1 && NVN_CT_INT == 2, "Unexpected vertex input ABI");
static const feo_vertex_state feo_vertex = { S.attr, &S.nattr, S.stream, S.vbuf, &S.restart };
extern int vattr_bytes(int);
extern int feo_vertex_last(const feo_vertex_state *, int, const p_draw *, const p_draw_idx *, uint64_t *);
extern unsigned feo_vertex_used(const feo_vertex_state *, const void *, int);
extern unsigned feo_vertex_need(const feo_vertex_state *, const void *, int, const p_draw *, const p_draw_idx *, uint64_t *, unsigned *);
extern unsigned feo_vertex_bias(const feo_vertex_state *, const void *, int, unsigned);
static int vstream_last(int st, const p_draw *dw, const p_draw_idx *di, uint64_t *last) {
    return feo_vertex_last(&feo_vertex, st, dw, di, last);
}
static unsigned g_vbuf_need_mask;
static unsigned vbuf_need(const nvn_refl *rf, const p_draw *dw, const p_draw_idx *di) {
    return feo_vertex_need(&feo_vertex, rf ? rf->v : NULL, rf ? rf->nv : 0, dw, di, g_vbuf_need, &g_vbuf_need_mask);
}
"#,
    )?;
    splice(
        src,
        "    unsigned m = 0;\n    for (int v = 0; rf && v < rf->nv; v++) { int a = rf->v[v].nvn;",
        "    if (pc_tp() == g_pc_rep_tp) { g_vss_rf",
        "    unsigned m = rf ? feo_vertex_used(&feo_vertex, rf->v, rf->nv) : 0;\n",
    )?;
    splice(
        src,
        "static unsigned vbuf_can_bias(",
        "    void *buffer;\n    uint64_t offset, gpu;",
        r#"static unsigned vbuf_can_bias(const nvn_refl *rf, unsigned stream) {
    unsigned rem = feo_vertex_bias(&feo_vertex, rf->v, rf->nv, stream);
    if (!rem) return 0;
    uint64_t addr = S.vbuf[stream].address, size = S.vbuf[stream].size;
"#,
    )?;
    splice(
        src,
        "// A failed full-stream lookup can recover a prefix",
        "// A vertex stream can bind from an offset inside a memory pool",
        r#"extern uint64_t feo_vertex_draw_bytes(const feo_vertex_state *, int, const void *, int,
    const p_draw *, const p_draw_idx *, const uint8_t *(*)(const p_draw_idx *),
    void (*)(const void *, int, int32_t, uint32_t *, uint32_t *));
static uint64_t vbuf_draw_bytes(int st, const nvn_refl *rf, const p_draw *dw, const p_draw_idx *di) {
    return feo_vertex_draw_bytes(&feo_vertex, st, rf ? rf->v : NULL, rf ? rf->nv : 0, dw, di, index_cpu_view, ix_minmax);
}
"#,
    )?;
    splice(
        src,
        "static void pull_layout_fill(",
        "    memset(Lp->s, 0, sizeof Lp->s);",
        r#"typedef struct {
    struct { uint64_t vgen; uint32_t nz, want, attr[32]; } slots[4];
    uint32_t next;
} feo_pull_cache;
_Static_assert(sizeof(feo_pull_cache) == 584, "Unexpected vertex pull cache ABI");
extern void feo_vertex_pull(const feo_vertex_state *, feo_pull_cache *, uint64_t,
    uint32_t, uint32_t, const uint32_t *, uint32_t *, void (*)(unsigned, uint64_t));
static void feo_pull_missing(unsigned stream, uint64_t address) {
    RED_ONCE(159, "vertex stream %d's buffer %#llx is in no memory pool; its attributes read zeros", (int)stream, (unsigned long long)address);
}
static void pull_layout_fill(pull_layout *Lp, const nvn_refl *rf, const p_draw *dw, const p_draw_idx *di) {
"#,
    )?;
    splice(
        src,
        "    static struct { uint64_t vgen; uint32_t nz, want;",
        "static void pull_bind(",
        r#"    static feo_pull_cache cache;
    feo_vertex_pull(&feo_vertex, can_cache ? &cache : NULL, can_cache ? g_vattr_gen : 0,
        nz_mask, want, lo, Lp->attr, feo_pull_missing);
}
"#,
    )?;
    splice(
        src,
        "static int vconv_i2f(",
        "// Shadow inputs instead of the conversion",
        r#"enum { VCONV_SLOT0 = 1, VCONV_MAX = 12 };
_Static_assert(sizeof(MTLVertexFormat) == 8 && MTLVertexFormatFloat4 == 31 &&
    MTLVertexFormatFloatRG11B10 == 54 && NVN_FORMAT_RGB10A2UI == 0x3e, "Unexpected vertex format ABI");
extern MTLVertexFormat vfmt(int);
extern MTLVertexFormat feo_vertex_format(MTLVertexFormat, int, int, int *);
extern int vconv_i2f(int, int *, int *);
extern int vconv_int(int, int *, int *);
extern int vconv_ncomp(int);
extern int vconv_size(int);
extern void vconv_elem(int, const uint8_t *, float *);
extern void vconv_fill(int, uint64_t, uint32_t, uint64_t, float *);
static MTLVertexFormat vfmt_for_ct(MTLVertexFormat f, int ct, int nvn_fmt) {
    int warning = 0;
    MTLVertexFormat result = feo_vertex_format(f, ct, nvn_fmt, &warning);
    if (warning == 91) RED_ONCE(91, "vertex attribute format %#x feeds a %s input: Metal does not allow it and the conversion slots are full; the raw bytes are read with the integer format of the same layout (the bit pattern differs from Maxwell's converted one)", nvn_fmt, ct == NVN_CT_UINT ? "uint" : "int");
    if (warning == 66) RED_ONCE(66, "vertex attribute format %#x does not match shader input type %s; the bit pattern is not preserved (original format kept)", nvn_fmt, ct == NVN_CT_UINT ? "uint" : ct == NVN_CT_INT ? "int" : "float");
    return result;
}
"#,
    )?;
    splice(
        src,
        "static int vin_ct(",
        "// Shared descriptor / draw routing:",
        r#"extern int feo_vertex_class(const void *, int, int);
extern int feo_vertex_convert(const void *, int, int);
static int vin_ct(const nvn_refl *rf, int v, int f, int on) {
    return feo_vertex_class(&rf->v[v], f, on);
}
"#,
    )?;
    splice(
        src,
        "static int vconv_wanted(",
        "// Whether the pipeline for key k draws",
        r#"static int vconv_wanted(const nvn_refl *rf, int v, const pso_key *k, int on) {
    return feo_vertex_convert(&rf->v[v], vin_fmt(k, rf->v[v].nvn), on);
}
"#,
    )?;
    splice(
        src,
        "// nv elements from src (stride bytes apart)",
        "// Draw-range CPU vertex conversion",
        "",
    )?;
    splice(
        src,
        "static void vk_gpu_write(uint64_t dst, uint64_t n) {",
        "    if (nvn_sparse_gen() || pend_hits(src, sn)",
        r#"_Static_assert(sizeof(vk_key) == 56 && sizeof(vk_ent) == 192 && __builtin_offsetof(vk_ent, lo) == 80 &&
    __builtin_offsetof(vk_ent, span) == 160 && __builtin_offsetof(vk_ent, strikes) == 184, "Unexpected vertex cache ABI");
extern void feo_vertex_invalidate(vk_ent *const *, int, const uint64_t *, const uint64_t *, int, void (*)(vk_ent *, int, int));
extern void feo_vertex_sweep(nvn_hmap *, uint64_t, void (*)(void *));
extern int vk_edges_same(const vk_ent *);
extern vk_ent *feo_vertex_keep(nvn_hmap *, const vk_key *, uint64_t, uint64_t, uint64_t, int, uint64_t *, uint64_t *, void (*)(vk_ent *, int, int));
static void vk_gpu_write_ranges(const uint64_t *los, const uint64_t *his, int nr) {
    if (g_vk_n && nr > 0 && his[nr - 1] > g_vk_lo && los[0] < g_vk_hi)
        feo_vertex_invalidate(g_vk_list, g_vk_n, los, his, nr, vk_drop);
}
static void vk_gpu_write(uint64_t dst, uint64_t n) {
    if (!g_vk_n) return;
    if (!n) { while (g_vk_n) vk_drop(g_vk_list[0], 1, 2); return; }
    uint64_t end = dst + n;
    if (end >= dst) vk_gpu_write_ranges(&dst, &end, 1);
}
static void vk_free(void *v) { vk_drop(v, 0, 3); free(v); }
static void vk_sweep(void) {
    if (g_sub_serial - g_vk_swept < 64) return;
    g_vk_swept = g_sub_serial;
    feo_vertex_sweep(&g_vk, g_sub_serial, vk_free);
}
static uint64_t vk_get(const vk_key *k, uint64_t src, uint64_t es) {
    int mn = vk_min();
    if (!mn || k->nt < (uint64_t)mn || !k->nv || !k->stride) return 0;
    uint64_t sn = (k->nv - 1) * k->stride + es, bytes = k->nt * 16, gpu = 0;
    vk_ent *e = feo_vertex_keep(&g_vk, k, src, sn, g_sub_serial, g_vk_n >= VK_MAX || g_vk_bytes + bytes > VK_BYTES,
        &g_vk_reused, &gpu, vk_drop);
    if (!e) return gpu;
"#,
    )?;
    splice(
        src,
        "static MTLVertexFormat vfmt(int f) {",
        "static MTLBlendFactor bfac(",
        "",
    )
}
