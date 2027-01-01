//! Texture pool bookkeeping and query snapshots. Preserve the renderer's
//! lock boundaries and its ARC operations on objects shared with Metal.
use super::splice;

const LOG: &str = r#"typedef __typeof__(g_plog[0]) feo_pool_log;
_Static_assert(sizeof(feo_pool_log) == 48 && POOL_LOG_SLOTS == 40 && DMSH_POOL_HEAD == 16, "pool log ABI");
extern void feo_plog_add(feo_pool_log *, int, uint32_t, uint64_t, uint32_t);
extern void feo_plog_build(feo_pool_log *, int, int, uint64_t);
static inline void plog_add_lead_k(int k, uint32_t i, uint64_t v, uint32_t l) { feo_plog_add(g_plog, k, i, v, l); }
#define plog_add_lead(q,i,v,l) plog_add_lead_k((int)((q)-g_psnap),i,v,l)
#define plog_add(q,i,v) plog_add_lead(q,i,v,UINT32_MAX)
#define plog_build_k(k,n,b) feo_plog_build(&g_plog[k],n,b,++g_pool_build)
"#;

const IDS: &str = r#"typedef struct { uint32_t *stamp; int cap; uint32_t cur; } feo_pool_marks;
static feo_pool_marks g_pids[6];
_Static_assert(POOL_IDS_MAX == 32768 && sizeof(pool_ids) == 16, "pool ID ABI");
extern void feo_ids_push(pool_ids *, int);
extern void feo_ids_begin(feo_pool_marks *);
extern int feo_ids_mark(feo_pool_marks *, int);
extern void feo_ids_add(feo_pool_marks *, pool_ids *, int);
extern void feo_ids_keep(feo_pool_marks *, pool_ids *, const pool_ids *);
extern void feo_ids_patch(feo_pool_marks *, int **, size_t *, size_t *, int, int, int, int);
#define ids_push feo_ids_push
static inline void ids_begin(int k) { feo_ids_begin(&g_pids[k]); }
static inline void ids_mark(int k, int i) { feo_ids_mark(&g_pids[k], i); }
static inline void ids_add(int k, pool_ids *l, int i) { feo_ids_add(&g_pids[k], l, i); }
static inline void ids_keep(int k, pool_ids *l, const pool_ids *old) { feo_ids_keep(&g_pids[k], l, old); }
"#;

const WALK: &str = r#"_Static_assert(sizeof(treg_t) == 600 && offsetof(treg_t, used) == 76 && offsetof(treg_t, t) == 88 &&
               offsetof(treg_t, v) == 216 && offsetof(treg_t, retired) == 504 && offsetof(treg_t, gone) == 508 &&
               sizeof(tex_t) == 128 && offsetof(tex_t, mem) == 88 && sizeof(view_t) == 16 &&
               POOL_FRAME_BYTES == (32u << 20), "texture registration ABI");
extern uint64_t feo_pool_room(uint64_t, uint64_t *, uint64_t *, uint64_t *, int *, uint64_t, uint64_t);
extern uint64_t feo_pool_limit(uint64_t, int, int, const treg_t *, int, int (*)(const tex_t *));
static uint64_t pool_room(void) {
    return feo_pool_room(atomic_load(&g_cur_frame), &g_walk_frame, &g_walk_spent, &g_walk_req,
                         &g_walk_over, pool_budget(), g_dev.currentAllocatedSize);
}
static uint64_t pool_walk_limit(int base, int n) {
    return feo_pool_limit(pool_room(), base, n, g_treg, g_ntreg, tex_already_made);
}
"#;

const STAND: &str = r#"_Static_assert(sizeof(stand_shape) == 28 && STAND_LEVEL == 1024 && STAND_PICK == 4096 && STAND_LAYERS == 8 &&
               MTLTextureType2D == 2 && MTLTextureType2DArray == 3, "stand-in ABI");
enum { STAND_SPARSE_GATHER = 256u << 10 };
static uint64_t g_stand_sparse, g_stand_sparse_unmapped;
extern int feo_stand_shape(const tex_t *, stand_shape *);
extern int feo_stand_layers(const treg_t *, unsigned *, unsigned *, MTLTextureType *, MTLTextureType (*)(int, int));
extern int feo_stand_span(const tex_t *, unsigned, unsigned, uint64_t *, uint64_t *);
extern int feo_stand_fill(const tex_t *, const stand_shape *, unsigned, unsigned, void *, uint64_t *, uint8_t **, uint64_t *);
#define stand_shape_of feo_stand_shape
#define stand_span feo_stand_span
#define stand_layers(r,s,n,t) feo_stand_layers(r,s,n,t,ttype)
void feo_stand_upload(void *dst, uint32_t w, uint32_t h, uint32_t k, uint32_t y, const void *data, size_t pitch, size_t size) {
    [(__bridge id<MTLTexture>)dst replaceRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:k slice:y
                                     withBytes:data bytesPerRow:pitch bytesPerImage:size];
}
static int stand_fill(const tex_t *t, const stand_shape *s, unsigned s0, unsigned ns, id<MTLTexture> into, uint64_t *sum) {
    static uint8_t *gather;
    return feo_stand_fill(t, s, s0, ns, (__bridge void *)into, sum, &gather, &g_stand_sparse_unmapped);
}
"#;

const SPARE: &str = r#"_Static_assert(sizeof(pool_spare) == 48 && offsetof(pool_spare, len) == 40 && POOL_SPARE_MAX == 96, "spare buffer ABI");
extern int feo_pool_take(const feo_pool_log *, const pool_spare *, int, uint64_t, size_t);
extern int feo_pool_evict(const feo_pool_log *, const pool_spare *, int, uint64_t);
extern int feo_pool_patch(const feo_pool_log *, int, const pool_spare *, int, uint64_t, size_t, int *);
extern uint64_t feo_plog_replay(const feo_pool_log *, uint64_t, int, const void *, void *);
"#;
const PATCH: &str = r#"    uint64_t t0 = mach_absolute_time();
    int reason, o = feo_pool_patch(&g_plog[k], k, g_pool_spare, g_npool_spare, g_done, cur_buf.length, &reason);
    id<MTLBuffer> b;
    if (o < 0) {
        b = pool_table_take(cur_buf.length);
        if (b) { g_stat_pool_copied[reason]++; memcpy(b.contents, cur_buf.contents, cur_buf.length); }
    } else {
        uint64_t from = g_pool_spare[o].lpos;
        b = spare_out(o); g_pool_reused++;
        g_stat_pool_replay_n += feo_plog_replay(&g_plog[k], from, has_lead, cur_buf.contents, b.contents);
        g_stat_pool_replayed++;
    }
"#;

const SEEN: &str = r#"_Static_assert(POOL_SEEN_WORDS == 32768 && POOL_SEEN_TYPES == 10, "GPU read bitmap ABI");
extern void feo_pool_seen(uint32_t, int, void *, const uint32_t *, const uint32_t (*)[POOL_SEEN_WORDS],
                          treg_t *, int, void (*)(const uint64_t *, size_t));
static void seen_stamp_used(uint32_t now, int clear) {
    if (g_seen_buf) feo_pool_seen(now, clear, g_seen_buf.contents, g_seen_done, g_seen_typed, g_treg, g_ntreg,
                                  clear && own_ghost_any() ? own_ghost_touch_batch : NULL);
}
"#;

const QUERY: &str = r#"typedef struct { void *object; uint32_t *data; size_t length; uint64_t fence; } feo_query_buffer;
typedef struct { feo_query_buffer current, spares[2]; uint64_t generation; int base; int *ids; size_t cap; } feo_query_state;
_Static_assert(sizeof(feo_query_state) == 128 && REG_LOG == 32768 && REG_POOL == 2 && DMSH_TEX_QUERY_WORDS == 6,
               "query table ABI");
extern int feo_pool_len(int, int);
#define pool_table_len feo_pool_len
extern void feo_pool_query(const treg_t *, uint32_t *, uint32_t (*)(uint32_t));
#define tex_query_row(r,row) feo_pool_query(r,row,gpu_samples)
extern void *feo_query_table(feo_query_state *, int, const treg_t *, int, uint64_t, const _Atomic uint64_t *,
                             const _Atomic uint64_t *, int (*)(uint64_t, int *, int *), uint32_t (*)(uint32_t));
void *feo_query_new(size_t length, uint32_t **data) {
    id<MTLBuffer> b = [g_dev newBufferWithLength:length options:MTLResourceStorageModeShared];
    if (b) res_add(b);
    *data = b.contents;
    return (__bridge_retained void *)b;
}
void feo_query_release(void *buffer) { defer_obj_release((__bridge_transfer id)buffer); }
static id<MTLBuffer> tex_query_table(int base) {
    static feo_query_state q;
    return (__bridge id<MTLBuffer>)feo_query_table(&q, base, g_treg, g_ntreg, atomic_load(&g_reg_gen),
                                                  &g_done, &g_fence, reg_read, gpu_samples);
}
"#;

// The teardown include and the standalone renderer checks address the
// pending ring and frame fields by their original names.
const PROBE: &str = r#"enum { PM_PROBE_RING = 16 };
typedef struct { uint64_t fence, frame; uint32_t tu; } pm_probe_pend;
typedef struct {
    pm_probe_pend pending[PM_PROBE_RING]; unsigned head, count;
    uint64_t frame, fence, last_skip;
    uint32_t time; int open, on, skip, submitted; uint32_t completed;
} feo_probe;
static feo_probe g_probe;
#define g_pm_pend g_probe.pending
#define g_pm_pend_head g_probe.head
#define g_pm_pend_n g_probe.count
#define g_pm_cur_frame g_probe.frame
#define g_pm_cur_fence g_probe.fence
#define g_pm_last_skip_frame g_probe.last_skip
#define g_pm_cur_tu g_probe.time
#define g_pm_cur_open g_probe.open
#define g_pm_cur_on g_probe.on
#define g_pm_cur_skip g_probe.skip
#define g_pm_sub_on g_probe.submitted
#define g_pm_probe_tu g_probe.completed
_Static_assert(sizeof(feo_probe) == 440 && GHOST_IDLE == 16 && TU_IDLE == 30 &&
               TU_IDLE_WARN_DS == 5 && TU_IDLE_CRIT_DS == 2, "pool probe ABI");
typedef const _Atomic uint64_t *feo_clock;
extern void feo_probe_commit(feo_probe *, int *, feo_clock, feo_clock, uint64_t);
extern void feo_probe_sync(feo_probe *, int *, feo_clock, feo_clock);
extern uint32_t feo_probe_idle(const feo_probe *, int, uint32_t, int);
extern int feo_probe_tick(const feo_probe *, int *, feo_clock, feo_clock, feo_clock, uint32_t, uint32_t, uint64_t *, uint64_t *);
extern int feo_probe_mark(feo_probe *, int *, feo_clock, uint64_t, uint32_t, int, feo_clock, uint64_t, int, int, int (*)(void));
static void pm_probe_commit(uint64_t fence) {
    feo_probe_commit(&g_probe, &g_pm_skipped_since_tu, &g_done, &g_cur_frame, fence);
}
static void pm_probe_sync(void) {
    feo_probe_sync(&g_probe, &g_pm_skipped_since_tu, &g_done, &g_cur_frame);
}
static own_dead_stats tu_pass_pressure(int critical) {
    pm_probe_sync();
    uint32_t idle = feo_probe_idle(&g_probe, g_pm_skipped_since_tu, g_tu_now, critical);
    return tu_pass_ex(idle, UINT32_MAX, critical ? TU_ALIAS_IDLE_CRIT : ALIAS_IDLE);
}
"#;

// Leave the Metal view creation and ARC calls at their original site.
// Only the bitmap traversal, budgeting and residency updates move to Rust.
fn seen_scan(src: &mut String) -> anyhow::Result<()> {
    use anyhow::Context;
    splice(
        src,
        "static int g_seen_todo_any;",
        "static void pool_seen_scan(void) {",
        r#"static int g_seen_todo_any;
_Static_assert(NVN_TEXTURE_FLAGS_COMPRESSIBLE == 8 && POOL_REQ_BYTES == (128u << 20), "stand-in budget ABI");
typedef struct {
    void (*note)(int); void (*first)(int, uint64_t);
    int (*live)(const tex_t *), (*made)(const tex_t *), (*storage)(const tex_t *);
    void (*warm)(uint64_t); void (*resolve)(int, uint32_t *);
} feo_seen_ops;
static void feo_seen_resolve(int, uint32_t *);
extern void feo_pool_scan(const feo_seen_ops *, const void *, uint32_t *, uint32_t *, uint32_t (*)[POOL_SEEN_WORDS],
                          int *, treg_t *, int, uint32_t, uint64_t, uint64_t *, uint32_t *, void (*)(const uint64_t *, size_t));
"#,
    )?;
    splice(
        src,
        "    const uint32_t *w = (const uint32_t *)g_seen_buf.contents; unsigned words",
        "                    void *tv = NULL; uint64_t tr = tex_fast_rid(id_, &tv);",
        r#"    static const feo_seen_ops ops = {pool_ds_note, pool_first_read, tex_storage_live, tex_already_made,
                                     tex_from_storage, pool_mark_warm, feo_seen_resolve};
    feo_pool_scan(&ops, g_seen_buf.contents, g_seen_done, g_seen_todo, g_seen_typed, &g_seen_todo_any,
                  g_treg, g_ntreg, g_tu_now, f, &g_walk_req, &forked, own_ghost_any() ? own_ghost_touch_batch : NULL);
}
static void feo_seen_resolve(int id_, uint32_t *forked) {
"#,
    )?;
    let start = src
        .find("                    void *tv = NULL; uint64_t tr = tex_fast_rid(id_, &tv);")
        .context("missing texture resolve")?;
    let end = start
        + src[start..]
            .find("                }\n            }\n        }\n        if (!budget_hit)")
            .context("missing texture resolve end")?;
    let mut helper = String::new();
    for line in src[start..end].lines() {
        let line = line
            .strip_prefix("                ")
            .context("unexpected texture resolve indentation")?;
        let line =
            if line.starts_with("    void *tv") || line.starts_with("    if (!treg_fam_pool_ok") {
                line.replace("continue;", "return;")
            } else {
                line.replace("&forked", "forked")
            };
        helper.push_str(&line);
        helper.push('\n');
    }
    helper.push_str("}\n");
    splice(
        src,
        "                    void *tv = NULL; uint64_t tr = tex_fast_rid(id_, &tv);",
        "// The tables' spare buffers.",
        &helper,
    )
}

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    seen_scan(src)?;
    splice(
        src,
        "static inline void plog_add_lead_k(",
        "static void plog_build(",
        LOG,
    )?;
    splice(
        src,
        "static void ids_push(pool_ids *",
        "// Whether a registered texture's storage",
        IDS,
    )?;
    splice(
        src,
        "static uint64_t pool_room(void) {",
        "static uint64_t pool_seen_gpu(void) {",
        WALK,
    )?;
    splice(
        src,
        "static int stand_shape_of(",
        "static int pool_first_log(",
        STAND,
    )?;
    splice(
        src,
        "uint64_t fence, build, lpos; int k; } pool_spare;",
        "static pool_spare g_pool_spare",
        "uint64_t fence, build, lpos; int k; size_t len; } pool_spare;\n",
    )?;
    splice(
        src,
        "static int spare_live(",
        "static id<MTLBuffer> spare_out(",
        SPARE,
    )?;
    splice(
        src,
        "uint64_t done = g_done; int o = -1;\n    for (int i = 0; i < g_npool_spare;",
        "    if (o >= 0) { g_pool_reused++",
        r#"
    int o = feo_pool_take(g_plog, g_pool_spare, g_npool_spare, g_done, len);
"#,
    )?;
    splice(
        src,
        "        int fin_cnt[POOL_LOG_SLOTS]",
        "        defer_obj_release(spare_out(o));",
        "        int o = feo_pool_evict(g_plog, g_pool_spare, g_npool_spare, done);\n",
    )?;
    splice(
        src,
        "lpos, k}; g_pool_spare_bytes += b.length;",
        "g_npool_spare++;",
        "lpos, k, b.length}; g_pool_spare_bytes += b.length; ",
    )?;
    splice(
        src,
        "    uint64_t t0 = mach_absolute_time(), done = g_done, ln = g_plog[k].n;",
        "    g_stat_pool_take_ns +=",
        PATCH,
    )?;
    splice(
        src,
        "static void seen_stamp_used(uint32_t now, int clear) {",
        "// Memory pressure and small-device periodic sweep",
        SEEN,
    )?;
    splice(
        src,
        "static void tex_query_row(",
        "static uint64_t pool_walk(int samp,",
        QUERY,
    )?;
    splice(
        src,
        "static inline int pool_table_len(int need, int cap) {",
        "static uint64_t pool_walk(int samp,",
        "",
    )?;
    splice(
        src,
        "        #define POOL_ID(x)",
        "        for (uint64_t g = p->reg + 1;",
        "        #define POOL_ID(x) feo_ids_patch(&g_pids[5], &ids, &nid, &idcap, x, base, nn, samp)\n",
    )?;
    splice(
        src,
        "static uint32_t g_pm_probe_tu;",
        "static int pool_mark_skip_mode(",
        PROBE,
    )?;
    splice(
        src,
        "    int mark_on = 0;\n    // Keep shader pool read marks",
        "static int g_tu_manual;",
        r#"    int pressure = mp_act_level() &&
        (atomic_load_explicit(&g_mp_cur, memory_order_relaxed) >= mp_act_level() ||
         res_budget_pressure(res_alloc_bytes_total(), g_dev ? (uint64_t)g_dev.recommendedMaxWorkingSetSize : 0) >= 1);
    return feo_probe_mark(&g_probe, &g_pm_skipped_since_tu, &g_done, f, g_tu_now, pressure, &g_pm_on_until,
                          g_pm_tu_probe_frame, g_pso_pred, g_cb != nil, own_ghost_over_cap);
}
"#,
    )?;
    splice(
        src,
        "    if (g_tu_now - g_tu_last >= 10) {",
        "        if (sw_on(tu_mode())) {",
        r#"    if (feo_probe_tick(&g_probe, &g_pm_skipped_since_tu, &g_done, &g_cur_frame, &g_fence, g_tu_now,
                       g_tu_last, &g_pm_tu_probe_frame, &g_pm_tu_probe_fence)) {
"#,
    )
}
