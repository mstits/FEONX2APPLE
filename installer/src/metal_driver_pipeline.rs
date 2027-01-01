//! Leave ARC, Metal property setters and renderer diagnostics in the driver.
//! Rust computes plans from the existing serialized keys and reflection.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static const prog_t *bind_stages(",
        "// S.prog after S was copied back",
        r#"typedef struct {
    uint64_t keys[512][5];
    uint16_t index[1024];
    uint32_t count, next;
} feo_program_cache;
_Static_assert(sizeof(prog_t) == 112 && __builtin_offsetof(prog_t, serial) == 104 &&
    PROG_ST_MESH == 64 && PROG_ST_UNKNOWN == 128, "Unexpected stage program ABI");
extern const prog_t *feo_pipeline_stages(feo_program_cache *, prog_t *, const prog_t **, const prog_t *,
    const prog_t *, int, uint8_t, void (*)(prog_t *));
static void feo_program_build(prog_t *out) {
    if (out->serial) prog_serial_del(out->serial);
    NvProg *o = [NvProg new];
    for (int st = 0; st < 5; st++) if (S.bst[st]) {
        __unsafe_unretained NvProg *src = prog_get(S.bst[st]);
        o->sh[st] = src ? src->sh[st] : nil;
    }
    prog_fold_gs(o);
    memset(out, 0, sizeof *out); out->magic = MAGIC('P', 'R', 'O', 'G');
    out->serial = nvn_new_serial(); prog_serial_put(out->serial, o);
    { static int once; if (!once++) MLOG("per-stage program binding: first combined program (vertex %s fragment %s)", o->sh[0] ? o->sh[0]->key : "-", o->sh[1] ? o->sh[1]->key : "-"); }
}
static const prog_t *bind_stages(const prog_t *p, int stages) {
    static prog_t combined[512];
    static feo_program_cache cache;
    uint8_t mask = p && (stages & 1) ? prog_stage_mask(p) : 0;
    return feo_pipeline_stages(&cache, combined, S.bst, S.prog, p, stages, mask, feo_program_build);
}
"#,
    )?;
    splice(
        src,
        "static int blend_is_src1(int f);",
        "static inline int stencil_draw_may_write(",
        r#"extern uint8_t feo_pipeline_written(const tex_t *const *, int, uint32_t, uint32_t, uint32_t, blend_st);
extern int stencil_face_may_write(uint32_t, uint32_t, uint8_t, uint8_t, uint8_t, uint8_t, int);
static uint8_t rt_draw_write_slots(const p_set_rt *r, __unsafe_unretained NvShader *fs) {
    if (!fs || S.rast_discard) return 0;
    uint32_t sm = fs->rf.color_known ? fs->rf.color_mask : UINT32_MAX;
    uint32_t om = fs->rf.omap_known ? fs->rf.omap : UINT32_MAX;
    return feo_pipeline_written(r->color, r->n, sm, S.chmask.mask & om, S.color.blend_en, S.blend[0]);
}
"#,
    )?;
    splice(
        src,
        "static MTLBlendFactor bfac(",
        "static int blend_is_src1(int f) {",
        r#"_Static_assert(sizeof(pso_key) == 424 && sizeof(blend_st) == 8 && __builtin_offsetof(pso_key, blend) == 72 &&
    __builtin_offsetof(pso_key, stream) == 200 && __builtin_offsetof(pso_key, attr_hi) == 352, "Unexpected PSO key ABI");
_Static_assert(DMSH_BLEND_ZERO_BITS == 2 && DMSH_BLEND_ROUND_BITS == 3 && DMSH_ROUND_F16 == 4 &&
    MTLBlendFactorSource1Color == 15 && MTLBlendOperationMax == 4 && MTLColorWriteMaskRed == 8, "Unexpected blend ABI");
extern blend_st adv_blend(blend_st);
extern int blend_reads_src1(blend_st);
extern int pso_reads_src1(const pso_key *, int);
extern int feo_pipeline_keep_mrt(const pso_key *, int, uint32_t, int);
"#,
    )?;
    splice(
        src,
        "static int blend_reads_src1(blend_st b) {",
        "static int mtl_bfac_is_src1(",
        "",
    )?;
    splice(
        src,
        "static blend_st adv_blend(blend_st b);",
        "static void pso_key_drop_mrt_for_dual(",
        r#"static int pso_key_keeps_src1_mrt(const pso_key *k, NvShader *fs) {
    return k && fs && feo_pipeline_keep_mrt(k, fs->rf.color_known, fs->rf.color_mask, fs->u_dual);
}
"#,
    )?;
    splice(
        src,
        "// An advanced blend mode (blend_st.adv,",
        "// Pipeline: cached by (program,",
        "",
    )?;
    splice(
        src,
        "static inline void *pso_gen_peek(",
        "static nvn_hmap g_pso_fail =",
        r#"extern void *pso_gen_peek(const nvn_hmap *, const nvn_hmap *, const void *);
extern void *pso_gen_get_ex(nvn_hmap *, nvn_hmap *, nvn_hmap *, const void *, int *);
extern void feo_pipeline_store(nvn_hmap *, nvn_hmap *, nvn_hmap *, const void *, void *, int);
extern uint32_t feo_pipeline_rotate(nvn_hmap *, nvn_hmap *, nvn_hmap *, nvn_hmap *, void (*)(void *, const void *), const void *);
static inline void *pso_gen_get(nvn_hmap *hot, nvn_hmap *evict, nvn_hmap *warm, const void *k) {
    return pso_gen_get_ex(hot, evict, warm, k, NULL);
}
static inline void pso_gen_put(nvn_hmap *hot, nvn_hmap *evict, nvn_hmap *warm, const void *k, id o, int evictable) {
    feo_pipeline_store(hot, evict, warm, k, (__bridge_retained void *)o, evictable);
}
typedef struct { void (*retire)(id); __unsafe_unretained NSMutableArray *drop; } feo_pipeline_sink;
static void feo_pipeline_retire(void *value, const void *context) {
    const feo_pipeline_sink *sink = context;
    id obj = CFBridgingRelease(value);
    if (sink->drop) [sink->drop addObject:obj];
    else if (sink->retire) sink->retire(obj);
}
static uint32_t pso_gen_rotate(nvn_hmap *hot, nvn_hmap *evict, nvn_hmap *warm, nvn_hmap *trimmed, void (*retire)(id), NSMutableArray *drop) {
    feo_pipeline_sink sink = {retire, drop};
    return feo_pipeline_rotate(hot, evict, warm, trimmed, feo_pipeline_retire, &sink);
}
static uint32_t pso_gen_drain_warm(nvn_hmap *warm, nvn_hmap *trimmed, void (*retire)(id), NSMutableArray *drop) {
    return pso_gen_rotate(NULL, NULL, warm, trimmed, retire, drop);
}
"#,
    )?;
    splice(
        src,
        "static int pso_cls_cfmt(",
        "static int pso_cls(",
        r#"extern int feo_pipeline_classes(const uint32_t *, uint32_t, uint32_t, uint32_t, uint32_t *);
static int pso_cls_cfmt(const uint32_t cfmt[8], NvShader *fs, uint32_t *cls) {
    const nvn_refl *r = &fs->rf;
    if (r->fcols_known) return feo_pipeline_classes(cfmt, r->ucols | r->scols | r->fcols, r->ucols, r->scols, cls);
    return feo_pipeline_classes(cfmt, r->color_known ? r->color_mask : UINT32_MAX, 0, 0, cls);
}
"#,
    )?;
    splice(
        src,
        "static uint32_t atest_key(",
        "    if (!fs->has_alpha) { RED_ONCE(128,",
        r#"extern int feo_pipeline_alpha(const uint32_t *, const uint8_t *, uint32_t, uint32_t);
static uint32_t atest_key(NvShader *fs, const uint32_t cfmt[8], const uint8_t *lmap) {
    if (!fs || !atest_on() || !feo_pipeline_alpha(cfmt, lmap, S.color.alpha_func, fs->rf.omap_known ? fs->rf.omap : UINT32_MAX)) return 0;
"#,
    )?;
    splice(
        src,
        "static uint32_t bz_word_for(",
        "static uint32_t bz_word(",
        r#"extern uint32_t feo_pipeline_zero(const uint32_t *, const uint8_t *, uint32_t, const blend_st *);
static uint32_t bz_word_for(const uint32_t cfmt[8], const uint8_t *lm, uint32_t blend_en, const blend_st blend[8]) {
    return blend_en && bz_on() ? feo_pipeline_zero(cfmt, lm, blend_en, blend) : 0;
}
"#,
    )?;
    splice(
        src,
        "static uint32_t rop_class(",
        "static uint32_t rop_word(",
        r#"static inline int lop_on(void);
extern uint32_t feo_pipeline_round(const uint32_t *, const uint8_t *, uint32_t, const blend_st *, int, int (*)(void));
static uint32_t rop_word_for(const uint32_t cfmt[8], const uint8_t *lm, uint32_t blend_en, const blend_st blend[8], int logic) {
    return rop_on() ? feo_pipeline_round(cfmt, lm, blend_en, blend, logic, rop_f16_need) : 0;
}
"#,
    )?;
    splice(
        src,
        "static int unorm_chan_masks(",
        "static os_unfair_lock g_lo_lock",
        r#"extern int feo_pipeline_logic(const pso_key *, uint32_t, int, int, int, int);
static uint32_t lop_key(const pso_key *k, NvShader *fs, int merged) {
    if (!fs || !lop_on()) return 0;
    int result = feo_pipeline_logic(k, fs->rf.color_known ? fs->rf.color_mask : UINT32_MAX, merged, fs->u_logic, fs->u_alpha, fs->has_logic);
    if (result == 134) RED_ONCE(134, "logic operation %u in a merged pass (shader %s): drawn with COPY", S.color.logic_op, fs->key);
    if (result == 133) RED_ONCE(133, "shader %s draws with logic operation %u into a target with no bits to combine (floating point, sRGB, signed) or an integer target it has no entry point for: drawn with COPY", fs->key, S.color.logic_op);
    if (result == 142) RED_ONCE(142, "shader %s draws with logic operation %u and an alpha test, which no library combines: drawn with COPY", fs->key, S.color.logic_op);
    if (result == 135) RED_ONCE(135, "shader %s draws with logic operation %u but has no logic operation entry point: drawn with COPY", fs->key, S.color.logic_op);
    return result == 1;
}
"#,
    )?;
    splice(
        src,
        "static void uint_chan_masks(",
        "static void lo_bind(",
        "extern void feo_pipeline_masks(const uint32_t *, uint32_t *);\n",
    )?;
    splice(
        src,
        "    for (int i = 0; i < 8; i++) if (g_pass.cfmt[i]) {   // a target with neither",
        "    if (!gpu || pass != g_pass.serial || memcmp(v, last, sizeof v))",
        "    feo_pipeline_masks(g_pass.cfmt, v + 4);\n",
    )?;
    splice(
        src,
        "static inline MTLColorWriteMask mtl_color_write_mask(",
        "static MTLRenderPipelineDescriptor *pso_desc(",
        r#"extern MTLColorWriteMask mtl_color_write_mask(MTLPixelFormat, uint32_t);
typedef struct { uint8_t mask, enabled, factors[4], operations[2]; } feo_color_state;
extern void feo_pipeline_colors(const pso_key *, int, int, uint32_t, uint32_t, int, int, feo_color_state *);
typedef struct { NSUInteger stride; uint32_t offset, rate; uint8_t format, buffer, step; } feo_vertex_slot;
_Static_assert(sizeof(feo_vertex_slot) == 24 && MTLVertexStepFunctionPerInstance == 2 &&
    MTLVertexFormatUInt4 == 39 && MTLVertexFormatInt4 == 35, "Unexpected Metal vertex slot ABI");
extern void feo_pipeline_vertices(const pso_key *, const void *, int, int, feo_vertex_slot *,
    MTLVertexFormat (*)(MTLVertexFormat, int, int), void (*)(int, unsigned, unsigned, unsigned));
static void feo_vertex_warning(int fmt, unsigned bytes, unsigned offset, unsigned stride) {
    if (!bytes) { RED_ONCE(15, "vertex attribute format %#x not mapped", fmt); return; }
    static _Atomic int noted;
    if (!atomic_exchange_explicit(&noted, 1, memory_order_relaxed))
        MLOG("vertex attribute (format %#x, %u bytes) at offset %u of a %u-byte vertex: dynamic stride (metal-tt refuses offset + size past a static stride)", fmt, bytes, offset, stride);
}
"#,
    )?;
    splice(
        src,
        "    for (int i = 0; i < 8; i++) {\n        if (!k->cfmt[i]) continue;\n        MTLRenderPipelineColorAttachmentDescriptor *c = d.colorAttachments[i];",
        "    d.depthAttachmentPixelFormat = (MTLPixelFormat)k->dfmt;",
        r#"    feo_color_state colors[8];
    feo_pipeline_colors(k, merged, fs && !fsfn && fs->rf.color_known, fs ? fs->rf.color_mask : 0,
        fs && !fsfn && fs->rf.omap_known ? fs->rf.omap : UINT32_MAX, dual, dual_fn, colors);
    for (int i = 0; i < 8; i++) {
        if (!k->cfmt[i]) continue;
        MTLRenderPipelineColorAttachmentDescriptor *c = d.colorAttachments[i];
        c.pixelFormat = (MTLPixelFormat)k->cfmt[i];
        c.writeMask = colors[i].mask;
        if (!colors[i].enabled) continue;
        c.blendingEnabled = YES;
        c.sourceRGBBlendFactor = colors[i].factors[0]; c.destinationRGBBlendFactor = colors[i].factors[1];
        c.sourceAlphaBlendFactor = colors[i].factors[2]; c.destinationAlphaBlendFactor = colors[i].factors[3];
        c.rgbBlendOperation = colors[i].operations[0]; c.alphaBlendOperation = colors[i].operations[1];
    }
"#,
    )?;
    splice(
        src,
        "    const nvn_refl *rf = &vs->rf; int nconv = 0, on = vin_on(vs, k,",
        "k->fsfn == TF_MARK",
        "    const nvn_refl *rf = &vs->rf; int on = vin_on(vs, k, ",
    )?;
    splice(
        src,
        "    #define ZERO_ATTR(i, ct_)",
        "    d.vertexDescriptor = vd;",
        r#"    feo_vertex_slot slots[31] = {0};
    feo_pipeline_vertices(k, rf->v, rf->nv, on, slots, vfmt_for_ct, feo_vertex_warning);
    for (unsigned i = 0; i < 31; ++i) {
        const feo_vertex_slot *s = slots + i;
        if (s->format) {
            vd.attributes[i].format = s->format;
            vd.attributes[i].offset = s->offset;
            vd.attributes[i].bufferIndex = s->buffer;
        }
        if (s->stride) {
            vd.layouts[i].stride = s->stride;
            vd.layouts[i].stepFunction = s->step;
            vd.layouts[i].stepRate = s->rate;
        }
    }
"#,
    )?;
    splice(
        src,
        "    const nvn_refl *rf = &vs->rf;\n    for (int v = 0; v < rf->nv; v++) { int a = rf->v[v].nvn; if (a < 32 && a < S.nattr)",
        "// ---- Parallel precompile: pipelines",
        r#"    extern void feo_pipeline_layout(pso_key *, const void *, int, const va_st *, int, const vs_st *);
    feo_pipeline_layout(k, vs->rf.v, vs->rf.nv, S.attr, S.nattr, S.stream);
    pso_key_norm(k, lmap);
}
extern void pso_key_vbuf_bias(pso_key *, uint32_t);
"#,
    )?;
    splice(
        src,
        "static int pso_pend_find(const pso_key *k) {",
        "static int hybrid_on(void);",
        r#"_Static_assert(PSO_PEND_MAX == 384 && PSO_PEND_ACTIVE == 2 && sizeof(g_pp[0]) == 496 &&
    __builtin_offsetof(__typeof__(g_pp[0]), used) == 440 && __builtin_offsetof(__typeof__(g_pp[0]), order) == 488,
    "Unexpected pending pipeline ABI");
extern int feo_pipeline_slot(const void *, const pso_key *, int);
static int pso_pend_find(const pso_key *k) { return feo_pipeline_slot(g_pp, k, -1); }
"#,
    )?;
    splice(
        src,
        "    int slot = -1, reclaim = -1, active = 0;",
        "    if (slot < 0) return -1;",
        "    int slot = feo_pipeline_slot(g_pp, k, spec);\n",
    )
}
