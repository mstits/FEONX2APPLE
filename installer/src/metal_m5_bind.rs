//! Metal argument encoding. The replay thread lends the shader cache and
//! submission arena to Rust, retaining all Objective-C resources in Metal.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "extern uint8_t feo_buffer_pool(",
        "typedef struct { uint8_t count, length_slot, lengths_ok; } feo_buffer_geo;",
        "",
    )?;
    splice(
        src,
        "extern feo_buffer_ix feo_buffer_indices(",
        "extern feo_buffer_geo feo_buffer_geometry(",
        "",
    )?;
    splice(
        src,
        "static __attribute__((noinline)) void ab_ix_build(",
        "static __attribute__((noinline)) void ab_gix_build(",
        "",
    )?;
    splice(
        src,
        "static __attribute__((noinline)) int encode_args_slow(",
        "static inline sh_ab_rw *sh_ab_rw_ensure(",
        "",
    )?;
    splice(
        src,
        "static inline void ab_note_sbufu_rw(",
        "// Frame-arena caches for NVN2 push constants",
        "",
    )?;
    splice(
        src,
        "static inline uint64_t push_buf_u(",
        "static struct { uint64_t epoch, sbgen, asgen, gpu;",
        "",
    )?;
    splice(
        src,
        "static __attribute__((noinline)) uint64_t drv0_buf_slow(",
        "static struct { uint64_t epoch, tgen, sgen, igen, gpu;",
        "",
    )?;
    splice(
        src,
        "static __attribute__((noinline)) uint64_t drv2_buf_slow(",
        "static id<MTLBuffer> g_quad_ib;",
        BRIDGE,
    )
}

const BRIDGE: &str = r#"// Replay state for incremental argument encoding. The input is borrowed only
// through feo_m5_ab_encode. No arena slice owns a Metal reference.
typedef struct {
    const uint64_t *arena, *snapshot, *command, *handles, *sparse, *sparse_gen, *pass, *pool, *draw, *feedback_pool, *seq;
    const uint64_t *push, *mesh_gpu; uint8_t *const *mesh_cpu; const uint32_t *mesh_dim;
    const uint64_t *geometry; const NSUInteger *mesh;
    const uint32_t *instance, *samples;
    const int *feedback, *rebind, *check, *geo_only, *keep_lengths, *watch;
    const _Atomic int *border, *rect;
    const uint64_t *args, *bind, *uniform, *sizes, *tex, *samp, *storage, *other;
    const uint64_t (*ubo_slots)[16], (*ssbo_slots)[16], (*tex_slots)[256], (*samp_slots)[128];
    const p_bind_buf (*ubo)[16], (*ssbo)[16]; const uint8_t (*constants)[2048];
    uint64_t *wrote, *patches, *reuse, *encodes; const uint64_t *read_gen; void *const *mesh_buffer;
    void *push_cache, *drv0_cache, *drv2_cache;
    const uint64_t *images, *acceleration;
    const int *tex_base, *samp_base;
    const uint64_t (*textures)[256], (*image_handles)[32], (*samplers)[128];
} feo_ab_clocks;
static const feo_ab_clocks feo_ab_clock = {
    &g_arena_epoch, &g_ubs_gen, &g_cbgen, &g_hu_gen, &g_sbuf_epoch, &g_args_sparse_seen, &g_pass.serial,
    &g_psnap_gen, &g_draw_seq, &g_fb_pool_seq, &g_args_seq, g_push_gen, &g_mtk_c0_gpu, &g_mtk_c0_cpu, g_mtk_dim,
    g_geo_bind, &g_args_mesh, &g_draw_binst, &g_pass.samples, &g_fb_n, &g_fb_rebind,
    &g_res_check_on, &g_args_geo_only, &g_args_sblen_keep, &g_ks_watch, &g_border_any, &g_has_rect_tex,
    g_args_gen, g_args_bind_gen, g_args_ugen, g_cbsize_gen, g_tex_gen, g_samp_gen, g_ssbo_gen, g_args_other_gen,
    g_ubo_sgen, g_ssbo_sgen, g_tex_sgen, g_samp_sgen, S.ubo, S.ssbo, S.push, g_args_wrote, &g_stat_args_patch, &g_stat_args_reuse,
    &g_stat_args_enc, &g_ubo_rc_gen, &g_mtk_c0_buf,
    g_push_cache, g_drv0_cache, g_drv2_cache, g_img_gen, g_as_gen, &S.tex_base, &S.samp_base, S.tex, S.img, S.samp
};
typedef struct {
    __unsafe_unretained NvShader *sh; __unsafe_unretained id<MTLCommandEncoder> en; const rt_argument_values *rt;
    void *cache, *plans, *flags; const nvn_rbind *bindings;
    uint32_t *instance, *dimensions; uint16_t *handle_mask, *cb_mask; _Atomic uint32_t *live;
    int stage, vertex, nb; uint32_t ro;
    uint8_t mesh_kind, driver, handles, pool, border, lengths, no_slots, discover;
    uint16_t bias_count; uint8_t lengths_fit, driver2, dynamic;
} feo_ab_input;
typedef struct { void *buf; uint8_t *cpu; uint64_t gpu; size_t off; } feo_ab_block;
typedef struct { void *buf; uint64_t off, gpu, len; int whole; } feo_ab_mapping;
_Static_assert(sizeof(feo_ab_input) == 128 && sizeof(feo_ab_clocks) == 464 && sizeof(feo_ab_block) == 32 &&
    sizeof(feo_ab_mapping) == 40 && sizeof(sh_ab_rw) == 264 && DMSH_SBLEN_BYTES == 768 && sizeof S.push[0] == 2048 &&
    NVN_RT_RESOURCE_STAGE == 6 && NVN_RESOURCE_STAGES == 7 && sizeof(nvn_rbind) == 28 && SBQ_MAX == 131072 &&
    sizeof(g_push_cache[0]) == 32 && sizeof(g_drv0_cache[0]) == 56 && sizeof(g_drv2_cache[0][0][0]) == 56 &&
    DMSH_BORDER_K == 16 && DMSH_BORDER_SAMPLERS == 32 && sizeof(ubo_local_rc) == 264 && sizeof(rt_argument_values) == 64, "argument replay ABI");
extern int feo_m5_ab_encode(const feo_ab_clocks *, const feo_ab_input *, int);

feo_ab_block feo_m5_ab_arena(size_t n) {
    __unsafe_unretained id<MTLBuffer> buf;
    arena_at at = arena_take_u(n, &buf);
    return (feo_ab_block){(__bridge void *)buf, at.cpu, at.gpu, at.off};
}
size_t feo_m5_ab_length(__unsafe_unretained NvShader *sh) { return shader_arg_len(sh); }
void feo_m5_ab_bind(const feo_ab_input *i, const feo_ab_block *b) {
    bind_args(i->en, i->stage, i->vertex, (__bridge id<MTLBuffer>)b->buf, b->gpu, b->off, i->sh->rf.abi);
}
uint64_t feo_m5_ab_cb(const feo_ab_input *i, const nvn_rbind *b, uint64_t gen) {
    __unsafe_unretained id<MTLBuffer> buf;
    uint64_t gpu = b && b->kind == NVN_RB_CBUF ? cbuf_slot_u(i->sh, i->stage, b, gen, &buf) : cbsize_table_u(i->stage, &buf);
    if (__builtin_expect(g_res_check_on && b, 0)) res_check(buf, i->sh->key, b->reg);
    return gpu;
}
void feo_m5_ab_global(uint64_t *slot) { *slot = gmem_map_for_encode().gpuAddress; gmem_slot_note(slot, NULL); }
void feo_m5_ab_low(uint64_t value, int slot) { za_check(value, "argument block address slot", slot); }
uint64_t feo_m5_ab_gen(void) { return pool_gen_cur(); }
int feo_m5_ab_busy(void) { return g_sbw_over || g_pend_over; }
int feo_m5_ab_ounce(void) { return dm_sdk_ounce(); }
int feo_m5_ab_report(void) { return passdump(); }
void feo_m5_ab_sync(const feo_ab_input *i, int discover) {
    if (discover) gmem_discover(i->sh, i->stage);
    args_sync_dirty();
}
int feo_m5_ab_render(__unsafe_unretained id<MTLCommandEncoder> en) { return en && (id)g_enc == en; }
void feo_m5_ab_note_write(uint64_t addr, uint64_t len) { sbw_note(addr, len, SBW_GPU); }
sh_ab_rw *feo_m5_ab_writes(__unsafe_unretained NvShader *sh) { return sh_ab_rw_ensure(sh); }
void feo_m5_ab_lock(void) { os_unfair_lock_lock(&g_rmu); }
void feo_m5_ab_unlock(void) { os_unfair_lock_unlock(&g_rmu); }
uint64_t feo_m5_ab_pool(const nvn_rbind *b) {
    __unsafe_unretained id<MTLBuffer> buf = nil;
    return b->kind == NVN_RB_SAMPP ? pool_gpu(1, 0, 0, S.samp_base, &buf) : pool_gpu(0, b->dtt, b->dpf, S.tex_base, &buf);
}
void feo_m5_ab_geometry(__unsafe_unretained NvShader *sh) { ab_gix_build(sh); }
int feo_m5_ab_border(void) { return border_keep_on(); }
int feo_m5_ab_texture(int stage, const nvn_rbind *b, uint64_t *value) {
    int tid = bound_tex_id(bound_tex(stage, b->reg));
    void *tv = NULL; uint8_t type = 0; uint32_t format = 0;
    uint64_t rid = tid >= 0 ? tex_fast_rid_meta(tid, &tv, &type, &format) : 0;
    if (tv && (!treg_fam_valid(tid, (__bridge id<MTLTexture>)tv) || type != b->dtt || b->dtt == MTLTextureTypeTextureBuffer ||
        (b->dpf == NVN_DPF_FLOAT && mtl_pf_dpf((MTLPixelFormat)format) != NVN_DPF_FLOAT))) return 0;
    *value = tv ? rid : g_dummy_tex_rid[b->dtt % DMY_NT][b->dpf & 3];
    return 1;
}
int feo_m5_ab_sampler(const feo_ab_input *i, const nvn_rbind *b, int rect, uint64_t *value) {
    int sid = b->kind == NVN_RB_SAMPT ? bound_samp_id(bound_handle(S.tex[i->stage][b->reg]))
            : b->kind == NVN_RB_SAMPI ? (b->reg ? b->reg + S.samp_base : SAMP_POOL_ZERO)
            : (int)(bound_handle(S.samp[i->stage][b->reg]) >> 20);
    int found = sid && samp_fast(sid);
    *value = found ? samp_rid(sid) : dummy_samp_rid();
    if (found && (rect || (sid > 0 && g_srid_g[sid]))) {
        int tid = samp_tex_id(i->sh, i->stage, b);
        if (tid >= 0 && treg_is_rect(tid)) return 0;
        if (tid >= 0 && sid > 0 && g_srid_g[sid] && !nvn_aniso_tex(treg_levels(tid))) {
            *value = g_srid_g[sid]; aniso_lone_log(i->sh, i->stage, sid);
        }
    }
    return 1;
}
uint64_t feo_m5_ab_zero(void) { return dummy_buf_gpu(); }
int feo_m5_ab_lookup(int st, int reg, uint64_t addr, uint64_t size, uint64_t gen, int mode, feo_ab_mapping *m) {
    enum { PUSHED = 1, GEOMETRY = 2, DIRECT = 3, UNIFORM = 4 };
    static struct { uint64_t gen; pc_ent pc; } memo[NVN_RESOURCE_STAGES][16];
    int handle = mode == PUSHED || mode == UNIFORM;
    int cache = mode != DIRECT && (size || handle) && pc_tp() == g_pc_rep_tp;
    uint64_t span = size ? size : MTL_LEN_UNKNOWN;
    if (cache) {
        const pc_ent *p = NULL;
        if (mode == GEOMETRY && memo[st][reg].gen == gen) {
            const pc_ent *c = &memo[st][reg].pc;
            if (addr >= c->lo && addr < c->hi && span <= UINT64_MAX - addr && pc_holds(c, addr, span)) {
                p = c; m->gpu = c->gpu + (addr - c->base);
            }
        }
        if (!p) p = vbp_lookup_ref(gen, addr, span, &m->gpu);
        if (p) {
            m->buf = (__bridge void *)p->buf; m->off = addr - p->base; m->len = p->blen; m->whole = p->whole_ord;
            return 1;
        }
    }
    int hit = handle ? mtl_lookup_why_ex(addr, span, mode == PUSHED ? "SBUFQ" : "SBUFU", &m->buf, &m->off, &m->gpu, &m->len, &m->whole)
            : size ? mtl_gpu_addr_len(addr, span, &m->buf, &m->off, &m->gpu, &m->len)
            : mtl_gpu_addr_len_why(addr, span, &m->buf, &m->off, &m->gpu, &m->len, "SBUFP size=0");
    if (hit && cache) {
        const pc_ent *c = pc_get(addr, span);
        if (c && c->buf == (__bridge id<MTLBuffer>)m->buf) {
            if (mode == GEOMETRY) { memo[st][reg].gen = gen; memo[st][reg].pc = *c; }
            vbp_insert_addr(gen, addr, c);
        } else if (mode == GEOMETRY) memo[st][reg].pc.hi = 0;
    }
    return hit;
}
uint64_t feo_m5_ab_span(uint64_t addr) {
    uint64_t lo = 0, hi = 0;
    return mtl_pool_span(addr, &lo, &hi) ? hi : 0;
}
void feo_m5_ab_note(__unsafe_unretained NvShader *sh, const nvn_rbind *b, const p_bind_buf *u, uint64_t room) { sb_note(sh, b, u, room); }
void feo_m5_ab_note_addr(__unsafe_unretained NvShader *sh, const nvn_rbind *b, uint64_t addr, int hit, int whole) { sb_note_addr(sh, b, addr, hit, whole); }
int feo_m5_ab_snapshot(void) { return mtl_sb_snap_on() && g_sbq_cur_tab != NULL; }
int feo_m5_ab_queued(__unsafe_unretained NvShader *sh, uint64_t addr, uint64_t size) { return sbq_find(sh, addr, size) != NULL; }
uint64_t feo_m5_ab_sparse(uint32_t *table, const nvn_rbind *b, uint64_t addr, uint64_t size, uint64_t room) { return sbuf_sparse(table, b, addr, size, room); }
uint64_t feo_m5_ab_room(void *buf, uint64_t off) { return sbw_len(0, buf, off); }

// Logging and object lifetime stay at the same Metal boundary as allocation.
int feo_m5_ab_trace(const feo_ab_input *i) {
    static uint64_t pass[NVN_RESOURCE_STAGES]; static int all = -1;
    if (all < 0) all = getenv("DM_NVN_PASSDUMP_ALL") != NULL;
    if (!passdump() || (!all && !g_kd_force && pass[i->stage] == g_stat_pass)) return 0;
    pass[i->stage] = g_stat_pass;
    __unsafe_unretained NvShader *sh = i->sh;
    PD("K %llu st%d key=%s nb=%d", g_stat_pass, i->stage, sh->key[0] ? sh->key : sh->builtin ? sh->builtin : "?", i->nb);
    return 1;
}
void feo_m5_ab_trace_cb(const feo_ab_input *i, int reg) {
    const p_bind_buf *u = &S.ubo[i->stage][reg];
    void *mb; uint64_t mo, gpu;
    if (!u->addr || !u->size || !mtl_gpu_addr(u->addr, u->size, &mb, &mo, &gpu)) return;
    PD("B %llu st%d cb reg%d addr=%#llx size=%llu pool=%#llx+%#llx f=%g,%g,%g,%g", g_stat_pass, i->stage, reg,
        u->addr, u->size, u->addr - mo, mo, ((float *)u->addr)[0], ((float *)u->addr)[1], ((float *)u->addr)[2], ((float *)u->addr)[3]);
    static const char *dir, *key; static int init;
    if (!init) { dir = getenv("DM_NVN_CBDUMP"); key = getenv("DM_NVN_CBDUMP_KEY"); init = 1; }
    if (!dir || (key && strcmp(i->sh->key, key))) return;
    char path[1024];
    snprintf(path, sizeof path, "%s/F%llu_p%llu_st%d_cb%d_%llx.bin", dir, (unsigned long long)atomic_load(&g_cur_frame),
             g_stat_pass, i->stage, reg, (unsigned long long)u->addr);
    FILE *file = fopen(path, "wb");
    if (file) { fwrite((const void *)u->addr, 1, u->size, file); fclose(file); }
    else RED_ONCE(197, "CBDUMP cannot write %s", path);
}
void feo_m5_ab_trace_slot(const feo_ab_input *i, const nvn_rbind *b, uint64_t addr, uint64_t size, int hit, uint64_t room, uint64_t sparse) {
    const char *access = b->rw ? "rw" : "ro";
    switch (b->kind) {
        case NVN_RB_GMEM: PD("B %llu st%d gmem %s", g_stat_pass, i->stage, access); break;
        case NVN_RB_BORDER: PD("B %llu st%d border mask=%#x", g_stat_pass, i->stage, (unsigned)addr); break;
        case NVN_RB_SBUFU: PD("B %llu st%d sbufu reg%d+%#x addr=%#llx %s", g_stat_pass, i->stage, b->reg, b->off, addr, access); break;
        case NVN_RB_SBUFQ: PD("B %llu st%d sbufq push+%#x addr=%#llx %s", g_stat_pass, i->stage, b->off, addr, access); break;
        default: PD("B %llu st%d sbufp reg%d %s addr=%#llx size=%llu %s direct=%llu sparse=%llu",
                    g_stat_pass, i->stage, b->reg, hit ? "real" : "dummy", addr, size, access, room, sparse);
    }
}
void feo_m5_ab_invalid(int kind) {
    if (kind >= NVN_RB_RT_SCENE && kind <= NVN_RB_RT_VFT) MDIE("[RED] RT argument requested outside ray-tracing dispatch");
    RED_ONCE(46, "binding kind %d not implemented", kind);
}
uint64_t feo_m5_ab_as(int stage, int reg) {
    uint64_t addr = mtl_as_bound_address((unsigned)stage, (unsigned)reg);
    nvn_as_binding asb;
    return (addr && mtl_as_acquire(addr, &asb)) ? asb.resource_id : 0;
}
int feo_m5_ab_fits(void) { return sw_on(sb_fits_mode()); }
uint64_t feo_m5_ab_ubo(ubo_local_rc *local, int stage, const nvn_rbind *b) {
    uint64_t addr = 0;
    ubo_local_read(local, stage, b->reg, b->off, 8, &addr);
    return addr;
}
void feo_m5_ab_unmapped(__unsafe_unretained NvShader *sh, uint16_t off, uint64_t addr) {
    static int noted;
    int nvn_vpool_unmapped(uint64_t);
    int sparse = (!noted || !atomic_load_explicit(&g_red_once[165], memory_order_relaxed)) && nvn_vpool_unmapped(addr);
    if (sparse && !noted) {
        noted = 1;
        MLOG("shader %s: the buffer address the game pushed at c[24] + %#x, %#llx, is an unmapped page of a sparse pool: bound to the zero buffer, as the GPU reads such a page as 0 (frame %llu)",
             sh->key, off, addr, (unsigned long long)atomic_load(&g_cur_frame));
    } else if (!sparse && !atomic_load_explicit(&g_red_once[165], memory_order_relaxed)) {
        char note[400]; dm_gfx_addr_note(addr, note, sizeof note);
        RED_ONCE(165, "shader %s: the buffer address the game pushed at c[24] + %#x is %#llx, in no memory pool: bound to a dummy buffer (frame %llu;%s)",
                 sh->key, off, addr, (unsigned long long)atomic_load(&g_cur_frame), note);
    }
}
void feo_m5_ab_partial(uint64_t addr, uint64_t size, uint64_t covered) {
    static int once;
    if (!once++) MLOG("storage buffer %#llx bound with %llu bytes, first Metal buffer covers %llu bytes (first such binding)", addr, size, covered);
}
int feo_m5_ab_queue(__unsafe_unretained NvShader *sh, uint64_t addr, uint64_t size, feo_ab_mapping *m) {
    sbq_slot *slot = mtl_sb_snap_on() ? sbq_find(sh, addr, size) : NULL;
    if (!slot) return 0;
    m->buf = slot->buf; m->gpu = slot->gpu; m->len = slot->len;
    return 1;
}
void feo_m5_ab_check(__unsafe_unretained NvShader *sh, int reg, void *resource) { res_check((__bridge id)resource, sh->key, reg); }
void *feo_m5_ab_new_map(void) { return (__bridge_retained void *)gmem_map_for_encode(); }
uint64_t feo_m5_ab_map(void *map, int log) {
    __unsafe_unretained id<MTLBuffer> buf = (__bridge id<MTLBuffer>)map;
    return log ? gml_take(buf) : buf.gpuAddress;
}
void feo_m5_ab_release(void *map) { (void)(__bridge_transfer id)map; }
void feo_m5_ab_end(const feo_ab_input *i, uint64_t *slots, size_t n, int global, int log) {
    args_check_addresses(&i->sh->rf, slots, n, i->stage);
    if (global >= 0) gmem_slot_note(slots + global, log ? (__bridge void *)g_gml_last : NULL);
}
uint64_t feo_m5_ab_builtin(const feo_ab_input *i, int kind, void **out) {
    __unsafe_unretained NvShader *sh = i->sh;
    __unsafe_unretained id<MTLBuffer> buf = nil;
    uint64_t gpu;
    switch (kind) {
        case NVN_RB_C1:
            c1_ensure(sh); buf = sh->c1buf ? sh->c1buf : zero_bank();
            gpu = sh->c1buf ? sh->c1_gpu + sh->c1off : zero_bank_gpu();
            break;
        case NVN_RB_SUPPORT: gpu = support_gpu(); if (g_res_check_on) buf = support_buf(); break;
        case NVN_RB_SBUFP: gpu = dummy_buf_gpu(); if (g_res_check_on) buf = dummy_buf(); break;
        default: gpu = zero_bank_gpu(); if (g_res_check_on) buf = zero_bank();
    }
    *out = (__bridge void *)buf;
    return gpu;
}
void feo_m5_ab_fill(uint8_t *cpu, int stage, int mesh, uint32_t samples, int indirect) { buffer_fill_c0(cpu, stage, mesh, samples, indirect); }
void feo_m5_ab_dispatch(void *buf, size_t off) { g_c0_dim_buf = (__bridge id<MTLBuffer>)buf; g_c0_dim_off = off; }
static int feo_ab_dispatch(__unsafe_unretained id<MTLCommandEncoder> en, __unsafe_unretained NvShader *sh, int stage, int vertex, const rt_argument_values *rt, int fast) {
    if ((unsigned)stage >= NVN_RESOURCE_STAGES) MDIE("argument encoding has unsupported resource stage %d", stage);
    if (!sh->rf.nb) return 1;
    if (__builtin_expect((uintptr_t)&sh->ab_buf - (uintptr_t)&sh->ab_rw != 96 ||
            (uintptr_t)&sh->ab_mtk_c0_gpu - (uintptr_t)&sh->ab_rw != 232 ||
            (uintptr_t)&sh->ab_np - (uintptr_t)sh->ab_sp_tex_ix != 108 ||
            (uintptr_t)sh->ab_gix - (uintptr_t)sh->ab_sp_tex_ix != 157 ||
            (uintptr_t)&sh->ab_push_ok - (uintptr_t)&sh->ab_cbuf_only != 16 ||
            (uintptr_t)&sh->ab_sblen_ok - (uintptr_t)&sh->ab_cbuf_only != 28, 0))
        MDIE("argument shader cache layout changed");
    const feo_ab_input i = {
        sh, en, rt, &sh->ab_rw, sh->ab_sp_tex_ix, &sh->ab_cbuf_only, sh->rf.b, &sh->ab_binst, sh->ab_mtk_dim,
        &sh->ab_hu_mask, &sh->ab_cb_mask, &sh->sb_live, stage, vertex, sh->rf.nb, sh->sb_ro,
        sh->mesh_kind, sh->rf.drv_read[0], sh->rf.htab, sh->rf.pool, sh->rf.border, sh->rf.sblen,
        sh->rf.tbias_n || sh->rf.drv_read[0] || sh->rf.drv_read[2], sh->rf.ngptr,
        sh->rf.tbias_n, sh->rf.sblen_fits, sh->rf.drv_read[2], sh->rf.dyn
    };
    return feo_m5_ab_encode(&feo_ab_clock, &i, fast);
}
static inline __attribute__((always_inline)) int encode_args(__unsafe_unretained id<MTLCommandEncoder> en, __unsafe_unretained NvShader *sh, int nvn_stage, int metal_vertex) {
    cbs_note(sh);
    za_shader((__bridge const void *)sh, sh->key[0] ? sh->key : sh->builtin ? sh->builtin : "?");
    AP_B;
    int result = feo_ab_dispatch(en, sh, nvn_stage, metal_vertex, NULL, 1);
    AP_E(3);
    return result;
}
static int encode_args_full(__unsafe_unretained id<MTLCommandEncoder> en, __unsafe_unretained NvShader *sh, int nvn_stage, int metal_vertex, const rt_argument_values *rt) {
    return feo_ab_dispatch(en, sh, nvn_stage, metal_vertex, rt, 0);
}
"#;
