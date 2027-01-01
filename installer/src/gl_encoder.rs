//! The pinned GL adapter owns the ARC objects and sends the Metal messages.
//! Rust prepares the keys, descriptor values and per-draw change mask.
use anyhow::{Context, Result};

const PIPELINE: &str = r#"typedef struct { uint32_t format; uint16_t stride; uint8_t step, rate; } feo_gl_vertex_layout;
typedef struct {
    feo_gl_vertex_layout layout[16];
    uint8_t masks[8], blend[8], factors[4];
} feo_gl_pipeline;
_Static_assert(sizeof(feo_gl_pipeline) == 148 && sizeof(pkey_t) == 168 &&
    __builtin_offsetof(pkey_t, cpf) == 112 && sizeof(shattr) == 50 && sizeof(vattr_t) == 12 &&
    sizeof(vbind_t) == 32 && __builtin_offsetof(vao_t, b) == 192, "GL pipeline ABI");
_Static_assert(sizeof(P) == 112 && __builtin_offsetof(__typeof__(P), cpf) == 32 &&
    sizeof(E) == 104 && __builtin_offsetof(__typeof__(E), pf) == 72 &&
    __builtin_offsetof(gl_state, blend_c) == 11656 && __builtin_offsetof(gl_state, st) == 11780 &&
    __builtin_offsetof(gl_state, dnear) == 11880, "GL pass and encoder ABI");
_Static_assert(MTLVertexFormatFloat4 == 31 && MTLVertexFormatHalf == 53 && MTLVertexFormatUInt1010102Normalized == 41 &&
    MTLVertexStepFunctionConstant == 0 && MTLVertexStepFunctionPerVertex == 1 && MTLVertexStepFunctionPerInstance == 2 &&
    MTLPixelFormatR16Uint == 23 && MTLPixelFormatRG32Uint == 103 && MTLPixelFormatRGBA32Uint == 123 &&
    MTLBlendFactorDestinationAlpha == 8 && MTLBlendOperationMax == 4 && MTLColorWriteMaskRed == 8, "Metal pipeline constants");

extern int feo_gl_encoder_key(pkey_t *, const gl_state *, const __typeof__(P) *, const vao_t *,
                              const int8_t *, const shattr *, int, int);
extern void feo_gl_encoder_pipeline(const pkey_t *, int, feo_gl_pipeline *);
extern MTLColorWriteMask feo_gl_encoder_mask(unsigned);
extern int feo_gl_encoder_uint(MTLPixelFormat);
typedef struct {
    uint64_t pipeline; uint32_t depth_key; uint8_t depth, stencil; MTLScissorRect scissor;
} feo_gl_clear_quad;
_Static_assert(sizeof(feo_gl_clear_quad) == 48 && __builtin_offsetof(feo_gl_clear_quad, scissor) == 16, "GL clear quad ABI");
extern feo_gl_clear_quad feo_gl_encoder_quad(const gl_state *, const __typeof__(P) *, unsigned, unsigned);
static MTLColorWriteMask mtl_color_mask(unsigned mask) { return feo_gl_encoder_mask(mask); }
static int color_is_uint(MTLPixelFormat pf) { return feo_gl_encoder_uint(pf); }

"#;

const LAYOUT: &str = r#"        feo_gl_pipeline plan;
        feo_gl_encoder_pipeline(k, p->fn[1] != nil, &plan);
        for (int i = 0; i < vs->na; i++) {
            int s = vs->a[i].slot;
            const feo_gl_vertex_layout *l = &plan.layout[s];
            vd.attributes[s].format = (MTLVertexFormat)l->format;
            vd.attributes[s].offset = 0; vd.attributes[s].bufferIndex = 30 - s;
            vd.layouts[30 - s].stride = l->stride;
            vd.layouts[30 - s].stepFunction = (MTLVertexStepFunction)l->step;
            if (l->step != MTLVertexStepFunctionPerVertex) vd.layouts[30 - s].stepRate = l->rate;
        }
"#;

const BLEND: &str = r#"            ca.writeMask = (MTLColorWriteMask)plan.masks[i];
            if (plan.blend[i]) {
                ca.blendingEnabled = YES;
                ca.sourceRGBBlendFactor = (MTLBlendFactor)plan.factors[0];
                ca.destinationRGBBlendFactor = (MTLBlendFactor)plan.factors[1];
                ca.sourceAlphaBlendFactor = (MTLBlendFactor)plan.factors[2];
                ca.destinationAlphaBlendFactor = (MTLBlendFactor)plan.factors[3];
"#;

const DEPTH: &str = r#"typedef struct { MTLViewport viewport; MTLScissorRect scissor; dkey depth; } feo_gl_changes;
_Static_assert(sizeof(dkey) == 56 && __builtin_offsetof(dkey, df) == 4 &&
    sizeof(feo_gl_changes) == 136 && __builtin_offsetof(feo_gl_changes, depth) == 80, "GL depth and encoder ABI");
_Static_assert(MTLCullModeBack == 2 && MTLWindingCounterClockwise == 1 && MTLTriangleFillModeLines == 1 &&
    MTLStencilOperationDecrementWrap == 7 && MTLCompareFunctionNever == 0, "Metal raster constants");
extern unsigned feo_gl_encoder_changes(const gl_state *, const __typeof__(P) *, __typeof__(E) *, feo_gl_changes *);
extern void feo_gl_encoder_depth(dkey *);
static id<MTLDepthStencilState> dss_get(const dkey *key) {
    for (int i = 0; i < g_ndss_cache; i++)
        if (!memcmp(&g_dss_cache[i].k, key, sizeof *key)) return g_dss_cache[i].s;
    dkey metal = *key;
    feo_gl_encoder_depth(&metal);
    MTLDepthStencilDescriptor *d = [MTLDepthStencilDescriptor new];
    if (metal.dt) {
        d.depthCompareFunction = (MTLCompareFunction)metal.df;
        d.depthWriteEnabled = metal.dm;
    }
    if (metal.st) for (int fc = 0; fc < 2; fc++) {
        const dface *f = &metal.f[fc];
        MTLStencilDescriptor *s = [MTLStencilDescriptor new];
        s.stencilCompareFunction = (MTLCompareFunction)f->sf;
        s.stencilFailureOperation = (MTLStencilOperation)f->s1;
        s.depthFailureOperation = (MTLStencilOperation)f->s2;
        s.depthStencilPassOperation = (MTLStencilOperation)f->s3;
        s.readMask = f->rm; s.writeMask = f->wm;
        if (fc) d.backFaceStencil = s; else d.frontFaceStencil = s;
    }
"#;

const ENCODE: &str = r#"enum { FEO_VIEWPORT = 1, FEO_SCISSOR = 2, FEO_CULL = 4, FEO_WIND = 8, FEO_FILL = 16,
       FEO_BIAS = 32, FEO_STENCIL = 64, FEO_BLEND = 128, FEO_BOTH_FACES = 256 };
static void enc_state(void) {
    id<MTLRenderCommandEncoder> e = g_enc;
    feo_gl_changes changes;
    unsigned dirty = feo_gl_encoder_changes(&S, &P, &E, &changes);
    if (dirty & FEO_VIEWPORT) [e setViewport:changes.viewport];
    if (dirty & FEO_SCISSOR) [e setScissorRect:changes.scissor];
    if (dirty & FEO_BOTH_FACES) RED1("culling front and back faces not implemented");
    if (dirty & FEO_CULL) [e setCullMode:(MTLCullMode)E.cull];
    if (dirty & FEO_WIND) [e setFrontFacingWinding:(MTLWinding)E.wind];
    if (dirty & FEO_FILL) [e setTriangleFillMode:E.fill ? MTLTriangleFillModeLines : MTLTriangleFillModeFill];
    if (dirty & FEO_BIAS) [e setDepthBias:E.pu slopeScale:E.pf clamp:0];
    if (dirty & FEO_STENCIL) [e setStencilFrontReferenceValue:E.sref[0] backReferenceValue:E.sref[1]];
    if (dirty & FEO_BLEND) [e setBlendColorRed:E.blend_c[0] green:E.blend_c[1] blue:E.blend_c[2] alpha:E.blend_c[3]];
    id<MTLDepthStencilState> ds = dss_get(&changes.depth);
"#;

const KEY: &str = r#"    pkey_t k;
    vao_t *v = cur_vao(); const shinfo *vs = p->si[0];
    if (!feo_gl_encoder_key(&k, &S, &P, v, p->amap, vs->a, vs->na, p == &g_ffp)) return 0;
"#;

const CLEAR: &str = r#"typedef struct { unsigned bits; uint8_t colors, action; } feo_gl_clear;
_Static_assert(sizeof(feo_gl_clear) == 8 && sizeof(g_pend_clear) == 152 &&
    __builtin_offsetof(__typeof__(g_pend_clear), d) == 136, "GL pending clear ABI");
extern feo_gl_clear feo_gl_encoder_clear(const gl_state *, unsigned, unsigned, GLbitfield, uint8_t, uint8_t);
extern void feo_gl_encoder_merge(__typeof__(g_pend_clear) *, const gl_state *, GLuint, feo_gl_clear, const GLfloat *);

static void clear_buffers(GLbitfield mask, uint8_t colors, const GLfloat *color) {
    uint32_t fw, fh; fb_size(S.fb, &fw, &fh);
    feo_gl_clear plan = feo_gl_encoder_clear(&S, fw, fh, mask, colors, draw_colors());
    switch (plan.action) {
        case 0: return;
        case 1:
            if (g_pend_clear.bits && g_pend_clear.fb != S.fb) clears_flush();
            if (P.open) pass_end();
            feo_gl_encoder_merge(&g_pend_clear, &S, S.fb, plan, color);
            return;
        case 2:
            if (pass_ensure()) clear_quad(plan.bits, color, plan.colors ? S.cmask[0] : 0);
            return;
    }
    int bits = plan.bits;
    colors = plan.colors;
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "static MTLVertexFormat vfmt_of(",
            "// Bytes per component (packed",
            "",
        ),
        (
            "// What a draw's pipeline",
            "static id<MTLRenderPipelineState> pso_get(",
            PIPELINE,
        ),
        (
            "        for (int i = 0; i < vs->na; i++) {\n            int s = vs->a[i].slot;\n            if (k->vf[s])",
            "        pd.vertexDescriptor = vd;",
            LAYOUT,
        ),
        (
            "            ca.writeMask = p->fn[1]",
            "                ca.rgbBlendOperation =",
            BLEND,
        ),
        (
            "typedef struct { uint8_t dt, dm, st; GLenum df;",
            " dface f[2]; } dkey;",
            "typedef struct { uint8_t dt, dm, st, reserved; GLenum df;",
        ),
        (
            "static id<MTLDepthStencilState> dss_get(void)",
            "    id<MTLDepthStencilState> st = [g_dev",
            DEPTH,
        ),
        (
            "g_dss_cache[g_ndss_cache].k = k;",
            " g_dss_cache[g_ndss_cache].s",
            "g_dss_cache[g_ndss_cache].k = *key;",
        ),
        (
            "static void enc_state(void) {",
            "    if ((__bridge void *)ds != E.dss)",
            ENCODE,
        ),
        (
            "    pkey_t k; memset(&k, 0, sizeof k);",
            "    id<MTLBuffer> cbuf[16]",
            KEY,
        ),
        (
            "        vkey_set(&k, s, a, vb);",
            "        if (!k.vf[s]",
            "",
        ),
        (
            "    for (int i = 0; i < NGL_COLORS; i++) if (P.cpf[i]) {",
            "    id<MTLRenderPipelineState> pso = pso_get(p, &k);",
            "",
        ),
        (
            "        uint64_t key = (uint64_t)pf |",
            "        id<MTLRenderPipelineState> pso = nil;",
            "        feo_gl_clear_quad quad = feo_gl_encoder_quad(&S, &P, bits, cmask);\n        uint64_t key = quad.pipeline;\n",
        ),
        (
            "        int d_clr = ((bits & GL_DEPTH_BUFFER_BIT)",
            "        static __strong id<MTLDepthStencilState> dcache",
            "        int d_clr = quad.depth, s_clr = quad.stencil;\n        uint32_t dkey = quad.depth_key;\n",
        ),
        (
            "        int sc[4] = {0, 0, (int)P.w, (int)P.h};",
            "        float z = (float)S.clear_d;",
            "        [e setScissorRect:quad.scissor];\n",
        ),
        (
            "static void clear_buffers(GLbitfield mask,",
            "    clears_flush(); pass_end();\n    for (int i = 0; i < NGL_COLORS;",
            CLEAR,
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL encoder start {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL encoder end {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
