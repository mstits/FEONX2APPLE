//! Share the submit-time slab allocator and snapshot tables between uniform,
//! compute and texture queues. Keep the driver lock and ARC operations here.
pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    super::splice(
        src,
        "enum { UBQ_SLAB_BYTES =",
        "// ---------- Submit-time buffer-to-texture snapshots",
        BRIDGE,
    )?;
    super::splice(
        src,
        "enum { B2TQ_SLAB_BYTES =",
        "// ---------- Submit-time compute storage-buffer snapshots",
        "",
    )?;
    super::splice(
        src,
        "enum { SBQ_SLAB_BYTES =",
        "static void mtl_cs_ro_learn(",
        r#"typedef struct feo_snap_cache {
    void *entries;
    uint32_t capacity;
    _Atomic uint32_t count;
    os_unfair_lock lock;
} feo_snap_cache;
_Static_assert(sizeof(feo_snap_cache) == 24 && offsetof(feo_snap_cache, lock) == 16, "Unexpected compute mask ABI");
feo_snap_cache feo_snap_masks = {.lock = OS_UNFAIR_LOCK_INIT};
#define g_cs_ro feo_snap_masks.entries
#define g_cs_ro_cap feo_snap_masks.capacity
#define g_cs_ro_n feo_snap_masks.count
#define g_cs_ro_lk feo_snap_masks.lock
extern void mtl_cs_sb_learn(uint64_t, uint32_t, uint32_t);
"#,
    )?;
    super::splice(
        src,
        "void mtl_cs_sb_masks(",
        "// For submit-time uniform copies (ub_snap)",
        "",
    )
}

const BRIDGE: &str = r#"enum { SNAP_UB, SNAP_TEX, SNAP_SB, UBQ_MAX = 4096, SBQ_MAX = 128u << 10 };
typedef struct feo_snap_slab {
    struct feo_snap_slab *next;
    uint8_t *cpu;
    uint64_t gpu, fence;
    void *buf;
    size_t len, used;
    unsigned refs;
} feo_snap_slab, b2tq_slab, sbq_slab;
typedef struct {
    feo_snap_slab *head, *current;
    void *active, *spare;
    uint64_t bytes, made;
    unsigned live, spares;
} feo_snap_pool;
typedef struct {
    uint64_t addr;
    uint32_t len, gen;
    uint64_t gpu;
    uint8_t *cpu;
    void *buf;
    uint32_t copy_len;
    uint8_t state;
} ubq_slot, sbq_slot;
typedef struct { uint64_t addr, len, off; void *buf; uint32_t rec_off; } b2tq_ent;
// Replay and teardown need only this prefix. The allocator owns the private tail.
struct mtl_ubq {
    mtl_ubq *active_next, *free_next;
    uint64_t done;
    ubq_slot *slot;
    feo_snap_slab **slabs;
    uint32_t cap, n, gen, cur;
};
struct mtl_sbq {
    mtl_sbq *active_next, *free_next;
    uint64_t done;
    sbq_slot *slot;
    feo_snap_slab **slabs;
    uint32_t cap, n, gen, cur;
};
struct mtl_b2tq {
    mtl_b2tq *active_next, *free_next;
    uint64_t done;
    b2tq_ent *ent;
    feo_snap_slab **slabs;
    uint32_t cap, n, gen, cur;
};
typedef struct { uint64_t lo, hi; uint32_t flags, sparse; } feo_snap_span;
typedef struct { uint64_t pool, sparse; } feo_snap_gen;
typedef struct { feo_snap_slab *pick, *drop; size_t want; uint64_t wait; } feo_snap_plan;
typedef struct { int width, height, depth, bw, bh, bpb; int64_t row, image; } feo_snap_dims;
_Static_assert(sizeof(feo_snap_slab) == 64 && sizeof(feo_snap_pool) == 56 &&
    sizeof(ubq_slot) == 48 && offsetof(ubq_slot, gen) == 12 && sizeof(b2tq_ent) == 40 && sizeof(feo_snap_span) == 24 &&
    sizeof(mtl_ubq) == 56 && sizeof(mtl_sbq) == 56 && sizeof(mtl_b2tq) == 56 &&
    offsetof(mtl_ubq, slot) == 24 && offsetof(mtl_b2tq, ent) == 24 &&
    sizeof(feo_snap_plan) == 32 && sizeof(feo_snap_dims) == 40 &&
    NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS == 1, "Unexpected submit snapshot ABI");

typedef int (*feo_snap_lookup)(uint64_t, uint64_t, unsigned, feo_snap_span *);
typedef struct { feo_snap_gen (*generations)(void); feo_snap_lookup lookup; } feo_snap_access;
extern uint64_t feo_snap_watermark(const feo_snap_pool *, uint64_t);
extern void *feo_snap_begin(feo_snap_pool *, unsigned, const _Atomic uint64_t *, const feo_snap_access *);
extern void feo_snap_seal(feo_snap_pool *, void *);
extern int feo_snap_release(feo_snap_pool *, void *, uint64_t);
extern void feo_snap_destroy(void *);
extern feo_snap_slab *feo_snap_trim(feo_snap_pool *, unsigned, uint64_t, uint64_t, uint64_t, int);
extern feo_snap_plan feo_snap_choose(feo_snap_pool *, unsigned, size_t, uint64_t, int, int);
extern void feo_snap_publish(feo_snap_pool *, feo_snap_slab *);
extern int feo_snap_attach(void *, feo_snap_slab *);
extern size_t feo_snap_uniform(void *, uint64_t, size_t);
extern size_t feo_snap_storage(void *, uint64_t, size_t);
extern size_t feo_snap_texture(void *, uint64_t, uint32_t, const feo_snap_dims *);

static pthread_mutex_t g_ubq_mu = PTHREAD_MUTEX_INITIALIZER;
static feo_snap_pool g_snaps[3];
static mtl_ubq *g_ubq_cur_tab;
static mtl_sbq *g_sbq_cur_tab;
static mtl_b2tq *g_b2tq_cur_tab;
static const uint8_t *g_b2tq_cur_base;
static uint64_t g_b2ts_used, g_b2ts_gpu, g_sbq_used, g_sbq_gpu;
// The existing shutdown path drains active and spare tables after workers exit.
#define g_b2tq_pool g_snaps[SNAP_TEX].head
#define g_b2tq_cur g_snaps[SNAP_TEX].current
#define g_b2tq_slabs_live g_snaps[SNAP_TEX].live
#define g_b2tq_live_bytes g_snaps[SNAP_TEX].bytes
#define g_b2tq_slabs_made g_snaps[SNAP_TEX].made
#define g_b2tq_active g_snaps[SNAP_TEX].active
#define g_b2tq_free g_snaps[SNAP_TEX].spare
#define g_b2tq_nfree g_snaps[SNAP_TEX].spares
#define g_sbq_pool g_snaps[SNAP_SB].head
#define g_sbq_cur g_snaps[SNAP_SB].current
#define g_sbq_slabs_live g_snaps[SNAP_SB].live
#define g_sbq_live_bytes g_snaps[SNAP_SB].bytes
#define g_sbq_slabs_made g_snaps[SNAP_SB].made
#define g_sbq_active g_snaps[SNAP_SB].active
#define g_sbq_free g_snaps[SNAP_SB].spare
#define g_sbq_nfree g_snaps[SNAP_SB].spares
static inline uint32_t ubq_hash(uint64_t a, uint32_t mask) { return (uint32_t)(((a >> 4) * 0x9E3779B97F4A7C15ull) >> 32) & mask; }
static uint64_t ubwp_watermark(void) {
    pthread_mutex_lock(&g_ubq_mu);
    uint64_t wm = feo_snap_watermark(g_snaps, atomic_load_explicit(&g_done, memory_order_acquire));
    pthread_mutex_unlock(&g_ubq_mu);
    return wm;
}
static feo_snap_gen snap_gen(void) {
    uint64_t pool = pool_gen_cur();
    return (feo_snap_gen){pool, nvn_sparse_gen_fast()};
}
static int snap_span(uint64_t addr, uint64_t end, unsigned kind, feo_snap_span *s) {
    if (!mtl_pool_span_flags(addr, &s->lo, &s->hi, kind == SNAP_UB ? NULL : &s->flags) || end > s->hi)
        return 0;
    s->sparse = (kind == SNAP_UB ? nvn_sparse_read_alias(s->lo, s->hi) : nvn_sparse_alias(s->lo, s->hi)) != 0;
    return 1;
}
static void *snap_begin(unsigned kind) {
    static const feo_snap_access access = {snap_gen, snap_span};
    pthread_mutex_lock(&g_ubq_mu);
    void *t = feo_snap_begin(&g_snaps[kind], kind, &g_done, &access);
    pthread_mutex_unlock(&g_ubq_mu);
    return t;
}
static void snap_seal(unsigned kind, void *t) {
    if (!t) return;
    pthread_mutex_lock(&g_ubq_mu);
    feo_snap_seal(&g_snaps[kind], t);
    pthread_mutex_unlock(&g_ubq_mu);
}
static void snap_release(unsigned kind, void *t, uint64_t fence) {
    if (!t) return;
    pthread_mutex_lock(&g_ubq_mu);
    int dispose = feo_snap_release(&g_snaps[kind], t, fence);
    pthread_mutex_unlock(&g_ubq_mu);
    if (dispose) feo_snap_destroy(t);
}
static uint64_t snap_drop(feo_snap_slab *drop, unsigned *count) {
    uint64_t bytes = 0;
    unsigned n = 0;
    if (drop) @autoreleasepool {
        for (feo_snap_slab *s = drop, *next; s; s = next) {
            next = s->next;
            id<MTLBuffer> b = (__bridge_transfer id<MTLBuffer>)s->buf;
            res_remove(b);
            bytes += s->len;
            n++;
            free(s);
        }
    }
    if (count) *count = n;
    return bytes;
}
static void b2tq_drop_list(b2tq_slab *drop) { snap_drop(drop, NULL); }
static void sbq_drop_list(sbq_slab *drop) { snap_drop(drop, NULL); }
static int snap_small(unsigned kind) {
    return kind != SNAP_UB && small_working_set(g_dev ? g_dev.recommendedMaxWorkingSetSize : 0);
}
static uint64_t snap_trim(unsigned kind, uint64_t idle, unsigned *n) {
    pthread_mutex_lock(&g_ubq_mu);
    uint64_t done = atomic_load_explicit(&g_done, memory_order_acquire);
    uint64_t fence = atomic_load_explicit(&g_fence, memory_order_relaxed);
    feo_snap_slab *drop = feo_snap_trim(&g_snaps[kind], kind, done, fence, idle, idle && snap_small(kind));
    pthread_mutex_unlock(&g_ubq_mu);
    return snap_drop(drop, n);
}
static void snap_extend(unsigned kind, void *t, size_t need) {
    feo_snap_pool *pool = &g_snaps[kind];
    int small = snap_small(kind);
    feo_snap_plan plan;
    for (int retry = 0; ; retry++) {
        pthread_mutex_lock(&g_ubq_mu);
        uint64_t done = atomic_load_explicit(&g_done, memory_order_acquire);
        plan = feo_snap_choose(pool, kind, need, done, small, retry);
        pthread_mutex_unlock(&g_ubq_mu);
        if (plan.drop) snap_drop(plan.drop, NULL);
        if (!plan.wait) break;
        mtl_wait(plan.wait, 5000000000ull);
    }
    feo_snap_slab *s = plan.pick;
    if (!s) {
        if (!plan.want) return;
        @autoreleasepool {
            if (!g_dev) mtl_init();
            id<MTLBuffer> b = [g_dev newBufferWithLength:plan.want options:MTLResourceStorageModeShared];
            if (!b) return;
            s = calloc(1, sizeof *s);
            if (!s) return;
            res_add(b);
            s->cpu = b.contents;
            if (kind != SNAP_TEX) s->gpu = b.gpuAddress;
            s->len = b.length;
            s->buf = (__bridge_retained void *)b;
        }
        pthread_mutex_lock(&g_ubq_mu);
        feo_snap_publish(pool, s);
        pthread_mutex_unlock(&g_ubq_mu);
    }
    if (!feo_snap_attach(t, s)) {
        pthread_mutex_lock(&g_ubq_mu);
        s->refs--;
        pthread_mutex_unlock(&g_ubq_mu);
    }
}
mtl_ubq *mtl_ubq_begin(void) { return snap_begin(SNAP_UB); }
mtl_b2tq *mtl_b2tq_begin(void) { return snap_begin(SNAP_TEX); }
mtl_sbq *mtl_sbq_begin(void) { return snap_begin(SNAP_SB); }
void mtl_ubq_take(mtl_ubq *t, uint64_t addr, uint64_t size) {
    size_t need = feo_snap_uniform(t, addr, size);
    if (need) snap_extend(SNAP_UB, t, need);
}
void mtl_sbq_take(mtl_sbq *t, uint64_t addr, uint64_t size) {
    size_t need = feo_snap_storage(t, addr, size);
    if (need) snap_extend(SNAP_SB, t, need);
}
void mtl_b2tq_take(mtl_b2tq *t, const void *copy_rec, uint32_t rec_size, uint32_t rec_off) {
    const p_copy_b2t *c = copy_rec;
    if (!t || !c || !c->tex || !c->src) return;
    feo_snap_dims d = {.width=c->r.width, .height=c->r.height, .depth=c->r.depth};
    d.bpb = nvn_fmt_bpb(c->tex->d.format, &d.bw, &d.bh);
    if (!d.bpb || d.width <= 0 || d.height <= 0 || d.depth < 0) return;
    const p_copy_strides *cs = copy_strides(c, rec_size);
    if (cs) { d.row = cs->row; d.image = cs->image; }
    size_t need = feo_snap_texture(t, c->src, rec_off, &d);
    if (need) snap_extend(SNAP_TEX, t, need);
}
void mtl_ubq_seal(mtl_ubq *t) { snap_seal(SNAP_UB, t); }
void mtl_b2tq_seal(mtl_b2tq *t) { snap_seal(SNAP_TEX, t); }
void mtl_sbq_seal(mtl_sbq *t) { snap_seal(SNAP_SB, t); }
void mtl_ubq_set(mtl_ubq *t) { g_ubq_cur_tab = t; g_ubo_rc_gen++; g_hu_gen++; }
void mtl_b2tq_set(mtl_b2tq *t, const uint8_t *cmd_base) {
    g_b2tq_cur_tab = t;
    g_b2tq_cur_base = cmd_base;
    if (t) t->cur = 0;
}
void mtl_sbq_set(mtl_sbq *t) { g_sbq_cur_tab = t; }
void mtl_ubq_release(mtl_ubq *t, uint64_t fence) { snap_release(SNAP_UB, t, fence); }
void mtl_b2tq_release(mtl_b2tq *t, uint64_t fence) { snap_release(SNAP_TEX, t, fence); }
void mtl_sbq_release(mtl_sbq *t, uint64_t fence) { snap_release(SNAP_SB, t, fence); }
static uint64_t ubq_trim(uint64_t idle, unsigned *n) { return snap_trim(SNAP_UB, idle, n); }
static uint64_t b2tq_trim(uint64_t idle, unsigned *n) { return snap_trim(SNAP_TEX, idle, n); }
static uint64_t sbq_trim(uint64_t idle, unsigned *n) { return snap_trim(SNAP_SB, idle, n); }

"#;
