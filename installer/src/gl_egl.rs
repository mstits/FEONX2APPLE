// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! EGL keeps its GL dispatch stubs, thread keys and Metal resource callbacks.
//! The Rust module owns configuration, lookup, validation and binding policy.
use anyhow::{Context, Result};

const CONFIG: &str = r#"static __thread EGLint t_egl_error = 0x3000;
static __thread EGLenum t_egl_api;
_Static_assert(WIN_COLOR_BITS == 8 && WIN_DEPTH_BITS == 24 && WIN_STENCIL_BITS == 8, "EGL config formats");
extern EGLBoolean feo_gl_egl_api(EGLenum, EGLenum *, EGLint *);
extern EGLBoolean feo_gl_egl_choose(EGLenum, const EGLint *, EGLConfig *, EGLint, EGLint *);
extern EGLBoolean feo_gl_egl_configs(EGLConfig *, EGLint, EGLint *, EGLint *);
extern int feo_gl_egl_config(EGLConfig, EGLint, EGLint *);
extern const char *feo_gl_egl_string(EGLint);
EGL(eglBindAPI, EGLBoolean, EGLenum api) { return feo_gl_egl_api(api, &t_egl_api, &t_egl_error); }
EGL(eglChooseConfig, EGLBoolean, EGLDisplay d, const EGLint *attr, EGLConfig *cfg, EGLint n, EGLint *num) {
    (void)d;
    return feo_gl_egl_choose(t_egl_api, attr, cfg, n, num);
}
EGL(eglGetConfigs, EGLBoolean, EGLDisplay d, EGLConfig *cfg, EGLint n, EGLint *num) {
    (void)d;
    return feo_gl_egl_configs(cfg, n, num, &t_egl_error);
}
EGL(eglGetConfigAttrib, EGLBoolean, EGLDisplay d, EGLConfig cfg, EGLint attr, EGLint *v) {
    (void)d;
    if (!feo_gl_egl_config(cfg, attr, v)) RED1("eglGetConfigAttrib(%#x) not implemented (0)", attr);
    return EGL_TRUE;
}
EGL(eglQueryString, const char *, EGLDisplay d, EGLint name) { (void)d; return feo_gl_egl_string(name); }
"#;

const BINDING: &str = r#"typedef struct {
    gl_context **contexts;
    egl_surface **surfaces;
    __typeof__(t_cur) *current;
    uintptr_t *next_handle, *next_surface;
    EGLint *error;
    EGLenum api;
    int made;
    uint32_t width, height;
} feo_egl_state;
typedef struct {
    int key_ok;
    pthread_t owner;
    gl_context *loaded, *fallback;
    GLint *viewport, *scissor;
    int (*set_thread)(gl_context *);
    void (*activate)(gl_context *);
    void (*flush)(void);
    void (*destroy)(gl_context *);
} feo_egl_binding;
_Static_assert(sizeof(gl_es_version) == 24 && sizeof(egl_surface) == 40 &&
               __builtin_offsetof(egl_surface, next) == 32 && sizeof(t_cur) == 32, "EGL surface ABI");
_Static_assert(__builtin_offsetof(gl_context, owner) == 48 && __builtin_offsetof(gl_context, next) == 64 &&
               __builtin_offsetof(gl_context, g_fbs) == 72, "EGL context prefix");
_Static_assert(sizeof(feo_egl_state) == 64 && sizeof(feo_egl_binding) == 80 &&
               __builtin_offsetof(feo_egl_binding, set_thread) == 48, "EGL binding ABI");
static feo_egl_state egl_state(void) {
    return (feo_egl_state){&g_contexts, &g_surfaces, &t_cur, &g_next_handle, &g_next_surface,
                            &t_egl_error, t_egl_api, g_win.made, g_win.w, g_win.h};
}
static int egl_set_thread(gl_context *c) { return pthread_setspecific(g_cur_key, c); }
static feo_egl_binding egl_binding(void) {
    return (feo_egl_binding){g_cur_key_ok, pthread_self(), g_loaded_context, &g_default_context,
                              S.vp, S.sc, egl_set_thread, context_activate, context_flush, context_free};
}
static gl_context *egl_allocate(gl_context *parent, int major, int minor, int fixed, const gl_es_version *es) {
    gl_context *c = zalloc(sizeof *c);
    c->share = parent ? parent->share : zalloc(sizeof *c->share);
    c->share->users++;
    c->state = (gl_state)GL_STATE_DEFAULT;
    if (fixed) ff_init(&c->fixed);
    GLOG("EGL context: OpenGL%s %d.%d%s%s", es ? " ES" : "", major, minor, fixed ? " (with fixed function)" : "", parent ? ", shared" : "");
    return c;
}
extern void feo_gl_egl_release(feo_egl_state, feo_egl_binding, gl_context *);
extern EGLBoolean feo_gl_egl_make(feo_egl_state, feo_egl_binding, EGLDisplay, EGLSurface, EGLSurface, EGLContext);
extern EGLContext feo_gl_egl_context(feo_egl_state, EGLConfig, EGLContext, const EGLint *, const gl_es_version *, size_t, __typeof__(&egl_allocate));
extern EGLBoolean feo_gl_egl_destroy_context(feo_egl_state, EGLContext, __typeof__(&context_free));
extern EGLSurface feo_gl_egl_surface(feo_egl_state, int, EGLConfig, const EGLint *, int, int, __typeof__(&zalloc));
extern EGLBoolean feo_gl_egl_query(feo_egl_state, EGLSurface, EGLint, EGLint *);
extern EGLBoolean feo_gl_egl_destroy_surface(feo_egl_state, EGLSurface);
"#;

const CREATE: &str = r#"EGL(eglDestroyContext, EGLBoolean, EGLDisplay d, EGLContext handle) {
    (void)d;
    return feo_gl_egl_destroy_context(egl_state(), handle, context_free);
}
EGL(eglCreatePbufferSurface, EGLSurface, EGLDisplay d, EGLConfig cfg, const EGLint *attr) {
    (void)d;
    EGLSurface s = feo_gl_egl_surface(egl_state(), EGL_SURF_PBUFFER, cfg, attr, 0, 0, zalloc);
    if (s) RED1("eglCreatePbufferSurface: drawing into it is not implemented");
    return s;
}
EGL(eglCreateContext, EGLContext, EGLDisplay d, EGLConfig cfg, EGLContext share, const EGLint *attr) {
    (void)d;
    return feo_gl_egl_context(egl_state(), cfg, share, attr, g_es_versions, sizeof g_es_versions / sizeof *g_es_versions, egl_allocate);
}
"#;

const MAKE: &str = r#"    return feo_gl_egl_surface(egl_state(), EGL_SURF_WINDOW, cfg, NULL, w, h, zalloc);
}
EGL(eglQuerySurface, EGLBoolean, EGLDisplay d, EGLSurface handle, EGLint attr, EGLint *v) {
    (void)d;
    EGLBoolean ok = feo_gl_egl_query(egl_state(), handle, attr, v);
    if (!ok && t_egl_error == 0x3004) RED1("eglQuerySurface(%#x) not implemented", attr);
    return ok;
}
EGL(eglDestroySurface, EGLBoolean, EGLDisplay d, EGLSurface handle) {
    (void)d;
    return feo_gl_egl_destroy_surface(egl_state(), handle);
}
EGL(eglMakeCurrent, EGLBoolean, EGLDisplay d, EGLSurface dr, EGLSurface rd, EGLContext handle) {
    pthread_once(&g_cur_once, cur_key_init);
    return feo_gl_egl_make(egl_state(), egl_binding(), d, dr, rd, handle);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    // Give Rust a stable prefix without depending on the size of the GL
    // table arrays, compatibility matrices or renderer-private state.
    let fields = text
        .find("    int use_fixed, profile, sized, destroyed;")
        .context("Missing EGL context prefix")?;
    let end = fields
        + text[fields..]
            .find("} gl_context;")
            .context("Missing EGL context end")?;
    let prefix: String = text.drain(fields..end).collect();
    let start = text
        .find("    GL_LOCAL_TABLES(GL_FIELD)")
        .context("Missing EGL local tables")?;
    text.insert_str(start, &prefix);
    for (begin, end, replacement) in [
        ("enum { EGL_OPENGL_ES_API =", "EGL(eglGetError,", CONFIG),
        ("EGL_OPENGL_ES_API; }", "\nEGL(eglWaitNative,", "0x30a0; }"),
        (
            "static gl_context *context_find(",
            "static void context_free(",
            "",
        ),
        (
            "static void context_release(",
            "static void cur_release(",
            BINDING,
        ),
        (
            "    gl_context *c = g_contexts;\n    while (c && c != binding)",
            "    t_gl_depth--;",
            "    feo_gl_egl_release(egl_state(), egl_binding(), binding);\n",
        ),
        (
            "EGL(eglDestroyContext,",
            "EGL(eglCreateWindowSurface,",
            CREATE,
        ),
        (
            "    return surface_new(EGL_SURF_WINDOW,",
            "EGL(eglReleaseThread,",
            MAKE,
        ),
    ] {
        let a = text
            .find(begin)
            .with_context(|| format!("Missing EGL anchor {begin}"))?;
        let b = a + text[a..]
            .find(end)
            .with_context(|| format!("Missing EGL anchor {end}"))?;
        text.replace_range(a..b, replacement);
    }
    Ok(())
}
