//! Replay snapshots, per-shader argument planning and NVN driver tables.
//! Metal retains ownership of arena slices, resource lifetimes and encoders.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static inline ubq_slot *ubq_find_clean(",
        "// Bindless handle (TEXU / SAMPU):",
        r#"_Static_assert(sizeof(nvn_rbind) == 28 && __builtin_offsetof(nvn_rbind, fixw) == 18 &&
    __builtin_offsetof(nvn_rbind, sbx) == 24 && NVN_RB_END == 48 && NVN_REFL_MAXB == 255 &&
    sizeof(p_bind_buf) == 24 && __builtin_offsetof(p_bind_buf, size) == 16 &&
    sizeof(ubq_slot) == 48 && __builtin_offsetof(ubq_slot, state) == 44 && SBQ_MAX == 131072,
    "Metal buffer binding ABI");
extern ubq_slot *feo_buffer_snapshot(ubq_slot *, uint32_t, uint32_t, uint64_t, uint64_t);
extern sbq_slot *feo_buffer_storage(sbq_slot *, uint32_t, uint32_t, uint64_t, uint64_t,
    const nvn_rbind *, int, uint32_t, const p_bind_buf *, int (*)(uint64_t, uint64_t *, uint64_t *));
static inline ubq_slot *ubq_find_clean(uint64_t addr, uint64_t need_len) {
    mtl_ubq *t = g_ubq_cur_tab;
    if (!t || !t->n) return NULL;
    ubq_slot *s = feo_buffer_snapshot(t->slot, t->cap, t->gen, addr, need_len);
    if (s && !s->state) {
        if (ubwp_since(addr, addr + s->copy_len, t->done)) { s->state = 2; g_ubs_sub_gpu++; return NULL; }
        s->state = 1;
        if (g_gml_on) { pthread_mutex_lock(&g_gsr_mu); uint64_t i = g_gsr_n++ % GSR_N; g_gsr[i].fence = g_fence + 1; g_gsr[i].lo = addr; g_gsr[i].hi = addr + s->copy_len; pthread_mutex_unlock(&g_gsr_mu); }
    }
    return s;
}
static sbq_slot *sbq_find(__unsafe_unretained NvShader *sh, uint64_t addr, uint64_t size) {
    mtl_sbq *t = g_sbq_cur_tab;
    if (!t || !t->n) return NULL;
    sbq_slot *s = feo_buffer_storage(t->slot, t->cap, t->gen, addr, size, sh->rf.b, sh->rf.nb, sh->sb_ro, S.ssbo[5], mtl_pool_span);
    if (!s) return NULL;
    if (g_sbw_over || g_pend_over || pend_hits(addr, size) || sbw_hits_exact(addr, addr + size) || hw_sub_hits(addr, addr + size) || ubwp_since_exact(addr, addr + size, t->done)) {
        g_sbq_gpu++;
        return NULL;
    }
    if (g_gml_on) { pthread_mutex_lock(&g_gsr_mu); uint64_t i = g_gsr_n++ % GSR_N; g_gsr[i].fence = g_fence + 1; g_gsr[i].lo = addr; g_gsr[i].hi = addr + size; pthread_mutex_unlock(&g_gsr_mu); }
    g_sbq_used++;
    return s;
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) int ubo_read_slow(",
        "static inline __attribute__((always_inline)) int ubo_read(",
        r#"static const uint8_t *buffer_mapped(uint64_t addr, uint64_t n) {
    void *mb; uint64_t off;
    return mtl_addr(addr, n, &mb, &off) ? (const uint8_t *)(uintptr_t)addr : NULL;
}
static int buffer_shadow(uint64_t lo, uint64_t hi, uint8_t *dst, int pad) {
    uint64_t gpu; const uint8_t *cpu;
    if (!(pad ? ubp_get(lo, hi, &gpu, &cpu) : ubp_shadow(lo, hi, &gpu, &cpu))) return 0;
    if (dst) { ubc_wait(g_ubp_ready); memcpy(dst, cpu, hi - lo); }
    return 1;
}
static void buffer_write_warning(int stage, int reg, int off, int kind) {
    RED_ONCE(47, "the uniform buffer holding bindless handles (stage %d slot %d +%#x) has GPU-side writes in this submission (%s): the current value is read", stage, reg, off,
             kind == 2 ? "a buffer copy" : kind == 3 ? "a fill" : kind == 1 ? "an inline update covering part of it" : "more writes than the host tracks");
}
typedef int (*feo_buffer_query)(uint64_t, uint64_t);
typedef struct {
    feo_buffer_query deferred, covers;
    void (*overlay)(uint64_t, size_t, void *);
    feo_buffer_query last;
    int (*pending)(int, uint64_t, uint64_t, void *, int *);
    feo_buffer_query storage, hardware, live, alias, readable;
    int (*shadow)(uint64_t, uint64_t, uint8_t *, int);
    ubq_slot *(*snapshot)(uint64_t, uint64_t);
    const uint8_t *(*mapped)(uint64_t, uint64_t);
    void (*report)(int, int, int, int);
} feo_buffer_access;
static const feo_buffer_access buffer_access = {
    ubd_hits, ubd_covers, ubd_read, pend_last, pend_read_at, sbw_hits, hw_sub_hits, gw_live, nvn_sparse_read_alias,
    nvn_host_readable, buffer_shadow, ubq_find_clean, buffer_mapped, buffer_write_warning
};
typedef struct {
    ubo_rc_ent *cache; uint64_t dirty, pool, sparse;
    int pending, stage, reg, offset, deferred, snapshot, storage_overflow, pending_overflow;
} feo_buffer_request;
_Static_assert(sizeof(ubo_rc_ent) == 56 && sizeof(feo_buffer_request) == 64, "Uniform read cache ABI");
extern int feo_buffer_read(const feo_buffer_access *, feo_buffer_request *, const p_bind_buf *, size_t, void *);
static inline int buffer_snapshots(uint64_t size) { return g_ubq_cur_tab && size <= UBQ_MAX && mtl_ub_snap_mode() >= 2; }
static __attribute__((noinline)) int ubo_read_slow(int stage, int reg, int off, size_t n, void *out) {
    const p_bind_buf *u = &S.ubo[stage][reg];
    feo_buffer_request r = {
        NULL, 0, 0, 0, g_npend, stage, reg, off, g_nubd, buffer_snapshots(u->size), g_sbw_over, g_pend_over
    };
    if (pc_tp() == g_pc_rep_tp && !g_sbw_over && u->size <= UINT64_MAX - u->addr) {
        r.cache = &g_ubo_rc[stage][reg];
        if (!g_pend_over) { r.dirty = g_ubo_rc_gen; r.pool = pool_gen_cur(); r.sparse = nvn_sparse_gen_fast(); }
    }
    return feo_buffer_read(&buffer_access, &r, u, n, out);
}
"#,
    )?;
    splice(
        src,
        "static int ub_pad_cpu_fill(",
        "static uint64_t ub_pad_gpu_copy(",
        r#"extern int feo_buffer_pad(const feo_buffer_access *, uint64_t, uint64_t, const uint8_t *, uint8_t *, int, int, int);
static int ub_pad_cpu_fill(uint64_t lo, uint64_t live, const uint8_t *mem, uint8_t *d) {
    return feo_buffer_pad(&buffer_access, lo, live, mem, d, g_nubd, g_sbw_over, buffer_snapshots(live));
}
"#,
    )?;
    splice(
        src,
        "static void c0_sample_rows(",
        "static uint64_t g_geo_bind[5];",
        r#"static void buffer_samples(MTLSamplePosition *positions, uint32_t count) {
    [g_dev getDefaultSamplePositions:positions count:count];
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) void ub_fix_init_sh(",
        "static __attribute__((noinline)) int ub_padded_prepare_sh_slow(",
        r#"extern uint8_t feo_buffer_fixes(const nvn_rbind *, int, uint8_t *, uint32_t *, uint32_t *);
static __attribute__((noinline)) void ub_fix_init_sh(__unsafe_unretained NvShader *sh) {
    sh->ub_fix_n = feo_buffer_fixes(sh->rf.b, sh->rf.nb, sh->ub_fix_reg, sh->ub_fix_short, sh->ub_fix_need);
    sh->ub_fix_init = 1;
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) uint64_t cbsize_table_slow(",
        "        g_cbsc[nvn_stage].sgen =",
        r#"_Static_assert(DMSH_CBSIZE_SLOTS == 14 && CBSIZE_WORDS == 16, "Metal uniform sizes");
extern int feo_buffer_sizes(const p_bind_buf *, const uint32_t *, uint32_t *);
static __attribute__((noinline)) uint64_t cbsize_table_slow(int nvn_stage, __unsafe_unretained id<MTLBuffer> *use) {
    uint32_t d[CBSIZE_WORDS];
    int valid = (unsigned)nvn_stage < NVN_RESOURCE_STAGES;
    const uint32_t *cached = valid && g_cbsc[nvn_stage].epoch == g_arena_epoch && g_cbsc[nvn_stage].gpu ? g_cbsc[nvn_stage].d : NULL;
    if (feo_buffer_sizes(valid ? S.ubo[nvn_stage] : NULL, cached, d)) {
"#,
    )?;
    splice(
        src,
        "            uint64_t *page = table.contents;",
        "            free(source);",
        r#"            extern void feo_buffer_pages(const uint8_t **, uint64_t, uint64_t *, int (*)(uint64_t, uint64_t, void **, uint64_t *, uint64_t *));
            feo_buffer_pages(source, count, table.contents, mtl_gpu_addr);
"#,
    )?;
    splice(
        src,
        "static int args_cbuf_only(__unsafe_unretained NvShader *sh) {",
        "// The shader lists of the last CBS_FLY",
        r#"_Static_assert(NTEX == 256 && DMSH_SREG_C2 == 255 && sizeof(((NvShader *)0)->ab_ix) == 23 &&
    sizeof(((NvShader *)0)->ab_gix) == 23 && sizeof(((NvShader *)0)->ab_pool_ix) == 8 &&
    sizeof(((NvShader *)0)->ab_sp_tex_ix) == 24 && sizeof(((NvShader *)0)->ab_sp_sampt_ix) == 24 &&
    sizeof(((NvShader *)0)->ab_sp_samp_ix) == 16 && sizeof(((NvShader *)0)->ab_sp_ssbo_ix) == 16 &&
    sizeof(((NvShader *)0)->ab_push_aid) == 4 && sizeof(((NvShader *)0)->ab_push_sbufq_ix) == 24, "Metal argument cache ABI");
extern uint8_t feo_buffer_uniforms(const nvn_rbind *, int, uint16_t *);
static int args_cbuf_only(__unsafe_unretained NvShader *sh) {
    if (__builtin_expect(g_res_check_on, 0)) return 0;
    if (!sh->ab_cbuf_only) sh->ab_cbuf_only = feo_buffer_uniforms(sh->rf.b, sh->rf.nb, &sh->ab_hu_mask);
    return sh->ab_cbuf_only == 1;
}
"#,
    )?;
    splice(
        src,
        "#define ZA_K(k)",
        "static inline __attribute__((always_inline)) int args_pool_patchable(",
        r#"_Static_assert(ZA_LOW == 0x100000, "Metal low address threshold");
extern void feo_buffer_addresses(const nvn_rbind *, int, const uint64_t *, size_t, int, int, void (*)(int, int, int, uint64_t));
static void buffer_report_address(int stage, int kind, int slot, uint64_t address) {
    if (!za_wants_text(0)) { za_count(0); return; }
    char w[64];
    snprintf(w, sizeof w, "stage %d argument block (binding kind %d) slot", stage, kind);
    za_note(w, slot, address);
}
static void args_check_addresses(const nvn_refl *rf, const uint64_t *slots, size_t arg_len, int nvn_stage) {
    feo_buffer_addresses(rf->b, rf->nb, slots, arg_len, nvn_stage, g_args_mesh, buffer_report_address);
}
extern uint8_t feo_buffer_pool(const nvn_rbind *, int, uint8_t *);
static __attribute__((noinline)) int args_pool_patchable_build(__unsafe_unretained NvShader *sh) {
    uint8_t n = sh->rf.htab ? 255 : feo_buffer_pool(sh->rf.b, sh->rf.nb, sh->ab_pool_ix);
    if (n != 255) sh->ab_pool_n = n;
    sh->ab_pool_ok = n == 255 ? 2 : 1;
    return n != 255;
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) void ab_ix_build(",
        "static __attribute__((noinline)) int encode_args_slow(",
        r#"typedef struct { uint16_t mask; uint8_t size_table, other, direct, size_slot, global_slot, driver_slot, count; } feo_buffer_ix;
typedef struct { uint8_t count, length_slot, lengths_ok; } feo_buffer_geo;
extern feo_buffer_ix feo_buffer_indices(const nvn_rbind *, int, int, uint8_t *, uint8_t *);
extern feo_buffer_geo feo_buffer_geometry(const nvn_rbind *, int, int, uint8_t *);
static __attribute__((noinline)) void ab_ix_build(__unsafe_unretained NvShader *sh) {
    feo_buffer_ix p = feo_buffer_indices(sh->rf.b, sh->rf.nb, sh->mesh_kind, sh->ab_ix, sh->ab_cb_bix);
    sh->ab_cb_mask = p.mask; sh->ab_has_cbsize = p.size_table; sh->ab_cb_other = p.other; sh->ab_cb_direct = p.direct;
    sh->ab_cbs_aid = p.size_slot; sh->ab_gmem_aid = p.global_slot; sh->ab_drv0_aid = p.driver_slot;
    sh->ab_np = p.count;
}
static __attribute__((noinline)) void ab_gix_build(__unsafe_unretained NvShader *sh) {
    feo_buffer_geo p = feo_buffer_geometry(sh->rf.b, sh->rf.nb, sh->rf.sblen, sh->ab_gix);
    sh->ab_gnp = p.count; sh->ab_sblen_aid = p.length_slot; sh->ab_sblen_ok = p.lengths_ok;
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) int args_need_rmu_build(",
        "static inline __attribute__((always_inline)) int args_uses_push(",
        r#"extern int feo_buffer_needs_lock(const nvn_rbind *, int);
extern int feo_buffer_uses_push(const nvn_rbind *, int);
static __attribute__((noinline)) int args_need_rmu_build(__unsafe_unretained NvShader *sh) {
    int need = feo_buffer_needs_lock(sh->rf.b, sh->rf.nb);
    sh->ab_no_rmu = need ? 1 : 2;
    return need;
}
static __attribute__((noinline)) int args_uses_push_build(__unsafe_unretained NvShader *sh) {
    int uses = feo_buffer_uses_push(sh->rf.b, sh->rf.nb);
    sh->ab_uses_push = uses ? 2 : 1;
    return uses;
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) int args_slot_patchable_build(",
        "static inline __attribute__((always_inline)) int args_slot_patchable(",
        r#"typedef struct { uint8_t ok, texture, combined, sampler, storage; } feo_buffer_slot_counts;
extern feo_buffer_slot_counts feo_buffer_slots(const nvn_rbind *, int, uint8_t *, uint8_t *, uint8_t *, uint8_t *);
static __attribute__((noinline)) int args_slot_patchable_build(__unsafe_unretained NvShader *sh) {
    if (!args_cbuf_only(sh) || sh->rf.tbias_n || sh->rf.drv_read[0] || sh->rf.drv_read[2]) { sh->ab_sp_ok = 2; return 0; }
    feo_buffer_slot_counts p = feo_buffer_slots(sh->rf.b, sh->rf.nb, sh->ab_sp_tex_ix, sh->ab_sp_sampt_ix, sh->ab_sp_samp_ix, sh->ab_sp_ssbo_ix);
    if (p.ok) {
        sh->ab_sp_tex_n = p.texture; sh->ab_sp_sampt_n = p.combined;
        sh->ab_sp_samp_n = p.sampler; sh->ab_sp_ssbo_n = p.storage;
    }
    sh->ab_sp_ok = p.ok ? 1 : 2;
    return p.ok;
}
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) int args_push_patchable_build(",
        "static inline __attribute__((always_inline)) int args_push_patchable(",
        r#"typedef struct { uint8_t ok, count, storage, length_slot; } feo_buffer_push_counts;
extern feo_buffer_push_counts feo_buffer_push(const nvn_rbind *, int, int, uint8_t *, uint8_t *);
static __attribute__((noinline)) int args_push_patchable_build(__unsafe_unretained NvShader *sh) {
    if (!args_cbuf_only(sh)) { sh->ab_push_ok = 2; return 0; }
    feo_buffer_push_counts p = feo_buffer_push(sh->rf.b, sh->rf.nb, sh->rf.sblen, sh->ab_push_aid, sh->ab_push_sbufq_ix);
    if (p.ok) {
        sh->ab_push_n = p.count; sh->ab_push_sbufq_n = p.storage; sh->ab_push_sblen_aid = p.length_slot;
    }
    sh->ab_push_ok = p.ok ? 1 : 2;
    return p.ok;
}
"#,
    )?;
    driver(src)
}

fn driver(src: &mut String) -> Result<()> {
    splice(
        src,
        "static __attribute__((noinline)) uint64_t drv0_buf_slow(",
        "    typeof(g_drv0_cache[0]) *c =",
        r#"_Static_assert(DMSH_DRV_SIZE == 0xa00 && DMSH_C0_ROW == 16 && DMSH_C0_SSBO_SLOTS == 16 &&
    DMSH_C0_CS_UBO == 0x210 && DMSH_C0_CS_UBO_SLOTS == 16 && DMSH_C0_DISPATCH == 0x200 &&
    DMSH_C0_DISPATCH_NVN2 == 4 && DMSH_C0_MESH_DIM == 0x8e0 && DMSH_C0_POINT_SIZE == 0x610 &&
    DMSH_C0_BASE_INSTANCE == 0x644 && DMSH_C0_AS == 0x900 && DMSH_C0_AS_SLOTS == 32 &&
    DMSH_C0_SAMPLE_TABLE == 0x620 && DMSH_C0_SAMPLE_BYTES == 16 && DMSH_C0_SAMPLE_INFO == 0x630 &&
    sizeof(MTLSamplePosition) == 8 && DMSH_C2_ROW == 8 && DMSH_C2_TEX == 32 &&
    DMSH_C2_TEX_SLOTS == 41 && DMSH_C2_IMG == 0x120 && DMSH_C2_IMG_SLOTS == 8 &&
    DMSH_C2_SEP_SLOTS == 128 && NVN_SEPTEX_SLOT0 == 128, "NVN driver constants ABI");
typedef struct {
    const p_bind_buf *storage, *uniforms;
    const uint64_t *acceleration;
    const uint32_t *dispatch, *mesh;
    int base; uint32_t instance, samples; int pixel, indirect;
} feo_buffer_params;
extern void feo_buffer_driver(uint8_t *, const feo_buffer_params *, void (*)(MTLSamplePosition *, uint32_t));
extern void feo_buffer_handles(uint8_t *, const uint64_t *, const uint64_t *, const uint64_t *, int, int, int, int);
static void buffer_fill_c0(uint8_t *d, int stage, int mesh_kind, uint32_t samples, int indirect) {
    int base = c0_ssbo_base(stage, mesh_kind), ounce = dm_sdk_ounce();
    if (base < 0) RED_ONCE(198, "stage %d shader reads driver segment c0; the storage buffer table base was never measured", stage);
    feo_buffer_params params = {
        S.ssbo[stage], stage == 5 ? S.ubo[stage] : NULL, ounce ? S.acceleration[stage] : NULL,
        stage == 5 ? g_dispatch_dim : NULL,
        (stage == 3 || stage == 4) && mesh_kind && ounce && !g_mtk_c0_cpu ? g_mtk_dim : NULL,
        base, g_draw_binst, samples, stage == 1, indirect
    };
    feo_buffer_driver(d, &params, buffer_samples);
}
static __attribute__((noinline)) uint64_t drv0_buf_slow(int nvn_stage, __unsafe_unretained id<MTLBuffer> *use, uint8_t **cpu_out) {
    __unsafe_unretained id<MTLBuffer> db; arena_at at = arena_take_u(DMSH_DRV_SIZE, &db);
    uint8_t *d = at.cpu;
    uint32_t samp = nvn_stage == 1 ? (uint32_t)g_pass.samples : 0;
    buffer_fill_c0(d, nvn_stage, 0, samp, 0);
"#,
    )?;
    splice(
        src,
        "static __attribute__((noinline)) uint64_t drv2_buf_slow(",
        "    typeof(g_drv2_cache[0][0][0]) *c =",
        r#"static __attribute__((noinline)) uint64_t drv2_buf_slow(int nvn_stage, int dyn, int pool, __unsafe_unretained id<MTLBuffer> *use) {
    __unsafe_unretained id<MTLBuffer> db; arena_at at = arena_take_u(DMSH_DRV_SIZE, &db);
    feo_buffer_handles(at.cpu, S.tex[nvn_stage], S.img[nvn_stage], S.samp[nvn_stage], S.tex_base, S.samp_base, dyn, pool);
"#,
    )?;
    // This arm follows the cached bank 2 path. Only compute and mesh
    // bank 0 arrive here. Preserve dimensions filled by the GPU.
    splice(
        src,
        "                if (bank == 0 && sh->mesh_kind == 2 && g_mtk_c0_cpu) {",
        "                slots[aid] = dgpu;",
        r#"                int indirect = sh->mesh_kind == 2 && g_mtk_c0_cpu;
                if (indirect) {
                    db = (__bridge id<MTLBuffer>)g_mtk_c0_buf; dgpu = g_mtk_c0_gpu; d = g_mtk_c0_cpu; doff = 0;
                } else {
                    arena_at at = arena_take_u(DMSH_DRV_SIZE, &db); doff = at.off; d = at.cpu; dgpu = at.gpu;
                }
                buffer_fill_c0(d, nvn_stage, sh->mesh_kind, g_pass.samples, indirect);
                if (nvn_stage == 5) { g_c0_dim_buf = db; g_c0_dim_off = doff + DMSH_C0_DISPATCH; }
"#,
    )
}
