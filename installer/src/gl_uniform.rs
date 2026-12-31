//! Project only the linked program's plain data into Rust. Keep the original
//! guard, GL registrations, object lookup and diagnostic call sites in hle_gl.
use anyhow::{Context, Result};

const REFLECTION: &str = r#"// GL uniform bridge
typedef struct {
    puni_t *u;
    pblk_t *blocks;
    const pbm_t *members;
    const GLenum *types;
    uint8_t *buffers[2];
    uint64_t *generation;
    int linked, nu, nb, nm, size[2];
} feo_gl_uniform_view;

_Static_assert(sizeof(feo_gl_uniform_view) == 80 && __builtin_offsetof(feo_gl_uniform_view, size) == 72, "uniform view ABI");
_Static_assert(sizeof(puni_t) == 104 && __builtin_offsetof(puni_t, loc) == 96 &&
               __builtin_offsetof(puni_t, off) == 52 && __builtin_offsetof(puni_t, unit) == 84, "uniform ABI");
_Static_assert(sizeof(pblk_t) == 64 && __builtin_offsetof(pblk_t, binding) == 60, "uniform block ABI");
_Static_assert(sizeof(pbm_t) == 112 && __builtin_offsetof(pbm_t, count) == 104, "uniform member ABI");
_Static_assert(T_INT == 4 && T_BOOL == 12 && T_MAT4X3 == 21 && T_SAMP2D == 22 && T_OTHER == 29 &&
               sizeof g_tenums == 30 * sizeof(GLenum) && NUBO == 72, "uniform type ABI");

static feo_gl_uniform_view gl_uniform_view(prog_t *p) {
    if (!p) return (feo_gl_uniform_view){0};
    return (feo_gl_uniform_view){p->u, p->blk, p->bm, g_tenums, {p->ub[0], p->ub[1]}, p->ub_gen,
        p->linked, p->nu, p->nblk, p->nbm,
        {p->linked ? p->si[0]->ub_size : 0, p->linked ? p->si[1]->ub_size : 0}};
}

extern GLenum feo_gl_uniform_active(feo_gl_uniform_view, GLuint, GLsizei, GLsizei *, GLint *, GLenum *, GLchar *, int);
extern GLenum feo_gl_uniform_indices(feo_gl_uniform_view, GLsizei, const GLchar *const *, GLuint *);
extern GLenum feo_gl_uniform_properties(feo_gl_uniform_view, GLsizei, const GLuint *, GLenum, GLint *);
extern void feo_gl_uniform_precision(GLenum, GLint *, GLint *);
extern GLint feo_gl_uniform_location(feo_gl_uniform_view, const GLchar *);
extern GLuint feo_gl_uniform_block_index(feo_gl_uniform_view, const GLchar *);
extern GLenum feo_gl_uniform_bind(feo_gl_uniform_view, GLuint, GLuint);
extern GLenum feo_gl_uniform_block_name(feo_gl_uniform_view, GLuint, GLsizei, GLsizei *, GLchar *);
extern GLenum feo_gl_uniform_block_property(feo_gl_uniform_view, GLuint, GLenum, GLint *);

GL(glGetActiveUniform, void, GLuint pr, GLuint index, GLsizei size, GLsizei *len, GLint *count, GLenum *type, GLchar *name) {
    feo_gl_uniform_active(gl_uniform_view(prog_of(pr)), index, size, len, count, type, name, 0);
}
GL(glGetActiveUniformName, void, GLuint pr, GLuint index, GLsizei size, GLsizei *len, GLchar *name) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_uniform_active(gl_uniform_view(prog_of(pr)), index, size, len, NULL, NULL, name, 1);
    if (e) gl_error(e);
}
GL(glGetUniformIndices, void, GLuint pr, GLsizei count, const GLchar *const *names, GLuint *indices) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_uniform_indices(gl_uniform_view(prog_of(pr)), count, names, indices);
    if (e) gl_error(e);
}
GL(glGetActiveUniformsiv, void, GLuint pr, GLsizei n, const GLuint *idx, GLenum pname, GLint *v) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_uniform_properties(gl_uniform_view(prog_of(pr)), n, idx, pname, v);
    if (e == UINT32_MAX || e == GL_INVALID_ENUM) RED1("glGetActiveUniformsiv(%#x) not implemented", pname);
    if (e && e != UINT32_MAX) gl_error(e);
}
GL(glGetShaderPrecisionFormat, void, GLenum stage, GLenum prec, GLint *range, GLint *precision) {
    (void)stage;
    feo_gl_uniform_precision(prec, range, precision);
}
GL(glGetUniformLocation, GLint, GLuint pr, const GLchar *name) {
    return feo_gl_uniform_location(gl_uniform_view(prog_of(pr)), name);
}
GL(glGetUniformBlockIndex, GLuint, GLuint pr, const GLchar *name) {
    if (!SP_CHECK(pr, 1)) return UINT32_MAX;
    return feo_gl_uniform_block_index(gl_uniform_view(prog_of(pr)), name);
}
GL(glUniformBlockBinding, void, GLuint pr, GLuint index, GLuint binding) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_uniform_bind(gl_uniform_view(prog_of(pr)), index, binding);
    if (e) gl_error(e);
}
GL(glGetActiveUniformBlockName, void, GLuint pr, GLuint index, GLsizei size, GLsizei *len, GLchar *name) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_uniform_block_name(gl_uniform_view(prog_of(pr)), index, size, len, name);
    if (e) gl_error(e);
}
GL(glGetActiveUniformBlockiv, void, GLuint pr, GLuint index, GLenum pname, GLint *v) {
    if (!SP_CHECK(pr, 1)) return;
    GLenum e = feo_gl_uniform_block_property(gl_uniform_view(prog_of(pr)), index, pname, v);
    if (e == UINT32_MAX) { RED1("glGetActiveUniformBlockiv(%#x) not implemented", pname); }
    else if (e) gl_error(e);
}
"#;

const WRITE: &str = r#"extern GLenum feo_gl_uniform_write(feo_gl_uniform_view, GLint, GLsizei, const void *, size_t, GLenum, int, size_t, int);
static void uni_write(prog_t *p, GLint loc, GLsizei n, const void *v, int comps, int is_int, int transpose, int cols) {
    feo_gl_uniform_write(gl_uniform_view(p), loc, n, v, comps, is_int ? GL_UNSIGNED_INT : GL_FLOAT, transpose, cols, 0);
}
static void uni_ints(prog_t *p, GLint loc, GLsizei n, const GLint *v, int comps) {
    feo_gl_uniform_write(gl_uniform_view(p), loc, n, v, comps, GL_INT, 0, 0, 0);
}
static void uni_floats(prog_t *p, GLint loc, GLsizei n, const GLfloat *v, int comps) {
    feo_gl_uniform_write(gl_uniform_view(p), loc, n, v, comps, GL_FLOAT, 0, 0, 0);
}
"#;

const DIRECT: &str = r#"static void program_uniform_target(GLuint name, GLint loc, GLsizei count, const void *v, size_t comps, GLenum input) {
    if (!SP_CHECK(name, 1)) return;
    GLenum e = feo_gl_uniform_write(gl_uniform_view(prog_of(name)), loc, count, v, comps, input, 0, 0, 1);
    if (e) gl_error(e);
}
GL(glProgramUniform1i, void, GLuint name, GLint loc, GLint v) {
    program_uniform_target(name, loc, 1, &v, 1, GL_INT);
}
GL(glProgramUniform4fv, void, GLuint name, GLint loc, GLsizei n, const GLfloat *v) {
    program_uniform_target(name, loc, n, v, 4, GL_FLOAT);
}
"#;

const READ: &str = r#"extern void feo_gl_uniform_read(feo_gl_uniform_view, GLint, void *, int);
static void uni_read(GLuint pr, GLint loc, void *out, int as_int) {
    feo_gl_uniform_read(gl_uniform_view(prog_of(pr)), loc, out, as_int);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "// The uniforms in the order",
            "// ARB assembly programs",
            REFLECTION,
        ),
        (
            "// Write count elements from location",
            "GL(glUniform1fv,",
            WRITE,
        ),
        (
            "static prog_t *program_uniform_target(",
            "GL(glProgramUniform4f,",
            DIRECT,
        ),
        (
            "// Values read back from the program's own copy",
            "GL(glGetUniformfv,",
            READ,
        ),
    ] {
        let from = text.find(start).context("Missing GL uniform start")?;
        let to = from + text[from..].find(end).context("Missing GL uniform end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
