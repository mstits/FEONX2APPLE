//! Keep guest stack entry, context selection and Metal-dependent queries in
//! the pinned GL bridge. Rust operates directly on the active context.
use anyhow::{Context, Result};

const RASTER: &str = r#"#define GL_FIELD(f, n) _Static_assert(__builtin_offsetof(gl_state, f) == n, "GL state " #f)
_Static_assert(sizeof(gl_state) == 13216 && NUNITS == 96 && NUBO == 72 && NGL_COLORS == 8 && NCLIP == 8, "GL context ABI");
GL_FIELD(fb, 96); GL_FIELD(ubo, 120); GL_FIELD(units, 2424); GL_FIELD(clear_c, 11640);
GL_FIELD(cmask, 11684); GL_FIELD(dmask, 11700); GL_FIELD(clip_origin, 11720);
GL_FIELD(sample_mask, 11768); GL_FIELD(restart_index, 11776); GL_FIELD(st, 11780);
GL_FIELD(vp, 11836); GL_FIELD(va, 11888); GL_FIELD(transfer, 12144); GL_FIELD(swap_interval, 13208);
#undef GL_FIELD

extern void feo_gl_raster_clear_color(gl_state *, float, float, float, float);
extern void feo_gl_raster_clear_depth(gl_state *, double);
extern void feo_gl_raster_clear_stencil(gl_state *, GLint);
extern void feo_gl_raster_range(gl_state *, double, double);
GL(glClearColor, void, GLfloat r, GLfloat g, GLfloat b, GLfloat a) { feo_gl_raster_clear_color(&S, r, g, b, a); }
GL(glClearDepth, void, GLdouble d) { feo_gl_raster_clear_depth(&S, d); }
GL(glClearDepthf, void, GLfloat d) { feo_gl_raster_clear_depth(&S, d); }
GL(glClearStencil, void, GLint s) { feo_gl_raster_clear_stencil(&S, s); }
GL(glDepthRange, void, GLdouble n, GLdouble f) { feo_gl_raster_range(&S, n, f); }
GL(glDepthRangef, void, GLfloat n, GLfloat f) { feo_gl_raster_range(&S, n, f); }
"#;

const ENABLE: &str = r#"extern int feo_gl_raster_enable(gl_state *, GLenum, int, uint32_t *, uint8_t *);
static void cap_set(GLenum cap, int on) {
    switch (feo_gl_raster_enable(&S, cap, on, &F.tex2d, &F.atest)) {
        case 0: return;
        case 2: clears_flush(); pass_end(); S.srgb = on; return;
    }
"#;

const SETTERS: &str = r#"extern void feo_gl_raster_restart(gl_state *, GLuint);
extern GLenum feo_gl_raster_mask(gl_state *, int, GLuint, uint32_t, uint32_t, uint32_t, uint32_t);
extern void feo_gl_raster_depth_mask(gl_state *, uint32_t);
extern void feo_gl_raster_depth_function(gl_state *, GLenum);
extern void feo_gl_raster_blend(gl_state *, GLenum, GLenum, GLenum, GLenum);
extern void feo_gl_raster_equation(gl_state *, GLenum, GLenum);
extern void feo_gl_raster_color(gl_state *, float, float, float, float);
extern GLenum feo_gl_raster_sample_mask(gl_state *, GLuint, GLbitfield);
extern void feo_gl_raster_cull(gl_state *, GLenum);
extern void feo_gl_raster_front(gl_state *, GLenum);
extern GLenum feo_gl_raster_clip(gl_state *, GLenum, GLenum);
extern void feo_gl_raster_point(gl_state *, float);
extern int feo_gl_raster_polygon(gl_state *, GLenum);
GL(glPrimitiveRestartIndex, void, GLuint index) { feo_gl_raster_restart(&S, index); }
GL(glColorMask, void, uint32_t r, uint32_t g, uint32_t b, uint32_t a) { feo_gl_raster_mask(&S, 0, 0, r, g, b, a); }
GL(glColorMaski, void, GLuint buf, uint32_t r, uint32_t g, uint32_t b, uint32_t a) {
    GLenum e = feo_gl_raster_mask(&S, 1, buf, r, g, b, a); if (e) gl_error(e);
}
GL(glDepthMask, void, uint32_t m) { feo_gl_raster_depth_mask(&S, m); }
GL(glDepthFunc, void, GLenum f) { feo_gl_raster_depth_function(&S, f); }
GL(glBlendFunc, void, GLenum s, GLenum d) { feo_gl_raster_blend(&S, s, d, s, d); }
GL(glBlendFuncSeparate, void, GLenum sc, GLenum dc, GLenum sa, GLenum da) { feo_gl_raster_blend(&S, sc, dc, sa, da); }
GL(glBlendEquation, void, GLenum e) { feo_gl_raster_equation(&S, e, e); }
GL(glBlendEquationSeparate, void, GLenum c, GLenum a) { feo_gl_raster_equation(&S, c, a); }
GL(glBlendColor, void, GLfloat r, GLfloat g, GLfloat b, GLfloat a) { feo_gl_raster_color(&S, r, g, b, a); }
GL(glSampleMaski, void, GLuint index, GLbitfield mask) {
    GLenum e = feo_gl_raster_sample_mask(&S, index, mask); if (e) gl_error(e);
}
GL(glCullFace, void, GLenum m) { feo_gl_raster_cull(&S, m); }
GL(glFrontFace, void, GLenum m) { feo_gl_raster_front(&S, m); }
GL(glClipControl, void, GLenum origin, GLenum depth) {
    GLenum e = feo_gl_raster_clip(&S, origin, depth);
    if (e) { gl_error(e); return; }
    if (depth == GL_ZERO_TO_ONE) RED1("glClipControl(%#x, GL_ZERO_TO_ONE): the depth mode is not implemented, depths take the far half of the range", origin);
}
GL(glPointSize, void, GLfloat s) { feo_gl_raster_point(&S, s); }
"#;

const STENCIL: &str = r#"extern int feo_gl_raster_stencil_func(gl_state *, GLenum, GLenum, GLint, GLuint);
extern int feo_gl_raster_stencil_op(gl_state *, GLenum, GLenum, GLenum, GLenum);
extern int feo_gl_raster_stencil_mask(gl_state *, GLenum, GLuint);
extern void feo_gl_raster_offset(gl_state *, float, float);
extern void feo_gl_raster_viewport(gl_state *, GLint, GLint, GLsizei, GLsizei);
extern void feo_gl_raster_scissor(gl_state *, GLint, GLint, GLsizei, GLsizei);
static void stencil_errors(int errors, const char *fn) {
    if (errors & 1) gl_error_at(GL_INVALID_ENUM, fn);
    if (errors & 2) gl_error_at(GL_INVALID_ENUM, "glStencilFunc");
}
GL(glStencilFunc, void, GLenum f, GLint ref, GLuint mask) {
    stencil_errors(feo_gl_raster_stencil_func(&S, GL_FRONT_AND_BACK, f, ref, mask), __func__);
}
GL(glStencilMask, void, GLuint m) { feo_gl_raster_stencil_mask(&S, GL_FRONT_AND_BACK, m); }
GL(glStencilOp, void, GLenum sf, GLenum zf, GLenum zp) { feo_gl_raster_stencil_op(&S, GL_FRONT_AND_BACK, sf, zf, zp); }
GL(glStencilFuncSeparate, void, GLenum face, GLenum f, GLint ref, GLuint mask) {
    stencil_errors(feo_gl_raster_stencil_func(&S, face, f, ref, mask), __func__);
}
GL(glStencilOpSeparate, void, GLenum face, GLenum sf, GLenum zf, GLenum zp) {
    stencil_errors(feo_gl_raster_stencil_op(&S, face, sf, zf, zp), __func__);
}
GL(glStencilMaskSeparate, void, GLenum face, GLuint m) {
    stencil_errors(feo_gl_raster_stencil_mask(&S, face, m), __func__);
}
GL(glStencilOpSeparateATI, void, GLenum face, GLenum sf, GLenum zf, GLenum zp) {
    stencil_errors(feo_gl_raster_stencil_op(&S, face, sf, zf, zp), __func__);
}
GL(glStencilFuncSeparateATI, void, GLenum ff, GLenum bf, GLint ref, GLuint mask) {
    stencil_errors(feo_gl_raster_stencil_func(&S, GL_FRONT, ff, ref, mask), __func__);
    stencil_errors(feo_gl_raster_stencil_func(&S, GL_BACK, bf, ref, mask), __func__);
}
GL(glPolygonOffset, void, GLfloat f, GLfloat u) { feo_gl_raster_offset(&S, f, u); }
GL(glViewport, void, GLint x, GLint y, GLsizei w, GLsizei h) { feo_gl_raster_viewport(&S, x, y, w, h); }
GL(glScissor, void, GLint x, GLint y, GLsizei w, GLsizei h) { feo_gl_raster_scissor(&S, x, y, w, h); }
"#;

const ENABLED: &str = r#"extern int feo_gl_raster_enabled(const gl_state *, GLenum, uint32_t, uint8_t);
GL(glIsEnabled, uint32_t, GLenum cap) {
    int value = feo_gl_raster_enabled(&S, cap, F.tex2d, F.atest);
    if (value >= 0) return (uint32_t)value;
"#;

const QUERIES: &str = r#"extern int feo_gl_raster_integer(const gl_state *, GLenum, GLint *);
extern GLenum feo_gl_raster_indexed(const gl_state *, GLenum, GLuint, GLint *);
extern int feo_gl_raster_boolean(const gl_state *, GLenum, uint8_t *);
extern int feo_gl_raster_float(const gl_state *, GLenum, GLfloat *);
GL(glGetIntegerv, void, GLenum p, GLint *v) {
    if (feo_gl_raster_integer(&S, p, v)) return;
    switch (p) {
        case GL_NUM_EXTENSIONS: *v = NEXTS; return;
        case 0xd52: case 0xd53: case 0xd54: case 0xd55: case 0xd56: case 0xd57:
            *v = framebuffer_component_bits(p - 0xd52); return;
        case GL_MAJOR_VERSION: *v = g_ctx_es ? g_ctx_es->major : 4; return;
        case GL_MINOR_VERSION: *v = g_ctx_es ? g_ctx_es->minor : 5; return;
        case GL_CONTEXT_PROFILE_MASK: *v = g_ctx_profile; return;
        case GL_MAX_TEXTURE_BUFFER_SIZE: *v = (GLint)texture_buffer_limit(); return;
        case 0x0c01: case 0x8825: {
            const fb_t *f = fb_of(S.fb);
            *v = f ? (f->draw[0] ? GL_COLOR_ATTACHMENT0 + f->draw[0] - 1 : 0) : S.default_draw;
            return;
        }
        case 0x0b97: case 0x8ca3: {
            GLint ref = S.st[p != 0x0b97].ref, max = (1 << framebuffer_component_bits(5)) - 1;
            *v = ref < 0 ? 0 : ref > max ? max : ref; return;
        }
        case 0x8895: *v = cur_vao()->ebo.name; return;
    }
"#;

const TYPED: &str = r#"GL(glGetIntegeri_v, void, GLenum target, GLuint index, GLint *v) {
    GLenum e = feo_gl_raster_indexed(&S, target, index, v);
    if (e == GL_INVALID_ENUM) RED1("glGetIntegeri_v(%#x, %u) not implemented", target, index);
    if (e) gl_error(e);
}
GL(glGetBooleanv, void, GLenum p, uint8_t *v) {
    if (feo_gl_raster_boolean(&S, p, v)) return;
    GLint iv[4] = {0}; h_glGetIntegerv(p, iv); *v = iv[0] != 0;
}
GL(glGetFloatv, void, GLenum p, GLfloat *v) {
    if (feo_gl_raster_float(&S, p, v)) return;
    RED1("glGetFloatv(%#x) not implemented (0)", p); *v = 0;
}

"#;

const FRAMEBUFFER: &str = r#"typedef struct {
    int kind, format, level, face;
    uint32_t target, width, height, depth;
    int levels, storage_levels;
    uint32_t defined, samples;
    uint8_t made, allocated, pending, color;
} feo_gl_attachment;
_Static_assert(sizeof(feo_gl_attachment) == 52 && __builtin_offsetof(feo_gl_attachment, made) == 48 &&
               MAXLV == 16 && F_L8 == 5 && F_LA8 == 7 && F_D16 == 17 && F_D32F == 18 && F_D32FS8 == 19 && F_S8 == 20,
               "GL framebuffer metadata ABI");
extern GLenum feo_gl_raster_framebuffer(const feo_gl_attachment *, int);
static feo_gl_attachment fb_snapshot(const att_t *a) {
    feo_gl_attachment d = {.kind = a->kind, .level = a->level, .face = a->face, .format = -1};
    if (a->kind == 1 && a->tex) {
        const tex_t *t = a->tex;
        d.target = t->target; d.width = t->w; d.height = t->h; d.depth = t->d;
        d.levels = t->levels; d.storage_levels = t->slevels; d.defined = t->defined;
        d.made = t->made != 0; d.allocated = t->tex != nil; d.format = t->fmt;
        if ((unsigned)a->face < 6) d.pending = t->pend[a->face][0].w != 0;
        d.samples = t->tex ? (uint32_t)t->tex.sampleCount : 1;
    } else if (a->kind == 2 && a->rb) {
        const rb_t *r = a->rb;
        d.width = r->w; d.height = r->h; d.format = r->fmt;
        d.allocated = r->tex != nil; d.samples = (uint32_t)r->tex.sampleCount;
    }
    d.color = (unsigned)d.format < F_N && g_fmt[d.format].kind == K_COL;
    return d;
}
static GLenum fb_check_status(GLuint fb) {
    if (!fb) return GL_FRAMEBUFFER_COMPLETE;
    const fb_t *f = fb_of(fb);
    if (!f) return GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
    feo_gl_attachment slots[NGL_COLORS + 2];
    for (int i = 0; i < NGL_COLORS; i++) slots[i] = fb_snapshot(&f->col[i]);
    slots[NGL_COLORS] = fb_snapshot(&f->depth);
    slots[NGL_COLORS + 1] = fb_snapshot(&f->stencil);
    return feo_gl_raster_framebuffer(slots, att_same(f->depth, f->stencil));
}
"#;

const DRAW_BUFFERS: &str = r#"extern int feo_gl_raster_color_index(GLuint, GLenum);
extern GLenum feo_gl_raster_draw_buffers(GLuint, GLsizei, const GLenum *, uint8_t *);
static int color_index(GLuint fb, GLenum buffer) { return feo_gl_raster_color_index(fb, buffer); }
GLB(glDrawBuffers, void, GLsizei n, const GLenum *b) {
    uint8_t draw[NGL_COLORS] = {0};
    GLenum e = feo_gl_raster_draw_buffers(S.fb, n, b, draw);
    if (e) { gl_error(e); return; }
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "// Validate one framebuffer attachment",
            "GL(glCheckFramebufferStatus,",
            FRAMEBUFFER,
        ),
        (
            "static int color_index(",
            "    fb_t *f = fb_of(S.fb);",
            DRAW_BUFFERS,
        ),
        ("GL(glClearColor,", "GLB(glClearBufferfv,", RASTER),
        (
            "static uint8_t *cap_of(",
            "    static GLenum seen[32];",
            ENABLE,
        ),
        (
            "GL(glPrimitiveRestartIndex,",
            "// Metal draws lines",
            SETTERS,
        ),
        (
            "    if (mode != 0x1b02",
            " { RED1(\"glPolygonMode",
            "    if (!feo_gl_raster_polygon(&S, mode))",
        ),
        ("    S.lines = mode ==", "\n}", ""),
        (
            "static int st_faces(",
            "extern int feo_gl_store_param(",
            STENCIL,
        ),
        ("GL(glIsEnabled,", "    RED1(\"glIsEnabled", ENABLED),
        ("GL(glGetIntegerv,", "    static GLenum seen[32];", QUERIES),
        (
            "GL(glGetIntegeri_v,",
            "// ---------- Buffers and vertex arrays",
            TYPED,
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL raster start {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL raster end {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
