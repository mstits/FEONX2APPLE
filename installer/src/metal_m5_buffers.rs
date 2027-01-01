//! The replay driver owns the Metal objects. Rust builds and updates the
//! shader-visible tables, borrowing those objects for the current submission.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static id<MTLBuffer> gmem_map_ex(int commit_res) {",
        "// Argument encoding reuses",
        r#"
typedef int (*m5_query)(uint64_t, uint64_t);
typedef struct {
    pool_ent *pools; const int *order; int count, previous_count;
    const void *previous; uint64_t zero; void *buffer; _Atomic int *wide;
    int (*meets)(uintptr_t, uintptr_t); int (*skip)(const pool_ent *); void (*materialize)(pool_ent *);
    void (*unlock)(void); void *(*allocate)(void *, size_t, uint64_t *);
    int overflow; size_t tail, radix;
} m5_directory;
_Static_assert(DMSH_GMEM_HDR_WORD == 131072 && DMSH_GMEM_HDR_WORDS == 12 &&
    DMSH_GMEM_MAP_ENTRIES == 16384 && DMSH_GMEM_MAP_ENTRY == 32 &&
    sizeof(pool_ent) == 104 && offsetof(pool_ent, gmem_skip) == 100 && REACH_SPAN == 3, "Raw pool directory ABI");
extern int feo_m5_directory(m5_directory *);
static void m5_resident(pool_ent *p) { pool_materialize(p); res_add(p->buf); p->res = 1; g_pool_res_n++; }
static void m5_pool_unlock(void) { os_unfair_lock_unlock(&g_mu); }
static void *m5_allocate_map(void *slot, size_t bytes, uint64_t *gpu) {
    id<MTLBuffer> b = [g_dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    if (!b) MDIE("raw global memory: out of memory for pool table buffer");
    *(__strong id<MTLBuffer> *)slot = b; *gpu = b.gpuAddress;
    return b.contents;
}
static id<MTLBuffer> gmem_map_ex(int commit_res) {
    if (big_can_drain_now()) big_prepare_gmem();
    uint64_t gen = atomic_load(&g_pool_gen);
    if (g_gmem_buf && g_gmem_gen == gen) return g_gmem_buf;
    if (!g_gmem_zero_buf) {
        g_gmem_zero_buf = [g_dev newBufferWithLength:NVN_GMEM_ZERO_BANK_BYTES options:MTLResourceStorageModeShared];
        if (!g_gmem_zero_buf) MDIE("raw global memory: out of memory for zero bank");
        memset(g_gmem_zero_buf.contents, 0, NVN_GMEM_ZERO_BANK_BYTES);
        res_add(g_gmem_zero_buf);
    }
    id<MTLBuffer> b = nil;
    os_unfair_lock_lock(&g_mu);
    g_gmem_active = 1;
    for (int k = 0; k < g_nbig; k++) if (!g_big[k].full && addr_meets(g_big[k].lo, g_big[k].hi)) big_full_locked(&g_big[k], "raw global memory's pool table");
    gen = atomic_load(&g_pool_gen); pidx_sort();
    m5_directory d = {g_pools, g_pidx, g_npool, g_gmem_n, g_gmem_buf.contents, g_gmem_zero_buf.gpuAddress, &b,
        &g_gmem_need_radix, addr_meets, pool_vtex_skippable_locked, m5_resident, m5_pool_unlock, m5_allocate_map, 0, 0, 0};
    int n = feo_m5_directory(&d); // releases g_mu after the residency walk
    if (n < 0) MDIE("raw global memory: out of memory for wide-VA radix fallback");
    if (!n) { g_gmem_gen = gen; return g_gmem_buf; }
    if (d.overflow) RED_ONCE(140, "raw global memory: %d more memory pools than the %d entries of the pool table; addresses in them are not reached", d.overflow, DMSH_GMEM_MAP_ENTRIES - 1);
    res_add(b);
    if (commit_res) res_commit();
    if (g_gmem_buf) defer_obj_release(g_gmem_buf);
    g_gmem_buf = b; g_gmem_gen = gen; g_gmem_n = n;
    { static int said; if (!said++) MLOG("raw global memory: pool table of %d ranges (%zu KB unified L1/L2%s, pool generation %llu), rebuilt whenever a pool comes or goes", n - 1, d.tail >> 8, d.radix ? " + wide-VA radix fallback" : "", (unsigned long long)gen); }
    return b;
}
"#,
    )?;
    splice(
        src,
        "static void gmem_discover(NvShader *sh, int stage) {",
        "// An argument block holds",
        r#"
typedef struct { uint64_t lo, hi; } m5_span;
typedef struct { m5_span ranges[32]; uint64_t generation; size_t count, next; } m5_known;
typedef struct {
    _Atomic uint64_t *generation, *bindings, *reads, *added, *bytes;
    int (*pending)(uint64_t, uint64_t, void *, int *); m5_query readable, mapped;
    int (*lookup)(uint64_t, m5_span *); void (*touch)(const void *, uint64_t), (*address)(const void *, uint64_t);
} m5_discovery;
_Static_assert(sizeof(struct nvn_gptr) == 4 && offsetof(struct nvn_gptr, off) == 2, "Raw pointer ABI");
extern void feo_m5_discover(const m5_discovery *, m5_known *, const struct nvn_gptr *, int, const p_bind_buf *);
static int m5_lookup(uint64_t ptr, m5_span *span) {
    os_unfair_lock_lock(&g_mu);
    int b = big_of(ptr), p = b < 0 ? pool_held_base(ptr, 1) : -1;
    if (b >= 0) *span = (m5_span){g_big[b].lo, g_big[b].hi};
    else if (p >= 0) *span = (m5_span){g_pools[p].lo, g_pools[p].hi};
    int fresh = span->hi > span->lo && !addr_meets(span->lo, span->hi);
    os_unfair_lock_unlock(&g_mu);
    return fresh;
}
static void gmem_discover(NvShader *sh, int stage) {
    static m5_known known;
    static const m5_discovery api = {&g_pool_gen, &g_gptr_bindings, &g_gptr_reads, &g_gptr_added, &g_gptr_bytes,
        pend_read, nvn_host_readable, mtl_addr_known, m5_lookup, mtl_vtouch_add, mtl_pool_addressed};
    feo_m5_discover(&api, &known, sh->rf.gptr, sh->rf.ngptr, S.ssbo[stage]);
}
"#,
    )?;
    splice(
        src,
        "typedef struct {\n    ubo_rc_ent *cache;",
        "static inline __attribute__((always_inline)) uint32_t ubo_handle(",
        r#"
typedef struct { const uint8_t *base[16]; uint64_t sz[16]; uint16_t probed; } ubo_local_rc;
typedef struct {
    const p_bind_buf (*slots)[16]; ubo_rc_ent (*cache)[16];
    const uint64_t (*textures)[256], (*samplers)[128]; const int *tex_base, *samp_base;
    const feo_buffer_access *access;
    int *pending, *storage_over, *pending_over, *deferred; uint64_t *dirty;
    int (*replay)(void); uint64_t (*pool)(void), (*sparse)(void); int (*snapshots)(uint64_t);
    uint64_t (*c2)(int, unsigned), (*bound)(int, int); int (*zero)(void);
} m5_uniform;
_Static_assert(sizeof(ubo_rc_ent) == 56 && sizeof(ubo_local_rc) == 264 && NVN_RESOURCE_STAGES == 7 &&
    NVN_RB_SAMPT == 11 && NVN_RB_TEXU == 13 && NVN_RB_SAMPU == 14 && NVN_RB_SAMPI == 15 &&
    NVN_RB_TEXA == 19 && NVN_RB_SAMPH == 25 && SAMP_POOL_ZERO == -1, "Uniform replay ABI");
static int m5_replay(void) { return pc_tp() == g_pc_rep_tp; }
static inline int buffer_snapshots(uint64_t size) { return g_ubq_cur_tab && size <= UBQ_MAX && mtl_ub_snap_mode() >= 2; }
static const m5_uniform m5_u = {S.ubo, g_ubo_rc, S.tex, S.samp, &S.tex_base, &S.samp_base, &buffer_access,
    &g_npend, &g_sbw_over, &g_pend_over, &g_nubd, &g_ubo_rc_gen, m5_replay, pool_gen_cur, nvn_sparse_gen_fast,
    buffer_snapshots, c2_handle, bound_tex, tex_slot0_id};
extern int feo_m5_read(const m5_uniform *, ubo_local_rc *, int, int, int, size_t, void *);
extern const uint8_t *feo_m5_base(const m5_uniform *, int, int, uint64_t *);
extern uint32_t feo_m5_handle(const m5_uniform *, ubo_local_rc *, int, const nvn_rbind *);
extern int feo_m5_sampler(const m5_uniform *, ubo_local_rc *, int, const nvn_rbind *, int);
extern int feo_m5_bound_sampler(const m5_uniform *, ubo_local_rc *, int, const nvn_rbind *);
extern int feo_m5_pair(const m5_uniform *, int, const nvn_rbind *, const nvn_rbind *, int);
static int ubo_read(int st, int reg, int off, size_t n, void *out) { return feo_m5_read(&m5_u, NULL, st, reg, off, n, out); }
static const uint8_t *ubo_rc_base(int st, int reg, uint64_t *size) { return feo_m5_base(&m5_u, st, reg, size); }
static int ubo_local_read(ubo_local_rc *rc, int st, int reg, int off, size_t n, void *out) { return feo_m5_read(&m5_u, rc, st, reg, off, n, out); }
static uint32_t ubo_local_handle(ubo_local_rc *rc, int st, int reg, int off) { uint32_t h; ubo_local_read(rc, st, reg, off, 4, &h); return h; }
static uint32_t ubo_local_bind_handle(ubo_local_rc *rc, int st, const nvn_rbind *b) { return feo_m5_handle(&m5_u, rc, st, b); }
"#,
    )?;
    splice(
        src,
        "// The handle a TEXU / SAMPU binding reads:",
        "// A handle in uniform memory is relative",
        r#"static uint32_t ubo_bind_handle(int stage, const nvn_rbind *b) { return feo_m5_handle(&m5_u, NULL, stage, b); }
"#,
    )?;
    splice(
        src,
        "// A SAMPU binding's sampler ID:",
        "// Mip level count of a registered texture",
        r#"static int sampu_id_rc(ubo_local_rc *rc, int st, const nvn_rbind *b, int k) { return feo_m5_sampler(&m5_u, rc, st, b, k); }
static int sampu_id(int st, const nvn_rbind *b, int k) { return sampu_id_rc(NULL, st, b, k); }
"#,
    )?;
    splice(
        src,
        "static int samp_tex_id(__unsafe_unretained NvShader *sh, int nvn_stage, const nvn_rbind *b) {",
        "static inline void aniso_lone_log(",
        r#"static int samp_tex_id(__unsafe_unretained NvShader *sh, int stage, const nvn_rbind *b) {
    return feo_m5_pair(&m5_u, stage, b, sh->rf.b, sh->rf.nb);
}
"#,
    )?;
    splice(
        src,
        "static inline __attribute__((always_inline)) int bind_sid_rc(",
        "// Whether a draw of sh binds a sampler",
        r#"static int bind_sid_rc(ubo_local_rc *rc, int st, const nvn_rbind *b) { return feo_m5_bound_sampler(&m5_u, rc, st, b); }
static int bind_sid(int st, const nvn_rbind *b) { return bind_sid_rc(NULL, st, b); }
"#,
    )?;
    splice(
        src,
        "static int border_need(__unsafe_unretained NvShader *sh, int nvn_stage) {",
        "// pso_key.border of a draw",
        r#"typedef struct {
    typeof(g_bdc[0]) *cache; uint64_t *arguments; _Atomic uint64_t *feedback, *registration;
    uint64_t *submission; os_unfair_lock *lock; int *count; uint8_t **valid; samp_par **samplers;
} m5_border;
_Static_assert(sizeof(g_bdc[0]) == 72 && sizeof(samp_par) == 40 && offsetof(samp_par, border) == 24, "Border cache ABI");
extern int feo_m5_border(const m5_uniform *, const m5_border *, const void *, int, const nvn_rbind *, int, uint8_t *);
static int border_need(__unsafe_unretained NvShader *sh, int stage) {
    if (!sh || !sh->rf.border) return 0;
    if (border_keep_on()) return 1;
    if (!atomic_load_explicit(&g_border_any, memory_order_relaxed)) return 0;
    static const m5_border state = {g_bdc, g_args_gen, &g_fbc_gen, &g_reg_gen, &g_sub_reg_gen, &g_rmu, &g_nsreg, &g_sreg_ok, &g_sreg};
    return feo_m5_border(&m5_u, &state, (__bridge const void *)sh, stage, sh->rf.b, sh->rf.nb, &sh->bd_sampu);
}
"#,
    )?;
    splice(
        src,
        "static void htab_emit(htab_snap *p) {",
        "static uint32_t g_dispatch_dim[3];",
        r#"typedef arena_at (*m5_take_fn)(size_t, __unsafe_unretained id<MTLBuffer> *);
typedef struct {
    htab_snap *tables; unsigned *next; _Atomic uint64_t *reg, *serial;
    uint64_t *epoch, *pass, *sub, *transient, *reads, *generation;
    int (*written)(const htab_snap *, uint64_t, uint64_t); m5_take_fn take;
    void (*mark)(int); uint64_t (*dummy)(const nvn_rbind *), (*sampler)(int, uint32_t);
    uint64_t (*texture)(int, int, uint64_t *, uint32_t *, uint32_t *);
    uint64_t (*clock)(void); void (*report)(uint64_t, const nvn_rbind *, uint32_t);
} m5_table_api;
_Static_assert(sizeof(htab_snap) == 168 && offsetof(htab_snap, copy) == 88 && HTAB_SNAPS == 64 &&
    MTLTextureTypeTextureBuffer == 9 && DMSH_POOL_HEAD == 16 && DMSH_POOL_BIAS == 4, "Uniform handle table ABI");
extern htab_snap *feo_m5_table(const m5_table_api *, const m5_uniform *, int, const nvn_rbind *);
static void m5_mark(int tid) { if (tid >= 0 && tid < g_ntreg) g_treg[tid].used = g_tu_now; }
static uint64_t m5_dummy(const nvn_rbind *b) {
    if (b->kind == NVN_RB_SAMPH) return dummy_samp_rid();
    return dummy_tex(b->dtt, b->dpf) ? g_dummy_tex_rid[b->dtt % DMY_NT][b->dpf & 3] : 0;
}
static uint64_t m5_sampler(int sid, uint32_t word) {
    if (!samp_known(sid) || !samp_fast(sid)) return 0;
    int tid = (atomic_load_explicit(&g_has_rect_tex, memory_order_relaxed) || (sid > 0 && g_srid_g[sid])) ? ubo_tex_id(word) : -1;
    if (tid >= 0 && treg_is_rect(tid)) { uint64_t ru; return samp_rect(sid, 0, &ru) ? ru : samp_rid(sid); }
    return tid >= 0 && sid > 0 && g_srid_g[sid] && !nvn_aniso_tex(treg_levels(tid)) ? g_srid_g[sid] : samp_rid(sid);
}
static uint64_t m5_texture(int tid, int type, uint64_t *serial, uint32_t *lead, uint32_t *retired) {
    if (tid < 0 || tid >= g_ntreg || !g_treg[tid].ok || g_treg[tid].gone || (!g_treg[tid].view && !tex_storage_live(&g_treg[tid].t))) return 0;
    void *tv = NULL; uint8_t vtt = 0; uint64_t rid = tex_fast_rid_meta(tid, &tv, &vtt, NULL);
    __unsafe_unretained id<MTLTexture> t = (__bridge id<MTLTexture>)tv;
    if (!t || !treg_fam_valid(tid, t)) return 0;
    if (vtt != type) { rid = 0; t = tex_fit_view(tid, t, (MTLTextureType)type, &rid); if (!t) return 0; }
    if (type == MTLTextureTypeTextureBuffer) *lead = tbuf_lead(tid, t);
    if (g_res_check_on) res_check(t, "htab_gpu", tid);
    *serial = g_treg[tid].t.serial;
    if (g_treg[tid].retired) *retired |= g_treg[tid].transient_sub == g_sub_serial ? 1 : 2;
    return rid;
}
static void m5_table_report(uint64_t t0, const nvn_rbind *b, uint32_t n) {
    static mach_timebase_info_data_t tb; if (!tb.denom) mach_timebase_info(&tb);
    double ms = (double)(mach_absolute_time() - t0) * tb.numer / tb.denom / 1e6; g_stat_htab_ms += ms;
    if (g_stat_htab_builds++ < 16 || g_stat_htab_builds % 1000 == 0)
        MLOG("table of a uniform buffer's handles: %s of %u elements from slot %d +%#x, built in %.3f ms (%llu builds, %.0f ms in all, %llu reads)", b->kind == NVN_RB_SAMPH ? "samplers" : "textures", n, b->reg, b->off, ms, (unsigned long long)g_stat_htab_builds, g_stat_htab_ms, (unsigned long long)g_stat_htab_reads);
}
static uint64_t htab_gpu(int stage, const nvn_rbind *b, __unsafe_unretained id<MTLBuffer> *out) {
    static const m5_table_api api = {g_htab, &g_htab_next, &g_reg_gen, &g_ser_gen, &g_arena_epoch, &g_pass.serial,
        &g_sub_serial, &g_treg_trans_gen, &g_stat_htab_reads, &g_psnap_gen, htab_written, arena_take_u,
        m5_mark, m5_dummy, m5_sampler, m5_texture, mach_absolute_time, m5_table_report};
    g_htab_last = feo_m5_table(&api, &m5_u, stage, b);
    *out = g_htab_last->buf;
    return g_htab_last->gpu;
}
"#,
    )?;
    splice(
        src,
        "static inline uint64_t ub_pad_live(",
        "static uint64_t cbsize_table(int nvn_stage,",
        r#"enum { UBS_N = 4096, CBSIZE_WORDS = 16 };
static uint64_t g_ubs_gen;
static struct { uint64_t addr, len, copy_len, sub, epoch, ubs_gen, gpu; __unsafe_unretained id<MTLBuffer> buf; } g_ubs[UBS_N];
static struct { uint32_t d[CBSIZE_WORDS]; uint64_t gpu, epoch, sgen; __unsafe_unretained id<MTLBuffer> buf; } g_cbsc[NVN_RESOURCE_STAGES];
static struct { uint64_t addr, len, gen, gpu; void *mb; pc_ent pc;
    uint64_t snap_clen, snap_sub, snap_fence, snap_epoch, snap_sbw, snap_ubs, snap_gpu; const void *snap_ubq; int snap_pend; void *snap_buf; } g_cbm[NVN_RESOURCE_STAGES][16];
_Static_assert(sizeof(pc_ent) == 80 && sizeof(g_cbm[0][0]) == 200 && sizeof(ub_pad_prep_t) == 88 &&
    sizeof(g_cbsc[0]) == 96 && DMSH_CBSIZE_SLOTS == 14 && UBQ_MAX == 4096 && sizeof(g_ubs[0]) == 64, "Uniform slot ABI");
typedef struct {
    const m5_uniform *uniform; ub_pad_prep_t *prepared; typeof(g_cbm[0][0]) *memo;
    typeof(g_ubs[0]) *copies; typeof(g_cbsc[0]) *sizes; uint16_t *bound; uint32_t *pending_gen, *storage_gen;
    uint64_t *submission, *epoch, *writes, *updates, *blits, *snapshots, *size_gen;
    _Atomic uint64_t *fence; mtl_ubq **table; uint64_t *made, *bytes, *reused, *direct, *slab;
    typeof(mtl_gpu_addr) *address; typeof(mtl_pool_span) *span; typeof(vbp_lookup) *lookup;
    typeof(vbp_insert_addr) *insert; typeof(pc_get) *pool; int (*mode)(void); ubq_slot *(*clean)(uint64_t, uint64_t);
    m5_query pending, storage, live, alias, readable, deferred, covers;
    typeof(ubd_shadow) *shadow; typeof(ubp_get) *partial; void (*track)(uint64_t, uint64_t);
    m5_take_fn take; const uint8_t *(*contents)(void *);
    void (*blit)(int, uint64_t, uint64_t, void *, uint64_t, void *, uint64_t);
    uint64_t (*zero)(__unsafe_unretained id<MTLBuffer> *);
    void (*report)(int, void *, int, int, const p_bind_buf *, uint64_t, uint32_t);
} m5_slot_api;
static void m5_track(uint64_t lo, uint64_t hi) {
    if (!g_gml_on) return;
    pthread_mutex_lock(&g_gsr_mu);
    uint64_t i = g_gsr_n++ % GSR_N;
    g_gsr[i].fence = g_fence + 1; g_gsr[i].lo = lo; g_gsr[i].hi = hi;
    pthread_mutex_unlock(&g_gsr_mu);
}
static const uint8_t *m5_contents(void *b) { return [(__bridge id<MTLBuffer>)b contents]; }
static void m5_blit(int st, uint64_t lo, uint64_t live, void *src, uint64_t mo, void *dst, uint64_t off) {
    enc_b_copy_buffer(blit_buf(lo, lo + live, 0, 0), (__bridge id<MTLBuffer>)src, mo, (__bridge id<MTLBuffer>)dst, off, live);
    if (st == 5) g_dsp_game_bar = 1;
}
static uint64_t m5_zero(__unsafe_unretained id<MTLBuffer> *out) { *out = zero_bank(); return zero_bank_gpu(); }
static void m5_slot_report(int reason, void *shader, int st, int reg, const p_bind_buf *u, uint64_t live, uint32_t need) {
    __unsafe_unretained NvShader *sh = (__bridge NvShader *)shader;
    if (reason == 0) {
        if (cb_miss_first(sh->key, st, reg, u && u->addr)) {
            char note[400] = ""; if (u && u->addr) dm_gfx_addr_note(u->addr, note, sizeof note);
            MLOG("[RED] stage %d cb%d has no uniform buffer bound: shader %s, address %#llx size %#llx (frame %llu)%s", st, reg, sh->key, u ? (unsigned long long)u->addr : 0ull, u ? (unsigned long long)u->size : 0ull, (unsigned long long)atomic_load(&g_cur_frame), note);
        }
    } else if (reason == 1) {
        static int noted; if (!noted++) MLOG("stage %d cb%d is bound empty by the game (address %#llx, size 0): shader %s reads it as 0, as a read past a binding's size is (frame %llu)", st, reg, (unsigned long long)u->addr, sh->key, (unsigned long long)atomic_load(&g_cur_frame));
    } else if (reason == 2) {
        RED_ONCE(209, "short uniform slot %d of shader %s (stage %d, %llu bytes < %u) had an unprepared GPU writer: falling back to current memory", reg, sh->key, st, (unsigned long long)live, need);
    } else if (reason == 3) {
        uint64_t n = ++g_ub_short;
        if (!(sh->logged & 16)) { sh->logged |= 16; static int nlog; if (nlog++ < 16) MLOG("uniform slot %d of shader %s (stage %d) is bound with %llu bytes (%llu readable, a multiple of 256) and read up to byte %u at fixed offsets: it is encoded with zeros past those (%llu such encodes so far)", reg, sh->key, st, (unsigned long long)u->size, (unsigned long long)live, need, (unsigned long long)n); }
    } else {
        RED_ONCE(92, "a uniform update deferred inside the pass covers only part of the binding (stage %d cb%d): the content before the update is read", st, reg);
    }
}
static const m5_slot_api m5_slots = {
    &m5_u, g_ubpad_prep[0], g_cbm[0], g_ubs, g_cbsc, S.ubo_set, &g_pend_gen, &g_sbw_gen, &g_sub_serial, &g_arena_epoch,
    &g_wr_epoch, &g_ubd_ver, &g_ubpad_blits, &g_ubs_gen, g_cbsize_gen, &g_fence, &g_ubq_cur_tab,
    &g_ubs_made, &g_ubs_bytes, &g_ubs_reused, &g_ubs_direct, &g_ubs_sub, mtl_gpu_addr, mtl_pool_span, vbp_lookup,
    vbp_insert_addr, pc_get, mtl_ub_snap_mode, ubq_find_clean, pend_hits, sbw_hits, gw_live, nvn_sparse_read_alias,
    nvn_host_readable, ubd_hits, ubd_covers, ubd_shadow, ubp_get, m5_track, arena_take_u, m5_contents, m5_blit, m5_zero, m5_slot_report
};
extern uint8_t feo_buffer_fixes(const nvn_rbind *, int, uint8_t *, uint32_t *, uint32_t *);
extern int feo_m5_prepare(const m5_slot_api *, int, int, const uint32_t *, uint8_t, const uint8_t *, const uint32_t *, const uint32_t *);
extern uint64_t feo_m5_slot(const m5_slot_api *, void *, int, const uint32_t *, const nvn_rbind *, uint64_t, __unsafe_unretained id<MTLBuffer> *);
extern uint64_t feo_m5_sizes(const m5_slot_api *, int, __unsafe_unretained id<MTLBuffer> *);
static inline int ub_padded_prepare_sh(__unsafe_unretained NvShader *sh, int st, int prepare) {
    if ((unsigned)st >= NVN_RESOURCE_STAGES) return 0;
    if (!sh->ub_fix_init) {
        sh->ub_fix_n = feo_buffer_fixes(sh->rf.b, sh->rf.nb, sh->ub_fix_reg, sh->ub_fix_short, sh->ub_fix_need);
        sh->ub_fix_init = 1;
    }
    return sh->ub_fix_n && feo_m5_prepare(&m5_slots, st, prepare, sh->cb_ext, sh->ub_fix_n, sh->ub_fix_reg, sh->ub_fix_short, sh->ub_fix_need);
}
static inline uint64_t cbuf_slot_u(__unsafe_unretained NvShader *sh, int stage, const nvn_rbind *b, uint64_t gen, __unsafe_unretained id<MTLBuffer> *out) {
    *out = nil;
    return feo_m5_slot(&m5_slots, (__bridge void *)sh, stage, sh->cb_ext, b, gen, out);
}
static inline uint64_t cbsize_table_u(int stage, __unsafe_unretained id<MTLBuffer> *out) {
    *out = nil;
    return feo_m5_sizes(&m5_slots, stage, out);
}
"#,
    )?;
    splice(
        src,
        "enum { CB_MISS_MAX = 64 };",
        "static uint64_t g_ubs_made,",
        r#"extern int feo_m5_missing(const char *, int, int, int);
static int cb_miss_first(const char *name, int stage, int reg, int unmapped) {
    int result = feo_m5_missing(name, stage, reg, unmapped);
    if (result < 0) MLOG("[RED] more than 64 uniform slots have no buffer bound: the others are not listed");
    return result > 0;
}
"#,
    )?;
    splice(
        src,
        "static inline void sblen_put_len(",
        "static void sblen_put(uint32_t *t,",
        r#"extern void feo_m5_length(uint32_t *, uint8_t, uint64_t, uint64_t);
extern int feo_m5_bounded(_Atomic uint32_t *, int, const nvn_rbind *, const p_bind_buf *, uint64_t, uint64_t, int, int);
static inline void sblen_put_len(uint32_t *t, const nvn_rbind *b, uint64_t len, uint64_t off) { feo_m5_length(t, b->sbx, len, off); }
static void sb_note(__unsafe_unretained NvShader *sh, const nvn_rbind *b, const p_bind_buf *u, uint64_t room) {
    if (!feo_m5_bounded(&sh->sb_live, sh->rf.sblen_fits, b, u, 0, room, 0, 0)) return;
    g_sb_flip = 1;
    static int n; if (n++ < 16) MLOG("shader %s: bounded storage binding kind %d reg %d sbx %u (addr %#llx, size %llu, Metal buffer room %llu) keeps its length-table tests", sh->key, b->kind, b->reg, b->sbx,
        u ? (unsigned long long)u->addr : 0ull, u ? (unsigned long long)u->size : 0ull, (unsigned long long)room);
}
static void sb_note_addr(__unsafe_unretained NvShader *sh, const nvn_rbind *b, uint64_t addr, int hit, int whole_ord) {
    if (!feo_m5_bounded(&sh->sb_live, sh->rf.sblen_fits, b, NULL, addr, 0, hit, whole_ord)) return;
    g_sb_flip = 1;
    static int n; if (n++ < 16) MLOG("shader %s: bounded storage binding kind %d reg %d sbx %u (addr %#llx, hit %d, whole_ord %d) keeps its length-table tests", sh->key, b->kind, b->reg, b->sbx, (unsigned long long)addr, hit, whole_ord);
}
"#,
    )?;
    splice(
        src,
        "static void storage_initial_store(",
        "enum { SBUF_MAPS =",
        r#"extern void feo_m5_store(const p_bind_buf *, uint64_t, uint32_t, typeof(mtl_addr) *, typeof(nvn_sparse_buffer_pages) *, typeof(sub_fill_buffer) *);
static void storage_initial_store(const p_bind_buf *u, uint64_t word, uint32_t value) {
    feo_m5_store(u, word, value, mtl_addr, nvn_sparse_buffer_pages, sub_fill_buffer);
}
"#,
    )?;
    splice(
        src,
        "static uint64_t sbuf_sparse(",
        "// Whether a block of sh can be patched",
        r#"typedef struct {
    typeof(g_sbuf_maps[0]) *entries; uint64_t (*sparse)(void), (*pool)(void);
    typeof(nvn_sparse_buffer_pages) *pages; void (*replace)(size_t, const uint8_t **, uint64_t); uint64_t (*address)(void *);
} m5_storage;
_Static_assert(DMSH_SBLEN_SLOTS == 32 && SBUF_MAPS == 64 && sizeof(g_sbuf_maps[0]) == 56 &&
    NVN_RB_SBUFP == 6 && NVN_RB_UBOP == 12, "Sparse storage ABI");
extern uint64_t feo_m5_sparse(const m5_storage *, uint32_t *, const nvn_rbind *, uint64_t, uint64_t, uint64_t);
static uint64_t m5_buffer_address(void *buffer) { return [(__bridge id<MTLBuffer>)buffer gpuAddress]; }
static void m5_replace_pages(size_t i, const uint8_t **source, uint64_t count) {
    id<MTLBuffer> table = nil;
    if (source) {
        table = [g_dev newBufferWithLength:count * sizeof(uint64_t) options:MTLResourceStorageModeShared];
        if (!table) MDIE("sparse storage page table of %llu pages", (unsigned long long)count);
        extern void feo_buffer_pages(const uint8_t **, uint64_t, uint64_t *, typeof(mtl_gpu_addr) *);
        feo_buffer_pages(source, count, table.contents, mtl_gpu_addr);
        free(source);
        res_add(table);
        res_commit();
    }
    if (g_sbuf_maps[i].pages) { defer_obj_release(g_sbuf_maps[i].pages); g_sbuf_epoch++; }
    g_sbuf_maps[i].pages = table;
}
static uint64_t sbuf_sparse(uint32_t *t, const nvn_rbind *b, uint64_t addr, uint64_t size, uint64_t direct_end) {
    static const m5_storage api = {g_sbuf_maps, nvn_sparse_gen, pool_gen_cur, nvn_sparse_buffer_pages, m5_replace_pages, m5_buffer_address};
    return feo_m5_sparse(&api, t, b, addr, size, direct_end);
}
"#,
    )?;
    splice(
        src,
        "static cbs_list *cbs_take(void) {",
        "static void cbs_feedback(cbs_list *l, NSError *err, const char *where) {",
        r#"_Static_assert(CBS_KEY == 24 && ZA_SHOW == 4 && ZA_TEXT == 176 && sizeof(cbs_list) == 712 &&
    sizeof(cbs_ent) == 28 && sizeof(cbs_tally_ent) == 32, "Command feedback ABI");
typedef void (*m5_event)(const char *);
static void m5_feedback_log(const char *text) { MLOG("%s", text); }
extern cbs_list *feo_m5_take_list(const cbs_ent *, uint32_t, const char (*)[ZA_TEXT], uint32_t);
extern void feo_m5_tally(const cbs_list *, cbs_tally_ent **, uint32_t *, uint32_t *, uint64_t, uint64_t, uint64_t, const char *, m5_event);
static cbs_list *cbs_take(void) {
    cbs_list *l = feo_m5_take_list(g_cbs, g_cbs_n, g_za, g_za_n);
    g_cbs_n = 0; g_cbs_serial++; g_za_n = 0;
    return l;
}
"#,
    )?;
    splice(
        src,
        "        cbs_tally_add(l);",
        "        pthread_mutex_unlock(&g_cbs_mu);",
        r#"        feo_m5_tally(l, &g_cbs_tally, &g_cbs_tally_n, &g_cbs_tally_cap, nth, g_cbs_serial - 1, g_za_total, where, m5_feedback_log);
"#,
    )?;
    splice(
        src,
        "static void cbs_fly_put(uint64_t fence, const cbs_list *l) {",
        "// The last IND_FLY",
        r#"extern void feo_m5_save_list(typeof(g_cbs_fly[0]) *, uint32_t *, uint64_t, const cbs_list *);
static void cbs_fly_put(uint64_t fence, const cbs_list *l) {
    pthread_mutex_lock(&g_cbs_mu);
    feo_m5_save_list(g_cbs_fly, &g_cbs_fly_i, fence, l);
    pthread_mutex_unlock(&g_cbs_mu);
}
"#,
    )?;
    splice(
        src,
        "static void cbs_fly_report_locked(uint64_t fence) {",
        "static void cbs_fly_report(uint64_t fence) {",
        r#"_Static_assert(IND_FLY == 64 && CBS_FLY == 64 && sizeof(g_ind_fly[0]) == 56, "In-flight command ABI");
extern void feo_m5_flight(const void *, const void *, uint64_t, typeof(m5_contents) *, m5_event);
static void cbs_fly_report_locked(uint64_t fence) {
    feo_m5_flight(g_cbs_fly, g_ind_fly, fence, m5_contents, m5_feedback_log);
}
"#,
    )?;
    splice(
        src,
        "static void gml_read(id<MTLBuffer> b, id<MTLBuffer> map, int predicted, uint64_t fence, NSMutableData *writes) {",
        "    const uint32_t *w = (const uint32_t *)b.contents;",
        r#"typedef struct { double min, max; } m5_ages;
static double m5_age(uint64_t lo, uint64_t hi, uint16_t index, uint16_t learned, uint64_t now) {
    os_unfair_lock_lock(&g_mu);
    int p = pool_peek(lo);
    double age = p >= 0 ? (double)(now - g_pools[p].born) / 1e6 : -1;
    os_unfair_lock_unlock(&g_mu);
    if (learned <= 64) MLOG("raw global memory: stores reach %#llx..%#llx (pool table entry %d)", (unsigned long long)lo, (unsigned long long)hi, index);
    return age;
}
extern m5_ages feo_m5_collect(const feo_gml_hit *, int, const uint8_t *, void *, uint64_t, typeof(m5_age) *);
extern void feo_m5_writeback(void *, size_t, typeof(nvn_shadow_writeback) *);
static void gml_read(id<MTLBuffer> b, id<MTLBuffer> map, int predicted, uint64_t fence, NSMutableData *writes) {
"#,
    )?;
    splice(
        src,
        "    for (int i = 0; i < report.count; ++i) {",
        "    uint64_t logs = g_gml_logs,",
        r#"    size_t base = writes.length;
    if (writes && report.count) [writes increaseLengthBy:(size_t)report.count * sizeof(m5_span)];
    void *out = writes && report.count ? (uint8_t *)writes.mutableBytes + base : NULL;
    m5_ages ages = feo_m5_collect(report.hits, report.count, t, out, now, m5_age);
    age_lo = ages.min; age_hi = ages.max;
"#,
    )?;
    splice(
        src,
        "    size_t count = writes.length / sizeof(post_op);",
        "static uint64_t gml_take(id<MTLBuffer> map) {",
        r#"    feo_m5_writeback(writes.mutableBytes, writes.length / sizeof(m5_span), nvn_shadow_writeback);
}
typedef void (*m5_ranges)(const uint64_t *, const uint64_t *, int);
typedef struct {
    uint32_t *storage_gen; uint64_t *dirty, *handles; const void *report;
    uint64_t *report_gen, *drain_sub, *drain_gen; int *drain_over, *vertices, *storage_over; uint32_t *pending_gen;
    uint64_t *report_sub, *report_key, *report_version, *draw_sub, *draw_key, *draw_version;
    uint64_t *storage_key, *storage_version, *arm_sub, *arm_key, *arm_version; int *arm_hit;
    m5_ranges record; void (*note)(uint64_t, uint64_t); m5_ranges vertex; int (*mode)(void); m5_ranges deferred;
    int (*insert)(const uint64_t *, const uint64_t *, int); uint64_t (*generation)(void);
    int (*arm)(const uint64_t *, const uint64_t *, const uint8_t *, int);
} m5_notifications;
static int m5_insert(const uint64_t *lo, const uint64_t *hi, int n) { return gwi_put(&g_sbw_w, lo, hi, 1, n, 1); }
extern int feo_m5_notify(const m5_notifications *, const uint64_t *, const uint64_t *, const uint8_t *, int, uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "    if (predict && n > 0) {\n        uint64_t key = g_gml_snap_key;",
        "    } else if (!predict) {",
        r#"    if (predict && n > 0) {
        static const m5_notifications api = {
            &g_sbw_gen, &g_ubo_rc_gen, &g_hu_gen, &g_rc_reports, &g_rc_change_gen, &g_drain_sub, &g_drain_gen, &g_drw_over,
            &g_vk_n, &g_sbw_over, &g_pend_gen, &g_gml_rc_sub, &g_gml_rc_key, &g_gml_rc_cgen,
            &g_gml_drw_sub, &g_gml_drw_key, &g_gml_drw_dgen, &g_gml_sbw_key, &g_gml_sbw_pgen,
            &g_gml_arm_sub, &g_gml_arm_key, &g_gml_arm_shgen, &g_gml_arm_hit,
            rc_gpu_write_ranges, drw_note, vk_gpu_write_ranges, mtl_ub_snap_mode, ubd_dirty_ranges, m5_insert, nvn_shadow_gen, nvn_shadow_arm_gml
        };
        shadow = feo_m5_notify(&api, g_gml_snap_lo, g_gml_snap_hi, g_gml_snap_hot, n, g_sub_serial, g_gml_snap_key);
"#,
    )?;
    Ok(())
}
