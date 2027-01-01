//! Keep the existing guarded GL entries and ARC routines. A single static
//! callback table lets Rust follow the current context and the resizable
//! name tables without retaining Metal objects or copying per-call snapshots.
use anyhow::{Context, Result};

const HOST: &str = r#"typedef struct feo_gl_fb_host {
    fb_t ***frames; GLuint *nf, *cf;
    rb_t ***buffers; GLuint *nr, *cr;
    GLuint *draw, *read; rb_bind_t *render;
    const int *pending; const GLuint *pending_frame;
    const int *open; const GLuint *pass_frame;
    GLuint (*create)(void ***, GLuint *, GLuint *, size_t);
    void *(*ensure)(void ***, GLuint *, GLuint *, GLuint, size_t);
    tex_t *(*texture)(GLuint);
    void (*init_texture)(tex_t *, GLenum);
    void (*assign)(rb_bind_t *, GLuint, rb_t *);
    void (*release)(rb_t *);
    void (*set)(att_t *, att_t);
    void (*destroy)(fb_t *);
    void (*flush)(void), (*end)(void), (*trace)(GLuint);
} feo_gl_fb_host;
_Static_assert(sizeof(feo_gl_fb_host) == 192 && sizeof(rb_bind_t) == 16 &&
    sizeof(rb_t) == 48 && __builtin_offsetof(rb_t, bound) == 40 &&
    sizeof(att_t) == 32 && __builtin_offsetof(att_t, tex) == 16 &&
    sizeof(fb_t) == 344 && __builtin_offsetof(fb_t, gen) == 320 &&
    __builtin_offsetof(fb_t, bound) == 337 && __builtin_offsetof(tex_t, w) == 20, "GL framebuffer ABI");
_Static_assert(F_SRGBA8 == 2 && F_D32F == 18 && F_R16UI == 48 && F_RG16 == 51 &&
    WIN_COLOR_BITS == 8 && WIN_DEPTH_BITS == 24 && WIN_STENCIL_BITS == 8, "GL framebuffer formats");

static void fb_trace(GLuint f) {
    static int on = -1;
    if (on < 0) on = getenv("DM_GL_FBLOG") != NULL;
    if (on) {
        uint32_t bw, bh; fb_size(f, &bw, &bh);
        GLOG("bind framebuffer %u %ux%u (was %u) after %llu draws", f, bw, bh, S.fb, (unsigned long long)g_n_draw);
    }
}
static void fb_destroy(fb_t *f) { fb_release_attachments(f); free(f); }
static const feo_gl_fb_host fb_host = {
    &g_fbs, &g_nfbs, &g_capfbs, &g_rbs, &g_nrbs, &g_caprbs, &S.fb, &S.read_fb, &S.rb,
    &g_pend_clear.bits, &g_pend_clear.fb, &P.open, &P.fb, name_new, name_at, tex_of,
    tex_init_params, rb_bind_set, rb_release, att_set, fb_destroy, clears_flush, pass_end, fb_trace
};
extern int feo_gl_fb_generate(const feo_gl_fb_host *, unsigned, GLsizei, GLuint *);
extern int feo_gl_fb_bind(const feo_gl_fb_host *, GLenum, GLuint);
extern int feo_gl_rb_bind(const feo_gl_fb_host *, GLuint);
extern void feo_gl_fb_delete(const feo_gl_fb_host *, int, GLsizei, const GLuint *);
extern void feo_gl_fb_detach(const feo_gl_fb_host *, GLuint, int, const void *);
extern int feo_gl_fb_attach(const feo_gl_fb_host *, GLuint, GLenum, unsigned, GLuint, GLint, GLint);
extern int feo_gl_fb_bits(const feo_gl_fb_host *, unsigned);
extern int feo_gl_fb_query(const feo_gl_fb_host *, GLenum, GLenum, GLenum, GLint *);
extern int feo_gl_rb_query(const rb_t *, GLenum, int, GLint *);
extern uint8_t feo_gl_fb_active(const feo_gl_fb_host *, GLenum);
extern const att_t *feo_gl_fb_color(const feo_gl_fb_host *, GLuint, int, int *, int *);
static void fb_detach_obj(GLuint fb, int kind, const void *object) {
    feo_gl_fb_detach(&fb_host, fb, kind, object);
}

"#;

const FRAMES: &str = r#"GL(glGenFramebuffers, void, GLsizei n, GLuint *out) { feo_gl_fb_generate(&fb_host, 0, n, out); }
GL(glCreateFramebuffers, void, GLsizei n, GLuint *out) {
    int rc = feo_gl_fb_generate(&fb_host, 1, n, out); if (rc) gl_error(rc);
}
GLB(glDeleteFramebuffers, void, GLsizei n, const GLuint *f) { feo_gl_fb_delete(&fb_host, 0, n, f); }
GLB(glBindFramebuffer, void, GLenum target, GLuint f) {
    if (!feo_gl_fb_bind(&fb_host, target, f)) RED1("glBindFramebuffer of name %u", f);
}
"#;

const STATUS: &str = r#"_Static_assert(sizeof(level_t) == 40 && __builtin_offsetof(level_t, w) == 24 &&
    __builtin_offsetof(tex_t, pend) == 48 && __builtin_offsetof(tex_t, tex) == 3896 &&
    MAXLV == 16 && F_L8 == 5 && F_LA8 == 7 && F_D16 == 17 && F_D32FS8 == 19 &&
    F_S8 == 20 && F_N == 52, "GL framebuffer metadata ABI");
extern int feo_gl_fb_status(GLuint, const fb_t *, GLenum, int, uint32_t (*)(const att_t *));
extern GLenum feo_gl_fb_draw(GLuint, fb_t *, GLenum *, GLsizei, const GLenum *, void (*)(GLuint));
extern int feo_gl_fb_read(GLuint, fb_t *, uint8_t *, GLenum);

static uint32_t fb_samples(const att_t *a) {
    return (uint32_t)(a->kind == 1 ? a->tex->tex : a->rb->tex).sampleCount;
}
GL(glCheckFramebufferStatus, GLenum, GLenum target) {
    GLuint fb = target == GL_READ_FRAMEBUFFER ? S.read_fb : S.fb;
    int status = feo_gl_fb_status(fb, fb_of(fb), target, 0, fb_samples);
    if (status < 0) { gl_error(-status); return 0; }
    return (GLenum)status;
}
GL(glCheckNamedFramebufferStatus, GLenum, GLuint fb, GLenum target) {
    int status = feo_gl_fb_status(fb, fb_of(fb), target, 1, fb_samples);
    if (status < 0) { gl_error(-status); return 0; }
    return (GLenum)status;
}
static void fb_before_draw(GLuint fb) {
    if (g_pend_clear.fb == fb) clears_flush();
    if (P.open && P.fb == fb) pass_end();
}
GLB(glDrawBuffers, void, GLsizei n, const GLenum *b) {
    GLenum rc = feo_gl_fb_draw(S.fb, fb_of(S.fb), &S.default_draw, n, b, fb_before_draw);
    if (rc) gl_error(rc);
}
GLB(glDrawBuffer, void, GLenum b) { h_glDrawBuffers(1, &b); }
GL(glReadBuffer, void, GLenum b) {
    int rc = feo_gl_fb_read(S.read_fb, fb_of(S.read_fb), &S.default_read, b);
    if (rc) gl_error(rc);
}
"#;

const BUFFERS: &str = r#"GL(glGenRenderbuffers, void, GLsizei n, GLuint *out) { feo_gl_fb_generate(&fb_host, 2, n, out); }
GLB(glDeleteRenderbuffers, void, GLsizei n, const GLuint *r) { feo_gl_fb_delete(&fb_host, 1, n, r); }
GL(glBindRenderbuffer, void, GLenum target, GLuint r) {
    (void)target;
    if (!feo_gl_rb_bind(&fb_host, r)) RED1("glBindRenderbuffer of name %u", r);
}
"#;

const ATTACH: &str = r#"enum { FB_LAYER, FB_IMAGE, FB_BUFFER, FB_NAMED };
static void fb_attach_obj(GLuint target, GLenum attachment, unsigned op, GLuint name, GLint level, GLint detail) {
    int rc = feo_gl_fb_attach(&fb_host, target, attachment, op, name, level, detail);
    if (rc == -1) { RED1("attachment to framebuffer 0 or to one never generated"); }
    else if (rc == -2) { RED1("framebuffer attachment %#x not implemented", attachment); }
    else if (rc) gl_error_at(rc, op == FB_NAMED && rc != GL_INVALID_ENUM ? "h_glNamedFramebufferTexture" : __func__);
}
GLB(glFramebufferTexture1D, void, GLenum target, GLenum att, GLenum textarget, GLuint t, GLint level) {
    (void)textarget;
    if (!t) { fb_attach_obj(target, att, FB_LAYER, 0, 0, 0); return; }
    RED1("glFramebufferTexture1D(%#x, %#x, %u, %d) not implemented", target, att, t, level);
    gl_error(GL_INVALID_OPERATION);
}
GLB(glFramebufferTexture2D, void, GLenum target, GLenum att, GLenum textarget, GLuint t, GLint level) {
    fb_attach_obj(target, att, FB_IMAGE, t, level, (GLint)textarget);
}
GLB(glFramebufferTextureLayer, void, GLenum target, GLenum att, GLuint t, GLint level, GLint layer) {
    fb_attach_obj(target, att, FB_LAYER, t, level, layer);
}
GLB(glFramebufferTexture3D, void, GLenum target, GLenum att, GLenum textarget, GLuint t, GLint level, GLint z) {
    (void)textarget; fb_attach_obj(target, att, FB_LAYER, t, level, z);
}
GLB(glFramebufferRenderbuffer, void, GLenum target, GLenum att, GLenum rbt, GLuint r) {
    (void)rbt; fb_attach_obj(target, att, FB_BUFFER, r, 0, 0);
}
GLB(glNamedFramebufferTexture, void, GLuint fb, GLenum att, GLuint t, GLint level) {
    fb_attach_obj(fb, att, FB_NAMED, t, level, 0);
}
GL(glGetFramebufferAttachmentParameteriv, void, GLenum target, GLenum attachment, GLenum p, GLint *v) {
    int rc = feo_gl_fb_query(&fb_host, target, attachment, p, v); if (rc) gl_error(rc);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "static GLuint rb_new(",
            "typedef struct { int kind; GLuint name; int level, face;",
            "",
        ),
        (
            "// Detach a deleted texture (kind=1)",
            "// ---------- Pipelines",
            HOST,
        ),
        (
            "static uint8_t draw_colors(",
            "static __strong id<MTLRenderPipelineState> g_clr_cache",
            "static uint8_t draw_colors(void) { return feo_gl_fb_active(&fb_host, S.default_draw); }\n",
        ),
        (
            "static const uint8_t g_format_bits",
            "extern int feo_gl_raster_integer(",
            "static GLint framebuffer_component_bits(unsigned component) {\n    return feo_gl_fb_bits(&fb_host, component);\n}\n",
        ),
        (
            "static void fb_init(GLuint name)",
            "GL(glIsFramebuffer,",
            FRAMES,
        ),
        (
            "static int att_same(att_t a, att_t b);",
            "GL(glInvalidateFramebuffer,",
            STATUS,
        ),
        ("GL(glGenRenderbuffers,", "GL(glIsRenderbuffer,", BUFFERS),
        (
            "    (void)target; rb_t *r = S.rb.obj;\n    switch (p)",
            "GLB(glRenderbufferStorage,",
            "    (void)target;\n    if (!feo_gl_rb_query(S.rb.obj, p, g_ctx_es != NULL, v)) RED1(\"glGetRenderbufferParameteriv(%#x) not implemented\", p);\n}\n",
        ),
        (
            "static int att_same(att_t a, att_t b) {",
            "// A framebuffer's colour image:",
            ATTACH,
        ),
        (
            "    fb_t *f = fb_of(fb); uint64_t g = 0;",
            "// glBlitFramebuffer of colour",
            "    uint64_t g = 0;\n    const att_t *a = feo_gl_fb_color(&fb_host, fb, draw, level, slice);\n    return a ? att_tex(a, &g) : nil;\n}\n",
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL framebuffer start {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL framebuffer end {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
