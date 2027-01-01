// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep ARC slots and teardown storage in the renderer. Metal setup,
//! allocation, lookup, and lifetime policy are implemented by Rust.
use super::splice;
use anyhow::Result;

const WANT: &str = r#"// Shader request tables are also cleared by nvn_teardown.inc.
typedef struct { const char *env; pthread_mutex_t mu, append_mu; uint64_t *tab; size_t n, cap; int has0, loaded, torn, warned; } want_list;
_Static_assert(sizeof(want_list) == 176 && offsetof(want_list, tab) == 136, "Shader request ABI");
static want_list g_bf_want = {"DM_NVN_BF_WANT", PTHREAD_MUTEX_INITIALIZER, PTHREAD_MUTEX_INITIALIZER};
static want_list g_missing_want = {"DM_NVN_MISSING_KEYS", PTHREAD_MUTEX_INITIALIZER, PTHREAD_MUTEX_INITIALIZER};
extern void feo_shader_want(want_list *, const char *, int);
void bf_want_note(const char *key) { feo_shader_want(&g_bf_want, key, 0); }
static void shader_missing_note(const char *key) { feo_shader_want(&g_missing_want, key, 1); }

"#;

const SETUP: &str = r#"static int g_rop_f16_hw_rtz;
static int g_present_queue_mode = FRONT_MAC_PQ_UNSET;
static void pool_fallback_init(void);
// +1 results keep objects live until the Rust caller has installed or used them.
static void *feo_m1_record(void *p) { return (__bridge_retained void *)rec_table((__bridge id)p); }
static void *feo_m1_clear(void) { NSError *e = nil; return (__bridge_retained void *)host_lib("clear", &e); }
static void *feo_m1_rps(void *p) { NSError *e = nil; return (__bridge_retained void *)dev_rps((__bridge MTLRenderPipelineDescriptor *)p, &e); }
static void *feo_m1_command(void) { return (__bridge_retained void *)cl_cb(); }
static void feo_m1_resident(void *p) { res_add((__bridge id<MTLAllocation>)p); }
typedef struct {
    void *dev, *classic_queue, *readbacks, *feedback, *present_feedback, *key, *main_queue, *present_queue;
    void *res[3], *copies[3], *events[2], *allocators[3], *buffers, *tables[6], *uniforms, *event, *replay_event, *keep;
    int *link; _Atomic int *link_env; int *latency, *check, *classic; _Atomic int *classic_ok;
    int *alloc_n, *mode; unsigned *vt_valid, *stride_valid, *ft_valid, *dirty; int *deswizzle, *rtz;
    int (*switch_mode)(const char *, int);
    void (*pressure)(void);
    void *(*record)(void *);
    void (*resident)(void *);
    void *(*clear)(void), *(*pipeline)(void *), *(*command)(void);
    void (*gpu_keep)(void), (*fallback)(void);
} feo_m1_device_slots;
_Static_assert(sizeof(feo_m1_device_slots) == 424 && PRESENT_UNIFORMS == 16 &&
    MTLGPUFamilyMetal4 == 5002 && MTLPixelFormatRGBA16Float == 115 && MTLCommandBufferStatusCompleted == 4 &&
    FRONT_MAC_PQ_UNSET == -2 && FRONT_MAC_PQ_AUTO == -1 && FRONT_MAC_PQ_AB == 2, "Metal initialization ABI");
const feo_m1_device_slots feo_m1_device = {
    &g_dev, &g_q, &g_present_readbacks, &g_feedback_q, &g_present_feedback_q, &g_feedback_key, &g_q4, &g_pq4,
    {&g_res, &g_tmp_res, &g_snap_res}, {&g_pring[0].cb, &g_pring[1].cb, &g_pring[2].cb}, {&g_pring_ev, &g_pres_ev},
    {g_alloc4, g_up_alloc4, g_present_alloc4}, g_present_cb, {&g_vt, &g_ft, &g_ct, &g_ot, &g_up_ct, &g_present_args},
    g_present_uv, &g_ev, &g_rx_ev, &g_keep,
    &g_dm_present_link, &g_present_link_env, &g_present_latency, &g_res_check_on, &g_classic, &g_classic_ok,
    &g_alloc_n, &g_present_queue_mode, &g_vt_valid, &g_vt_stride_valid, &g_ft_valid, &g_vbuf_dirty, &g_nvn_deswz_gpu, &g_rop_f16_hw_rtz,
    sw_mode, mem_pressure_start, feo_m1_record, feo_m1_resident, feo_m1_clear, feo_m1_rps, feo_m1_command, gpu_keep_init, pool_fallback_init
};
extern int present_queue_mode(void);
extern int present_queue_ensure(void);
extern void feo_m1_initialize(void);
void mtl_init(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{ feo_m1_initialize(); });
}

"#;

const CACHE: &str = r#"_Static_assert(sizeof(pc_ent) == 80 && offsetof(pc_ent, whole_ord) == 72, "Pool cache entry ABI");
extern _Atomic uintptr_t feo_pc_replay_tp;
#define g_pc_rep_tp atomic_load_explicit(&feo_pc_replay_tp, memory_order_relaxed)
"#;

const INDEX: &str = r#"static feo_pool_span *g_vtouch; static size_t g_nvtouch, g_vtouch_cap;
extern int vtouch_overlaps(uintptr_t, uintptr_t);
extern int vtouch_add_locked(uintptr_t, uintptr_t);
extern void vtouch_drop_range_locked(uintptr_t, uintptr_t);
extern int pool_vtex_skippable_locked(const pool_ent *);
extern void pidx_sort(void);
extern void pidx_before_swap_remove_locked(int, int);
extern int pidx_first_base_overlap(uintptr_t);
extern int big_bbuf_bound(uint64_t, uintptr_t, uintptr_t, uintptr_t *, uintptr_t *);
extern void vtex_add(uint64_t, const void *, uintptr_t, uintptr_t);
extern void vtex_del(uint64_t);
"#;

const LOOKUP: &str = r#"static void gsb_tmp_drop_range(uintptr_t, uintptr_t);
static int feo_m1_pool_upload(void) { return t_tex_upload_lookup; }
static void *feo_m1_allocate(uintptr_t lo, uintptr_t hi) { return (__bridge_retained void *)pool_buf(lo, hi); }
static void feo_m1_pool_defer(void *obj, uint64_t fence) { defer_obj_at((__bridge id)obj, 0, fence); }
typedef struct { feo_pool_span **data; size_t *count, *capacity; } feo_m1_pool_ranges;
typedef struct {
    _Atomic uint64_t *registration;
    feo_m1_pool_ranges addresses, touches;
    int *raw_table, *capacity, *order_capacity; uint64_t *adds;
    void *keep, *dead; os_unfair_lock *retire_lock; void *retire;
    _Atomic unsigned *retire_count;
    _Atomic uint64_t *open, *committed; void (**between)(void);
    int (*upload)(void);
    void *(*allocate)(uintptr_t, uintptr_t);
    void (*resident)(void *), (*commit)(void), (*defer)(void *, uint64_t);
    void (*drop_pool)(const void *), (*drop_range)(uintptr_t, uintptr_t), (*drain)(void);
    int (*can_drain)(void);
    void (*promote)(const void *, const char *);
} feo_m1_pool_slots;
_Static_assert(sizeof(feo_m1_pool_slots) == 232 && BIG_MIN == (256u << 20) && BIG_MAX == 32 &&
    REG_LOG == 32768 && REG_POOL == 2 && CLOCK_MONOTONIC == 6, "Metal pool ABI");
const feo_m1_pool_slots feo_m1_pool = {
    &g_reg_gen, {&g_addr, &g_naddr, &g_addr_cap}, {&g_vtouch, &g_nvtouch, &g_vtouch_cap},
    &g_gmem_active, &g_cap, &g_pidx_cap, &g_pool_adds, &g_keep, &g_dead_pools,
    &g_big_retire_lk, &g_big_retire, &g_big_retire_n, &g_sub_open, &g_fence, &g_pool_gone_between,
    feo_m1_pool_upload, feo_m1_allocate, feo_m1_resident, res_commit, feo_m1_pool_defer, as_drop_pool,
    gsb_tmp_drop_range, gsb_tmp_drain, big_can_drain_now, big_promote
};
extern void pool_gone_release(NSMutableArray<id<MTLBuffer>> *);
extern int big_new(big_pool *, uintptr_t, uintptr_t, uintptr_t, int);
extern void big_take_chunks_locked(big_pool *, NSMutableArray<id<MTLBuffer>> *);
extern int big_full_locked(big_pool *, const char *);
extern int pool_held(uint64_t, uint64_t);
extern int pool_held_base(uint64_t, uint64_t);
extern int pool_find(uint64_t, uint64_t);
extern int pool_peek(uint64_t);
extern uint64_t pool_wired_bytes_locked(uintptr_t, uintptr_t);
extern int mtl_pool_span_flags(uint64_t, uint64_t *, uint64_t *, uint32_t *);
extern int mtl_lookup_why_ex(uint64_t, uint64_t, const char *, void **, uint64_t *, uint64_t *, uint64_t *, int *);
extern int mtl_gpu_addr(uint64_t, uint64_t, void **, uint64_t *, uint64_t *);
extern int mtl_gpu_addr_why(uint64_t, uint64_t, void **, uint64_t *, uint64_t *, const char *);
extern int mtl_gpu_addr_len(uint64_t, uint64_t, void **, uint64_t *, uint64_t *, uint64_t *);
extern int mtl_gpu_addr_len_why(uint64_t, uint64_t, void **, uint64_t *, uint64_t *, uint64_t *, const char *);

"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// A list of shader keys the host keeps",
        "// ---------- Memory pools",
        WANT,
    )?;
    splice(
        src,
        "// One-time startup probe of hardware",
        "// No-copy buffers of finalized pools",
        SETUP,
    )?;
    splice(
        src,
        "// Address → pool cache per thread",
        "static _Atomic uint64_t g_pool_gen ",
        "",
    )?;
    splice(
        src,
        "// A second table direct-mapped by 64 KB",
        "static inline uintptr_t pc_tp(",
        CACHE,
    )?;
    splice(
        src,
        "void mtl_pc_claim(void) {",
        "static _Atomic uint64_t g_reg_gen ",
        r#"extern uint64_t pool_gen_cur(void);
extern int pc_holds(const pc_ent *, uint64_t, uint64_t);
extern const pc_ent *pc_get(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "// The changes behind g_reg_gen",
        "typedef struct { uintptr_t lo, hi; } feo_pool_span;",
        r#"enum { REG_LOG = 32768, REG_POOL = 2 };
extern void reg_bump(int, int);
extern int reg_read(uint64_t, int *, int *);
"#,
    )?;
    splice(
        src,
        "extern int feo_pool_overlaps(",
        "// Live virtual-pool ranges under g_mu",
        r#"static feo_pool_span *g_addr; static size_t g_naddr, g_addr_cap;
static int g_gmem_active;
extern int addr_meets(uintptr_t, uintptr_t);
extern int pool_in_gmem(const pool_ent *);
"#,
    )?;
    splice(
        src,
        "static feo_pool_span *g_vtouch;",
        "enum { BIG_MIN =",
        INDEX,
    )?;
    splice(
        src,
        "static void big_retire_chunks_note(",
        "static void big_retired_chunks_flush(void);",
        "extern void big_retire_chunks_note(NSArray<id<MTLBuffer>> *);\n",
    )?;
    splice(
        src,
        "static int big_of(uint64_t addr) {",
        "// Replaced pool-run ranges",
        r#"extern int big_of(uint64_t);
extern int big_by_mem(const void *);
extern int feo_pool_res_note(const void *, char *, size_t);
static int pool_res_note(id<MTLBuffer> buf, char *out, size_t len) {
    return feo_pool_res_note((__bridge const void *)buf, out, len);
}
extern void pool_materialize(pool_ent *);
extern void pool_res(int);
"#,
    )?;
    splice(
        src,
        "extern void feo_prun_note(",
        "// ---------- Submission ----------",
        LOOKUP,
    )
}
