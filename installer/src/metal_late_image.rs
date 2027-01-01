//! Bindless image tables. Keep ARC lifetimes, renderer locks, the shared
//! registration and serial logs, and teardown allocations on the host.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int img_pool_target_ok(",
        "static int img_pool_writable_format(MTLPixelFormat pf, int target) {",
        "",
    )?;
    splice(
        src,
        "static int img_pool_matches(",
        "static void img_pool_note_bound(",
        r#"typedef struct {
    int (*live)(const tex_t *), (*stored)(const tex_t *), (*sparse)(const void *);
    int (*format)(int, uint32_t *, uint8_t *), (*writable)(MTLPixelFormat, int);
    MTLPixelFormat (*atomic)(int, int);
    size_t (*bytes)(MTLPixelFormat);
    int (*rgb)(int), (*pixel_class)(MTLPixelFormat);
} feo_image_policy;
_Static_assert(sizeof(treg_t) == 600 && offsetof(treg_t, view) == 8 && offsetof(treg_t, t) == 88 &&
    offsetof(treg_t, t.d.target) == 92 && offsetof(treg_t, t.d.format) == 96 && offsetof(treg_t, t.d.flags) == 100 &&
    offsetof(treg_t, t.d.samples) == 104 && offsetof(treg_t, t.has_layout) == 132 && offsetof(treg_t, t.pool) == 184 &&
    offsetof(treg_t, v) == 216 && offsetof(treg_t, v.target) == 217 && offsetof(treg_t, v.format) == 220 &&
    offsetof(treg_t, has_v) == 232 && offsetof(treg_t, next) == 492 && offsetof(treg_t, gone) == 508 &&
    sizeof(nvn_rbind) == 28 && offsetof(nvn_rbind, atom) == 16 && offsetof(pool_t, flags) == 4 &&
    NVN_TEXTURE_TARGET_BUFFER == 10 && NVN_TEXTURE_FLAGS_IMAGE == 4 && NVN_TEXTURE_FLAGS_VIDEO_DECODE == 2 &&
    (NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS | NVN_MEMORY_POOL_FLAGS_VIRTUAL) == 0x201, "Unexpected image descriptor ABI");
static const feo_image_policy image_policy = {tex_storage_live, tex_from_storage, nvn_sparse_pool, nvn_fmt_to_mtl,
    img_pool_writable_format, img_atomic_pf, mtl_pf_bytes, rgb3_comp_bytes, mtl_pf_dpf};
extern int feo_image_match(const treg_t *, const nvn_rbind *, const feo_image_policy *, int, int);
static int img_pool_matches(const treg_t *r, const nvn_rbind *b) {
    return feo_image_match(r, b, &image_policy, dm_sdk_ounce(), -1) > 0;
}
"#,
    )?;
    splice(
        src,
        "    if (!r->ok || r->gone || !img_pool_target_ok(r, b->dtt)) return 0;",
        "    if (!r->view && r->evicted && !own_peek_ref(",
        r#"    int match = feo_image_match(r, b, &image_policy, dm_sdk_ounce(), -1);
    if (match <= 0) { if (match < 0 && dead) *dead = 1; return 0; }
"#,
    )?;
    splice(
        src,
        "static int bcp_img_pool_match(",
        "static uint64_t image_prepare_one(",
        r#"static int bcp_img_pool_match(const treg_t *r, const nvn_rbind *b) {
    return feo_image_match(r, b, &image_policy, 0, S.tex_base != 0);
}
"#,
    )?;
    splice(
        src,
        "static void img_pool_id_add(",
        "// One element of an image pool table:",
        r#"static int *g_img_delta; static size_t g_img_dcap;
typedef struct { int **ids, *n, *cap; } feo_image_list;
typedef struct { feo_image_list lists[4]; uint8_t **bits; int *cap; uint64_t *generation; int *implicit; } feo_image_index;
typedef struct {
    const feo_image_index *candidates, *images;
    int **delta; size_t *capacity;
    uint64_t (*generation)(void);
    int (*reg)(uint64_t, int *, int *);
    int (*head)(uint64_t);
    const feo_image_policy *policy;
} feo_image_registry;
typedef struct {
    const feo_image_registry *registry; const treg_t *rows; const nvn_rbind *binding;
    uint64_t rg, sg, need_rg;
    int dtt, dpf, rw, atom, base, count, implicit;
} feo_image_query;

static uint64_t image_generation(void) { return atomic_load(&g_reg_gen); }
static int image_head(uint64_t g) {
    uint64_t serial = 0;
    if (!own_note_at(g, &serial)) return -1;
    return serial ? (int)(uintptr_t)nvn_hm_get(&g_treg_serial, &serial) : 0;
}
static feo_image_query image_query(const nvn_rbind *b, int base) {
    static const feo_image_index candidates = {
        {{&g_ipool_ids, &g_ipool_nids, &g_ipool_cap}},
        &g_ipool_ids_in, &g_ipool_ids_incap, &g_ipool_ids_rg, &g_ipool_ids_implicit
    };
    static const feo_image_index images = {{
        {&g_ipool_img_ids, &g_ipool_img_nids, &g_ipool_img_cap},
        {&g_ipool_img_gws_ids, &g_ipool_img_ngws, &g_ipool_img_gws_cap},
        {&g_ipool_img_sp_ids, &g_ipool_img_nsp, &g_ipool_img_sp_cap},
        {&g_ipool_img_dead_ids, &g_ipool_img_ndead, &g_ipool_img_dead_cap}},
        &g_ipool_img_in, &g_ipool_img_incap, &g_ipool_img_rg, NULL
    };
    static const feo_image_registry registry = {&candidates, &images, &g_img_delta, &g_img_dcap,
        image_generation, reg_read, image_head, &image_policy};
    uint64_t rg = image_generation(), sg = atomic_load(&g_ser_gen);
    return (feo_image_query){&registry, g_treg, b, rg, sg, g_sub_reg_gen ? g_sub_reg_gen : rg,
        b->dtt, b->dpf, b->rw, b->atom, base, g_ntreg, dm_sdk_ounce()};
}
"#,
    )?;
    splice(
        src,
        "static uint64_t img_pool_gpu(",
        "// Resolve shader image writes before an encoder",
        r#"typedef struct { id<MTLBuffer> buf; uint64_t position; int metadata; } image_owner;
typedef struct {
    int (*covered)(const img_pool *, uint64_t, uint64_t);
    int (*retained)(int);
    void *(*contents)(const img_pool *);
    void *(*allocate)(image_owner *, size_t, int, const img_pool *);
    uint64_t (*sink)(const nvn_rbind *, uint64_t *);
    void (*walk)(int, int);
    int (*element)(int, const nvn_rbind *, uint64_t *, uint32_t *, int *, int *);
    void (*log)(int, uint32_t, uint64_t, uint32_t);
    void (*begin)(int), (*add)(int, pool_ids *, int), (*mark)(int, int), (*keep)(int, pool_ids *, const pool_ids *);
} feo_image_ops;
typedef struct {
    const feo_image_ops *ops; image_owner *owner;
    uint64_t sub, trans_gen, dirty, vgen, sparse_writes;
    int capacity, n, metadata, log_base;
} feo_image_walk;
typedef struct { int slot, action, sparse_stats, candidates, real; } feo_image_result;
_Static_assert(IMG_POOLS == 16 && POOL_IDS_MAX == 32768 && REG_LOG == 32768 && SER_LOG == 32768 && REG_POOL == 2 &&
    DMSH_POOL_HEAD == 16 && DMSH_POOL_BIAS == 4 && sizeof(pool_ids) == 16 && sizeof(img_pool) == 192 &&
    __builtin_offsetof(img_pool, dead) == 112 && sizeof(feo_image_query) == 80 && sizeof(feo_image_walk) == 72 &&
    IMG_POOL_TRANSIENT == 1 && IMG_POOL_PKG == 2 && IMG_POOL_RETIRED == 4 && IMG_POOL_SPARSE == 8 && IMG_POOL_SPARSE_FB == 16,
    "Unexpected image pool ABI");
extern feo_image_result feo_image_gpu(const feo_image_query *, const feo_image_walk *, img_pool *, int *);

static int image_retained(int tid) {
    if (tid < 0 || tid >= g_ntreg) return 0;
    const treg_t *r = &g_treg[tid];
    return r->ok && !r->gone && r->retired && r->view && r->transient_sub == g_sub_serial;
}
static void *image_contents(const img_pool *p) { return p->buf.contents; }
static void *image_allocate(image_owner *o, size_t bytes, int slot, const img_pool *old) {
    if (old) {
        int k = POOL_SNAPS + slot;
        o->buf = pool_patch_take_k(k, old->buf, o->metadata);
        o->position = g_plog[k].n;
    } else o->buf = pool_table_take(bytes);
    return o->buf.contents;
}
static uint64_t image_sink(const nvn_rbind *b, uint64_t *seen) {
    if (b->rw && b->dtt != MTLTextureTypeTextureBuffer) *seen = img_seen_gpu();
    id<MTLTexture> sink = b->atom ? dummy_img_atomic(b->dtt, b->dpf, b->atom == 2) : dummy_img(b->dtt, b->dpf);
    return sink.gpuResourceID._impl;
}
static void image_walk(int active, int writable) { g_pool_walk = active; g_ipool_rw_walk = writable; }
static uint64_t img_pool_gpu(const nvn_rbind *b, int base, __unsafe_unretained id<MTLBuffer> *out) {
    static const feo_image_ops ops = {img_spkg_covered, image_retained, image_contents, image_allocate, image_sink,
        image_walk, img_pool_elem, plog_add_lead_k, ids_begin, ids_add, ids_mark, ids_keep};
    if (b->rw || b->atom) tex_wf_note_rw_img();
    feo_image_query q = image_query(b, base);
    image_owner owner = {.metadata = b->dtt == MTLTextureTypeTextureBuffer};
    const int capacity = g_tpool_n;
    int n = pool_table_len(g_ntreg - base, capacity > base ? capacity - base : 0);
    feo_image_walk walk = {&ops, &owner, g_sub_serial, g_treg_trans_gen, nvn_dirty_now(),
        nvn_sparse_gen(), nvn_dirty_sparse_writes(), capacity, n, owner.metadata, POOL_SNAPS};
    feo_image_result r = feo_image_gpu(&q, &walk, g_ipool, &g_ipool_next);
    img_pool *t = &g_ipool[r.slot];
    enum { HIT, KEPT, PATCH, BUILD, RESIDENT, FAILED };
    if (r.sparse_stats > 0) g_stat_ipool_spkg_sel_skip++;
    if (r.sparse_stats < 0) g_stat_ipool_spkg_fallback++;
    if (r.action >= RESIDENT) {
        RED_ONCE(187, "no memory for an image pool table of %d IDs at base %d: keeping a resident table or the write sink", n, base);
        if (r.action == FAILED) return pool_fallback_table(0, 1, b->dtt, b->dpf, b->atom, out);
    } else if (r.action != HIT || r.sparse_stats > 0) t->sp_over = g_sp_notes_over;
    if (r.action == KEPT) g_stat_ipool_kept++;
    if (r.action == BUILD || r.action == PATCH) {
        int k = POOL_SNAPS + r.slot;
        pool_table_give(t->buf, r.action == BUILD ? -1 : k, owner.position);
        if (r.action == BUILD) {
            plog_build_k(k, n, owner.metadata);
            g_stat_ipool_builds++;
            static int logged;
            if (logged++ < 8) MLOG("image pool (Metal type %d, class %d, %s): %d IDs, %d candidates, %d viewed for the shader",
                b->dtt, b->dpf, b->atom ? "atomic" : b->rw ? "rw" : "ro", n, r.candidates, r.real);
        } else g_stat_ipool_patched++;
        t->buf = owner.buf;
        t->gpu = owner.buf.gpuAddress;
        g_psnap_gen++;
    }
    *out = t->buf;
    return t->gpu;
}
"#,
    )?;
    splice(
        src,
        "static void iprep_bcp_add(",
        "static void iprep_collect_comp_fams(",
        "",
    )?;
    splice(
        src,
        "static int *g_img_delta; static size_t g_img_dcap;\nstatic void image_prepare_shader(",
        "static void image_prepare_shader(",
        r#"typedef struct {
    uint64_t writes, sparse, pairs;
    int lazy, latched;
    img_prep_ent *entries; int *next;
    int (*inspect)(int, const nvn_rbind *, int);
    pool_ids prepare, upgrade;
} feo_image_plan;
_Static_assert(sizeof(img_prep_ent) == 80 && __builtin_offsetof(img_prep_ent, bcp_ids) == 64 &&
    sizeof(feo_image_plan) == 88, "Unexpected image preparation ABI");
extern int feo_image_prepare(const feo_image_query *, feo_image_plan *);

static int image_inspect(int tid, const nvn_rbind *b, int mode) {
    enum { GUEST_WRITES = 1, SPARSE_WRITES = 2, LAZY = 4, ALIAS = 8 };
    enum { SKIP, PREPARE, UPGRADE, PAIRED };
    const treg_t *r = &g_treg[tid];
    if (!r->ok || r->gone) return SKIP;
    if (!(r->t.d.flags & NVN_TEXTURE_FLAGS_IMAGE))
        return (mode & LAZY) && nvn2_sw_treg_needs_upgrade(r, b) ? UPGRADE : SKIP;
    if (mode == LAZY || !img_pool_matches(r, b)) return SKIP;
    if (mode == GUEST_WRITES) {
        if (r->t.pool && !(r->t.pool->flags & (NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS | NVN_MEMORY_POOL_FLAGS_VIRTUAL))) {
            tex_t image = r->t;
            mtl_tex_gpu_written(&image);
        }
        return SKIP;
    }
    if (mode == SPARSE_WRITES)
        return r->t.d.target != NVN_TEXTURE_TARGET_BUFFER && r->t.pool && nvn_sparse_pool(r->t.pool) ? PREPARE : SKIP;
    if (r->t.d.target == NVN_TEXTURE_TARGET_BUFFER) { mtl_tex_gpu_written(&r->t); return SKIP; }
    tex_t pair;
    return (mode & ALIAS) && bcp_img_pool_match(r, b) && bcp_find(&r->t, &pair) ? PAIRED : PREPARE;
}
"#,
    )?;
    splice(
        src,
        "            int nprep = 0, ndecomp = 0, nupgrade = 0;",
        "        if (b->kind != NVN_RB_IMGU && b->kind != NVN_RB_IMGQ",
        r#"            int ndecomp = 0;
            os_unfair_lock_lock(&g_rmu);
            img_pool_note_bound(st);
            feo_image_query q = image_query(b, S.tex_base);
            feo_image_plan p = {atomic_load_explicit(&g_gws_clear_gen, memory_order_acquire), nvn_sparse_gen(),
                atomic_load_explicit(&g_bcp_pair_gen, memory_order_acquire), lazy_check, latched_now,
                g_iprep, &g_iprep_next, image_inspect, {g_img_prep_ids, 0, g_img_prep_cap}, {g_img_upgrade_ids, 0, g_img_upgrade_cap}};
            int slot = feo_image_prepare(&q, &p);
            g_img_prep_ids = p.prepare.v; g_img_prep_cap = p.prepare.cap;
            g_img_upgrade_ids = p.upgrade.v; g_img_upgrade_cap = p.upgrade.cap;
            iprep_collect_comp_fams(b, &g_img_decomp_ids, &g_img_decomp_cap, &ndecomp);
            os_unfair_lock_unlock(&g_rmu);
            uint64_t sg_before = slot >= 0 ? atomic_load(&g_ser_gen) : 0;
            if (p.upgrade.n) nvn2_sw_upgrade_ids(p.upgrade.v, p.upgrade.n, NULL, NULL);
            for (int k = 0; k < p.prepare.n; k++) image_prepare_one(p.prepare.v[k], b, 1);
            iprep_run_decomp(g_img_decomp_ids, ndecomp);
            if (slot >= 0) {
                img_prep_ent *pe = &g_iprep[slot];
                pe->rg = q.rg; pe->sg = sg_before == q.sg ? atomic_load(&g_ser_gen) : q.sg;
                pe->gws_cg = p.writes; pe->spg = p.sparse; pe->bcp_gen = p.pairs;
            }
            continue;
        }
"#,
    )
}
