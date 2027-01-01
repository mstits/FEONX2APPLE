//! Rust owns texture placement, family migration, sparse views and lifetime.
//! Keep the driver hooks that touch private ARC ivars and submission state.
use super::splice;
use anyhow::Result;

pub(crate) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static void reup_note(const NvPkg *pk,",
        "static uint64_t g_texinfo_ser[8];",
        r#"extern unsigned feo_resolve_sparse_level(const tex_t *, unsigned, unsigned);
static void sparse_view(NvPkg *pk, const tex_t *t) {
    unsigned n = (unsigned)pk->tex.mipmapLevelCount, r = feo_resolve_sparse_level(t, n, pk->vbase);
    if (pk->view) defer_obj_unref(pk->view);
    vc_set_free(pk->sample_views); pk->sample_views = NULL;
    pk->view = r ? [pk->tex newTextureViewWithPixelFormat:pk->tex.pixelFormat textureType:pk->tex.textureType levels:NSMakeRange(r, n - r) slices:NSMakeRange(0, 1)] : nil;
    pk->vbase = (int)r;
}
"#,
    )?;
    splice(
        src,
        "// NVN storage is bytes, not descriptions:",
        "@interface NvStoragePair :",
        "",
    )?;
    splice(
        src,
        "// Whether this GPU lays the pair out as NVN does,",
        "// The host texture a texture already has,",
        r#"_Static_assert(sizeof(alias_key) == 56 && __builtin_offsetof(image_desc_ent, loc_next) == 152 &&
    sizeof(MTLTextureSwizzleChannels) == 4 && MTLHeapTypePlacement == 1 && MTLCommandBufferStatusCompleted == 4 &&
    MTLTextureUsageShaderAtomic == 32 && MTLTextureUsagePixelFormatView == 16, "Unexpected texture resolution ABI");
static _Atomic unsigned g_pair_probes;
static size_t mtl_pf_block_bytes(MTLPixelFormat pf);
static int pf_int_kind(MTLPixelFormat f);
extern int pair_layout_ok(MTLTextureDescriptor *, MTLTextureDescriptor *, uint32_t *);
extern id<MTLTexture> feo_resolve_pair(const tex_t *, MTLTextureDescriptor *) NS_RETURNS_RETAINED;
extern id<MTLTexture> feo_resolve_image(const tex_t *, MTLTextureDescriptor *) NS_RETURNS_RETAINED;
extern id<MTLTexture> feo_resolve_migrate(const tex_t *, id<MTLTexture>, MTLTextureUsage) NS_RETURNS_RETAINED;
extern void fam_clear_whole(id<MTLTexture>);
extern void fam_prepare_write(id<MTLTexture>, int);
static id<MTLTexture> fam_decompress(const tex_t *t, id<MTLTexture> base, MTLTextureUsage add) {
    return feo_resolve_migrate(t, base, add);
}
void *feo_resolve_device(void) { return (__bridge void *)g_dev; }
int feo_resolve_pf_atomic(MTLPixelFormat pf) { return pf_atomic(pf); }
void feo_resolve_add(id<MTLAllocation> obj) { res_add(obj); }
void feo_resolve_defer(id obj) { defer_obj_release(obj); }
MTLTextureDescriptor *feo_resolve_desc(const tex_t *t) NS_RETURNS_RETAINED { return tex_desc(t, 0); }
int feo_resolve_red(size_t key) { return !atomic_fetch_add_explicit(&g_red_once[key], 1, memory_order_relaxed); }
void feo_resolve_each(const tex_t *t, void *ctx, void (*visit)(void *, const alias_key *, id)) {
    own_alias_at_locked(t->pool, t->off, ^(const alias_key *k, id mt) { visit(ctx, k, mt); });
}
void *feo_resolve_pipeline(MTLPixelFormat pf, size_t *bytes) {
    pair_cmp_init();
    *bytes = mtl_pf_block_bytes(pf);
    return (__bridge void *)g_pair_cmp_ps[pf_int_kind(pf)];
}
id<MTLCommandBuffer> feo_resolve_cb(void) NS_RETURNS_RETAINED { return cl_cb(); }
void feo_resolve_probe_note(void) { atomic_fetch_add(&g_pair_probes, 1); }
typedef struct { const void *image, *recycled, *pair, *meta; } feo_resolution_keys;
const feo_resolution_keys *feo_resolve_keys(void) {
    static const feo_resolution_keys keys = { &g_image_heap_owner_key, &g_rh_owner_key, &g_pair_key, &g_tex_meta_key };
    return &keys;
}
void feo_resolve_pair_owner(id mt, id owner, int recycled) {
    objc_setAssociatedObject(mt, recycled ? &g_rh_owner_key : &g_image_heap_owner_key, owner, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    if (recycled) {
        atomic_store_explicit(&((NvRecycledHeap *)owner)->aliased, 1, memory_order_release);
        atomic_store_explicit(&g_ad_ext_dirty, 1, memory_order_release);
    }
    atomic_fetch_add(&g_pair_n, 1);
    objc_setAssociatedObject(mt, &g_pair_key, [NvStoragePair new], OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}
int feo_resolve_is_texture(id obj) { return [obj conformsToProtocol:@protocol(MTLTexture)]; }
NvImageHeap *feo_resolve_family(id<MTLTexture> mt, uint64_t *wh) NS_RETURNS_RETAINED { return fam_owner(mt, wh); }
void feo_resolve_valid(NvImageHeap *o, uint64_t wh) { fam_set_valid(o, wh); }
int feo_resolve_compressed(NvImageHeap *o) { return o->compressed; }
int feo_resolve_matches(NvImageHeap *o, uint64_t wh) { return !o->compressed || atomic_load_explicit(&o->valid_wh, memory_order_acquire) == wh; }
void feo_resolve_stop(int clear) { rp_end_at(clear ? "fam_clear_whole" : "fam_decompress", __LINE__); }
void feo_resolve_close_blit(void) { enc_close_blit(); }
void feo_resolve_render_clear(MTL4RenderPassDescriptor *rp) { enc_r_end(enc_r_begin(rp)); }
void feo_resolve_written(id<MTLTexture> mt, int clear) { if (clear) tex_wf_note_tex(mt); else tex_wf_note_id(mt); }
id<MTLBuffer> feo_resolve_zeros(size_t row) NS_RETURNS_RETAINED { return zero_buf(row); }
void feo_resolve_zero_copy(id<MTLBuffer> zb, id<MTLTexture> mt, NSUInteger l, size_t row, MTLSize size, NSUInteger y) {
    enc_b_copy_buffer_texture(blit(), zb, 0, row, row * size.height, size, mt, 0, l, MTLOriginMake(0, y, 0));
}
NvImageHeap *feo_resolve_new_family(const tex_t *t, size_t capacity, id src, int compressed) NS_RETURNS_RETAINED {
    int reused;
    id<MTLHeap> heap = rh_heap(capacity, [src storageMode], [src cpuCacheMode], [src hazardTrackingMode], &reused);
    if (!heap) return nil;
    NvImageHeap *owner = [NvImageHeap new];
    owner->heap = heap;
    owner->compressed = (uint8_t)compressed;
    atomic_store_explicit(&owner->valid_wh, 0, memory_order_relaxed);
    if (compressed) {
        comp_fam_add((__bridge void *)owner, t->pool, t->off, t->d.format);
        atomic_fetch_add(&g_image_heap_comp_n, 1);
    }
    atomic_fetch_add(&g_image_heap_n, 1);
    return owner;
}
void *feo_resolve_heap(NvImageHeap *o) { return (__bridge void *)o->heap; }
void feo_resolve_init(id<MTLTexture> mt) { tex_zero_fill(mt); }
const image_desc_ent *feo_resolve_head(const tex_t *t) {
    image_desc_loc key = {(uint64_t)(uintptr_t)t->pool, t->off};
    return nvn_hm_get(&g_image_desc_loc, &key);
}
int feo_resolve_nocomp(void) { return fam_nocomp() || g_ipool_rw_walk; }
int feo_resolve_skip(id<MTLTexture> mt) { return zp_take(mt) != nil; }
int feo_resolve_is_valid(id<MTLTexture> mt) { return fam_is_valid(mt); }
id<MTL4ComputeCommandEncoder> feo_resolve_blit(void) NS_RETURNS_RETAINED { return blit(); }
void feo_resolve_copy(id enc, id<MTLTexture> src, id<MTLTexture> dst, NSUInteger level, NSUInteger slice, MTLSize size) {
    MTLOrigin zero = MTLOriginMake(0, 0, 0);
    enc_b_copy_texture(enc, src, slice, level, zero, size, dst, slice, level, zero);
}
void feo_resolve_end_compression(NvImageHeap *owner) {
    owner->compressed = 0;
    comp_fam_del((__bridge void *)owner);
    atomic_fetch_sub(&g_image_heap_comp_n, 1);
}
void feo_resolve_upgrade(id<MTLTexture> src, id<MTLTexture> dst) {
    ua_upgrade(src, dst);
    tu_upgrade(src, dst);
    defer_obj_release(src);
}
void feo_resolve_dirty(void) { args_dirty_all(); }
"#,
    )?;
    splice(
        src,
        "// NVN formats whose Metal format is the other one of an sRGB / linear pair",
        "@interface NvSparseTbuf :",
        r#"extern const uint8_t *srgb_twins(uint32_t);
extern MTLTextureUsage tbuf_usage(MTLPixelFormat);
extern id<MTLTexture> feo_resolve_alias_view(const tex_t *, const alias_key *) NS_RETURNS_RETAINED;
extern id<MTLTexture> sparse_buf_tex_refresh(const tex_t *, id<MTLTexture>, id<MTLTexture>) NS_RETURNS_RETAINED;
extern id<MTLTexture> tex_buffer(const tex_t *) NS_RETURNS_RETAINED;
"#,
    )?;
    splice(
        src,
        "static id<MTLTexture> tex_buffer(const tex_t *t) {",
        "static void *tex_mtl_resolve(const tex_t *ct,",
        r#"typedef struct {
    uint64_t seq, vgen, stamp, wseen, wphys_seen, wsh_seen, wown, wframe, mapped_end;
    uint8_t sp_untracked;
} feo_buffer_stamp;
size_t feo_resolve_align(MTLPixelFormat pf, int linear) {
    return linear ? tbuf_align([g_dev minimumLinearTextureAlignmentForPixelFormat:pf]) : tbuf_view_align(pf);
}
void feo_resolve_update_stamp(NvSparseTbuf *b, const feo_buffer_stamp *s, int full) {
    b->wsh_seen = s->wsh_seen;
    b->wseen = s->wseen;
    if (full) {
        b->seq = s->seq;
        b->wphys_seen = s->wphys_seen;
        b->wown = s->wown;
        b->wframe = s->wframe;
    }
}
void feo_resolve_stamp(id mt, id<MTLBuffer> buf, const feo_buffer_stamp *s) {
    NvSparseTbuf *b = [NvSparseTbuf new];
    b->buf = buf;
    b->vgen = s->vgen;
    b->stamp = s->stamp;
    b->mapped_end = s->mapped_end;
    b->sp_untracked = s->sp_untracked;
    feo_resolve_update_stamp(b, s, 1);
    objc_setAssociatedObject(mt, &g_tbuf_sparse_key, b, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}
NvSparseTbuf *feo_resolve_read_stamp(id mt, feo_buffer_stamp *s) NS_RETURNS_RETAINED {
    NvSparseTbuf *b = objc_getAssociatedObject(mt, &g_tbuf_sparse_key);
    if (b) *s = (feo_buffer_stamp){b->seq, b->vgen, b->stamp, b->wseen, b->wphys_seen, b->wsh_seen, b->wown, b->wframe, b->mapped_end, b->sp_untracked};
    return b;
}
extern id<MTLTexture> feo_resolve_packaged(const tex_t *, id, int, int) NS_RETURNS_RETAINED;
id<MTLTexture> feo_resolve_pkg_view(NvPkg *pk, const tex_t *t, int off, int owned) NS_RETURNS_RETAINED {
    return pkg_tex_for(pk, t, off, owned);
}
void feo_resolve_sync(NvSparse *ps, const tex_t *t, int whole) {
    if (whole) sparse_sync(ps, t, 1); else sparse_look(ps, t);
}
NvSparse *feo_resolve_make_sparse(const tex_t *t, void **out) NS_RETURNS_RETAINED {
    id<MTLTexture> made = nil;
    NvSparse *ps = sparse_make(t, 0, &made);
    *out = (__bridge_retained void *)made;
    return ps;
}
int feo_resolve_packet(void) { return g_cb != nil; }
void feo_resolve_kept(uint64_t serial) { pkg_kept_add(serial); }
int feo_resolve_held(const tex_t *t) { return gsb_held(t->mem, t->L.size); }
void feo_resolve_flush(NvPkg *p) { wt_flush_one_pkg(p); }
int feo_resolve_edges(NvPkg *p, const tex_t *t, int inner) {
    return (!inner || !pkg_inner_written(p, t)) && pkg_edges_clean(p, t);
}
void feo_resolve_lost_report(uint64_t serial) {
    uint64_t k = atomic_load(&g_up_lost_redo);
    if (k <= 3 || !atomic_load(&g_up_lost_n)) MLOG("re-uploading a texture whose upload was dropped ser=%llu (%llu in total, %d left in the record)", serial, k, atomic_load(&g_up_lost_n));
}
void feo_resolve_audit(NvPkg *p, const tex_t *t, uint64_t now) {
    if (dirtycheck() && full_hash(t->mem, t->L.size) != p->hash) { g_pkg_miss++; pkg_miss_report(p, t, now); }
}
typedef struct { uint64_t bytes, cpu, time; } feo_upload_stats;
feo_upload_stats feo_resolve_upload_stats(void) { return (feo_upload_stats){ g_bp_up_bytes, g_up_cpu_count, bp_now() }; }
id<MTLTexture> feo_resolve_upload(const tex_t *t, uint64_t *stamp, id<MTLTexture> reuse, MTLTextureUsage usage, id<MTLTexture> prior, const void *span, uint64_t since, unsigned *taken) NS_RETURNS_RETAINED {
    return pkg_upload(t, stamp, reuse, usage, prior, span, since, taken);
}
int feo_resolve_untracked(void) { return g_up_sparse_untracked; }
void feo_resolve_report(NvPkg *p, const tex_t *t, int reupload) {
    if (p->sparse) sparse_view(p, t);
    zb_report(t, p->sparse ? (unsigned)p->vbase : 0, reupload ? "re-upload" : "upload");
}
void feo_resolve_take_snapshot(NvPkg *p, const tex_t *t) { pkg_hash_take(p, t); pkg_edges_take(p, t); }
int feo_resolve_eligible(NvPkg *p, const tex_t *t) { return wt_pkg_eligible(p, t); }
void feo_resolve_follow(const tex_t *t, id<MTLTexture> mt) { bcp_up_follow(t, mt); ua_note_cpu_write(t, mt); }
void feo_resolve_share(const tex_t *t, NvPkg *p) { pkg_share_put(t, p); }
extern void feo_resolve_info(const tex_t *, int);
extern int feo_resolve_first(const tex_t *);
extern id<MTLTexture> feo_resolve_plain(const tex_t *, id, int, int, int *) NS_RETURNS_RETAINED;
void feo_resolve_record(uint64_t serial) {
    if (g_texinfo_n >= 8) return;
    for (int i = 0; i < g_texinfo_n; i++) if (g_texinfo_ser[i] == serial) return;
    g_texinfo_ser[g_texinfo_n++] = serial;
}
NvPkg *feo_resolve_shared(const tex_t *t) NS_RETURNS_RETAINED { return pkg_shared(t); }
int feo_resolve_fit(const tex_t *t) {
    uint32_t pf; void *mb; uint64_t mo; size_t row;
    return linear_fit(t, &pf, &mb, &mo, &row);
}
int feo_resolve_object(id mt) { return obj_is_tex(mt); }
void feo_resolve_look(const tex_t *t, id mt) { sparse_gpu_look(t, mt); }
void feo_resolve_used(id mt) { if (!g_pool_walk) tu_stamp(mt, 0); }
void feo_resolve_meta(id<MTLTexture> mt, const tex_t *t, int kind) { tex_meta_set(mt, t, kind, 0); }
int feo_resolve_bcp(const tex_t *t) { tex_t pair; return bcp_find(t, &pair); }
id<MTLTexture> feo_resolve_linear(const tex_t *t, int *unmapped) NS_RETURNS_RETAINED { return tex_linear(t, unmapped); }
id<MTLTexture> feo_resolve_sparse(const tex_t *t) NS_RETURNS_RETAINED { return sparse_gpu_make(t); }
int feo_resolve_fits(const tex_t *t, MTLTextureUsage usage) { return rh_fits(t, usage); }
id<MTLTexture> feo_resolve_recycled(const tex_t *t, MTLTextureDescriptor *d) NS_RETURNS_RETAINED { return rh_texture(t, d); }
int feo_resolve_bcp_fill(const tex_t *t, id<MTLTexture> mt) { return bcp_up_fill(t, mt); }
int feo_resolve_init_fill(const tex_t *t, id<MTLTexture> mt) { return tex_init_fill(t, mt); }
void feo_resolve_zero_rt(const tex_t *t, id<MTLTexture> mt) { tex_zero_fill_rt(t, mt); }
int feo_resolve_profile(void) { return g_allocprof; }
void feo_resolve_register(id<MTLTexture> mt, uint64_t serial, int unheld) { tu_register(mt, serial, unheld); }
void feo_resolve_clear_buffer(NvSparseTbuf *b) { if (b->buf) { defer_obj_release(b->buf); b->buf = nil; } }
"#,
    )?;
    splice(
        src,
        "    {   // Diagnostic DM_NVN_TEXINFO=WxH:",
        "    if (packaged) {
        NvPkg *pk =",
        r#"    feo_resolve_info(t, packaged);
    id have = (!off && g_pool_walk) ? (__bridge id)own_peek_ref(t->serial) : tex_get(t->serial);
    if (!packaged && !have && on_sub_thread()) packaged = feo_resolve_first(t);
"#,
    )?;
    splice(
        src,
        "    if (packaged) {\n        NvPkg *pk =",
        "    if ([have isKindOfClass:[NvPkg class]]) have = nil;   // a movie texture dropped back",
        r#"    if (packaged) {
        if (off && in_storage) { *in_storage = 1; return NULL; }
        return tex_mtl_result(feo_resolve_packaged(t, have, off, owned != NULL), owned);
    }
"#,
    )?;
    splice(
        src,
        "    if ([have isKindOfClass:[NvPkg class]]) have = nil;   // a movie texture dropped back",
        "// Memory readout line:",
        r#"    if ([have isKindOfClass:[NvPkg class]]) have = nil;
    return tex_mtl_result(feo_resolve_plain(t, have, off, retired, in_storage), owned);
}
"#,
    )?;
    splice(
        src,
        "int mtl_tex_release(tex_t *t) {",
        "// ---------- Render passes: SetRenderTargets",
        r#"void feo_resolve_released(int depth) {
    atomic_fetch_add_explicit(depth ? &g_ds_cc_rel_gen : &g_col_cc_rel_gen, 1, memory_order_release);
}
void feo_resolve_remove(uint64_t serial) { image_desc_del_locked(serial); }

"#,
    )
}
