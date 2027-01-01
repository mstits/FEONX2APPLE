//! Retain ARC ownership of pool buffers and texture views in the renderer.
//! Walk, validation, copy-on-write and entry resolution run under its g_rmu.
pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    super::splice(
        src,
        "static uint64_t g_stat_pool_builds;",
        "typedef struct { uint32_t *stamp;",
        r#"typedef struct {
    uint64_t builds; double ms; uint64_t why[5], patched, kept, nopatch[6], pchg, schg, timed_sub;
    double elapsed; int *pending; size_t capacity;
} feo_m5_pool_stats;
static feo_m5_pool_stats g_walk_stats;
"#,
    )?;
    super::splice(
        src,
        "static uint64_t g_walk_frame = ",
        "static uint64_t pool_tex_size(",
        r#"static uint64_t g_walk_frame = ~0ull, g_walk_spent; static int g_walk_over;
"#,
    )?;
    super::splice(
        src,
        "static int pool_unwritten_target(",
        "static int pool_budget_full(",
        "",
    )?;
    super::splice(
        src,
        "// A stand-in for a texture the walk leaves out.",
        "static int g_seen_todo_any;",
        r#"enum { STAND_HEAPS = 32, STAND_FRAME = 512 };
static __strong id<MTLHeap> g_stand_heap[STAND_HEAPS]; static int g_nstand_heap, g_stand_heap_at;
typedef struct { uint32_t bits[POOL_SEEN_WORDS], pending, generated; uint64_t frame; } feo_m5_stands;
static feo_m5_stands g_stands = {.frame = UINT64_MAX};
typedef struct { uint64_t values[13]; uint32_t logged; uint8_t *gather; } feo_m5_stand_stats;
static feo_m5_stand_stats g_stand_stats;
static void feo_m5_heap_ready(void *p) { res_add((__bridge id<MTLHeap>)p); res_commit(); }
const struct {
    feo_m5_stand_stats *stats; __typeof__(&g_dev) device; __strong id<MTLHeap> *heaps;
    int *count, *current; uint64_t *live, *done;
    __typeof__(&ttype) texture_type; __typeof__(&treg_swizzle) swizzle; void (*resident)(void *);
} feo_m5_stand_host = {&g_stand_stats, &g_dev, g_stand_heap, &g_nstand_heap, &g_stand_heap_at,
                       &g_stand_live, &g_stand_done, ttype, treg_swizzle, feo_m5_heap_ready};
_Static_assert(sizeof(feo_m5_stand_host) == 80 && sizeof(feo_m5_stand_stats) == 120 &&
    MTLTextureType2D == 2 && MTLTextureType2DArray == 3 && MTLTextureUsageShaderRead == 1 &&
    MTLHeapTypeAutomatic == 0 && MTLStorageModeShared == 0 && sizeof(MTLTextureSwizzleChannels) == 4 &&
    STAND_WAIT == 2 && STAND_NO == 1 && CLOCK_UPTIME_RAW == 8 && NVN_TEXTURE_FLAGS_SPARSE == 32,
    "stand-in ABI");
extern int feo_m5_stand_make(treg_t *);
extern void feo_m5_stand_scan(treg_t *, int, uint32_t *);
extern void feo_m5_stand_report(uint64_t);
extern void feo_m5_first_read(int, uint64_t, const treg_t *);
static int stand_on(void) { static int v = -1; if (v < 0) { const char *e = getenv("DM_NVN_POOL_STANDIN"); v = !(e && !strcmp(e, "0")); } return v; }
static int stand_make(int i) { return feo_m5_stand_make(&g_treg[i]); }
static void pool_first_read(int i, uint64_t f) { if (i >= 0 && i < g_ntreg) feo_m5_first_read(i, f, &g_treg[i]); }
"#,
    )?;
    super::splice(
        src,
        "    if (g_stand_todo_n) pool_stand_scan",
        "    static const feo_seen_ops ops =",
        r#"    if (g_stands.pending) feo_m5_stand_scan(g_treg, g_ntreg, &forked);
    feo_m5_stand_report(f);
"#,
    )?;
    super::splice(
        src,
        "static void feo_seen_resolve(int id_, uint32_t *forked) {",
        "// The tables' spare buffers.",
        r#"extern void feo_m5_pool_resolve(int, treg_t *, uint64_t, uint32_t *);
static void feo_seen_resolve(int id_, uint32_t *forked) {
    feo_m5_pool_resolve(id_, &g_treg[id_], g_sub_serial, forked);
}
"#,
    )?;
    super::splice(
        src,
        "static uint64_t pool_entry(int samp, int dtt,",
        "// Fold shader reads from g_seen_buf",
        r#"typedef struct { void *object, *data; uint64_t position; } feo_m5_allocation;
typedef struct {
    treg_t *regs; int total, registered, capacity;
    uint64_t sub, trans_gen, reg, serial, need;
} feo_m5_registry;
_Static_assert(sizeof(feo_m5_registry) == 64 && sizeof(feo_m5_pool_stats) == 168 &&
    sizeof(pool_snap) == 128 && offsetof(pool_snap, dead) == 88 && offsetof(pool_snap, handed_out) == 124 &&
    sizeof(treg_t) == 600 && offsetof(treg_t, view_rid) == 32 && offsetof(treg_t, palt) == 264 &&
    offsetof(treg_t, next) == 492 && offsetof(treg_t, stand) == 528 && offsetof(treg_t, tt1) == 520 &&
    POOL_SNAPS == 24 && POOL_SUB_MS == 2 && STAND_FRAME == 512 && MTLTextureTypeTextureBuffer == 9 &&
    MTLTextureTypeCube == 5 && MTLTextureTypeCubeArray == 6 && DMSH_POOL_BIAS == 4 &&
    REG_LOG == 32768 && SER_LOG == 32768 && REG_POOL == 2, "sampled table ABI");
static int feo_m5_pool_head(uint64_t serial) { return (int)(uintptr_t)nvn_hm_get(&g_treg_serial, &serial); }
const struct {
    pool_snap *snapshots; unsigned *next; feo_pool_marks *marks; feo_m5_pool_stats *stats;
    const _Atomic uint64_t *frame; uint64_t *spent, *requested; int *over;
    uint32_t *seen, *typed; int *check; uint64_t *trans_gen;
    __typeof__(&reg_read) read; __typeof__(&own_note_at) note; int (*head)(uint64_t);
    int (*full)(void), (*enabled)(void); uint64_t (*room)(void), (*limit)(int,int), (*bitmap)(int);
    __typeof__(&plog_add_lead_k) log;
    int (*live)(const tex_t *), (*made)(const tex_t *), (*storage)(const tex_t *);
    __typeof__(&nvn_sparse_pool) sparse; __typeof__(&nvn_vpool_unmapped) unmapped;
    __typeof__(&pool_entry_probe) probe; __typeof__(&feo_m5_eager) eager;
    __typeof__(&feo_m5_deferred) deferred; __typeof__(&pool_type_note) type_note;
    void (*sampled)(int); feo_m5_stands *stands; int (*make)(int);
} feo_m5_pool_host = {
    g_psnap, &g_psnap_next, g_pids, &g_walk_stats, &g_cur_frame, &g_walk_spent, &g_walk_req, &g_walk_over,
    g_seen_done, g_seen_typed[0], &g_res_check_on, &g_treg_trans_gen, reg_read, own_note_at, feo_m5_pool_head,
    pool_budget_full, stand_on, pool_room, pool_walk_limit, pool_seen_gpu_t, plog_add_lead_k,
    tex_storage_live, tex_already_made, tex_from_storage, nvn_sparse_pool, nvn_vpool_unmapped, pool_entry_probe,
    feo_m5_eager, feo_m5_deferred, pool_type_note, treg_sampled_pkg_add, &g_stands, stand_make
};
void *feo_m5_pool_contents(void *p) { return ((__bridge id<MTLBuffer>)p).contents; }
feo_m5_allocation feo_m5_pool_allocate(int k, size_t bytes) {
    id<MTLBuffer> b = k < 0 ? pool_table_take(bytes) : pool_patch_take(&g_psnap[k]);
    return (feo_m5_allocation){(__bridge_retained void *)b, b.contents, k < 0 ? 0 : g_plog[k].n};
}
void feo_m5_pool_publish(int k, feo_m5_allocation a, int n, int metadata) {
    pool_snap *q = &g_psnap[k];
    if (a.object) {
        pool_table_give(q->buf, n < 0 ? k : -1, a.position);
        if (n >= 0) plog_build(q, n, metadata);
        q->buf = (__bridge_transfer id<MTLBuffer>)a.object; q->gpu = q->buf.gpuAddress;
    }
    g_psnap_gen++; g_tex_snap_gen++;
}
uint64_t feo_m5_pool_dummy(feo_m5_pool_key q) {
    if (q.samp) return dummy_samp_rid();
    if (q.dtt == MTLTextureTypeTextureBuffer) return dummy_tbuf(q.dpf) ? g_dummy_tbuf_rid[q.dpf & 3] : 0;
    return dummy_tex(q.dtt, q.dpf) ? g_dummy_tex_rid[q.dtt % DMY_NT][q.dpf & 3] : 0;
}
uint64_t feo_m5_pool_sampler(int i, uint64_t dummy) {
    if (!i) return samp_pool_zero() ? g_samp_zero_rid : dummy;
    return g_sreg_ok[i] && samp_fast(i) ? g_srid[i] : 0;
}
int feo_m5_pool_pair(const tex_t *t) { tex_t other; return bcp_find(t, &other); }
uint64_t feo_m5_pool_texture(int i, void **v, uint8_t *tt, int scan) {
    uint64_t rid = scan ? tex_fast_rid(i, v) : tex_fast_rid_meta(i, v, tt, NULL);
    if (!*v || (scan && !rid)) return 0;
    treg_t *r = &g_treg[i]; r->evicted = 0;
    if (!treg_fam_pool_ok(i, (__bridge id<MTLTexture>)*v, r->t.serial)) { *v = NULL; *tt = UINT8_MAX; return 0; }
    if (scan) *tt = (uint8_t)((__bridge id<MTLTexture>)*v).textureType;
    else r->tt1 = *tt + 1;
    return rid;
}
uint64_t feo_m5_pool_fit(int i, void *v, int tt) { return pool_fit(i, (__bridge id<MTLTexture>)v, tt); }
void *feo_m5_pool_buffer(int i, void *v, int pf, uint64_t *rid, uint32_t *lead) {
    id<MTLTexture> view = pool_buffer_view(i, (__bridge id<MTLTexture>)v, pf, rid);
    if (view) *lead = tbuf_lead(i, view);
    return (__bridge void *)view;
}
void feo_m5_pool_checked(int i, void *view, int rect) {
    if (rect) RED_ONCE(190, "NVN_TEXTURE_TARGET_RECTANGLE texture ID %d read through a bindless 2D pool: unnormalized coordinates are not supported on unbound sampler pools", i);
    else res_check((__bridge id)view, "pool_gpu", i);
}
"#,
    )?;
    super::splice(
        src,
        "static uint64_t pool_walk(int samp, int dtt,",
        "    if (!samp && g_stat_pool_builds % 500 == 0)",
        r#"extern int feo_m5_pool_gpu(const feo_m5_registry *, feo_m5_pool_key);
extern void feo_m5_pool_inspect(const feo_m5_registry *);
static feo_m5_registry pool_registry(int samp) {
    uint64_t reg = atomic_load(&g_reg_gen), ser = samp ? 0 : atomic_load(&g_ser_gen);
    return (feo_m5_registry){g_treg, g_ntreg, samp ? g_nsreg : g_ntreg, samp ? g_spool_n : g_tpool_n,
        g_sub_serial, g_treg_trans_gen, reg, ser, g_sub_reg_gen ? g_sub_reg_gen : reg};
}
static uint64_t pool_gpu(int samp, int dtt, int dpf, int base, __unsafe_unretained id<MTLBuffer> *out) {
    g_pool_walk = 1;
    pool_seen_scan();
    if (!samp) (void)treg_ep();
    feo_m5_registry r = pool_registry(samp);
    int k = feo_m5_pool_gpu(&r, (feo_m5_pool_key){samp, dtt, dpf, base});
    uint64_t gpu;
    if (k < 0) {
        RED_ONCE(186, "no memory for a pool table of %d IDs at base %d (%s): keeping a resident table or the dummy",
            pool_table_len(r.registered - base, r.capacity > base ? r.capacity - base : 0), base, samp ? "samplers" : "textures");
        k = -2 - k;
    }
    if (k < 0) gpu = pool_fallback_table(samp, 0, dtt, dpf, 0, out);
    else { *out = g_psnap[k].buf; gpu = g_psnap[k].gpu; }
    g_pool_walk = 0;
    return gpu;
}
double feo_m5_pool_report(feo_m5_pool_key key, int n, int real, int gone, int left, uint64_t t0) {
    int samp = key.samp, dtt = key.dtt, dpf = key.dpf, base = key.base;
    static mach_timebase_info_data_t tb; if (!tb.denom) mach_timebase_info(&tb);
    double ms = (double)(mach_absolute_time() - t0) * tb.numer / tb.denom / 1e6; g_walk_stats.ms += ms;
"#,
    )?;
    super::splice(
        src,
        "    *out = b; return p->gpu;\n}\nstatic void pool_snap_res_check(void) {",
        "// Once a second, when a submission begins:",
        r#"    return ms;
}
static void pool_snap_res_check(void) {
    feo_m5_registry r = pool_registry(0);
    feo_m5_pool_inspect(&r);
}
void feo_m5_pool_missing(int k, int tid, uint64_t rid, void *matched) {
    if (matched) { res_check((__bridge id)matched, "pool_snap", tid); return; }
    if (g_res_missing >= 40) return;
    const treg_t *r = tid >= 0 && tid < g_ntreg ? &g_treg[tid] : NULL;
    MLOG("[RED] missing residency #%d: pool_snap(%d,%d) slot %d stale resource ID %#llx (ok=%d gone=%d retired=%d view=%p stand=%p)",
         ++g_res_missing, g_psnap[k].dtt, g_psnap[k].dpf, tid, (unsigned long long)rid,
         r ? r->ok : 0, r ? r->gone : 0, r ? r->retired : 0, r ? r->view : NULL, r ? r->stand : NULL);
}
"#,
    )?;
    super::splice(
        src,
        "// The tables' spare buffers.",
        "enum { POOL_SPARE_MAX =",
        r#"// Spare slots transfer a +1 buffer to Rust until taken, evicted or cleared at teardown.
"#,
    )?;
    super::splice(
        src,
        "extern int feo_pool_take(",
        "static id<MTLTexture> dummy_img_atomic(",
        r#"static int g_pool_table_fail;
static size_t img_pool_table_bytes(void);
static size_t feo_m5_buffer_length(void *p) { return ((__bridge id<MTLBuffer>)p).length; }
const struct {
    pool_spare *buffers; int *count; uint64_t *bytes; feo_pool_log *logs; size_t *cap; int *fail;
    _Atomic uint64_t *done, *fence;
    uint64_t *made, *reused, *replayed, *entries, *copied, *ticks;
    pool_snap *snapshots; feo_m5_pool_stats *stats; size_t (*images)(void), (*length)(void *);
} feo_m5_spares = {
    g_pool_spare, &g_npool_spare, &g_pool_spare_bytes, g_plog, &g_pool_spare_cap, &g_pool_table_fail,
    &g_done, &g_fence, &g_pool_made, &g_pool_reused, &g_stat_pool_replayed, &g_stat_pool_replay_n,
    g_stat_pool_copied, &g_stat_pool_take_ns, g_psnap, &g_walk_stats, img_pool_table_bytes, feo_m5_buffer_length
};
_Static_assert(sizeof(feo_m5_spares) == 144 && POOL_STATS == 14 && POOL_SPARE_BYTES == (16 << 20), "pool spares ABI");
extern void *feo_m5_spare_take(size_t);
extern void *feo_m5_spare_patch(int, void *, size_t, int);
extern void feo_m5_spare_give(void *, size_t, int, uint64_t);
extern void feo_m5_spare_stats(uint64_t *, uint32_t, uint32_t);
static id<MTLBuffer> pool_table_take(size_t need) { return (__bridge_transfer id<MTLBuffer>)feo_m5_spare_take(need); }
static void pool_table_give(id<MTLBuffer> b, int k, uint64_t position) {
    if (b) feo_m5_spare_give((__bridge_retained void *)b, b.length, k, position);
}
static id<MTLBuffer> pool_patch_take_k(int k, id<MTLBuffer> b, int lead) {
    return (__bridge_transfer id<MTLBuffer>)feo_m5_spare_patch(k, (__bridge void *)b, b.length, lead);
}
"#,
    )?;
    super::splice(
        src,
        "static uint64_t pool_fallback_table(int samp, int img,",
        "static id<MTLTexture> pool_buffer_view(int tid, id<MTLTexture> t, int dpf, uint64_t *rid) {",
        r#"typedef struct { int samp, dtt, dpf, base; } feo_m5_pool_key;
_Static_assert(POOL_FALLBACK_STRIDE == 32 && POOL_FALLBACK_SLOTS == 161, "fallback table ABI");
extern int feo_m5_pool_fallback(feo_m5_pool_key, int, int, uint8_t *, void *);
uint64_t feo_m5_image_seen(void) { return img_seen_gpu(); }
uint64_t feo_m5_image_sink(int tt, int pf, int atom) {
    return (atom ? dummy_img_atomic(tt, pf, atom == 2) : dummy_img(tt, pf)).gpuResourceID._impl;
}
static uint64_t pool_fallback_table(int samp, int img, int dtt, int dpf, int atom, __unsafe_unretained id<MTLBuffer> *out) {
    pool_fallback_init();
    int offset = feo_m5_pool_fallback((feo_m5_pool_key){samp, dtt, dpf, 0}, img, atom, g_pool_fallback_ready, g_pool_fallback_buf.contents);
    if (offset < 0) MDIE("cannot allocate fallback pool table resources");
    *out = g_pool_fallback_buf;
    return g_pool_fallback_buf.gpuAddress + (uint64_t)offset;
}
static id<MTLBuffer> pool_patch_take(const pool_snap *q) {
    return pool_patch_take_k((int)(q - g_psnap), q->buf, !q->samp && q->dtt == MTLTextureTypeTextureBuffer);
}
void mtl_pool_stats(uint64_t s[POOL_STATS]) {
    static mach_timebase_info_data_t tb; if (!tb.denom) mach_timebase_info(&tb);
    os_unfair_lock_lock(&g_rmu);
    feo_m5_spare_stats(s, tb.numer, tb.denom);
    os_unfair_lock_unlock(&g_rmu);
}
"#,
    )?;
    super::splice(
        src,
        "// Once a second, when a submission begins:",
        "enum { TU_IDLE = 30",
        "",
    )?;
    super::splice(
        src,
        "static int tu_use_of(id o, own_use *u)",
        "static void tu_pass(void) {",
        r#"static tu_rec *feo_m5_target_find(void *p) { return tu_find((__bridge id)p); }
static uint64_t g_target_report_frame, g_target_report_count;
const struct {
    os_unfair_lock *registry, *serial, *lock;
    treg_t **regs; int *count; uint32_t *now, *last, *pass;
    nvn_hmap *uses, *gone; uint64_t *remade, *images;
    uint64_t *released, *bytes, *serials, *pinned, *ns, *passes, *report_frame, *report_count;
    __typeof__(&seen_stamp_used) stamp; __typeof__(&feo_m5_target_find) find;
    __typeof__(&treg_drop_views) release; __typeof__(&pool_seen_clear) clear;
} feo_m5_targets = {
    &g_rmu, &g_smu, &g_tu_lk, &g_treg, &g_ntreg, &g_tu_now, &g_tu_last, &g_tu_pass_no, &g_tu, &g_tu_gone,
    &g_tu_remade, &g_stat_ipool_builds, &g_tu_n, &g_tu_bytes, &g_tu_serials, &g_tu_pinned, &g_tu_ns,
    &g_tu_passes, &g_target_report_frame, &g_target_report_count, seen_stamp_used, feo_m5_target_find, treg_drop_views, pool_seen_clear
};
_Static_assert(sizeof(feo_m5_targets) == 192 && sizeof(tu_rec) == 32 && sizeof(own_dead_stats) == 24 &&
    offsetof(own_use, unheld_only) == 16 && ALIAS_BUF_IDLE == 180 && ALIAS_IDLE_SUBS == 512 &&
    ALIAS_BUF_IDLE_SUBS == 4096 && ALIAS_BUF_TRIM == 4096 && MTLTextureUsageShaderWrite == 2, "target lifetime ABI");
extern own_dead_stats feo_m5_targets_pass(uint32_t, uint32_t, uint32_t);
#define tu_pass_ex feo_m5_targets_pass
"#,
    )?;
    super::splice(
        src,
        "// Memory pressure and small-device periodic sweep:",
        "// A dynamic TXQ reads",
        r#"static _Atomic uint64_t g_evict_n, g_evict_bytes;
static int g_sweep_on = -1; static uint32_t g_sweep_messages[2];
const struct {
    nvn_hmap *shared, *views; unsigned *reasons;
    _Atomic uint64_t *count, *bytes; uint32_t *last;
    _Atomic uint64_t *sweeps, *swept, *trims, *freed; _Atomic int *pressure;
    int *enabled; uint32_t *messages; __typeof__(&reg_bump) bump;
    __typeof__(&mp_act_level) level; __typeof__(&res_alloc_bytes_total) allocated;
} feo_m5_eviction = {&g_pkg_share, &g_vc, g_evict_why, &g_evict_n, &g_evict_bytes, &g_sweep_last,
    &g_sweep_n, &g_sweep_bytes, &g_mp_trims, &g_mp_freed, &g_mp_cur, &g_sweep_on, g_sweep_messages,
    reg_bump, mp_act_level, res_alloc_bytes_total};
_Static_assert(sizeof(feo_m5_eviction) == 128 && sizeof(alias_key) == 56 && PKG_IDLE_DS == 300 &&
    PKG_IDLE_CRIT_DS == 50 && PKG_SWEEP_DS == 100, "package lifetime ABI");
extern void feo_m5_package_note(void *, uint64_t, void *, int, uint32_t);
extern int feo_m5_package_victim(void *, void *);
extern void feo_m5_package_gone(void *, uint64_t);
void feo_m5_package_list(void *state) {
    own_each_locked(^(uint64_t serial, id o, int ghost) {
        if ([o isKindOfClass:[NvPkg class]]) feo_m5_package_note(state, serial, (__bridge void *)o, ghost, ((NvPkg *)o)->used_tu);
    });
}
void feo_m5_package_drop(void *state) {
    own_drop_where_locked(^int(id o) { return feo_m5_package_victim(state, (__bridge void *)o); },
                          ^(uint64_t serial) { feo_m5_package_gone(state, serial); });
}
int feo_m5_package_category(void *object) {
    NvPkg *pk = (__bridge NvPkg *)object;
    if (pk->ps || !pk->tex || pk->tex.heap || !pk->mem || !pk->size) return 2;
    return pk->stored || pk->movie_gen || gws_owned(pk->mem, pk->mem + pk->size) ? 3 : 0;
}
static int feo_m5_tex_held(id<MTLTexture> t) { return t && (tex_object_pinned(t) || own_shared_locked(t) || entry_holds((__bridge void *)t)); }
int feo_m5_package_held(void *object) {
    NvPkg *pk = (__bridge NvPkg *)object;
    return tex_object_pinned(pk) || own_shared_locked(pk->tex) || entry_holds((__bridge void *)pk->tex) ||
        feo_m5_tex_held(pk->view) || feo_m5_tex_held(pk->twin);
}
uint64_t feo_m5_package_size(void *object) {
    NvPkg *pk = (__bridge NvPkg *)object;
    atomic_store_explicit(&pk->wt_ok, 0, memory_order_release);
    return pk->tex.allocatedSize + (pk->spare && !pk->spare.heap ? pk->spare.allocatedSize : 0);
}
void *feo_m5_package_ref(void *ref) { return (__bridge void *)((__bridge NvPkgRef *)ref)->pkg; }
void feo_m5_view_free(void *set) { vc_pool_unlink(set); vc_set_free(set); }
extern uint64_t feo_m5_package_evict(uint32_t, unsigned *);
extern void feo_m5_package_sweep(void);
static uint64_t pkg_evict_idle(uint32_t idle, unsigned *count) { return feo_m5_package_evict(idle, count); }
static void pkg_sweep(void) { feo_m5_package_sweep(); }
"#,
    )?;
    super::splice(
        src,
        "// The depth and stencil textures shaders have read through a pool,",
        "enum { STAND_HEAPS =",
        r#"static nvn_hmap g_pool_ds = {.klen = sizeof(alias_key)}, g_pool_ds_loc = {.klen = 16};
static uint64_t g_pool_ds_gen;
typedef struct { nvn_hmap *keys, *locations; uint64_t *generation, serial, seen; int read; } feo_m5_pool_depth_state;
static feo_m5_pool_depth_state g_pool_depth = {&g_pool_ds, &g_pool_ds_loc, &g_pool_ds_gen, 0, UINT64_MAX, 0};
extern int feo_m5_pool_depth(feo_m5_pool_depth_state *, const tex_t *, int);
static void pool_ds_note(int i) {
    if (i >= 0 && i < g_ntreg && g_treg[i].ok) feo_m5_pool_depth(&g_pool_depth, &g_treg[i].t, 1);
}
static int pool_ds_read(const tex_t *t) { return feo_m5_pool_depth(&g_pool_depth, t, 0); }
"#,
    )?;
    super::splice(
        src,
        "static id<MTLTexture> pool_buffer_view(int tid, id<MTLTexture> t, int dpf, uint64_t *rid) {",
        "// Single-lock g_smu probe",
        r#"static void feo_m5_view_retire(void *t) { defer_obj_unref((__bridge id)t); }
static uint64_t feo_m5_empty_tbuf(int pf) { return dummy_tbuf(pf) ? g_dummy_tbuf_rid[pf & 3] : 0; }
const struct {
    __typeof__(&mtl_pf_dpf) pixel_class; __typeof__(&tbuf_view_format) view_format;
    void (*retire)(void *); uint64_t (*dummy)(int);
} feo_m5_texture_views = {mtl_pf_dpf, tbuf_view_format, feo_m5_view_retire, feo_m5_empty_tbuf};
_Static_assert((NVN_TEXTURE_FLAGS_COMPRESSIBLE | NVN_TEXTURE_FLAGS_DISPLAY | NVN_TEXTURE_FLAGS_VIDEO_DECODE) == 11 &&
    NVN_TEXTURE_TARGET_2D == 1 && NVN_TEXTURE_TARGET_RECTANGLE == 7 && NVN_TEXTURE_TARGET_BUFFER == 10 &&
    offsetof(treg_t, palt_of) == 304 && offsetof(treg_t, palt_rid) == 344 && sizeof(NSRange) == 16, "pool views ABI");
extern void *feo_m5_buffer_view(treg_t *, void *, int, uint64_t *);
extern int feo_m5_eager(const treg_t *, int);
extern uint64_t feo_m5_deferred(const treg_t *, int, int, uint32_t *);
static id<MTLTexture> pool_buffer_view(int i, id<MTLTexture> t, int pf, uint64_t *rid) {
    return (__bridge id<MTLTexture>)feo_m5_buffer_view(&g_treg[i], (__bridge void *)t, pf, rid);
}
"#,
    )?;
    super::splice(
        src,
        "// A live NVN_TEXTURE_TARGET_BUFFER with no materialized Metal texture yet",
        "typedef struct { void *object, *data; uint64_t position; } feo_m5_allocation;",
        "",
    )?;
    for field in [
        "builds", "ms", "why", "patched", "kept", "nopatch", "pchg", "schg",
    ] {
        *src = src.replace(
            &format!("g_stat_pool_{field}"),
            &format!("g_walk_stats.{field}"),
        );
    }
    Ok(())
}
