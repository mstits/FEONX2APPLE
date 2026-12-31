//! Keep tag lifetime, sparse translation, output ownership and teardown in
//! the renderer. Its replay thread lends the active tables to Rust.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int mdx_rng_cmp(",
        "static inline void mdx_rng_reset(",
        r#"_Static_assert(sizeof(mdx_rng) == 16 && MDX_SLOTS == 65536 &&
    sizeof(mdx_ent) == 72 && __builtin_offsetof(mdx_ent, words) == 56 &&
    sizeof(mdx_c0_ent) == 48 && __builtin_offsetof(mdx_c0_ent, tag) == 24 &&
    sizeof(mdxr_ent) == 96 && __builtin_offsetof(mdxr_ent, stride) == 72 &&
    __builtin_offsetof(mdxr_ent, use_icb) == 90, "Unexpected indirect draw table ABI");
extern int feo_mdx_rng_add(mdx_rng **, int *, int *, uint64_t *, uint64_t *, uint64_t, uint64_t,
    void *(*)(void *, size_t, const char *));
extern int feo_mdx_rng_finish(mdx_rng *, int);
extern int feo_mdx_rng_hits(const mdx_rng *, int, uint64_t, uint64_t);
extern const mdxr_ent *feo_mdxr_find(const mdxr_ent *, int, uint64_t, uint64_t, uint64_t, int64_t,
    uint32_t, uint32_t, uint64_t, uint8_t, uint8_t, uint8_t);
extern size_t feo_mdx_slot_ib(const mdx_ent *, uint64_t, uint64_t, uint64_t, uint32_t, uint32_t, uint64_t, uint8_t);
extern size_t feo_mdx_c0_slot(const mdx_c0_ent *, uint64_t, uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "    if (!blo || bytes > UINT64_MAX - blo) { g_mdx_unknown",
        "static inline int mdx_rng_hits(",
        r#"    g_mdx_unknown = feo_mdx_rng_add(&g_mdx_rng, &g_mdx_rng_n, &g_mdx_rng_cap,
        &g_mdx_lo, &g_mdx_hi, blo, bytes, realloc_or_die);
}
static void mdx_rng_finish(void) {
    if (!g_mdx_unknown) g_mdx_rng_n = feo_mdx_rng_finish(g_mdx_rng, g_mdx_rng_n);
}
"#,
    )?;
    splice(
        src,
        "    int lo = 0, hi = g_mdx_rng_n;",
        "static void mdx_note_update(",
        "    return feo_mdx_rng_hits(g_mdx_rng, g_mdx_rng_n, blo, bhi);\n}\n",
    )?;
    splice(
        src,
        "static int mdx_multi_span(",
        "static int mdx_wanted_multi(",
        "extern int mdx_multi_span(uint64_t, int64_t, uint32_t, uint64_t, uint64_t *, uint64_t *);\n",
    )?;
    splice(
        src,
        "    for (int i = 0; i < g_mdxr_n; i++) {\n        const mdxr_ent *e",
        "static int mdxr_find_sib(",
        r#"    const mdxr_ent *e = feo_mdxr_find(g_mdxr, g_mdxr_n, g_mdx_tag,
        ind, cnt, stride, max_n, words, ibuf, itype, prim, use_icb);
    if (!e) return 0;
    if (out) *out = e->out;
    if (ib_gpu) *ib_gpu = e->ib_gpu;
    if (ib_len) *ib_len = e->ib_len;
    if (icb_out) *icb_out = e->icb;
    if (range_gpu_out) *range_gpu_out = e->icb_range_gpu;
    return 1;
}
"#,
    )?;
    splice(
        src,
        "    uint64_t key_ib = ibuf ?",
        "static mdx_ent *mdx_slot(",
        "    return &g_mdx[feo_mdx_slot_ib(g_mdx, g_mdx_tag, ind, cnt, words, i, ibuf, itype)];\n}\n",
    )?;
    splice(
        src,
        "static uint64_t mdx_site(",
        "static int mdx_find_c0(",
        r#"extern uint64_t mdx_site(const uint8_t *, const uint8_t *const *, int);
static mdx_c0_ent *mdx_c0_slot(uint64_t ind, uint64_t site) {
    return &g_mdx_c0[feo_mdx_c0_slot(g_mdx_c0, g_mdx_tag, ind, site)];
}
"#,
    )
}
