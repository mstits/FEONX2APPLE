// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The serialized replay thread lends its tag tables, current command and
//! encoder to Rust. ARC retains pipelines, the argument table and buffers.
use super::splice;
use anyhow::Result;

const RINGS: &str = r#"_Static_assert(SIB_SLOTS == 8 && ICB_SLOTS == 8 && ICB_CAP_MAX == 262144 &&
    sizeof(sib_slot) == 40 && offsetof(sib_slot, in_use) == 32 &&
    sizeof(icb_slot) == 32 && offsetof(icb_slot, in_use) == 28 &&
    (MTLIndirectCommandTypeDraw | MTLIndirectCommandTypeDrawIndexed) == 3 &&
    MTLResourceStorageModePrivate == 32 && MTLResourceStorageModeShared == 0, "indirect ring ABI");
const struct {
    sib_slot *sparse;
    icb_slot *icb;
    sib_slot **current_sparse;
    icb_slot **current_icb;
    _Atomic uint64_t *ib_cap;
    _Atomic uint32_t *jobs_cap, *icb_cap;
    const uint64_t *submission;
    const void *device;
} feo_m6_rings = {g_sib_ring, g_icb_ring, &g_sib_cur, &g_icb_cur,
    &g_sib_ib_cap, &g_sib_jobs_cap, &g_icb_cap, &g_sub_serial, &g_dev};
void feo_m6_wait(void) { if (g_fence) mtl_wait_at(g_fence, UINT64_MAX, WS_ALLOC); }
void feo_m6_fatal(const char *what, uint64_t n) { MDIE("%s (size %llu)", what, (unsigned long long)n); }
void feo_m6_install(__strong id *slot, id value) {
    if (*slot) defer_obj_release(*slot);
    *slot = value;
    res_add(value);
}
void feo_m6_resident(void) { res_commit(); }
extern void feo_m6_completed(_Atomic int *, const uint32_t *, uint32_t);
void feo_m6_completion(_Atomic int *busy, id<MTLBuffer> cursor, uint32_t cap) {
    [g_commit_blocks addObject:^{ feo_m6_completed(busy, cursor.contents, cap); }];
}
void feo_m6_overflow(uint32_t kind, uint32_t cap, uint32_t request, uint32_t next) {
    static _Atomic int logged[3];
    if (kind == 2 && request > ICB_CAP_MAX) {
        RED_ONCE(208, "multi-draw ICB exceeded %u live commands in one submission (%u requested; trailing draws truncated)", (unsigned)ICB_CAP_MAX, request);
    } else if (atomic_fetch_add_explicit(&logged[kind], 1, memory_order_relaxed) < 4) {
        if (!kind) MLOG("sparse indirect index staging overflowed %u MB; growing buffer", cap);
        else if (kind == 1) MLOG("sparse indirect index job list overflowed %u jobs; growing buffer", cap);
        else MLOG("multi-draw ICB needed %u commands (cap %u); growing to %u", request, cap, next);
    }
}
"#;

const BRIDGE: &str = r#"typedef struct {
    const uint8_t *current, *next, *const *returns;
    const uint64_t *handles;
    int depth, nhandles;
    const p_multi_draw *active;
    const prog_t *programs[5];
} feo_m6_replay;
typedef struct {
    mdx_ent *draws;
    mdx_c0_ent *meshes;
    mdxr_ent *ranges;
    int *ndraws, *nmeshes, *nranges;
    uint64_t *tag;
    const uint8_t **stop;
} feo_m6_tables;
typedef struct {
    __strong id<MTL4ComputeCommandEncoder> ce;
    __unsafe_unretained id<MTL4ArgumentTable> at;
    __unsafe_unretained id<MTLComputePipelineState> ps[7];
} feo_m6_encoder;
_Static_assert(sizeof(feo_m6_replay) == 88 && offsetof(feo_m6_replay, programs) == 48 &&
    sizeof(feo_m6_tables) == 64 &&
    MDXR_SLOTS == 128 && sizeof(p_multi_draw) == 48 && offsetof(p_multi_draw, itype) == 40 &&
    offsetof(p_draw, mdi_i) == 40 && offsetof(p_draw_idx, mdi_i) == 48 &&
    DM_PRIM_MESH_TASKS == 64 && DM_PRIM_MESH_TASKS_3D == 65 && DMSH_MESH_GRID == 1024 &&
    DMSH_C0_MESH_DIM == 0x8e0 && PROG_ST_MESH == 64 && PROG_ST_UNKNOWN == 128 && OP_TF_STATE == 44,
    "indirect submission ABI");
int feo_m6_ib_sparse(uint64_t addr) { return ib_is_sparse(addr); }
int feo_m6_icb_ok(const p_multi_draw *m, uint32_t w) { return mdx_icb_ok_m(m, w); }
int feo_m6_want(const p_draw *d, const p_draw_idx *i) { return mdx_wanted(d, i); }
int feo_m6_want_multi(const p_multi_draw *m) { return mdx_wanted_multi(m); }
uint32_t feo_m6_extra(const prog_t *const *p, const p_draw *d, const p_draw_idx *i) { return pv_mdx_extra_bst(p, d, i); }
uint8_t feo_m6_stages(const prog_t *p) { return prog_stage_mask(p); }
int feo_m6_hw(void) { return pv_hw(); }
int feo_m6_hoisted(const uint8_t *p) { return csh_has(p); }
void feo_m6_split(void) {
    if (g_enc) { g_mdx_splits++; PD("M %llu indirect-count multi-draw masking: render pass split here", g_stat_pass); rp_end(); }
}
int feo_m6_haz_active(void) { return sub_haz_active(SUB_HAZ_STORAGE); }
void feo_m6_haz(uint64_t lo, uint64_t hi) { sub_haz_range(lo, hi, SUB_HAZ_STORAGE); }
int feo_m6_flush(int prior) {
    ubd_land();
    uint64_t gen = nvn_sparse_gen();
    int changed = gen != g_mdx_sparse;
    int rebuild = prior && (g_mdx_ep != g_mdx_epoch || changed);
    if (rebuild) {
        g_mdx_tag++; g_mdx_n = g_mdx_c0_n = g_mdxr_n = 0;
        g_mdx_wr = UINT64_MAX;
        g_mdx_stop = NULL;
    }
    if (rebuild || changed) mdx_rng_reset();
    g_mdx_ep = g_mdx_epoch;
    g_mdx_sparse = gen;
    return rebuild | (changed << 1);
}
void feo_m6_backing(uint64_t addr, uint64_t lo, uint64_t n) { mdx_rng_add(addr, lo, n); }
void feo_m6_sorted(void) { mdx_rng_finish(); }
void feo_m6_mesh_arena(mdx_c0_ent *slot) {
    __unsafe_unretained id<MTLBuffer> b;
    arena_at a = arena_take_u(DMSH_DRV_SIZE, &b);
    slot->buf = (__bridge void *)b; slot->gpu = a.gpu; slot->cpu = a.cpu;
}
int feo_m6_pages(uint64_t addr, uint64_t *gpu, uint32_t *off, uint32_t *n) { return sib_pages_for(addr, gpu, off, n); }
int feo_m6_indices(uint64_t addr, uint64_t *gpu, uint64_t *n) { return ib_gpu_addr_why(addr, MTL_LEN_UNKNOWN, gpu, n, NULL); }
void feo_m6_dispatch(feo_m6_encoder *e, uint32_t k, uint64_t gpu, uint64_t groups, uint32_t barrier) {
    static const char *const names[] = {"multi-draw indirect table slot", "multi-draw indirect range slot",
        "sparse indirect draw plan slot", "sparse multi-draw indirect range slot", "sparse indirect index copy args",
        "multi-draw ICB plan args", "multi-draw ICB encode job"};
    if (!e->ce) { e->ce = dispatch_enc(); [e->ce setArgumentTable:e->at]; }
    if (barrier == 1 || (barrier == 2 && g_sib_ce_sub == g_sub_serial && g_sib_ce_last == (__bridge const void *)e->ce))
        [e->ce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
    if (k == 6 && barrier) [e->ce setComputePipelineState:e->ps[k]];
    at_addr(e->at, gpu, 0, names[k], 0);
    if (k != 6) [e->ce setComputePipelineState:e->ps[k]];
    MTLSize width = MTLSizeMake(64, 1, 1);
    if (k == 4 || k == 6) enc_c_dispatch_indirect(e->ce, groups, width);
    else enc_c_dispatch(e->ce, MTLSizeMake(groups, 1, 1), width);
}
void feo_m6_done(feo_m6_encoder *e, uint64_t total_draws, uint32_t ci, uint32_t cap, uint64_t sparse) {
    static int once_icb, once;
    if (ci && !once_icb++) MLOG("multi-draw indirect command buffer: first run (%u range%s encoded on GPU, %u-command private ICB)", ci, ci == 1 ? "" : "s", cap);
    if (sparse && e->ce) {
        g_sib_ce_sub = g_sub_serial; g_sib_ce_last = (__bridge const void *)e->ce;
        if (!once++) MLOG("sparse indirect index buffer compaction: first run (GPU-side copy through sparse page table, %llu MB staging)", (unsigned long long)(sparse >> 20));
    }
    if (e->ce) { [e->ce setArgumentTable:g_ct]; g_blit_ct = 1; }
    args_dirty_all();
    g_mdx_draws += total_draws; if (g_mdx_wr == ~0ull) g_mdx_wr = g_vbuf_write_epoch;
    if (!g_mdx_runs++) MLOG("indirect-count multi-draw masking: first time, %llu draws (their records are copied on the GPU, zeros past the count, before the render pass)", (unsigned long long)total_draws);
    else if (g_mdx_runs % 3600 == 0) MLOG("indirect-count multi-draw masking: %llu times, %llu draws (%llu encoded alone, mdx_next; %llu ICB calls covering %llu max draws), render pass split %llu times (scans at a pass's opening %llu); waits for the GPU-written count %llu",
        (unsigned long long)g_mdx_runs, (unsigned long long)g_mdx_draws, (unsigned long long)g_mdx_fast, (unsigned long long)g_mdx_icb_calls, (unsigned long long)g_mdx_icb_max, (unsigned long long)g_mdx_splits, (unsigned long long)g_mdx_pre, (unsigned long long)g_mdi_waits);
}
extern uint64_t feo_m6_mask(const feo_m6_tables *, const feo_m6_replay *, feo_m6_encoder *,
    const p_draw *, const p_draw_idx *, const p_multi_draw *, uint32_t, int);
"#;

const SUBMIT: &str = r#"    static const feo_m6_tables tables = {g_mdx, g_mdx_c0, g_mdxr, &g_mdx_n, &g_mdx_c0_n, &g_mdxr_n, &g_mdx_tag, &g_mdx_stop};
    feo_m6_replay replay = {g_exec_cur, g_exec_next, g_ret, g_rest, g_ret_n, g_nrest, g_mdx_range, {0}};
    memcpy(replay.programs, S.bst, sizeof replay.programs);
    feo_m6_encoder encoder = {nil, at, {ps, ps_range, ps_sib, ps_sib_range, ps_sib_copy, ps_icb_plan, ps_icb_enc}};
    return feo_m6_mask(&tables, &replay, &encoder, dw, di, lead_m, lead_extra, allow_icb);
}
"#;

pub fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static sib_slot *sib_acquire(void) {",
        "// Per-submission ring of private MTLIndirectCommandBuffers",
        "",
    )?;
    splice(
        src,
        "static icb_slot *icb_acquire(void) {",
        "static inline int mdx_icb_ok_m(",
        RINGS,
    )?;

    splice(
        src,
        "    int had_prior = g_mdx_n",
        "static uint64_t mdx_run_ex(",
        SUBMIT,
    )?;
    let anchor = "static uint64_t mdx_run_core(";
    anyhow::ensure!(src.matches(anchor).count() == 1, "indirect draw entry");
    src.insert_str(src.find(anchor).unwrap(), BRIDGE);
    Ok(())
}
