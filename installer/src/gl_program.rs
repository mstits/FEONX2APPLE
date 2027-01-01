//! Run after the pinned GL transfer, shader, and uniform adapters. Objective-C
//! retains the Metal functions and encoders, owns GL names, and clears linked
//! storage. Rust reads plain shader records and populates the linked tables.
use anyhow::{Context, Result};

const SOURCE: &str = r#"// GL program bridge
typedef void *(*feo_gl_program_alloc)(size_t);
typedef struct {
    const shinfo *stages[2];
    puni_t *u;
    pblk_t *blocks;
    pbm_t *members;
    abind_t *bindings;
    int8_t *map;
    const char *log;
    int nu, nb, nm, nbind, linked, validated, deleted;
    GLuint attached[3];
} feo_gl_program_view;
_Static_assert(sizeof(abind_t) == 16 && __builtin_offsetof(abind_t, index) == 8, "GL attribute binding ABI");
_Static_assert(sizeof(feo_gl_program_view) == 104 && __builtin_offsetof(feo_gl_program_view, nu) == 64 &&
               __builtin_offsetof(feo_gl_program_view, attached) == 92, "GL program view ABI");
static feo_gl_program_view gl_program_view(prog_t *p) {
    return (feo_gl_program_view){{p->si[0], p->si[1]}, p->u, p->blk, p->bm, p->bind, p->amap,
        p->validation_log, p->nu, p->nblk, p->nbm, p->nbind, p->linked, p->validated, p->deleted,
        {p->vs, p->fs, p->other}};
}
extern char *feo_gl_program_source(GLsizei, const GLchar *const *, const GLint *, size_t *, feo_gl_program_alloc);
extern GLenum feo_gl_program_text(const char *, GLsizei, GLsizei *, GLchar *);
extern int feo_gl_program_shader_query(GLenum, size_t, int, int, int, GLenum, GLint *);
static int gl_program_encoder(void *context, size_t st, int slot) {
    prog_t *p = context;
    p->ae[st] = [p->fn[st] newArgumentEncoderWithBufferIndex:slot];
    return p->ae[st].encodedLength && p->ae[st].alignment <= 256;
}
extern int feo_gl_program_build(feo_gl_program_view *, uint8_t **, void *, int (*)(void *, size_t, int), feo_gl_program_alloc, const char **);
extern GLenum feo_gl_program_bind(abind_t **, int *, int *, GLuint, const GLchar *);
extern const char *feo_gl_program_validate(feo_gl_program_view);
extern int feo_gl_program_query(feo_gl_program_view, int, GLenum, GLint *);
extern GLint feo_gl_program_location(feo_gl_program_view, const GLchar *);
extern GLenum feo_gl_program_attribute(feo_gl_program_view, GLuint, GLsizei, GLsizei *, GLint *, GLenum *, GLchar *, const GLenum *);

GL(glShaderSource, void, GLuint sh, GLsizei count, const GLchar *const *str, const GLint *len) {
    if (!SP_CHECK(sh, 0)) return;
    if (count < 0) { gl_error(GL_INVALID_VALUE); return; }
    shader_t *s = shader_of(sh);
    char *data = feo_gl_program_source(count, str, len, &s->len, zalloc);
    if (!data) { gl_error(GL_OUT_OF_MEMORY); return; }
    free(s->src); s->src = data; s->compiled = 0;
}
"#;

const SHADER: &str = r#"GL(glGetShaderiv, void, GLuint sh, GLenum p, GLint *v) {
    if (!SP_CHECK(sh, 0)) { *v = 0; return; }
    shader_t *s = shader_of(sh);
    if (!feo_gl_program_shader_query(s->type, s->len, s->compiled, s->deleted, g_capture_compiler != NULL, p, v))
        RED1("glGetShaderiv(%#x) not implemented", p);
}
GL(glGetShaderInfoLog, void, GLuint sh, GLsizei size, GLsizei *len, GLchar *log) {
    (void)sh;
    feo_gl_program_text(NULL, size > 0 ? size : 0, len, log);
}
GL(glGetShaderSource, void, GLuint sh, GLsizei size, GLsizei *len, GLchar *src) {
    if (!SP_CHECK(sh, 0)) return;
    GLenum e = feo_gl_program_text(shader_of(sh)->src, size, len, src);
    if (e) gl_error(e);
}
"#;

const LINK: &str = r#"    feo_gl_program_view view = gl_program_view(p);
    const char *reason = NULL;
    int result = feo_gl_program_build(&view, p->ub, p, gl_program_encoder, zalloc, &reason);
    p->u = view.u; p->nu = view.nu; p->blk = view.blocks; p->nblk = view.nb; p->bm = view.members; p->nbm = view.nm;
    if (result == 1) { RED1("shader %s: invalid argument buffer layout", reason); return; }
    if (result == 2) { RED1("shader %s: invalid uniform buffer size", reason); return; }
    if (result == 3) { RED1("uniform block %s: conflicting bindings across stages", reason); return; }
"#;

const PROGRAM: &str = r#"GL(glBindAttribLocation, void, GLuint pr, GLuint index, const GLchar *name) {
    if (!SP_CHECK(pr, 1)) return;
    prog_t *p = prog_of(pr);
    GLenum e = feo_gl_program_bind(&p->bind, &p->nbind, &p->capbind, index, name);
    if (e) gl_error(e);
}
GL(glValidateProgram, void, GLuint pr) {
    if (!SP_CHECK(pr, 1)) return;
    prog_t *p = prog_of(pr);
    const char *why = feo_gl_program_validate(gl_program_view(p));
    p->validated = !why;
    strlcpy(p->validation_log, why ? why : "", sizeof p->validation_log);
}
GL(glGetProgramiv, void, GLuint pr, GLenum p, GLint *v) {
    if (!SP_CHECK(pr, 1)) { *v = 0; return; }
    if (!feo_gl_program_query(gl_program_view(prog_of(pr)), g_capture_compiler != NULL, p, v))
        RED1("glGetProgramiv(%#x) not implemented", p);
}
"#;

const ATTR: &str = r#"GL(glGetAttribLocation, GLint, GLuint pr, const GLchar *name) {
    if (!SP_CHECK(pr, 1)) return -1;
    return feo_gl_program_location(gl_program_view(prog_of(pr)), name);
}
GL(glGetActiveAttrib, void, GLuint pr, GLuint index, GLsizei size, GLsizei *len, GLint *count, GLenum *type, GLchar *name) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_program_attribute(gl_program_view(prog_of(pr)), index, size, len, count, type, name, g_tenums);
    if (e) gl_error(e);
}
GL(glGetProgramInfoLog, void, GLuint pr, GLsizei size, GLsizei *len, GLchar *log) {
    if (len) *len = 0;
    prog_t *p = prog_of(pr); if (!p) { (void)SP_CHECK(pr, 1); return; }
    GLenum e = feo_gl_program_text(p->validation_log, size, len, log);
    if (e) gl_error(e);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("GL(glShaderSource,", "// OpenGL ES 2.0 §2.10.2", SOURCE),
        ("GL(glGetShaderiv,", "static void shader_free(", SHADER),
        (
            "    int cap = p->si[0]->nu + p->si[0]->nt",
            "    p->serial = ++serials;",
            LINK,
        ),
        (
            "GL(glBindAttribLocation,",
            "static void prog_free(",
            PROGRAM,
        ),
        ("GL(glGetAttribLocation,", "// GL uniform bridge", ATTR),
    ] {
        let from = text.find(start).context("Missing GL program start")?;
        let to = from + text[from..].find(end).context("Missing GL program end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
