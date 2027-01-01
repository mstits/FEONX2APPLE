//! Share the live replay tables with the Rust binding kernels. Pass dump
//! logging and deferred handle refresh still run before the slot updates.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static inline void args_dirty_ubo(int st)",
        "static inline void args_dirty_as(int st)",
        "",
    )?;
    splice(
        src,
        "// A deferred inline update changes what the draws after it read",
        "// NVN permits byte-aligned vertex streams;",
        r#"typedef struct {
    uint64_t *seq, *gen, *bind_gen, *nonbuffer_gen, *deferred_gen, *size_gen;
    uint16_t *bound;
    struct { p_bind_buf (*values)[16]; uint64_t *stage, (*slot)[16]; } uniforms, storage;
    struct { uint64_t (*values)[NTEX], *stage, (*slot)[NTEX]; } textures;
    struct { uint64_t (*values)[128], *stage, (*slot)[128]; } samplers;
    const int *deferred, *has_alias;
    const uint64_t *sparse_gen, *env_lo, *env_hi;
    NVNbufferRange *vertex;
    uint32_t *vertex_dirty, *unaligned;
    uint16_t *clean;
    const uint64_t *vertex_ver, *deferred_ver;
} feo_bindings;
_Static_assert(NVN_RESOURCE_STAGES == 7 && NTEX == 256 &&
    sizeof(p_bind_buf) == 24 && __builtin_offsetof(p_bind_buf, addr) == 8 &&
    sizeof(NVNbufferRange) == 16 && __builtin_offsetof(NVNbufferRange, size) == 8 &&
    sizeof(feo_bindings) == 240 && __builtin_offsetof(feo_bindings, vertex) == 192 &&
    __builtin_offsetof(feo_bindings, uniforms) == 56 &&
    __builtin_offsetof(feo_bindings, deferred) == 152, "Unexpected Metal binding ABI");

// S and the generation counters keep their addresses across queue restores.
static feo_bindings g_bindings = {
    &g_args_seq, g_args_gen, g_args_bind_gen, g_args_ngen, g_args_ubd_ugen, g_cbsize_gen,
    S.ubo_set,
    {S.ubo, g_args_ugen, g_ubo_sgen},
    {S.ssbo, g_ssbo_gen, g_ssbo_sgen},
    {S.tex, g_tex_gen, g_tex_sgen},
    {S.samp, g_samp_gen, g_samp_sgen},
    &g_nubd, &g_ubd_has_alias, &g_ubd_sparse_gen, &g_ubd_env_lo, &g_ubd_env_hi,
    S.vbuf, &g_vbuf_dirty, &g_vbuf_unaligned_mask, &g_vbuf_ubd_clean, &g_vbuf_ubd_ver, &g_ubd_ver
};

extern void feo_bind_vertex(feo_bindings *, unsigned, int, const NVNbufferRange *, int batch);
extern int feo_bind_dirty(feo_bindings *, uint64_t, uint64_t);
extern void feo_bind_dirty_ranges(feo_bindings *, const uint64_t *, const uint64_t *, int);
extern void feo_bind_ubo(feo_bindings *, int, int, uint64_t, uint64_t);
extern void feo_bind_ssbo(feo_bindings *, int, int, uint64_t, uint64_t);
extern void feo_bind_handles(feo_bindings *, int, int, int, const uint64_t *, int sampler);

static int ubd_dirty(uint64_t lo, uint64_t hi) {
    return feo_bind_dirty(&g_bindings, lo, hi);
}
static void ubd_dirty_ranges(const uint64_t *los, const uint64_t *his, int nr) {
    feo_bind_dirty_ranges(&g_bindings, los, his, nr);
}
"#,
    )?;
    splice(
        src,
        "static inline void state_vbuf_range(unsigned slot, NVNbufferRange range) {",
        "static inline void state_bind_vbuf1(",
        r#"static inline void state_vbuf_range(unsigned slot, NVNbufferRange range) {
    feo_bind_vertex(&g_bindings, slot, 1, &range, 0);
}
"#,
    )?;
    splice(
        src,
        "        case OP_BIND_VBUF: { p_bind_vbuf tmp;",
        "        case OP_BIND_UBO_SMALL: state_bind_ubo_small",
        r#"        case OP_BIND_VBUF: {
            const p_bind_vbuf *b = a;
            feo_bind_vertex(&g_bindings, (unsigned)b->first, b->n, b->r, 1);
            break; }
"#,
    )?;
    splice(
        src,
        "static inline void state_bind_ubo_small(const void *a) {",
        "static inline void state_bind_tex1(const void *a) {",
        r#"static inline void state_bind_ubo_small(const void *a) {
    const p_bind_ubo_small *b = a;
    feo_bind_ubo(&g_bindings, b->stage, b->index, b->addr, b->size);
}
static inline void state_bind_ubo(const void *a) {
    const p_bind_buf *b = a;
    feo_bind_ubo(&g_bindings, b->stage, b->index, b->addr, b->size);
}
static inline void state_bind_ssbo(const void *a) {
    const p_bind_buf *b = a;
    feo_bind_ssbo(&g_bindings, b->stage, b->index, b->addr, b->size);
}
"#,
    )?;
    splice(
        src,
        "    if ((unsigned)b->stage < NVN_RESOURCE_STAGES && (unsigned)b->slot < NTEX && S.tex[",
        "static inline void state_bind_program(const void *a) {",
        "    feo_bind_handles(&g_bindings, b->stage, b->slot, 1, &h, 0);\n}\n",
    )?;
    for (slots, sampler, end) in [
        ("NTEX", 0, "        case OP_BIND_SAMP: {"),
        ("128", 1, "        case OP_BIND_IMG: {"),
    ] {
        splice(
            src,
            &format!(
                "            if (resource_range_fits(b->stage, b->first, b->n, {slots}) && memcmp("
            ),
            end,
            &format!(
                "            feo_bind_handles(&g_bindings, b->stage, b->first, b->n, b->h, {sampler}); break; }}\n"
            ),
        )?;
    }
    Ok(())
}
