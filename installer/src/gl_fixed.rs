//! Applied within the digest-checked GL adapter. Keep the guest ABI, EGL
//! context ownership, shared VAO bindings and Metal object lifetime in hle_gl.
use anyhow::{Context, Result};

const INIT: &str = r#"typedef __typeof__(F) feo_fixed;
_Static_assert(sizeof(ff_stack) == 2052 && sizeof(feo_fixed) == 20720 &&
    __builtin_offsetof(feo_fixed, mode) == 20520 && __builtin_offsetof(feo_fixed, tex2d) == 20544 &&
    __builtin_offsetof(feo_fixed, envc) == 20580 && __builtin_offsetof(feo_fixed, afunc) == 20712,
    "GL fixed state ABI");
extern void feo_gl_fixed_init(feo_fixed *);
static void ff_init(feo_fixed *f) { feo_gl_fixed_init(f); }
"#;

const BIND: &str = r#"typedef struct {
    int fmt; uint32_t w, h, defined; int slevels, made, levels, maxlv, minf;
} feo_fixed_image;
_Static_assert(sizeof(feo_fixed_image) == 36 && sizeof(ff_vu) == 144 && sizeof(ff_fu) == 48 &&
    MAXLV == 16 && F_L8 == 5 && F_A8 == 6 && F_BC1_RGB == 21, "GL fixed texture and shader ABI");
extern int feo_gl_fixed_complete(feo_fixed_image);
extern void feo_gl_fixed_bind(const feo_fixed *, float, int, GLint, ff_vu *, ff_fu *);

static int ff_texture_complete(const tex_t *t, GLint minf) {
    return t && feo_gl_fixed_complete((feo_fixed_image){t->fmt, t->w, t->h, (uint32_t)t->defined,
        t->slevels, t->made, t->levels, t->maxlv, minf});
}
static void ff_bind(void) {
    id<MTLRenderCommandEncoder> e = g_enc;
    id<MTLTexture> texture = g_tex0;
    id<MTLSamplerState> sampler = g_samp0;
    tex_t *t = S.units[0].t2d.obj;
    so_t *so = S.units[0].samp.obj;
    int textured = (F.tex2d & 1) && t && ff_texture_complete(t, so ? so->sp.minf : t->sp.minf) && t->tex;
    ff_vu v; ff_fu f;
    feo_gl_fixed_bind(&F, S.psize, textured ? t->fmt : -1, textured ? t->ifmt : 0, &v, &f);
    if (textured) { texture = t->tex; sampler = tex_sampler(t, so); t->use = g_serial; }
    if (F.tex2d & ~1u) RED1("GL_TEXTURE_2D enabled on texture unit %d: the fixed pipeline textures from unit 0 only", __builtin_ctz(F.tex2d & ~1u));
"#;

const CALLS: &str = r#"typedef struct { int index; uint32_t norm; int bgra, doubles; } feo_fixed_pointer;
_Static_assert(sizeof(feo_fixed_pointer) == 16, "GL fixed pointer ABI");
extern feo_fixed_pointer feo_gl_fixed_pointer(const feo_fixed *, GLenum, GLint, GLenum, GLsizei);
extern int feo_gl_fixed_client(feo_fixed *, GLenum);
extern int feo_gl_fixed_array(const feo_fixed *, GLenum);
extern void feo_gl_fixed_color(feo_fixed *, const GLfloat *);
extern void feo_gl_fixed_color_bytes(feo_fixed *, uint32_t, uint32_t, uint32_t, uint32_t);
extern int feo_gl_fixed_mode(feo_fixed *, GLenum);
extern int feo_gl_fixed_matrix(feo_fixed *, int, unsigned, const GLfloat *);
extern int feo_gl_fixed_projection(feo_fixed *, int, int, double, double, double, double, double, double);
extern int feo_gl_fixed_env(feo_fixed *, int, GLenum, GLenum, int, GLenum, const void *);
extern int feo_gl_fixed_alpha(feo_fixed *, GLenum, GLfloat);

static void ff_pointer(GLenum array, GLint size, GLenum type, GLsizei stride, const void *ptr, const char *fn) {
    feo_fixed_pointer p = feo_gl_fixed_pointer(&F, array, size, type, stride);
    if (p.index == -1) { RED1("glTexCoordPointer for texture unit %d", F.client_unit); return; }
    if (p.index < 0) { gl_error_at(GL_INVALID_VALUE, fn); return; }
    if (p.bgra) RED1("%s with GL_BGRA components: read as RGBA", fn);
    if (p.doubles) RED1("%s of doubles: Metal reads no double vertex attribute", fn);
    va_pointer(p.index, size, type, p.norm, stride, ptr);
}
GL(glVertexPointer, void, GLint size, GLenum type, GLsizei stride, const void *ptr) { ff_pointer(GL_VERTEX_ARRAY, size, type, stride, ptr, __func__); }
GL(glColorPointer, void, GLint size, GLenum type, GLsizei stride, const void *ptr) { ff_pointer(GL_COLOR_ARRAY, size, type, stride, ptr, __func__); }
GL(glNormalPointer, void, GLenum type, GLsizei stride, const void *ptr) { ff_pointer(GL_NORMAL_ARRAY, 3, type, stride, ptr, __func__); }
GL(glTexCoordPointer, void, GLint size, GLenum type, GLsizei stride, const void *ptr) { ff_pointer(GL_TEXTURE_COORD_ARRAY, size, type, stride, ptr, __func__); }
GL(glClientActiveTexture, void, GLenum u) { int rc = feo_gl_fixed_client(&F, u); if (rc) gl_error(rc); }
static void client_state(GLenum a, int on) {
    int i = feo_gl_fixed_array(&F, a);
    if (i < 0) { RED1("gl%sClientState(%#x) not implemented", on ? "Enable" : "Disable", a); return; }
    cur_vao()->a[i].on = (uint8_t)on;
}
GL(glEnableClientState, void, GLenum a) { client_state(a, 1); }
GL(glDisableClientState, void, GLenum a) { client_state(a, 0); }
GL(glColor4f, void, GLfloat r, GLfloat g, GLfloat b, GLfloat a) { feo_gl_fixed_color(&F, (GLfloat[]){r, g, b, a}); }
GL(glColor3f, void, GLfloat r, GLfloat g, GLfloat b) { feo_gl_fixed_color(&F, (GLfloat[]){r, g, b, 1}); }
GL(glColor4fv, void, const GLfloat *v) { feo_gl_fixed_color(&F, v); }
GL(glColor4ub, void, uint32_t r, uint32_t g, uint32_t b, uint32_t a) { feo_gl_fixed_color_bytes(&F, r, g, b, a); }

enum { FF_IDENTITY, FF_LOAD, FF_MULTIPLY, FF_PUSH, FF_POP, FF_ROTATE, FF_TRANSLATE, FF_SCALE };
static void ff_result(int rc, const char *fn) {
    if (rc < 0) { RED1("fixed-function texture matrix on unsupported unit %d", S.unit); }
    else if (rc) gl_error_at(rc, fn);
}
static void ff_matrix_op(unsigned op, const GLfloat *v, const char *fn) {
    ff_result(feo_gl_fixed_matrix(&F, S.unit, op, v), fn);
}
GL(glMatrixMode, void, GLenum m) { int rc = feo_gl_fixed_mode(&F, m); if (rc) gl_error(rc); }
GL(glLoadIdentity, void, void) { ff_matrix_op(FF_IDENTITY, NULL, __func__); }
GL(glLoadMatrixf, void, const GLfloat *m) { ff_matrix_op(FF_LOAD, m, __func__); }
GL(glMultMatrixf, void, const GLfloat *m) { ff_matrix_op(FF_MULTIPLY, m, __func__); }
GL(glPushMatrix, void, void) { ff_matrix_op(FF_PUSH, NULL, __func__); }
GL(glPopMatrix, void, void) { ff_matrix_op(FF_POP, NULL, __func__); }
GL(glRotatef, void, GLfloat a, GLfloat x, GLfloat y, GLfloat z) { ff_matrix_op(FF_ROTATE, (GLfloat[]){a, x, y, z}, __func__); }
GL(glTranslatef, void, GLfloat x, GLfloat y, GLfloat z) { ff_matrix_op(FF_TRANSLATE, (GLfloat[]){x, y, z}, __func__); }
GL(glScalef, void, GLfloat x, GLfloat y, GLfloat z) { ff_matrix_op(FF_SCALE, (GLfloat[]){x, y, z}, __func__); }
GL(glOrtho, void, GLdouble l, GLdouble r, GLdouble b, GLdouble t, GLdouble n, GLdouble f) {
    ff_result(feo_gl_fixed_projection(&F, S.unit, 0, l, r, b, t, n, f), "m_ortho");
}
GL(glOrthof, void, GLfloat l, GLfloat r, GLfloat b, GLfloat t, GLfloat n, GLfloat f) {
    ff_result(feo_gl_fixed_projection(&F, S.unit, 0, l, r, b, t, n, f), "m_ortho");
}
GL(glFrustum, void, GLdouble l, GLdouble r, GLdouble b, GLdouble t, GLdouble n, GLdouble f) {
    ff_result(feo_gl_fixed_projection(&F, S.unit, 1, l, r, b, t, n, f), __func__);
}

static void ff_env(GLenum target, GLenum pname, int vector, GLenum type, const void *data) {
    int rc = feo_gl_fixed_env(&F, S.unit, target, pname, vector, type, data);
    if (rc == -1) { RED1("glTexEnv on texture unit %d", S.unit); }
    else if (rc == -2) { RED1("GL_COMBINE is not implemented"); }
    else if (rc == -3) gl_error_at(GL_INVALID_ENUM, "tex_env_mode");
    else if (rc) gl_error_at(rc, "tex_env_params");
}
GL(glTexEnvf, void, GLenum t, GLenum p, GLfloat v) { ff_env(t, p, 0, GL_FLOAT, &v); }
GL(glTexEnvi, void, GLenum t, GLenum p, GLint v) { ff_env(t, p, 0, GL_INT, &v); }
GL(glTexEnvfv, void, GLenum t, GLenum p, const GLfloat *v) { ff_env(t, p, 1, GL_FLOAT, v); }
GL(glTexEnviv, void, GLenum t, GLenum p, const GLint *v) { ff_env(t, p, 1, GL_INT, v); }
GL(glAlphaFunc, void, GLenum f, GLfloat ref) { int rc = feo_gl_fixed_alpha(&F, f, ref); if (rc) gl_error(rc); }

"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("static void m_ident(", "// The layer's program:", INIT),
        (
            "static int ff_texture_complete(",
            "    [e setVertexBytes:&v length:sizeof v atIndex:0];",
            BIND,
        ),
        (
            "// An array of the fixed pipeline:",
            "// ---------- Textures",
            CALLS,
        ),
    ] {
        let from = text
            .find(start)
            .context("Missing GL fixed-function start")?;
        let to = from
            + text[from..]
                .find(end)
                .context("Missing GL fixed-function end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
