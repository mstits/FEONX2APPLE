//! Keep submission-owned Metal objects in the driver. Rust schedules
//! transfers, writes the ABI parameter records and issues blit commands.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "// The RGB565 family's red / blue exchange (rb_packed_shift) on the GPU,",
        "// ReadTexels from the texture's storage,",
        TRANSFER,
    )?;
    splice(
        src,
        "static void copy_b2t(const p_copy_b2t *c, uint32_t size) {\n    if (!c->tex) return;",
        "// Texture copies a blit cannot do",
        "",
    )?;
    splice(
        src,
        "static int fmt_int_or_ds(MTLPixelFormat f) {",
        "// flags: the copy's NVN_COPY_FLAGS_MIRROR_X_BIT",
        r#"extern int feo_m7_dispatch_integer_depth(NSUInteger);
static int fmt_int_or_ds(MTLPixelFormat f) { return feo_m7_dispatch_integer_depth(f); }
"#,
    )?;
    splice(
        src,
        "static size_t mtl_pf_block_bytes(MTLPixelFormat pf) {",
        "static int b2tq_find_clean(",
        r#"extern size_t feo_m7_dispatch_block_bytes(NSUInteger);
static size_t mtl_pf_block_bytes(MTLPixelFormat pf) { return feo_m7_dispatch_block_bytes(pf); }
"#,
    )?;
    splice(
        src,
        "// ReadTexels from the texture's storage,",
        "static void mtl_read_texels_wait(",
        READBACK,
    )?;
    splice(
        src,
        "    int bw, bh, bpb = nvn_fmt_bpb(t->d.format, &bw, &bh);\n    size_t wb = (size_t)((r->width + bw - 1) / bw) * bpb, hb =",
        "extern size_t feo_m7_dispatch_block_bytes(",
        r#"    int mr = movie_read_texels(t, level, layer0, r, dst, row);
    feo_m7_dispatch_read read = {t, level, layer0, r, dst, {row,img}};
    if (mr > 0 || (!mr && feo_m7_dispatch_read_cpu(&read, 0))) return;
    @autoreleasepool {
        int in_storage = 0; AP_B;
        id<MTLTexture> mt = tex_mtl_(t, &in_storage); AP_E(4);
        if (in_storage) { read_texels_storage(t, level, layer0, r, dst, row, img); return; }
        if (!mt || !tex_level_ok(mt, level, "CPU readback") || !fam_is_valid(mt)) { memset(dst, 0, img * (r->depth ?: 1)); return; }
        mtl_read_texels_wait(t, mt);
        feo_m7_dispatch_read_gpu(&read, g_dev, mt);
    }
}
static int tex_storage_dst(const tex_t *t) { return feo_m7_dispatch_storage_dst(t); }
"#,
    )?;
    splice(
        src,
        "    mtl_b2tq *t = g_b2tq_cur_tab;\n    if (!t || !t->n || !g_b2tq_cur_base",
        "    if (g_sbw_over || g_pend_over || pend_hits(e->addr, bytes)",
        r#"    mtl_b2tq *t = g_b2tq_cur_tab;
    const b2tq_ent *e = feo_m7_dispatch_snapshot(t, g_b2tq_cur_base, c, bytes);
    if (!e) return 0;
"#,
    )?;
    splice(
        src,
        "// Proactive two-generation (hot / warm) rotation",
        "// shader_load can return distinct objects",
        CACHE,
    )?;
    splice(
        src,
        "static void dispatch_(const p_dispatch *dp) {",
        "// Image stores into a side of a compressed-alias pair",
        COMPUTE,
    )?;
    splice(
        src,
        "// Texture copies a blit cannot do",
        "extern int feo_m7_dispatch_integer_depth(",
        "",
    )?;
    splice(
        src,
        "// flags: the copy's NVN_COPY_FLAGS_MIRROR_X_BIT",
        "    if (!g_copy_t2t_pso) {",
        DRAW,
    )?;
    splice(
        src,
        "    // A registered source can be a view already. Make the copy's views from",
        "    NSNumber *pk = @((d.pixelFormat * 2 + scopy) * 2 + square);",
        r#"    return 1;
}
feo_m7_dispatch_render feo_m7_dispatch_copy_pipeline(NSUInteger pf, int depth, int stencil, int scopy, int square, int linear) {
"#,
    )?;
    let start = src
        .find("    NSNumber *pk = @((d.pixelFormat * 2 + scopy) * 2 + square);")
        .expect("copy pipeline");
    let end = start
        + src[start..]
            .find("    unsigned sw = MAX(s.width >> sl")
            .expect("copy extent");
    let compiler = src[start..end]
        .replace("d.pixelFormat", "pf")
        .replace("return 0;", "return (feo_m7_dispatch_render){0};");
    src.replace_range(start..end, &compiler);
    splice(
        src,
        "    unsigned sw = MAX(s.width >> sl",
        "static void draw_tex(const p_draw_tex *c) {",
        r#"    return (feo_m7_dispatch_render){ps, g_copy_t2t_at, g_copy_t2t_samp[linear], depth ? (scopy ? g_copy_t2t_dss_s : g_copy_t2t_dss) : nil};
}
static int copy_t2t_draw(id<MTLTexture> s, id<MTLTexture> d, unsigned sl, unsigned ss, unsigned dl, unsigned ds, const NVNcopyRegion *sr, const NVNcopyRegion *dr, int linear, int flags) {
    return !g_copy_t2t_failed && feo_m7_dispatch_copy_draw(&(feo_m7_dispatch_copy_job){s,d,sl,ss,dl,ds,sr,dr,linear,flags});
}
"#,
    )?;
    splice(
        src,
        "        NSUInteger tw = MAX(d.width >> lv, 1ul), th = MAX(d.height >> lv, 1ul);\n        // the destination rectangle",
        "        PD(\"T %llu draw texture",
        r#"        NVNcopyRegion rr = {0};
        feo_m7_dispatch_draw_job layer = {c, t, d, rt, {ps, g_draw_tex_at, ss, nil}, R.has_sc ? &R.sc : NULL,
                                 lv, sl, wm, mtl_pf_chmask(d.pixelFormat)};
        int drawn = feo_m7_dispatch_draw_layer(&layer, &rr);
        if (drawn < 0) return;
        if (!drawn) continue;
        fam_mark_valid(d);
        gsb_store(rt, d, (unsigned)lv, (unsigned)sl, 1, &rr);
        if (paired) bcp_after_to(rt, &pair, (unsigned)lv, (unsigned)sl, &rr);
        if (lv == 0) ua_note_write(rt, d, 0, 0);
"#,
    )?;
    splice(
        src,
        "        { static int once; if (!once++) MLOG(\"DrawTexture: first case",
        "    }\n    args_dirty_all(); g_dss_dirty = 1; PSO_DIRTY();",
        r#"        static int once;
        if (!once++) MLOG("DrawTexture: first case %gx%g texels of a %lux%lu texture (format %lu) → %gx%g pixels of target %d (%lux%lu, format %lu)",
            c->s.x1-c->s.x0, c->s.y1-c->s.y0, t.width, t.height, t.pixelFormat, dw, dh, k, MAX(d.width >> lv, 1ul), MAX(d.height >> lv, 1ul), d.pixelFormat);
"#,
    )?;
    splice(
        src,
        "// Compute dispatches are ordered by the game's own barriers,",
        "static int dbar_game(void) {",
        "",
    )?;
    splice(
        src,
        "static geo_access cs_access_of(",
        "static int dbar_unknown_game(void) {",
        "",
    )?;
    splice(
        src,
        "static id<MTL4ComputeCommandEncoder> dispatch_enc_cs(NvShader *cs, uint64_t ind) {",
        "// GPU-only compute containment",
        ORDER,
    )?;
    splice(
        src,
        "static uint64_t loop_state(NvShader *cs) {",
        "enum { CPS_DIED_RETRY_MAX",
        r#"_Static_assert(DMSH_LOOP_BYTES == 16 && DMSH_LOOP_HIT == 8, "Loop feedback layout");
extern uint64_t feo_m7_dispatch_loop_state(uint64_t *, uint64_t, void *, unsigned, const char *, uint64_t *, uint64_t *);
void feo_m7_dispatch_post_loop(void *shader, uint32_t *slot) {
    post((post_op){.kind = POST_LOOP_HIT, .val = slot, .vis = (void *)CFBridgingRetain((__bridge id)shader)});
}
static uint64_t loop_state(NvShader *cs) {
    static uint64_t shared[2];
    return feo_m7_dispatch_loop_state(shared, atomic_load(&g_fence) + 1, (__bridge void *)cs,
                             cs->rf.loop_sites, cs->key, &cs->loop_sub, &cs->loop_gpu);
}
"#,
    )?;
    Ok(())
}

const TRANSFER: &str = r#"typedef struct { size_t row, image; } feo_m7_dispatch_pitch;
typedef struct { arena_at allocation; void *buffer; } feo_transfer_slot;
typedef struct {
    const p_copy_b2t *record;
    __unsafe_unretained id<MTLTexture> texture;
    unsigned level, layer;
    int upload, depth_view;
    feo_m7_dispatch_pitch guest;
} feo_transfer;
_Static_assert(sizeof(feo_transfer) == 48 && sizeof(feo_transfer_slot) == 32 &&
    sizeof(p_copy_b2t) == 64 && offsetof(p_copy_b2t, r) == 36 && sizeof(tex_t) == 128 &&
    offsetof(tex_t, d) == 4 && offsetof(tex_t, L) == 48 && offsetof(tex_t, serial) == 120 &&
    sizeof(NVNcopyRegion) == 24 && sizeof(MTLOrigin) == 24 && sizeof(MTLSize) == 24 &&
    MTLPixelFormatDepth32Float_Stencil8 == 260 && NVN_FORMAT_DEPTH24_STENCIL8 == 0x35 &&
    MTLTextureTypeCube == 5 && MTLTextureTypeCubeArray == 6 &&
    MTLBlitOptionDepthFromDepthStencil == 1 && MTLBlitOptionStencilFromDepthStencil == 2, "Metal transfer ABI");
extern int feo_m7_dispatch_transfer(const feo_transfer *);
extern int feo_m7_dispatch_swap(uint64_t, feo_m7_dispatch_pitch, uint64_t, feo_m7_dispatch_pitch, size_t, size_t, size_t, int);
static int rb_swap_gpu(uint64_t src, size_t row, size_t img, uint64_t dst, size_t drow, size_t dimg, size_t wb, size_t rows, size_t nz, int shift) {
    return feo_m7_dispatch_swap(src, (feo_m7_dispatch_pitch){row,img}, dst, (feo_m7_dispatch_pitch){drow,dimg}, wb, rows, nz, shift);
}
static int rb_copy_shift(const tex_t *t, id<MTLTexture> mt) { return mt.buffer ? 0 : rb_packed_shift(t->d.format); }
static id<MTLComputePipelineState> g_rb_swap_ps;
static int g_rb_swap_failed;
void *feo_transfer_pipeline(int k) {
    static id<MTLComputePipelineState> ps[3];
    static int failed[3];
    if (k ? failed[k-1] : g_rb_swap_failed) return NULL;
    id<MTLComputePipelineState> pipeline = k ? ps[k-1] : g_rb_swap_ps;
    if (!pipeline) {
        const char *lib[] = {"rb_swap","rgb3_conv","rgb3_conv","pack_d24s8"};
        NSString *name[] = {@"rb_swap",@"rgb3_expand",@"rgb3_pack",@"pack_d24s8"};
        NSError *error = nil;
        id<MTLFunction> fn = [host_lib(lib[k], &error) newFunctionWithName:name[k]];
        pipeline = fn ? dev_cps(fn, &error) : nil;
        if (!pipeline) {
            if (!k) g_rb_swap_failed = 1;
            else if (k != 3) failed[k-1] = 1;
            const char *what[] = {"the red / blue exchange for RGB565-family copies", "the three-component expand pipeline", "the three-component pack pipeline", "D24S8 copy packer"};
            MLOG("[RED] cannot create %s: %s", what[k], error.localizedDescription.UTF8String);
        } else if (k) ps[k-1] = pipeline;
        else g_rb_swap_ps = pipeline;
    }
    return (__bridge void *)pipeline;
}
feo_transfer_slot feo_transfer_arena(size_t bytes) {
    __unsafe_unretained id<MTLBuffer> buffer;
    arena_at at = arena_take_u(bytes, &buffer);
    return (feo_transfer_slot){at, (__bridge void *)buffer};
}
void feo_transfer_run(void *ps, uint64_t args, MTLSize groups, const char *label) {
    id<MTL4ComputeCommandEncoder> e = dispatch_enc();
    at_addr(g_ct, args, 0, label, 0);
    enc_c_pso(e, (__bridge id<MTLComputePipelineState>)ps);
    enc_c_dispatch(e, groups, MTLSizeMake(64, 1, 1));
}
void *feo_transfer_blit(void) { return (__bridge void *)blit(); }
void feo_transfer_start_write(__unsafe_unretained id t, int full) { fam_prepare_write(t, full); }
void feo_transfer_note_write(__unsafe_unretained id e, __unsafe_unretained id d) {
    fbd_written(d); ds_cc_inv(d); col_cc_inv(d);
    if (e == g_blit) tex_wf_note_tex(d);
}
void feo_transfer_fault(int code, int format) {
    switch (code) {
    case 6: RED_ONCE(6, "RGB565-family texture→buffer copy left in Metal's order: red and blue exchanged"); break;
    case 7: RED_ONCE(7, "RGB565-family buffer→texture copy left in the guest's order: red and blue exchanged"); break;
    case 84: RED_ONCE(84, "format-converting / scaling texture copy: cannot create the source view / argument block"); break;
    case 127: RED_ONCE(127, "DrawTexture: no argument block"); break;
    case 191: RED_ONCE(191, "three-component buffer→texture copy format %#x: GPU expansion failed; copy skipped", format); break;
    case 192: RED_ONCE(192, "three-component texture→buffer copy format %#x: GPU packing failed; buffer not written", format); break;
    }
}
static int b2tq_find_clean(const p_copy_b2t *, size_t, __strong id<MTLBuffer> *, uint64_t *);
void *feo_transfer_buffer(const feo_transfer *x, feo_m7_dispatch_pitch stride, size_t bytes, uint64_t *off) {
    const p_copy_b2t *c = x->record;
    void *mb;
    if (!x->upload) {
        if (!mtl_addr(c->src, bytes, &mb, off)) { RED_ONCE(194, "texture→buffer copy destination is in no memory pool"); return NULL; }
        sub_haz_tex(c->tex, SUB_HAZ_RTMD_ALIAS);
        sub_haz_span(c->src, bytes, SUB_HAZ_RTMD);
        sbw_note(c->src, bytes, SBW_GPU);
        if (!fam_is_valid(x->texture)) { mtl_sub_fill(c->src, bytes, 0); return NULL; }
        return mb;
    }
    PD("C ser=%llu target %d %ux%ux%u format %#x lv%u sl%u region %d,%d,%d %dx%dx%d from %#llx row %zu image %zu",
       c->tex->serial, c->tex->d.target, c->tex->d.width, c->tex->d.height, c->tex->d.depth, c->tex->d.format, x->level, x->layer,
       c->r.xoffset, c->r.yoffset, c->r.zoffset, c->r.width, c->r.height, c->r.depth, (unsigned long long)c->src, stride.row, stride.image);
    sub_haz_span(c->src, bytes, SUB_HAZ_RTMD);
    id<MTLBuffer> sb;
    if (b2tq_find_clean(c, bytes, &sb, off)) mb = (__bridge void *)sb;
    else if (!mtl_addr(c->src, bytes, &mb, off)) { RED_ONCE(23, "buffer→texture copy source is in no memory pool"); return NULL; }
    g_cut_copy = 1;
    if (c->tex->d.target == 2 && passdump()) {
        const char *dd = getenv("DM_NVN_CBDUMP");
        if (dd) {
            char p[1024]; snprintf(p, sizeof p, "%s/F%llu_c3d_%llu.bin", dd, (unsigned long long)atomic_load(&g_cur_frame), (unsigned long long)c->tex->serial);
            FILE *f = fopen(p, "wb");
            if (f) { fwrite((const uint8_t *)((__bridge id<MTLBuffer>)mb).contents + *off, 1, bytes, f); fclose(f); }
        }
    }
    return mb;
}
void feo_transfer_store(const feo_transfer *x, uint64_t gpu, feo_m7_dispatch_pitch pitch) {
    const p_copy_b2t *c = x->record;
    unsigned layer = c->tex->d.target == 2 ? 0 : x->layer;
    gsb_store_buf(c->tex, x->level, layer + c->r.zoffset, c->r.depth ?: 1, &c->r, gpu, pitch.row, pitch.image);
}
static void transfer_buffer_texture(const p_copy_b2t *c, uint32_t size, int upload) {
    if (upload && !c->tex) return;
    rp_flush();
    if (upload) sub_haz_tex(c->tex, SUB_HAZ_RTMD_TEX);
    else { g_wr_epoch++; g_mdx_epoch++; }
    id<MTLTexture> t = tex_mtl_all(c->tex);
    if (upload) { sparse_gpu_wrote(c->tex); tu_wrote(t); }
    if (!t) { if (upload) PD("C ser=%llu (no host texture)", c->tex->serial); return; }
    tex_t pair; int paired = upload && bcp_before(c->tex, t, &pair);
    unsigned level = c->has_view && c->view.set_levels ? c->view.base_level : 0;
    unsigned layer = c->has_view && c->view.set_layers ? c->view.min_layer : 0;
    if (!upload && !level) ua_before_read(c->tex, t);
    if (!tex_level_ok(t, level, upload ? "buffer-to-texture copy" : "texture-to-buffer copy")) return;
    if (upload && !level && (c->r.xoffset || c->r.yoffset || (NSUInteger)c->r.width != t.width || (NSUInteger)c->r.height != t.height)) ua_before_read(c->tex, t);
    const p_copy_strides *cs = copy_strides(c, size);
    feo_transfer x = {c, t, level, layer, upload, !c->has_view || !c->view.set_format || c->view.format == NVN_FORMAT_DEPTH24_STENCIL8,
                      {cs ? cs->row : S.copy_stride, cs ? cs->image : S.copy_img_stride}};
    if (!feo_m7_dispatch_transfer(&x) || !upload) return;
    if (paired) bcp_after_to(c->tex, &pair, level, layer + c->r.zoffset, &c->r);
    if (!level) ua_note_write(c->tex, t, 0, 0);
    fb_snap_invalidate(c->tex->serial);
}
static void copy_b2t(const p_copy_b2t *c, uint32_t size) { transfer_buffer_texture(c, size, 1); }
static void copy_t2b(const p_copy_b2t *c, uint32_t size) { transfer_buffer_texture(c, size, 0); }
"#;

const READBACK: &str = r#"typedef struct {
    const tex_t *tex;
    unsigned level, layer;
    const NVNcopyRegion *r;
    uint8_t *dst;
    feo_m7_dispatch_pitch pitch;
} feo_m7_dispatch_read;
_Static_assert(sizeof(feo_m7_dispatch_read) == 48 && offsetof(tex_t, has_layout) == 44 && offsetof(pool_t, flags) == 4 &&
    sizeof(mtl_b2tq) == 56 && offsetof(mtl_b2tq, ent) == 24 && offsetof(mtl_b2tq, cur) == 52 &&
    sizeof(b2tq_ent) == 40 && offsetof(b2tq_ent, rec_off) == 32, "Readback and snapshot ABI");
extern const b2tq_ent *feo_m7_dispatch_snapshot(mtl_b2tq *, const uint8_t *, const p_copy_b2t *, size_t);
extern int feo_m7_dispatch_read_cpu(const feo_m7_dispatch_read *, int);
extern void feo_m7_dispatch_read_gpu(const feo_m7_dispatch_read *, __unsafe_unretained id, __unsafe_unretained id);
extern int feo_m7_dispatch_storage_dst(const tex_t *);
int feo_transfer_package(uint64_t serial) {
    id o = tex_get(serial);
    if (![o isKindOfClass:[NvPkg class]]) return 0;
    return ((NvPkg *)o)->ps ? 2 : 1;
}
void feo_transfer_read_fault(const tex_t *t, size_t stride, int code) {
    if (code == 155) RED_ONCE(155, "ReadTexels of a linear texture outside its one level of rows (%ux%u format %#x, stride %zu)", t->d.width, t->d.height, t->d.format, stride);
    else RED_ONCE(195, "ReadTexels deswizzle failed");
}
void feo_transfer_sparse_failed(uint64_t n) { MDIE("sparse texture copy of %llu bytes failed", (unsigned long long)n); }
void feo_transfer_finish(void) { mtl_finish_gpu_at(WS_READTEX); }
id<MTLCommandBuffer> feo_transfer_command(void) { return q_cb(); }
static void read_texels_storage(const tex_t *t, unsigned level, unsigned layer0, const NVNcopyRegion *r, uint8_t *dst, size_t row, size_t img) {
    feo_m7_dispatch_read_cpu(&(feo_m7_dispatch_read){t,level,layer0,r,dst,{row,img}}, 1);
}
"#;

const CACHE: &str = r#"static uint64_t g_pso_rot_last, g_pso_rot_count, g_pso_rot_retired;
typedef struct { nvn_hmap *hot, *evict, *warm; } feo_m7_dispatch_generation;
const struct {
    feo_m7_dispatch_generation pipelines[4], base;
    nvn_hmap *trimmed;
    os_unfair_lock *lock;
    _Atomic uint32_t *archived;
    uint64_t *last, *rotations, *retired;
} feo_m7_dispatch_cache = {
    {{&g_pso, &g_pso_evict, &g_pso_warm}, {&g_pso_hy, &g_pso_hy_evict, &g_pso_hy_warm},
     {&g_pso_mtk, &g_pso_mtk_evict, &g_pso_mtk_warm}, {&g_cps, &g_cps_evict, &g_cps_warm}},
    {&g_pbase, &g_pbase_arch, &g_pbase_warm}, &g_pbase_trimmed, &g_pbase_lock, &g_pbase_arch_n,
    &g_pso_rot_last, &g_pso_rot_count, &g_pso_rot_retired
};
_Static_assert(sizeof(feo_m7_dispatch_cache) == 168 && offsetof(nvn_hmap, n) == 24 && CLOCK_UPTIME_RAW == 8, "Pipeline generations ABI");
extern uint32_t pso_cache_cap_for(uint64_t, const char *);
extern uint32_t feo_m7_dispatch_rotate(const char *, int);
extern int feo_m7_dispatch_rotation(uint32_t, int);
void feo_m7_dispatch_retire(void *value) { pso_retire_obj(CFBridgingRelease(value)); }
void feo_m7_dispatch_cache_dirty(void) { PSO_DIRTY(); }
static uint32_t pso_cache_cap(void) {
    return g_pre_tool ? 0 : pso_cache_cap_for(g_dev.recommendedMaxWorkingSetSize, getenv("DM_PSO_CACHE_CAP"));
}
static uint32_t pso_cache_rotate_all(const char *why, int drain_warm_only) {
    @autoreleasepool { return feo_m7_dispatch_rotate(why, drain_warm_only); }
}
static uint32_t pso_cache_pressure_trim(int critical) {
    int action = critical && g_comp4 ? feo_m7_dispatch_rotation(pso_cache_cap(), 1) : 0;
    return action ? pso_cache_rotate_all("memory pressure critical", action == 1) : 0;
}
static void pso_cache_tick(void) {
    if (g_comp4 && feo_m7_dispatch_rotation(pso_cache_cap(), 0)) pso_cache_rotate_all("watermark", 0);
}
"#;

const ORDER: &str = r#"typedef struct { uint64_t *lo, *hi; int *count; } feo_m7_dispatch_ranges;
const struct {
    feo_m7_dispatch_ranges bw, br, dw, dr;
    int *bar, *ops;
    uint64_t *stats[5];
} feo_m7_dispatch_order = {
    {g_bw_lo, g_bw_hi, &g_bw_n}, {g_br_lo, g_br_hi, &g_br_n},
    {g_dw_lo, g_dw_hi, &g_dw_n}, {g_dr_lo, g_dr_hi, &g_dr_n},
    &g_dsp_game_bar, &g_blit_ops, {&g_dbar_game, &g_dbar_copy, &g_dbar_unknown, &g_dbar_free, &g_dbar_ufree}
};
_Static_assert(sizeof(feo_m7_dispatch_order) == 152 && DW_MAX == 256 && sizeof(feo_lc_stage) == 48 &&
    NVN_RB_SUPPORT == 7 && NVN_RB_SAMPT == 11 && NVN_RB_BORDER == 26 && NVN_RB_CBSIZE == 32 &&
    NVN_RB_TBIAS == 34 && NVN_RB_SBLEN == 35, "Compute hazard ABI");
extern void *feo_m7_dispatch_dispatch_order(feo_lc_stage, const uint32_t *, uint64_t);
void *feo_m7_dispatch_open_blit(void) { return (__bridge void *)blit_open(); }
void feo_m7_dispatch_barrier(void) { blit_barrier(); }
int feo_m7_dispatch_allow_unknown(void) { return dbar_unknown_game(); }
static id<MTL4ComputeCommandEncoder> dispatch_enc_cs(NvShader *cs, uint64_t ind) {
    if (!dbar_game()) { g_dsp_game_bar = 0; return dispatch_enc(); }
    id<MTL4ComputeCommandEncoder> e = (__bridge id)feo_m7_dispatch_dispatch_order(lc_reflect(cs, 5), cs->cb_ext, ind);
    if (!e) return dispatch_enc();
    if (!g_blit_ct) { [e setArgumentTable:g_ct]; g_blit_ct = 1; }
    return e;
}
"#;

const DRAW: &str = r#"enum { COPY_T2T_SQUARE = 1 << 30, COPY_T2T_EDGE = 1 << 29, COPY_T2T_CLAMP = 1 << 28 };
typedef struct { __unsafe_unretained id pipeline, table, sampler, depth; } feo_m7_dispatch_render;
typedef struct {
    __unsafe_unretained id src, dst;
    unsigned sl, ss, dl, ds;
    const NVNcopyRegion *source, *destination;
    int linear, flags;
} feo_m7_dispatch_copy_job;
typedef struct {
    const p_draw_tex *command;
    __unsafe_unretained id source, target;
    const tex_t *rt;
    feo_m7_dispatch_render render;
    const p_scissor *clip;
    unsigned level, slice, mask, channels;
} feo_m7_dispatch_draw_job;
_Static_assert(sizeof(feo_m7_dispatch_render) == 32 && sizeof(feo_m7_dispatch_copy_job) == 56 && sizeof(feo_m7_dispatch_draw_job) == 88 &&
    sizeof(p_draw_tex) == 40 && sizeof(p_scissor) == 16 && sizeof(MTLTextureSwizzleChannels) == 4 &&
    sizeof(MTLResourceID) == 8 && sizeof(MTLViewport) == 48 && sizeof(MTLScissorRect) == 32 &&
    MTLTextureType2D == 2 && MTLRenderStageFragment == 2 && MTLPrimitiveTypeTriangle == 3 &&
    NVN_COPY_FLAGS_MIRROR_X_BIT == 4 && NVN_COPY_FLAGS_MIRROR_Y_BIT == 8, "Draw texture ABI");
extern int feo_m7_dispatch_copy_draw(const feo_m7_dispatch_copy_job *);
extern int feo_m7_dispatch_draw_layer(const feo_m7_dispatch_draw_job *, NVNcopyRegion *);
void *feo_m7_dispatch_pass_start(MTL4RenderPassDescriptor *desc) { return (__bridge void *)enc_r_begin(desc); }
void feo_m7_dispatch_pass_end(id encoder) { enc_r_end(encoder); }
void feo_m7_dispatch_pass_args(id table, uint64_t gpu, const char *label) { at_addr(table, gpu, 0, label, 0); }
void feo_m7_dispatch_pass_close(int draw) { if (!draw) rp_end(); enc_close_blit(); }
void feo_m7_dispatch_pass_done(void) { args_dirty_all(); g_dss_dirty = 1; PSO_DIRTY(); }
void feo_m7_dispatch_defer_view(id view) { defer_obj_unref(view); }
void feo_m7_dispatch_pass_read(const tex_t *rt, id tex) { ua_before_read(rt, tex); }
int feo_m7_dispatch_pass_valid(id tex) { return fam_is_valid(tex); }
int feo_m7_dispatch_copy_init(void) {
"#;

const COMPUTE: &str = r#"typedef struct { void *buffer; uint64_t offset, gpu; } feo_m7_dispatch_indirect;
typedef struct {
    void *program;
    __unsafe_unretained NvShader *shader;
    const char *key, *builtin;
    const void *first;
    const uint16_t *groups;
    unsigned spill, stores;
    int ndve;
    unsigned loops;
    int has_as;
} feo_m7_dispatch_kernel;
_Static_assert(sizeof(feo_m7_dispatch_kernel) == 72 && sizeof(feo_m7_dispatch_indirect) == 24 && sizeof(p_dispatch) == 32 &&
    offsetof(p_dispatch, ind) == 24 && sizeof(((nvn_refl *)0)->first[0]) == 8 &&
    DMSH_LOOP_SLOT == 28 && DMSH_TG_SLOT == 30 && DMSH_TG_MAX == 32768 &&
    DMSH_C0_DISPATCH == 0x200 && DMSH_C0_DISPATCH_NVN2 == 4 &&
    MTLStageBlit == (1 << 28) && MTLStageDispatch == (1 << 27) && sizeof(g_red_once)/sizeof(*g_red_once) > 162, "Compute ABI");
const struct {
    const p_bind_buf *uniform, *storage;
    _Atomic int *red;
    typeof(storage_initial_store) *first;
    typeof(dispatch_pso) *pipeline;
    typeof(ndve_engine_dispatch) *engine;
    typeof(up_mfx_encode) *upscale;
    typeof(mdi_wait) *wait;
    typeof(dispatch_enc_cs) *encoder;
    typeof(enc_c_pso) *bind;
    typeof(enc_c_args) *args;
    typeof(loop_state) *loop;
    typeof(enc_c_dispatch) *direct;
    typeof(enc_c_dispatch_indirect) *indirect;
    typeof(bufsnap_after) *snapshot;
    typeof(enc_c_end) *end;
} feo_m7_dispatch_commands = {
    S.ubo[5], S.ssbo[5], g_red_once, storage_initial_store, dispatch_pso, ndve_engine_dispatch, up_mfx_encode,
    mdi_wait, dispatch_enc_cs, enc_c_pso, enc_c_args, loop_state, enc_c_dispatch, enc_c_dispatch_indirect, bufsnap_after, enc_c_end
};
int feo_m7_dispatch_resolve(const p_dispatch *dp, const feo_m7_dispatch_indirect *ind, feo_m7_dispatch_kernel *out) {
    NvProg *pr = prog_get(S.cprog);
    NvShader *cs = pr->sh[5];
    if (!cs) { RED_ONCE(28, "the dispatched program has no compute shader (or it is not mapped)"); return 0; }
    if (dp->ind) ind_fly_put(cs->key, dp->ind, ind->offset, ind->buffer);
    if (passdump()) {
        uint32_t n[3] = {0};
        if (dp->ind && nvn_host_readable(dp->ind, 12)) memcpy(n, (const void *)(uintptr_t)dp->ind, 12);
        PD("g %llu dispatch %s %ux%ux%u indirect=%#llx (now %u %u %u)", g_stat_pass, cs->key, dp->x, dp->y, dp->z, (unsigned long long)dp->ind, n[0], n[1], n[2]);
    }
    *out = (feo_m7_dispatch_kernel){(__bridge_retained void *)pr, cs, cs->key, cs->builtin, cs->rf.first, cs->rf.tg,
        cs->rf.tg_spill, cs->rf.nfirst, cs->builtin ? -1 : ndve_dispatch_index(cs), cs->rf.loop_sites, cs->rf.has_as};
    return 1;
}
id feo_m7_dispatch_builtin(NvShader *cs, const p_dispatch *dp, uint64_t uniform) {
    if (!cs->logged++) {
        module_t *m = module_of((void *)dp->caller);
        MLOG("embedded compute kernel %s first dispatch: call site %s+%#llx, threadgroups %dx%dx%d, element count (current CPU-side value) %u", cs->builtin, m ? m->name : "?",
             (unsigned long long)(dp->caller - (m ? (uint64_t)m->base : 0)), dp->x, dp->y, dp->z, *(uint32_t *)uniform);
    }
    if (g_nlc) lc_land();
    if (g_nrtmd) rt_mirror_drain();
    rp_end(); enc_close_blit(); args_dirty_all();
    return enc_c_begin();
}
int feo_m7_dispatch_use_upscale(NvShader *cs) { return up_mfx_wanted(cs) && sw_on(g_up_mfx_mode); }
void feo_m7_dispatch_prepare(const feo_m7_dispatch_kernel *k, uint64_t ind) {
    NvShader *cs = k->shader;
    if (g_nubd && ubd_conflict_cs(cs, ind)) { g_ubd_conflicts++; ubd_land(); }
    if (g_nrtmd && rtmd_conflict_cs(cs, ind)) rt_mirror_drain();
    if (g_enc) rp_end();
    else {
        int pend = R.clear_d || R.clear_s;
        for (int i = 0; i < 8; i++) pend |= R.clear_c[i];
        if (pend) { if (g_cb) lc_push(); else rp_flush(); }
    }
    if (g_nlc) {
        if (k->ndve >= 0 || (up_mfx_wanted(cs) && !ind && sw_on(g_up_mfx_mode))) lc_land();
        else lc_resolve_stage(cs, 5);
    }
    ua_prepare_shader(cs, 5);
    image_prepare((__bridge NvProg *)k->program, 0x20);
}
uint64_t feo_m7_dispatch_max_buffer(void) { return g_dev.maxBufferLength; }
int feo_m7_dispatch_encode(const feo_m7_dispatch_kernel *k, const p_dispatch *dp) {
    __unsafe_unretained NvProg *pr = (__bridge NvProg *)k->program;
    __unsafe_unretained NvShader *cs = k->shader;
    memcpy(g_dispatch_dim, dp, sizeof g_dispatch_dim);
    g_c0_dim_buf = nil;
    if (atomic_load_explicit(&g_big_chunked_n, memory_order_relaxed)) big_prepare_shader(cs, 5);
    if (!pr->cs_ro_pub && S.cprog->serial) cs_ro_publish(S.cprog->serial, pr);
    g_sb_flip = 0;
    ub_padded_prepare_sh(cs, 5, 1);
    encode_args(nil, cs, 5, 0);
    int changed = g_sb_flip; g_sb_flip = 0;
    return changed;
}
void feo_m7_dispatch_as_barrier(void) { if (g_as_dirty) { as_barrier(); g_as_dirty = 0; } }
void *feo_m7_dispatch_dimensions(size_t *off) { *off = g_c0_dim_off; return (__bridge void *)g_c0_dim_buf; }
NSUInteger feo_m7_dispatch_visibility(void) { return resource_vis(); }
extern void feo_m7_dispatch_compute(const p_dispatch *);
static void dispatch_(const p_dispatch *dp) {
    if (dispatch_empty(dp)) return;
    g_wr_epoch++; g_mdx_epoch++;
    if (!S.cprog) { RED_ONCE(27, "no program bound before the dispatch"); return; }
    feo_m7_dispatch_compute(dp);
}
"#;
