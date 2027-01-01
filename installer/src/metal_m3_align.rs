// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Alignment and index visibility share the submitter's write history.
//! Keep the replay-thread fast-path guards at their inlined call sites.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static uint64_t vbuf_unaligned(uint64_t addr,",
        "typedef struct {\n    const va_st *attr;",
        r#"extern uint64_t vbuf_unaligned(uint64_t, uint64_t, uint64_t, int);
"#,
    )?;
    splice(
        src,
        "// Move the low address bits (1..3 bytes) from the base",
        "static inline __attribute__((always_inline)) uint32_t vbuf_prepare_draw_ex(",
        r#"_Static_assert(sizeof(vbuf_copy) == 32 && VBUF_COPY_MAX == (64u << 20) &&
    sizeof(arena_at) == 24 && offsetof(p_draw_idx, ibuf) == 24 &&
    offsetof(p_draw_idx, mdi_cnt) == 40, "Rust vertex snapshot ABI");
static const uint8_t *feo_align_contents(void *buffer) { return [(__bridge id<MTLBuffer>)buffer contents]; }
static arena_at feo_align_allocate(size_t len, void **out) {
    __unsafe_unretained id<MTLBuffer> buffer;
    arena_at at = arena_take_u(len, &buffer);
    *out = (__bridge void *)buffer;
    return at;
}
static uint64_t g_align_generations[3];
const struct {
    nvn_hmap *map; uint64_t *epoch, *writes; uint32_t *storage;
    int *pending, *overflow, *storage_over, *reports;
    uint64_t *virtual_fence, *overflow_fence; _Atomic uint64_t *done, *fence;
    uint64_t *copies, *bytes, *submission, *generations;
    uint32_t *mask, *unaligned; uint64_t *needs; const feo_vertex_state *state;
    int *alias; _Atomic int *red;
    typeof(pend_last) *last; typeof(sbw_hits) *storage_hits;
    typeof(hw_sub_hits) *sub_hits; typeof(hw_live) *live; typeof(gw_live) *gpu_live;
    typeof(drw_valid) *drained; typeof(drw_hits_backing) *written;
    typeof(feo_align_contents) *contents; typeof(feo_align_allocate) *allocate;
    typeof(blit) *encoder; typeof(enc_b_copy_buffer) *copy;
    typeof(pool_gen_cur) *pool_gen; typeof(vs_streams) *used;
    typeof(vstream_cd_mask) *constant_mask; typeof(vbuf_need) *need;
} feo_align = {
    &g_vbuf_unaligned, &g_wr_epoch, &g_vbuf_write_epoch, &g_sbw_gen,
    &g_npend, &g_pend_over, &g_sbw_over, &g_nhw_sub,
    &g_hw_virtual_fence, &g_hw_overflow_fence, &g_done, &g_fence,
    &g_vbuf_copies, &g_vbuf_copy_bytes, &g_sub_serial, g_align_generations,
    &g_vbuf_need_mask, &g_vbuf_unaligned_mask, g_vbuf_need, &feo_vertex,
    &g_blit_alias, g_red_once, pend_last, sbw_hits, hw_sub_hits, hw_live, gw_live,
    drw_valid, drw_hits_backing, feo_align_contents, feo_align_allocate, blit,
    enc_b_copy_buffer, pool_gen_cur, vs_streams, vstream_cd_mask, vbuf_need
};
extern uint32_t feo_align_prepare(const nvn_refl *, const void *, int, const p_draw *, const p_draw_idx *, int, int, int);
static uint32_t vbuf_prepare_slow(const nvn_refl *rf, const p_draw *dw, const p_draw_idx *di, int pull, int allow_bias) {
    return feo_align_prepare(rf, rf ? rf->v : NULL, rf ? rf->nv : 0, dw, di, pull, allow_bias, pc_tp() == g_pc_rep_tp);
}
"#,
    )?;
    splice(
        src,
        "static int index_report_pending(uint64_t lo, uint64_t n) {",
        "static const uint8_t *index_cpu_view(const p_draw_idx *di) {",
        "extern int index_report_pending(uint64_t, uint64_t);\nextern int index_reports_pending(uint64_t, uint64_t);\nextern const uint8_t *index_cpu_view_(const p_draw_idx *, int);\n",
    )
}
