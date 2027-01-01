//! The renderer retains Metal objects and constructs descriptors. Rust owns
//! heap selection, eviction order, serial compaction and family membership.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "enum { RH_CAP =",
        "static _Atomic uint64_t g_rh_made",
        r#"typedef struct { void *heap; uint64_t size, t, storage, cache; } rh_ent;
typedef struct { rh_ent *entries; unsigned n, cap; uint64_t bytes; os_unfair_lock lock; } feo_heap_cache;
typedef struct { uint64_t bytes; unsigned count; int more; } feo_heap_batch;
_Static_assert(sizeof(rh_ent) == 40 && sizeof(feo_heap_cache) == 32 &&
    offsetof(feo_heap_cache, lock) == 24 && sizeof(feo_heap_batch) == 16, "Unexpected heap ABI");
static feo_heap_cache recycled = {.lock = OS_UNFAIR_LOCK_INIT};
#define g_rh recycled.entries
#define g_rh_n recycled.n
#define g_rh_cap recycled.cap
#define g_rh_bytes recycled.bytes
#define g_rh_lk recycled.lock
void *feo_res_resize(void *p, size_t size, const char *why) { return realloc_or_die(p, size, why); }
extern int res_budget_pressure(uint64_t, uint64_t);
extern uint64_t rh_new_heap_size(uint64_t, int, uint64_t);
extern void feo_heap_wait(feo_heap_cache *, rh_ent);
extern void *feo_heap_acquire(feo_heap_cache *, uint64_t, uint64_t, uint64_t);
extern feo_heap_batch feo_heap_trim(feo_heap_cache *, int, uint64_t, uint64_t, void **);
"#,
    )?;
    splice(
        src,
        "    rh_ent e = {(void *)CFBridgingRetain(heap)",
        "@interface NvRecycledHeap",
        r#"    feo_heap_wait(&recycled, (rh_ent){(void *)CFBridgingRetain(heap), heap.size,
        clock_gettime_nsec_np(CLOCK_MONOTONIC), heap.storageMode, heap.cpuCacheMode});
}
"#,
    )?;
    splice(
        src,
        "static os_unfair_lock g_comp_fam_lk =",
        "@implementation NvImageHeap",
        r#"typedef struct { comp_fam_ent *v; uint32_t n, cap; os_unfair_lock lock; } feo_families;
typedef struct { fam_pool_ser *v; uint32_t n, cap; os_unfair_lock lock; } feo_serials;
_Static_assert(sizeof(comp_fam_ent) == 32 && sizeof(fam_pool_ser) == 16 &&
    sizeof(feo_families) == 24 && sizeof(feo_serials) == 24, "Unexpected family ABI");
static feo_families families = {.lock = OS_UNFAIR_LOCK_INIT};
#define g_comp_fam_lk families.lock
#define g_comp_fams families.v
#define g_comp_fams_n families.n
#define g_comp_fams_cap families.cap
extern void feo_family_insert(feo_families *, void *, const void *, int64_t, uint32_t);
extern void feo_family_remove(feo_families *, void *);
static void comp_fam_add(void *owner, const void *pool, int64_t off, uint32_t format) {
    feo_family_insert(&families, owner, pool, off, format);
}
static void comp_fam_del(void *owner) { feo_family_remove(&families, owner); }
@interface NvImageHeap : NSObject { @public id<MTLHeap> heap; _Atomic uint64_t valid_wh; uint8_t compressed; feo_serials serials; } @end
"#,
    )?;
    splice(
        src,
        "- (void)dealloc { free(pool_sers);",
        " rh_wait(heap); if (compressed)",
        "- (void)dealloc { free(serials.v);",
    )?;
    splice(
        src,
        "static void fam_track_pool_serial(",
        "static inline void fam_mark_valid(",
        r#"extern void feo_family_track(feo_serials *, uint64_t, uint64_t, int (*)(uint64_t));
extern void feo_family_changed(feo_serials *, os_unfair_lock *, int (*)(uint64_t), uint64_t, uint64_t);
static void fam_track_pool_serial(__unsafe_unretained NvImageHeap *o, uint64_t serial, uint64_t wh) {
    if (o && serial) feo_family_track(&o->serials, serial, wh, treg_serial_held);
}
static void fam_set_valid(NvImageHeap *o, uint64_t wh) {
    if (!o || !o->compressed) return;
    uint64_t prev = atomic_load_explicit(&o->valid_wh, memory_order_acquire);
    if (prev == wh) return;
    atomic_store_explicit(&o->valid_wh, wh, memory_order_release);
    args_dirty_all();
    feo_family_changed(&o->serials, &g_treg_ser_lk, treg_serial_held, prev, wh);
}
"#,
    )?;
    splice(src, "enum { RH_SLACK =", "static id<MTLHeap> rh_heap(", "")?;
    splice(
        src,
        "    uint64_t top = size + size / 2;",
        "    if (got) { *reused",
        "    void *got = on ? feo_heap_acquire(&recycled, size, sm, cm) : NULL;\n",
    )?;
    splice(
        src,
        "static uint64_t rh_trim_n(int all, unsigned *n_out) {",
        "    if (n) atomic_fetch_add(&g_rh_trimmed, n);",
        r#"static uint64_t rh_trim_n(int all, unsigned *n_out) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_MONOTONIC), bytes = 0;
    uint64_t ws = g_dev ? g_dev.recommendedMaxWorkingSetSize : 0;
    unsigned n = 0;
    for (;;) {
        void *drop[64];
        feo_heap_batch batch = feo_heap_trim(&recycled, all, now, ws, drop);
        for (unsigned i = 0; i < batch.count; i++) {
            id<MTLHeap> heap = CFBridgingRelease(drop[i]);
            res_remove(heap);
        }
        bytes += batch.bytes;
        n += batch.count;
        if (!batch.more) break;
    }
"#,
    )
}
