//! Registration storage stays visible to nvn_teardown.inc. The descriptors
//! hand Rust the addresses of those globals once, including the leaf locks.
use super::splice;

pub(super) fn apply(src: &mut String) -> anyhow::Result<()> {
    splice(
        src,
        "static int bcp_kind(const tex_t *t) {",
        "// The host texture a side already has",
        r#"typedef struct { void *p; uint32_t n; } id_pos_tab;
typedef struct {
    nvn_hmap *map;
    id_pos_tab *pos;
    os_unfair_lock *lock;
    _Atomic uint64_t *gen;
} feo_alias_index;
static nvn_hmap g_bcp_idx = {.klen = 16};
static id_pos_tab g_bcp_pos;
static os_unfair_lock g_bcp_lk = OS_UNFAIR_LOCK_INIT;
static void *g_bcp_uncomp;
static uint32_t g_nbcp_uncomp, g_cap_bcp_uncomp;
static _Atomic uint32_t feo_bcp_live;
const struct {
    feo_alias_index index;
    void **uncomp;
    uint32_t *count, *cap;
    _Atomic uint32_t *live;
} feo_alias_bc = {
    {&g_bcp_idx, &g_bcp_pos, &g_bcp_lk, &g_bcp_pair_gen},
    &g_bcp_uncomp, &g_nbcp_uncomp, &g_cap_bcp_uncomp, &feo_bcp_live
};
_Static_assert(sizeof(tex_t) == 128 && __builtin_offsetof(tex_t, d) == 4 &&
    __builtin_offsetof(tex_t, L) == 48 && __builtin_offsetof(tex_t, mem) == 88 &&
    __builtin_offsetof(tex_t, pool) == 96 && __builtin_offsetof(tex_t, serial) == 120 &&
    sizeof(nvn_texdesc) == 40 && sizeof(id_pos_tab) == 16 && sizeof(feo_alias_bc) == 64 &&
    sizeof(os_unfair_lock) == 4 && NVN_TEXTURE_TARGET_2D == 1 && NVN_TEXTURE_TARGET_2D_ARRAY == 4 &&
    NVN_TEXTURE_TARGET_CUBEMAP == 8 && NVN_TEXTURE_FLAGS_COMPRESSIBLE == 8 &&
    (NVN_TEXTURE_FLAGS_LINEAR | NVN_TEXTURE_FLAGS_LINEAR_RENDER_TARGET) == 0x50, "Unexpected alias ABI");
extern int feo_bcp_kind(const tex_t *);
extern void feo_bcp_idx(int, const tex_t *, int);
extern int feo_bcp_find(const tex_t *, tex_t *);
extern int feo_bcp_seen(_Atomic uint32_t *, uint32_t, tex_t *);
static int bcp_kind(const tex_t *t) { return feo_bcp_kind(t); }
static void bcp_idx(int id_, const tex_t *t, int add) { feo_bcp_idx(id_, t, add); }
// The empty hint avoids an unlocked read of the map. Every hit rechecks it under the lock.
static inline int feo_bcp_active(void) { return atomic_load_explicit(&feo_bcp_live, memory_order_acquire) != 0; }
static int bcp_find(const tex_t *t, tex_t *o) { return feo_bcp_active() && bcp_on() && feo_bcp_find(t, o); }
"#,
    )?;
    splice(
        src,
        "static int bcp_geom(id<MTLTexture> from,",
        "// The copy in the replay's own command order:",
        r#"typedef struct { NSUInteger width, height, bytes, x, y; int compressed; } feo_bc_level;
_Static_assert(sizeof(feo_bc_level) == 48 && sizeof(bcp_geo) == 112 &&
    __builtin_offsetof(bcp_geo, row) == 96, "Unexpected Metal region ABI");
extern int feo_bcp_geom(feo_bc_level, feo_bc_level, NSUInteger, NSUInteger, bcp_geo *);
static feo_bc_level feo_bc_mip(id<MTLTexture> t, unsigned l, NSUInteger x, NSUInteger y) {
    MTLPixelFormat pf = t.pixelFormat;
    if (l >= t.mipmapLevelCount || l >= 64 || mtl_fmt_depth(pf)) return (feo_bc_level){0};
    int bc = mtl_fmt_block(pf);
    return (feo_bc_level){MAX(t.width >> l, (NSUInteger)1), MAX(t.height >> l, (NSUInteger)1),
        bc ? (size_t)bc_block_bytes(pf) : mtl_pf_bytes(pf), x, y, bc};
}
static int bcp_geom(id<MTLTexture> from, unsigned fl, NSUInteger fx, NSUInteger fy, NSUInteger nx, NSUInteger ny, id<MTLTexture> to, unsigned tl, NSUInteger tx, NSUInteger ty, bcp_geo *g) {
    return feo_bcp_geom(feo_bc_mip(from, fl, fx, fy), feo_bc_mip(to, tl, tx, ty), nx, ny, g);
}
"#,
    )?;
    splice(
        src,
        "    tex_t hits[16]; int nh = 0;\n    os_unfair_lock_lock(&g_bcp_lk);",
        "    for (int i = 0; i < nh; i++)",
        "    tex_t hits[16]; int nh = feo_bcp_seen(w, POOL_SEEN_WORDS, hits);\n",
    )?;
    anyhow::ensure!(src.matches("!g_bcp_idx.n").count() == 3);
    *src = src.replace("!g_bcp_idx.n", "!feo_bcp_active()");
    splice(
        src,
        "typedef struct { int id; int bpp; nvn_texdesc d; } ua_reg_ent;",
        "static nvn_hmap g_ua_reg =",
        "",
    )?;
    splice(
        src,
        "static inline uint32_t ua_bit_idx(",
        "static void ua_upgrade(id<MTLTexture> old_base, id<MTLTexture> new_base) {",
        r#"const struct {
    feo_alias_index index;
    ua_reg_ev *events;
    uint32_t *n_events;
    int *overflow;
    nvn_hmap *writers;
    _Atomic uint64_t *bits;
    uint64_t **hot;
    uint32_t *words, *n_hot;
    uint64_t *seen, *generation;
    const void ***dirty;
    uint32_t *n_dirty, *c_dirty;
    os_unfair_lock *drop_lock;
    const void ***drops;
    uint32_t *n_drops, *c_drops;
    _Atomic uint32_t *queued;
} feo_alias_ua = {
    {&g_ua_reg, &g_ua_pos, &g_ua_reg_lk, &g_ua_reg_gen},
    g_ua_reg_ev, &g_nua_reg_ev, &g_ua_reg_ev_over, &g_ua_wr, g_ua_bits,
    &g_ua_hot, &g_ua_hot_words, &g_ua_hot_n, &g_ua_reg_seen, &g_ua_gen,
    &g_ua_bdirty, &g_nua_bdirty, &g_cua_bdirty, &g_ua_drop_lk,
    &g_ua_drops, &g_nua_drops, &g_cua_drops, &g_ua_drop_n
};
_Static_assert(sizeof(feo_alias_ua) == 176 && sizeof(ua_reg_ev) == 16 && UA_REG_EV == 2048 &&
    sizeof(ua_entry) == 192 && __builtin_offsetof(ua_entry, t) == 16 &&
    __builtin_offsetof(ua_entry, gen) == 160 && __builtin_offsetof(ua_entry, bsynced) == 187, "Unexpected alias writer ABI");
extern int ua_bit_test(const void *);
extern int ua_kind_desc(const nvn_texdesc *);
extern int ua_compat_desc(const nvn_texdesc *, int, const nvn_texdesc *, int);
extern void feo_ua_reg_idx(int, const tex_t *, int);
extern void feo_ua_drop_pool(const void *);
extern void feo_ua_drain_drops(void);
extern void feo_ua_refresh(void);
extern int feo_ua_candidates(const ua_entry *, int *, int, uint8_t, uint64_t, uint64_t);
extern uint64_t feo_ua_record(const tex_t *, void *, int, uint64_t, uint64_t, int, int);
static int ua_kind(const tex_t *t) { return t && t->mem ? ua_kind_desc(&t->d) : 0; }
static void ua_reg_idx(int id_, const tex_t *t, int add) { feo_ua_reg_idx(id_, t, add); }
static void ua_drop_pool(const void *pool) { feo_ua_drop_pool(pool); }
static void ua_drain_drops(void) {
    if (atomic_load_explicit(&g_ua_drop_n, memory_order_acquire)) feo_ua_drain_drops();
}
static void ua_hot_refresh(void) {
    if (atomic_load_explicit(&g_ua_reg_gen, memory_order_acquire) != g_ua_reg_seen) feo_ua_refresh();
}
static inline int ua_hot_test(int tid) {
    return tid >= 0 && ((unsigned)tid >> 6) < g_ua_hot_words && ((g_ua_hot[(unsigned)tid >> 6] >> (tid & 63)) & 1);
}
"#,
    )?;
    splice(
        src,
        "static void ua_before_read(const tex_t *t, id<MTLTexture> mt) {",
        "static void ua_note_write_ex(",
        r#"extern int feo_ua_source(const tex_t *, int, ua_entry *);
static void feo_ua_before(const tex_t *t, id<MTLTexture> mt, int reason) {
    if (!bcp_on() || !t || !t->mem) return;
    ua_drain_drops();
    ua_entry ws;
    if (g_ua_wr.n && feo_ua_source(t, reason == UA_RSN_CLEAR, &ws))
        ua_sync_tex(t, mt ? mt : tex_mtl_replay(t), &ws, reason);
}
static void ua_before_read(const tex_t *t, id<MTLTexture> mt) { feo_ua_before(t, mt, UA_RSN_DIRECT); }
static void ua_before_write_only(const tex_t *t, id<MTLTexture> mt) { feo_ua_before(t, mt, UA_RSN_CLEAR); }
"#,
    )?;
    splice(
        src,
        "    ua_entry *e = nvn_hm_get(&g_ua_wr, &t->mem);",
        "}\nstatic void ua_note_write(",
        r#"    uint64_t gen = feo_ua_record(t, (__bridge void *)mt, bpp, bar, g_sub_serial, is_clear, zero_clear);
    NvUaStamp *st = objc_getAssociatedObject(mt, &g_ua_stamp_key);
    if (st) { st->mem = t->mem; st->gen = gen; }
"#,
    )?;
    splice(
        src,
        "        // Do not sync a texture's storage to bindless aliases",
        "        int keep = 0;",
        r#"        int cids[32];
        int ncids = feo_ua_candidates(w, cids, in_draw && ua_active_rt_mem(w->mem), bmask, g_fb_bar, g_sub_serial);
        if (ncids < 0) {
            g_ua_bdirty[g_nua_bdirty++] = w->mem;
            continue;
        }
"#,
    )
}
