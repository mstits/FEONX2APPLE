// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Rust tracks named queries and results, leaving ARC-managed command
//! buffers and observation of Metal visibility passes with the renderer.
use anyhow::{Context, Result};

const QUERIES: &str = r#"static void query_free(gl_query_t *q) { q->passes = nil; q->timestamp = nil; free(q); }
static GLuint query_new(void) { return name_new((void ***)&g_queries, &g_nqueries, &g_capqueries, sizeof(gl_query_t)); }
static void query_reset(gl_query_t *q) { q->passes = [NSMutableArray new]; }
static uint64_t query_stamp(gl_query_t *q) {
    dm_gfx_enter();
    if (g_pend_clear.bits) clears_flush();
    q->timestamp = cb_get();
    uint64_t serial = cb_commit();
    dm_gfx_leave();
    return serial;
}
static int query_wait(gl_query_t *q, double *seconds) {
    if (!q->timestamp) return 0;
    [q->timestamp waitUntilCompleted];
    *seconds = q->timestamp.GPUEndTime;
    q->timestamp = nil;
    return 1;
}
static void query_submit(void) { dm_gfx_enter(); cb_commit(); dm_gfx_leave(); }
static uint64_t query_samples(gl_query_t *q) {
    uint64_t samples = 0;
    @autoreleasepool {
        for (id<MTLBuffer> b in q->passes) samples += *(const uint64_t *)b.contents;
        q->passes = nil;
    }
    return samples;
}
typedef struct {
    void (*destroy)(gl_query_t *), (*end)(void), (*reset)(gl_query_t *);
    uint64_t (*stamp)(gl_query_t *);
    int (*wait)(gl_query_t *, double *);
    void (*submit)(void), (*drain)(void);
    uint64_t (*samples)(gl_query_t *);
    const _Atomic uint64_t *done;
} feo_query_ops;
typedef struct { gl_query_t **slots, **active; const feo_query_ops *ops; uint32_t count; } feo_query_table;
_Static_assert(__builtin_offsetof(gl_query_t, passes) == 24 && sizeof(feo_query_ops) == 72 &&
               sizeof(feo_query_table) == 32 && _Alignof(_Atomic uint64_t) == 8, "GL query ABI");
static feo_query_table query_table(void) {
    static const feo_query_ops ops = {query_free, pass_end, query_reset, query_stamp, query_wait,
                                      query_submit, dm_gl_drain, query_samples, &g_done};
    return (feo_query_table){g_queries, g_active_query, &ops, g_nqueries};
}
extern GLenum feo_gl_query_generate(GLsizei, GLuint *, GLuint (*)(void));
extern GLenum feo_gl_query_delete(feo_query_table, GLsizei, const GLuint *);
extern GLenum feo_gl_query_boundary(feo_query_table, GLenum, GLuint, int);
extern GLenum feo_gl_query_counter(feo_query_table, GLuint, GLenum);
extern GLenum feo_gl_query_get(feo_query_table, uint64_t, GLuint, GLenum, void *, int);
static void query_error(GLenum err, GLenum target, const char *fn) {
    if (err == 1) { RED1("query target %#x: only occlusion queries are implemented", target); }
    else if (err) gl_error_at(err, fn);
}
GL(glGenQueries, void, GLsizei n, GLuint *ids) {
    query_error(feo_gl_query_generate(n, ids, query_new), 0, __func__);
}
GL(glDeleteQueries, void, GLsizei n, const GLuint *ids) {
    query_error(feo_gl_query_delete(query_table(), n, ids), 0, __func__);
}
GLB(glBeginQuery, void, GLenum target, GLuint name) {
    query_error(feo_gl_query_boundary(query_table(), target, name, 1), target, __func__);
}
GLB(glEndQuery, void, GLenum target) {
    query_error(feo_gl_query_boundary(query_table(), target, 0, 0), target, __func__);
}
GLB(glQueryCounter, void, GLuint name, GLenum target) {
    query_error(feo_gl_query_counter(query_table(), name, target), 0, __func__);
}
GLB(glGetQueryObjectuiv, void, GLuint name, GLenum p, GLuint *v) {
    query_error(feo_gl_query_get(query_table(), g_serial, name, p, v, 0), 0, "query_result");
}
GLB(glGetQueryObjecti64v, void, GLuint name, GLenum p, int64_t *v) {
    query_error(feo_gl_query_get(query_table(), g_serial, name, p, v, 1), 0, "query_result");
}
"#;

const STRINGS: &str = r#"extern int feo_gl_query_count(void);
extern const char *feo_gl_query_extension(GLenum, GLuint);
extern const char *feo_gl_query_string(GLenum, const char *, const char *);
#define NEXTS feo_gl_query_count()
GL(glGetString, const char *, GLenum n) {
    const char *s = feo_gl_query_string(n, g_ctx_es ? g_ctx_es->version : NULL, g_ctx_es ? g_ctx_es->glsl : NULL);
    if (!s) gl_error(GL_INVALID_ENUM);
    else if (!*s) RED1("glGetString(%#x) not implemented", n);
    return s;
}
GL(glGetStringi, const char *, GLenum n, GLuint i) { return feo_gl_query_extension(n, i); }
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (begin, end, adapter) in [
        (
            "// These three occlusion targets",
            "// Debug output and labels",
            QUERIES,
        ),
        (
            "// Nintendo's GLEW loads",
            "GL(glMaxShaderCompilerThreadsARB,",
            STRINGS,
        ),
    ] {
        let a = text
            .find(begin)
            .with_context(|| format!("Missing GL query anchor {begin}"))?;
        let b = a + text[a..]
            .find(end)
            .with_context(|| format!("Missing GL query anchor {end}"))?;
        text.replace_range(a..b, adapter);
    }
    Ok(())
}
