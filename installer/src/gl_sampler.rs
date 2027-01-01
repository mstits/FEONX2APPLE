//! Keep ARC-managed texture and sampler references in the Metal renderer.
//! Rust selects the state slot and supplies descriptor fields on cache misses.
use anyhow::{Context, Result};

const TEXTURES: &str = r#"// GL texture object bindings
typedef struct {
    tex_t **names; GLuint count;
    tex_bind_t *first; size_t stride;
    void (*assign)(tex_bind_t *, GLuint, tex_t *);
    void (*release)(tex_t *);
} feo_gl_texture_objects;
typedef __typeof__(S.units[0]) feo_gl_texture_unit;
_Static_assert(sizeof(feo_gl_texture_objects) == 48 && sizeof(tex_bind_t) == 16 &&
               __builtin_offsetof(tex_bind_t, obj) == 8 && __builtin_offsetof(tex_t, target) == 0 &&
               __builtin_offsetof(feo_gl_texture_unit, t2d) == 0 && __builtin_offsetof(feo_gl_texture_unit, tcube) == 16 &&
               __builtin_offsetof(feo_gl_texture_unit, t3d) == 32 && __builtin_offsetof(feo_gl_texture_unit, t2da) == 48 &&
               __builtin_offsetof(feo_gl_texture_unit, tbuf) == 64, "GL texture bindings ABI");
_Static_assert(F_R32F == 12 && F_RG32F == 13 && F_RGBA32F == 9, "GL texture buffer formats");
extern int feo_gl_texture_create(GLenum, GLsizei);
extern void feo_gl_texture_delete(feo_gl_texture_objects, GLsizei, const GLuint *, GLuint, GLuint,
                                  void (*)(GLuint, int, const void *));
extern int feo_gl_texture_bind(feo_gl_texture_objects, GLuint, GLenum, GLuint, tex_t *(*)(GLuint), void (*)(tex_t *, GLenum));
extern void feo_gl_texture_bind_many(feo_gl_texture_objects, GLuint, GLsizei, const GLuint *,
                                     void (*)(int, GLenum, const char *), const char *);
extern int feo_gl_texture_buffer(int, GLenum, GLuint, int);

static feo_gl_texture_objects texture_objects(void) {
    return (feo_gl_texture_objects){g_texs, g_ntexs, &S.units[0].t2d, sizeof S.units[0], tex_bind_set, tex_release};
}
GL(glCreateTextures, void, GLenum target, GLsizei n, GLuint *out) {
    int rc = feo_gl_texture_create(target, n);
    if (rc > 0) { gl_error(rc); return; }
    if (rc < 0) { RED1("glCreateTextures target %#x not implemented", target); return; }
    for (GLsizei i = 0; i < n; i++) {
        out[i] = tex_new();
        tex_init_params(tex_of(out[i]), target);
    }
}
GLB(glDeleteTextures, void, GLsizei n, const GLuint *t) {
    feo_gl_texture_delete(texture_objects(), n, t, S.fb, S.read_fb, fb_detach_obj);
}
GL(glActiveTexture, void, GLenum u) { if (u >= GL_TEXTURE0 && u < GL_TEXTURE0 + NUNITS) S.unit = u - GL_TEXTURE0; }
GL(glBindTexture, void, GLenum target, GLuint t) {
    int rc = feo_gl_texture_bind(texture_objects(), S.unit, target, t, tex_at, tex_init_params);
    if (rc < 0) RED1("texture target %#x not implemented", target);
    else if (!rc) RED1("glBindTexture of name %u", t);
}
static void texture_bind_error(int error, GLenum target, const char *fn) {
    if (error) gl_error_at(error, fn);
    else RED1("glBindTextures: texture target %#x not implemented", target);
}
GL(glBindTextures, void, GLuint first, GLsizei count, const GLuint *textures) {
    feo_gl_texture_bind_many(texture_objects(), first, count, textures, texture_bind_error, __func__);
}
static void tex_buffer_set(tex_t *t, GLenum internal_format, GLuint name) {
    buf_t *b = buf_of(name);
    int f = feo_gl_texture_buffer(t != NULL, internal_format, name, b != NULL);
    if (f < 0) { gl_error(-f); return; }
    texture_buffer_attach(t, b); t->fmt = f; t->ifmt = (GLint)internal_format;
}
"#;

const SELECT: &str = r#"// GL sampler selection
typedef struct { uint32_t keys[256][11]; uint16_t index[512]; int count; } feo_gl_sampler_cache;
typedef struct {
    int slot, create, attach;
    uint32_t min_filter, mag_filter, mip_filter, address[3], border, anisotropy;
    int compare_enabled, compare_func;
    float lo, hi, bias;
} feo_gl_sampler_plan;
_Static_assert(sizeof(samp_p) == 60 && __builtin_offsetof(samp_p, border) == 44 &&
               sizeof(feo_gl_sampler_cache) == 12292 && sizeof(feo_gl_sampler_plan) == 64, "GL sampler ABI");
_Static_assert(MTLSamplerMinMagFilterNearest == 0 && MTLSamplerMinMagFilterLinear == 1 &&
               MTLSamplerMipFilterNotMipmapped == 0 && MTLSamplerMipFilterNearest == 1 && MTLSamplerMipFilterLinear == 2 &&
               MTLSamplerAddressModeClampToEdge == 0 && MTLSamplerAddressModeRepeat == 2 &&
               MTLSamplerAddressModeMirrorRepeat == 3 && MTLSamplerAddressModeClampToBorderColor == 5 &&
               MTLSamplerBorderColorTransparentBlack == 0 && MTLSamplerBorderColorOpaqueBlack == 1 &&
               MTLSamplerBorderColorOpaqueWhite == 2, "Metal sampler enums");
_Static_assert(sizeof(MTLTextureSwizzleChannels) == 4 && MTLTextureSwizzleZero == 0 && MTLTextureSwizzleOne == 1, "Metal swizzles");
extern uint32_t feo_gl_sampler_swizzle(MTLTextureSwizzleChannels, const GLint *);
extern int feo_gl_sampler_select(feo_gl_sampler_cache *, const samp_p *, const samp_p *, GLenum,
                                 int, int, int, int, feo_gl_sampler_plan *);

static MTLTextureSwizzleChannels tex_swz(const tex_t *t) {
    return __builtin_bit_cast(MTLTextureSwizzleChannels, feo_gl_sampler_swizzle(g_fmt[t->fmt].swz, t->swz));
}

static feo_gl_sampler_cache g_sampler_keys;
// hle_gl_teardown.inc releases these references then resets the count.
#define g_nsamp_cache g_sampler_keys.count
static struct { __strong id<MTLSamplerState> s; } g_samp_cache[256];
static id<MTLSamplerState> tex_sampler(tex_t *t, so_t *so) {
    feo_gl_sampler_plan p;
    if (!feo_gl_sampler_select(&g_sampler_keys, &t->sp, so ? &so->sp : NULL, t->target, t->levels,
                               t->maxlv, t->smp_dirty, t->smp != nil, &p)) return t->smp;
    id<MTLSamplerState> s;
    if (!p.create) s = g_samp_cache[p.slot].s;
    else {
        MTLSamplerDescriptor *d = [MTLSamplerDescriptor new];
        d.supportArgumentBuffers = YES;
        d.magFilter = p.mag_filter; d.minFilter = p.min_filter; d.mipFilter = p.mip_filter;
        d.lodMinClamp = p.lo; d.lodMaxClamp = p.hi;
        d.sAddressMode = p.address[0]; d.tAddressMode = p.address[1]; d.rAddressMode = p.address[2];
        d.borderColor = p.border; d.maxAnisotropy = p.anisotropy; d.lodBias = p.bias;
        if (p.compare_enabled) d.compareFunction = (MTLCompareFunction)p.compare_func;
        s = [g_dev newSamplerStateWithDescriptor:d];
        if (p.slot >= 0) g_samp_cache[p.slot].s = s;
        else RED1("more than 256 distinct sampler parameter sets");
    }
    if (p.attach) { t->smp = s; t->smp_dirty = 0; }
    return s;
}
"#;

const PARAMS: &str = r#"// GL sampler parameters and binding
typedef struct { GLint *maxlv, *swz; int *dirty, *generate; int made; } feo_gl_sampler_texture;
typedef struct {
    so_t **names; GLuint count;
    so_bind_t *first; size_t stride;
    void (*assign)(so_bind_t *, GLuint, so_t *);
    void (*release)(so_t *);
} feo_gl_sampler_objects;
_Static_assert(sizeof(feo_gl_sampler_texture) == 40 && sizeof(feo_gl_sampler_objects) == 48 &&
               sizeof(so_bind_t) == 16 && __builtin_offsetof(so_bind_t, obj) == 8 && NUNITS == 96, "GL sampler binding ABI");

enum { FEO_SAMP_F, FEO_SAMP_I, FEO_SAMP_FV, FEO_SAMP_IV };
extern int feo_gl_sampler_param(samp_p *, const feo_gl_sampler_texture *, GLenum, unsigned, const void *);
extern int feo_gl_sampler_bind(feo_gl_sampler_objects, GLuint, GLuint);
extern void feo_gl_sampler_delete(feo_gl_sampler_objects, GLsizei, const GLuint *);

static void tex_param(tex_t *t, GLenum p, unsigned kind, const void *v, const char *direct) {
    if (direct && (!t || !t->target || t->target == GL_TEXTURE_BUFFER)) { gl_error_at(GL_INVALID_OPERATION, direct); return; }
    if (!t) return;
    feo_gl_sampler_texture view = {&t->maxlv, t->swz, &t->smp_dirty, &t->gen_mip, t->made};
    int rc = feo_gl_sampler_param(&t->sp, &view, p, kind, v);
    if (!rc) RED1("glTexParameter(%#x) not implemented", p);
    if (rc == 2) RED1("texture swizzle changed after the texture was made: ignored");
}
GL(glTexParameteri, void, GLenum target, GLenum p, GLint v) { tex_param(bound_tex(target), p, FEO_SAMP_I, &v, NULL); }
GL(glTexParameterf, void, GLenum target, GLenum p, GLfloat v) { tex_param(bound_tex(target), p, FEO_SAMP_F, &v, NULL); }
GL(glTexParameterfv, void, GLenum target, GLenum p, const GLfloat *v) { tex_param(bound_tex(target), p, FEO_SAMP_FV, v, NULL); }
GL(glTexParameteriv, void, GLenum target, GLenum p, const GLint *v) { tex_param(bound_tex(target), p, FEO_SAMP_IV, v, NULL); }
GL(glTextureParameteri, void, GLuint name, GLenum p, GLint v) { tex_param(tex_of(name), p, FEO_SAMP_I, &v, __func__); }
GL(glTextureParameterf, void, GLuint name, GLenum p, GLfloat v) { tex_param(tex_of(name), p, FEO_SAMP_F, &v, __func__); }
GL(glTextureParameterfv, void, GLuint name, GLenum p, const GLfloat *v) { tex_param(tex_of(name), p, FEO_SAMP_FV, v, __func__); }

static feo_gl_sampler_objects sampler_objects(void) {
    return (feo_gl_sampler_objects){g_sos, g_nsos, &S.units[0].samp, sizeof S.units[0], so_bind_set, so_release};
}
GL(glGenSamplers, void, GLsizei n, GLuint *out) {
    for (GLsizei i = 0; i < n; i++) out[i] = so_new();
}
GL(glDeleteSamplers, void, GLsizei n, const GLuint *s) {
    feo_gl_sampler_delete(sampler_objects(), n, s);
}
GL(glIsSampler, uint32_t, GLuint s) { return so_of(s) != NULL; }
GL(glBindSampler, void, GLuint unit, GLuint s) {
    int rc = feo_gl_sampler_bind(sampler_objects(), unit, s);
    if (rc < 0) RED1("glBindSampler on unit %u: the layer has %d", unit, NUNITS);
    else if (!rc) RED1("glBindSampler of sampler %u, which glGenSamplers did not give", s);
}
static void so_param(GLuint s, GLenum p, unsigned kind, const void *v) {
    so_t *o = so_of(s);
    if (!o) { RED1("glSamplerParameter on sampler %u, which glGenSamplers did not give", s); return; }
    if (!feo_gl_sampler_param(&o->sp, NULL, p, kind, v)) RED1("glSamplerParameter(%#x) not implemented", p);
}
GL(glSamplerParameteri, void, GLuint s, GLenum p, GLint v) { so_param(s, p, FEO_SAMP_I, &v); }
GL(glSamplerParameterf, void, GLuint s, GLenum p, GLfloat v) { so_param(s, p, FEO_SAMP_F, &v); }
GL(glSamplerParameterfv, void, GLuint s, GLenum p, const GLfloat *v) { so_param(s, p, FEO_SAMP_FV, v); }
GL(glSamplerParameteriv, void, GLuint s, GLenum p, const GLint *v) { so_param(s, p, FEO_SAMP_IV, v); }
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("GL(glCreateTextures,", "GL(glTexBuffer,", TEXTURES),
        (
            "static MTLSamplerAddressMode wrap_of(",
            "static void tex_init_params(",
            "",
        ),
        (
            "// The swizzle a texture is made with:",
            "static void lv_free(",
            SELECT,
        ),
        (
            "// A sampling parameter (samp_p)",
            "// With GL_PIXEL_UNPACK_BUFFER",
            PARAMS,
        ),
    ] {
        let from = text.find(start).context("Missing GL sampler start")?;
        let to = from + text[from..].find(end).context("Missing GL sampler end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
