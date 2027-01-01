// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Bridge the serialized replay driver to the Rust index and face encoders.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "void feo_ix_encode(const feo_ix_encoder *",
        "void feo_ix_expanded(",
        "",
    )?;
    splice(
        src,
        "static void ixc_run(const p_draw *dw,",
        "// ---------- 8-bit indices written",
        "extern void ixc_run(const p_draw *, const p_draw_idx *);\n",
    )?;
    splice(
        src,
        "static void wide_run(const p_draw_idx *di) {",
        "// ---------- Direct triangle lists",
        "extern void wide_run(const p_draw_idx *);\n",
    )?;
    splice(
        src,
        "static const trst_ent *trst_run(const p_draw_idx *di) {",
        "// Diagnostic DM_NVN_UBP_CHECK",
        COMPUTE,
    )?;
    splice(
        src,
        "static void mdi_wait(void);",
        "\n",
        "extern void mdi_wait(void);",
    )?;
    splice(
        src,
        "static void mdi_wait(void) {",
        "// ---------- Indirect-count multi-draws masked",
        DRAWS,
    )?;
    splice(
        src,
        "static int sib_pages_for(uint64_t addr,",
        "typedef struct { __strong id<MTLBuffer> ib, jobs, curs;",
        PAGES,
    )?;
    splice(
        src,
        "static void fsp_encode(id<MTLRenderCommandEncoder> encoder,",
        "// Face-split draws merged by level",
        FACES,
    )?;
    Ok(())
}

const DRAWS: &str = r#"static void feo_replay_wait_note(int event, uint64_t a, uint32_t n, uint32_t first) {
    switch (event) {
    case 0: RED_ONCE(97, "indirect-count multi-draw: the GPU did not finish within 10 s; the count is read anyway"); break;
    case 1: MLOG("indirect-count multi-draw: first wait for the GPU-written count at frame %llu pass %llu", (unsigned long long)atomic_load(&g_cur_frame), g_stat_pass); break;
    case 2: RED_ONCE(98, "indirect-count multi-draw: the count at %#llx is in an unmapped page of a sparse pool, nothing drawn", (unsigned long long)a); break;
    case 3: MLOG("indirect indexed draw on chunked large pool: resolved extent from indirect record (%u indices, first %u, %u-byte) without promoting whole pool", n, first, (unsigned)a); break;
    }
}
extern int feo_ix_resolve(const p_draw_idx *, p_draw_idx *, uint32_t *);
const struct {
    uint64_t *waits, *epoch, *sub, *addr, *writer;
    uint32_t *count;
    const uint64_t *writes, *serial, *vbuf;
    typeof(&gpu_read_wait) wait;
    typeof(&sub_haz_span) span;
    typeof(&feo_replay_wait_note) note;
    typeof(&feo_ix_resolve) resolve;
    int site; unsigned read;
} feo_replay_mdi = { &g_mdi_waits, &g_mdi_epoch, &g_mdi_sub, &g_mdi_addr, &g_mdi_wr, &g_mdi_count,
    &g_wr_epoch, &g_sub_serial, &g_vbuf_write_epoch, gpu_read_wait, sub_haz_span, feo_replay_wait_note, feo_ix_resolve, WS_MDI, SUB_HAZ_BUF_READ };
_Static_assert(sizeof(feo_replay_mdi) == 112 && __builtin_offsetof(p_draw_idx, mdi_i) == 48, "multi-draw replay ABI");
extern uint32_t mdi_count(uint64_t);
extern int mdi_live(uint64_t, int);
extern int big_ind_resolve(const p_draw_idx *, p_draw_idx *);
"#;

const PAGES: &str = r#"static void feo_replay_pages_failed(uint64_t n) { MDIE("sparse index page table of %llu pages", (unsigned long long)n); }
const struct {
    typeof(*g_sib_maps) *maps;
    id<MTLDevice> __strong *device;
    typeof(&feo_m1_resident) add;
    typeof(&res_commit) commit;
    typeof(&defer_obj_release) retire;
    typeof(&feo_replay_pages_failed) failed;
} feo_replay_pages = {g_sib_maps, &g_dev, feo_m1_resident, res_commit, defer_obj_release, feo_replay_pages_failed};
_Static_assert(SIB_MAPS == 16 && sizeof(*g_sib_maps) == 48 && sizeof(feo_replay_pages) == 48 &&
    MTLResourceStorageModeShared == 0, "sparse index replay ABI");
extern int sib_pages_for(uint64_t, uint64_t *, uint32_t *, uint32_t *);
"#;

// ARC owns block captures until the GPU completes. The arena callback
// returns a +1 buffer, balanced at the end of the batch.
const COMPUTE: &str = r#"static arena_at feo_replay_arena(size_t n, void **out) {
    id<MTLBuffer> b;
    arena_at a = arena_take(n, &b);
    *out = (__bridge_retained void *)b;
    return a;
}
static void feo_replay_debug(const ixc_ent *e, id<MTLBuffer> keep, size_t off) {
    const uint32_t *src = (const uint32_t *)(uintptr_t)e->ind, *arg = (const uint32_t *)((const uint8_t *)keep.contents + off);
    int prim = e->prim, it = e->itype;
    unsigned long long fr = atomic_load(&g_cur_frame), pass = g_stat_pass, splits = g_ixc_splits;
    [g_commit_blocks addObject:^{ (void)keep; MLOG("indirect draw conversion frame %llu pass %llu: primitive %d index type %d record %u,%u,%u,%u → arguments %u,%u,%u,%d,%u (splits so far %llu)", fr, pass, prim, it, src[0], src[1], src[2], src[3], arg[0], arg[1], arg[2], (int)arg[3], arg[4], splits); }];
}
static void feo_replay_error(const char *what, NSError *e, const char *fallback) {
    MLOG("[RED] %s: cannot create the compute pipeline %s%s", what, e.localizedDescription.UTF8String, fallback);
}
static void feo_replay_split(const char *what, const char *fn) {
    PD("M %llu %s: render pass split here", g_stat_pass, what);
    rp_end_at(fn, __LINE__);
}
static void feo_replay_compact(const trst_ent *first, int n) {
    PD("T %llu restart compact ib=%#llx count=%d jobs=%d", g_stat_pass, (unsigned long long)first->ibuf, first->count, n);
}
static void feo_replay_first(const char *what, int n, const char *reason) {
    MLOG("%s: first time, %d draws (%s)", what, n, reason);
}
static void feo_replay_totals(const char *what, uint64_t runs, uint64_t draws, uint64_t splits, int has_draws) {
    if (has_draws) MLOG("%s: %llu times, %llu draws, render pass split %llu times", what, (unsigned long long)runs, (unsigned long long)draws, (unsigned long long)splits);
    else MLOG("%s: %llu times, render pass split %llu times", what, (unsigned long long)runs, (unsigned long long)splits);
}
typedef struct {
    void *entries; int *count;
    uint64_t *epoch, *sub, *writer, *runs, *draws, *splits;
} feo_replay_batch;
const struct {
    feo_replay_batch indirect, wide, restart;
    id<MTL4RenderCommandEncoder> __strong *render;
    id<MTL4ArgumentTable> __strong *table;
    id<MTLDevice> __strong *device;
    const uint64_t *vbuf, *writes, *serial;
    const _Atomic unsigned *chunked;
    int *blit_ct;
    typeof(&host_lib) library;
    typeof(&feo_m1_record) record;
    typeof(&enc_c_begin) begin;
    typeof(&enc_c_end) end;
    typeof(&dispatch_enc) dispatch;
    typeof(&at_addr) bind;
    typeof(&enc_close_blit) close;
    typeof(&args_dirty_all) dirty;
    typeof(&feo_replay_arena) arena;
    typeof(&feo_replay_debug) debug;
    typeof(&feo_replay_error) error;
    typeof(&feo_replay_split) split;
    typeof(&feo_replay_compact) compact;
    typeof(&feo_replay_first) first;
    typeof(&feo_replay_totals) totals;
} feo_replay_compute = {
    {g_ixc, &g_ixc_n, &g_ixc_epoch, &g_ixc_sub, &g_ixc_wr, &g_ixc_runs, NULL, &g_ixc_splits},
    {g_wide, &g_wide_n, &g_wide_epoch, &g_wide_sub, &g_wide_wr, &g_wide_runs, &g_wide_draws, &g_wide_splits},
    {&restart_cache, &g_trst_n, NULL, NULL, &g_trst_wr, &g_trst_runs, &g_trst_draws, &g_trst_splits},
    &g_enc, &g_ct, &g_dev, &g_vbuf_write_epoch, &g_wr_epoch, &g_sub_serial, &g_big_chunked_n, &g_blit_ct,
    host_lib, feo_m1_record, enc_c_begin, enc_c_end, dispatch_enc, at_addr, enc_close_blit, args_dirty_all,
    feo_replay_arena, feo_replay_debug, feo_replay_error, feo_replay_split, feo_replay_compact, feo_replay_first, feo_replay_totals
};
_Static_assert(sizeof(feo_replay_compute) == 376 && sizeof(feo_ix_encoder) == 32 && sizeof(MTLSize) == 24, "index compute replay ABI");
extern const trst_ent *trst_run(const p_draw_idx *);
extern void trst_prescan(void);
"#;

const FACES: &str = r#"static void feo_replay_face_error(int index) {
    if (index) { RED_ONCE(22, "index buffer is in no memory pool"); }
    else { RED_ONCE(35, "visibility slots exhausted"); }
}
const struct {
    const int *count, *physical; const uint8_t *layers;
    typeof(&g_fsp_ps) pipelines; typeof(&g_enc_pso) current;
    typeof(&g_fsp_map) basic; typeof(&g_fsm_map) merged;
    const int *counting, *need, *attached; int *vis;
    uint32_t *used; int *slot; uint64_t *pass; const uint64_t *serial;
    typeof(&g_vis) buffer; vis_slot **slots; int *len, *cap;
    typeof(&wide_wanted) wants; typeof(&wide_find) find; typeof(&feo_replay_face_error) error;
} feo_replay_faces = {
    &g_rp.fsp_n, &g_rp.fsp_phys, g_rp.fsp_layer, &g_fsp_ps, &g_enc_pso, &g_fsp_map, &g_fsm_map,
    &g_vis_counting, &g_vis_need, &g_rp.has_vis, &g_rp.vis, &g_vis_n, &g_vis_cur, &g_vis_cur_pass,
    &g_pass.serial, &g_vis, &g_vs, &g_nvs, &g_vscap, wide_wanted, wide_find, feo_replay_face_error
};
_Static_assert(sizeof(feo_replay_faces) == 176 && sizeof(vis_slot) == 16 &&
    MTLVisibilityResultModeCounting == 2 && MTLVisibilityResultModeDisabled == 0 && MTLIndexTypeUInt16 == 0 &&
    MTLIndexTypeUInt32 == 1 && sizeof(MTLVertexAmplificationViewMapping) == 8, "face encoding ABI");
extern void fsp_encode(id<MTLRenderCommandEncoder>, MTLPrimitiveType, const p_draw *, const p_draw_idx *);
"#;
