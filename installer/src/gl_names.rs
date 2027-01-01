//! Replace the pinned name tables and GL entry logic after the buffer adapter.
//! The GL stack guards and ARC destruction callbacks stay in the renderer.
use anyhow::{Context, Result};

const NAMES: &str = r#"extern uint32_t feo_gl_names_new(void ***, uint32_t *, uint32_t *, size_t);
extern void *feo_gl_names_at(void ***, uint32_t *, uint32_t *, uint32_t, size_t);
static uint32_t name_new(void ***tab, uint32_t *n, uint32_t *cap, size_t sz) {
    uint32_t name = feo_gl_names_new(tab, n, cap, sz);
    if (!name) die("[gl] out of memory %zu", sz);
    return name;
}
static void *name_at(void ***tab, uint32_t *n, uint32_t *cap, uint32_t k, size_t sz) {
    void *obj = feo_gl_names_at(tab, n, cap, k, sz);
    if (!obj) die("[gl] out of memory %zu", sz);
    return obj;
}

"#;

const SLOT: &str = r#"extern void feo_gl_names_replace(buf_bind_t *, GLuint, buf_t *, void (*)(buf_t *));
static void buf_bind_set(buf_bind_t *slot, GLuint name, buf_t *obj) {
    feo_gl_names_replace(slot, name, obj, buf_free);
}

"#;

const RELEASE: &str = r#"extern void feo_gl_names_release_array(vao_t *, void (*)(buf_t *));
static void vao_release_buffers(vao_t *v) { feo_gl_names_release_array(v, buf_free); }
"#;

const BIND: &str = r#"typedef struct {
    gl_state *state;
    buf_t ***buffers; uint32_t *nb, *cb;
    vao_t ***arrays; uint32_t *nv, *cv;
    vao_t *zero;
    const void *texture_objects;
    size_t unit_stride, buffer_field;
    void (*detach)(tex_t *, buf_t *);
    void (*destroy)(buf_t *);
    void (*error)(GLenum, const char *, GLenum, GLsizeiptr);
    int (*transfer)(buf_t *, uint32_t, GLintptr, GLsizeiptr, GLbitfield, const void *, const char *, GLenum);
} feo_names;
_Static_assert(sizeof(feo_names) == 120 && NUNITS == 96 && sizeof(vao_t) == 728 &&
               __builtin_offsetof(vao_t, ebo) == 704 && __builtin_offsetof(buf_t, refs) == 56, "GL names ABI");
static void names_error(GLenum e, const char *fn, GLenum tag, GLsizeiptr size) {
    switch (e) {
        case 0: return;
        case 1: RED1("glBindBuffer target %#x not implemented", tag); return;
        case 2: RED1("%s target %#x not implemented", fn, tag); return;
        case 3: RED1("glGetBufferParameteriv(%#x) not implemented", tag); return;
        case 4: RED1("glBufferData with no buffer bound to %#x", tag); return;
        case 5: RED1("glBufferStorage(%#x, %ld) with no buffer bound", tag, (long)size); return;
        default: gl_error_at(e, fn); return;
    }
}
static int buf_run(buf_t *, uint32_t, GLintptr, GLsizeiptr, GLbitfield, const void *, const char *, GLenum);
static const feo_names names = {
    &S, &g_bufs, &g_nbufs, &g_capbufs, &g_vaos, &g_nvaos, &g_capvaos, &g_vao0,
    &S.units[0].tbuf.obj, sizeof(S.units[0]), __builtin_offsetof(tex_t, buffer),
    texture_buffer_attach, buf_free, names_error, buf_run
};
enum { FEO_BUFFER, FEO_CREATED_BUFFER, FEO_VERTEX_ARRAY };
extern GLenum feo_gl_names_generate(const feo_names *, uint32_t, GLsizei, GLuint *);
extern void feo_gl_names_delete(const feo_names *, uint32_t, GLsizei, const GLuint *);
extern uint32_t feo_gl_names_is(const feo_names *, uint32_t, GLuint);
extern GLenum feo_gl_names_bind(const feo_names *, GLenum, GLuint);
extern GLenum feo_gl_names_range(const feo_names *, GLenum, GLuint, GLuint, GLintptr, GLsizeiptr);
extern buf_t *feo_gl_names_bound(const feo_names *, GLenum);
extern GLenum feo_gl_names_query(const buf_t *, GLenum, void *, int);
extern void feo_gl_names_array(const feo_names *, GLuint);
extern void feo_gl_names_enable(const feo_names *, GLuint, GLuint, uint8_t);
#define GL_NAME_RESULT(expr, tag) names_error((expr), __func__, (tag), 0)
static buf_t *bound_buf(GLenum target) { return feo_gl_names_bound(&names, target); }
GL(glGenBuffers, void, GLsizei n, GLuint *out) { GL_NAME_RESULT(feo_gl_names_generate(&names, FEO_BUFFER, n, out), 0); }
GL(glCreateBuffers, void, GLsizei n, GLuint *out) { GL_NAME_RESULT(feo_gl_names_generate(&names, FEO_CREATED_BUFFER, n, out), 0); }
GL(glDeleteBuffers, void, GLsizei n, const GLuint *b) { feo_gl_names_delete(&names, FEO_BUFFER, n, b); }
GL(glIsBuffer, uint32_t, GLuint b) { return feo_gl_names_is(&names, FEO_BUFFER, b); }
GL(glBindBuffer, void, GLenum target, GLuint b) { GL_NAME_RESULT(feo_gl_names_bind(&names, target, b), target); }
GL(glBindBufferRange, void, GLenum t, GLuint i, GLuint b, GLintptr off, GLsizeiptr len) {
    GL_NAME_RESULT(feo_gl_names_range(&names, t, i, b, off, len), t);
}
GL(glBindBufferBase, void, GLenum t, GLuint i, GLuint b) { GL_NAME_RESULT(feo_gl_names_range(&names, t, i, b, 0, 0), t); }
GL(glGetBufferParameteriv, void, GLenum t, GLenum p, GLint *v) { GL_NAME_RESULT(feo_gl_names_query(bound_buf(t), p, v, 0), p); }
GL(glGetBufferPointerv, void, GLenum t, GLenum p, void **v) { GL_NAME_RESULT(feo_gl_names_query(bound_buf(t), p, v, 1), p); }
"#;

const IO: &str = r#"static int buf_wait_gpu(buf_t *b, const char *fn, GLenum target, GLintptr off, GLsizeiptr len) {
    return buf_run(b, FEO_BUF_WAIT, off, len, 0, NULL, fn, target);
}
enum { FEO_BUF_MAP_ALL = 6, FEO_BUF_NAMED = 16 };
extern void *feo_gl_names_io(const feo_names *, uint32_t, GLuint, GLintptr, GLsizeiptr, GLbitfield, const void *, const char *);
extern GLenum feo_gl_names_unmap(const feo_names *, GLuint, int, int);
#define GL_BUFFER_IO(op, tag, off, len, flags, data) feo_gl_names_io(&names, op, tag, off, len, flags, data, __func__)
GLB(glBufferData, void, GLenum t, GLsizeiptr n, const void *p, GLenum u) { GL_BUFFER_IO(FEO_BUF_DATA, t, 0, n, u, p); }
GLB(glNamedBufferData, void, GLuint b, GLsizeiptr n, const void *p, GLenum u) { GL_BUFFER_IO(FEO_BUF_NAMED | FEO_BUF_DATA, b, 0, n, u, p); }
GLB(glBufferStorage, void, GLenum t, GLsizeiptr n, const void *p, GLbitfield f) { GL_BUFFER_IO(FEO_BUF_STORAGE, t, 0, n, f, p); }
GLB(glNamedBufferStorage, void, GLuint b, GLsizeiptr n, const void *p, GLbitfield f) { GL_BUFFER_IO(FEO_BUF_NAMED | FEO_BUF_STORAGE, b, 0, n, f, p); }
GLB(glBufferSubData, void, GLenum t, GLintptr off, GLsizeiptr n, const void *p) { GL_BUFFER_IO(FEO_BUF_SUB_DATA, t, off, n, 0, p); }
GLB(glNamedBufferSubData, void, GLuint b, GLintptr off, GLsizeiptr n, const void *p) { GL_BUFFER_IO(FEO_BUF_NAMED | FEO_BUF_SUB_DATA, b, off, n, 0, p); }
GLB(glGetBufferSubData, void, GLenum t, GLintptr off, GLsizeiptr n, void *p) { GL_BUFFER_IO(FEO_BUF_READ, t, off, n, 0, p); }
GLB(glMapBuffer, void *, GLenum t, GLenum a) { return GL_BUFFER_IO(FEO_BUF_MAP_ALL, t, 0, 0, a, NULL); }
GLB(glMapNamedBuffer, void *, GLuint b, GLenum a) { return GL_BUFFER_IO(FEO_BUF_NAMED | FEO_BUF_MAP_ALL, b, 0, 0, a, NULL); }
GLB(glMapBufferRange, void *, GLenum t, GLintptr off, GLsizeiptr n, GLbitfield a) { return GL_BUFFER_IO(FEO_BUF_MAP, t, off, n, a, NULL); }
GLB(glMapNamedBufferRange, void *, GLuint b, GLintptr off, GLsizeiptr n, GLbitfield a) { return GL_BUFFER_IO(FEO_BUF_NAMED | FEO_BUF_MAP, b, off, n, a, NULL); }
#undef GL_BUFFER_IO
GL(glUnmapBuffer, uint32_t, GLenum t) { return !feo_gl_names_unmap(&names, t, 0, 0); }
GL(glUnmapNamedBuffer, uint32_t, GLuint b) {
    GLenum e = feo_gl_names_unmap(&names, b, 1, 0);
    if (e) gl_error(e);
    return !e;
}
GL(glFlushMappedBufferRange, void, GLenum target, GLintptr off, GLsizeiptr len) { (void)target; (void)off; (void)len; }
GL(glFlushMappedNamedBufferRange, void, GLuint b, GLintptr off, GLsizeiptr len) {
    (void)off; (void)len;
    GL_NAME_RESULT(feo_gl_names_unmap(&names, b, 1, 1), b);
}

"#;

const ARRAYS: &str = r#"GL(glGenVertexArrays, void, GLsizei n, GLuint *out) { GL_NAME_RESULT(feo_gl_names_generate(&names, FEO_VERTEX_ARRAY, n, out), 0); }
GL(glDeleteVertexArrays, void, GLsizei n, const GLuint *v) { feo_gl_names_delete(&names, FEO_VERTEX_ARRAY, n, v); }
GL(glBindVertexArray, void, GLuint v) { feo_gl_names_array(&names, v); }
GL(glIsVertexArray, uint32_t, GLuint v) { return feo_gl_names_is(&names, FEO_VERTEX_ARRAY, v); }
GL(glEnableVertexAttribArray, void, GLuint i) { feo_gl_names_enable(&names, S.vao, i, 1); }
GL(glDisableVertexAttribArray, void, GLuint i) { feo_gl_names_enable(&names, S.vao, i, 0); }
GL(glEnableVertexArrayAttrib, void, GLuint vao, GLuint i) { feo_gl_names_enable(&names, vao, i, 1); }
#undef GL_NAME_RESULT
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "static uint32_t name_new(",
            "// use: serial of the last command buffer",
            NAMES,
        ),
        (
            "static void buf_bind_set(",
            "// The sampling parameters",
            SLOT,
        ),
        ("static void vao_release_buffers(", "NAMES(vao_t,", RELEASE),
        ("static void buf_gen(", "_Static_assert(sizeof(buf_t)", ""),
        (
            "extern buf_bind_t *feo_gl_buffer_slot(",
            "static int sync_wait(",
            BIND,
        ),
        ("static void buf_data(", "// ---------- Sync objects", IO),
        (
            "GL(glGenVertexArrays,",
            "extern void feo_gl_draw_format(",
            ARRAYS,
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing GL names anchor {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing GL names anchor {end}"))?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
