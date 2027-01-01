//! Leave compiler hooks and renderer-specific diagnostics at the ARC boundary.
use super::splice;
use anyhow::Result;
pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int mtl_bfac_is_src1(MTLBlendFactor f) {",
        "static int pso_key_keeps_src1_mrt(",
        r#"extern int feo_m3_src1_mrt(void *);
static int pso_desc_has_src1_mrt(MTLRenderPipelineDescriptor *d) {
    return feo_m3_src1_mrt((__bridge void *)d);
}
"#,
    )?;
    splice(
        src,
        "static MTLRenderPipelineDescriptor *pso_desc(const pso_key *k,",
        "// ---- Metal 4 pipelines: a base per pipeline",
        r#"typedef struct {
    __unsafe_unretained id base, early, tf, geo, discard;
    const char *key; const void *attributes; int count; uint32_t output, colors, mapping;
    uint8_t mesh, layer, alpha, logic, dual, depth, readonly, primitive, known, map_known;
} feo_desc_fields;
static feo_desc_fields feo_desc_get(NvShader *s) {
    return (feo_desc_fields){s->fn, s->early_fn, s->tf_fn, s->geo_fn, s->discard_fn, s->key,
        s->rf.v, s->rf.nv, s->geo_output, s->rf.color_mask, s->rf.omap, s->mesh_kind,
        s->layer_out, s->u_alpha, s->u_logic, s->u_dual, s->u_depth, s->early_read_only,
        s->rf.reads_prim_id, s->rf.color_known, s->rf.omap_known};
}
static id<MTLFunction> feo_desc_shadow(NvShader *vs) { g_vin_psos++; return vs->vfn; }
static void *feo_desc_highlight(NSString *source) {
    NSError *err = nil;
    id<MTLLibrary> lib = dev_lib(source, &err);
    if (!lib) MLOG("[RED] HILITE shader compile failed %s", err.localizedDescription.UTF8String);
    return (__bridge_retained void *)lib;
}
static void feo_desc_warning(int code, NvShader *fs, const pso_key *k, uint32_t cls) {
    switch (code) {
        case 152: {
            if (fs->u_name) RED_ONCE(152, "shader %s: typed-output specialization failed for colour classes 0x%x: the target takes undefined values", fs->key, cls);
            else { char hint[200]; RED_ONCE(152, "shader %s: no typed-output entry point for colour classes 0x%x: the target takes undefined values%s", fs->key, cls, pso_fout_hint(fs, k->cfmt, hint, sizeof hint)); }
            break;
        }
        case 201: RED_ONCE(201, "shader %s writes output 1 and a pipeline blends with it as the second source, but it has no dual-source entry point%s: the second source counts as zero", fs->key, fs->u_dual ? " (side library specialization failed above)" : ""); break;
        case 129: RED_ONCE(129, "alpha test not applied to a specialized fragment (readable-tile merge or diagnostic) of %s", fs->key); break;
        case 136: RED_ONCE(136, "logic operation not applied to a specialized fragment (readable-tile merge or diagnostic) of %s", fs->key); break;
    }
}
typedef struct {
    const void *tf, *geo, *discard, *amp, *face;
    typeof(feo_desc_get) *fields; typeof(feo_desc_shadow) *shadow; typeof(feo_desc_highlight) *highlight;
    typeof(feo_desc_warning) *warning; typeof(pso_cls) *classes; typeof(pso_reads_src1) *reads; typeof(pso4_on) *metal4;
    typeof(typed_fn) *typed; typeof(at_fn) *alpha; typeof(lo_fn) *logic;
    typeof(bc_fs_fn) *bias_fs; typeof(bc_vs_fn) *bias_vs; typeof(vin_on) *input;
    typeof(feo_pipeline_colors) *colors; typeof(feo_pipeline_vertices) *vertices;
    typeof(vfmt_for_ct) *format; typeof(feo_vertex_warning) *vertex_warning;
} feo_desc_hooks;
_Static_assert(sizeof(feo_desc_fields) == 88 && sizeof(feo_desc_hooks) == 176 && VIN_SHADOW == 1 &&
    MTLBlendFactorOneMinusSource1Alpha == 18 && MTLPrimitiveTopologyClassPoint == 1 &&
    MTLPrimitiveTopologyClassLine == 2 && MTLPrimitiveTopologyClassTriangle == 3, "Unexpected descriptor ABI");
extern void *feo_m3_descriptor(const feo_desc_hooks *, const pso_key *, void *, void *, void *, int);
static MTLRenderPipelineDescriptor *pso_desc(const pso_key *k, NvShader *vs, NvShader *fs_, id<MTLFunction> fsfn_, int merged) {
    static const feo_desc_hooks hooks = {
        TF_MARK, GEO_MARK, DISCARD_MARK, AMP_MARK, FSP_MARK,
        feo_desc_get, feo_desc_shadow, feo_desc_highlight, feo_desc_warning, pso_cls, pso_reads_src1, pso4_on,
        typed_fn, at_fn, lo_fn, bc_fs_fn, bc_vs_fn, vin_on, feo_pipeline_colors, feo_pipeline_vertices,
        vfmt_for_ct, feo_vertex_warning
    };
    return (__bridge_transfer MTLRenderPipelineDescriptor *)feo_m3_descriptor(&hooks, k,
        (__bridge void *)vs, (__bridge void *)fs_, (__bridge void *)fsfn_, merged);
}
"#,
    )
}
