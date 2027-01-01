//! The pinned GL and shader-table adapters have already run. Keep the
//! library and ARC ownership in the renderer, including the stable addresses
//! used by programs that outlive their shader objects.
use anyhow::{Context, Result};

const CAPTURE: &str = r#"typedef struct capture_stage {
    shinfo info;
    __strong id<MTLFunction> fn, no_depth;
    struct capture_stage *next;
} capture_stage;
static capture_stage *g_capture_stages;
_Static_assert(__builtin_offsetof(capture_stage, info.key) == 0 && __builtin_offsetof(capture_stage, info.frag) == 20 &&
               __builtin_offsetof(capture_stage, next) == 128, "GL capture stage ABI");
typedef struct {
    const char *directory, *compiler;
    capture_stage *head;
    const char *(*temp_dir)(void);
    void *(*load)(const char *, const char *, const char *, int);
} feo_gl_capture_args;
_Static_assert(PATH_MAX == 1024 && sizeof(feo_gl_capture_args) == 40, "GL capture ABI");
extern void *feo_gl_capture(feo_gl_capture_args, const char *, const char *, size_t, GLenum);
static const char *capture_temp_dir(void) { return NSTemporaryDirectory().fileSystemRepresentation; }
static void *capture_load(const char *table, const char *library, const char *key, int frag) {
    capture_stage *c = NULL;
    @autoreleasepool {
        FILE *f = fopen(table, "r");
        shinfo info;
        if (f && feo_gl_shader_capture(f, &info)) {
            id<MTLFunction> no_depth = nil;
            id<MTLFunction> fn = info.frag == frag && !strcmp(info.key, key) ? sh_function(sh_library(library), &info, &no_depth) : nil;
            if (fn) {
                c = zalloc(sizeof *c);
                c->info = info; c->fn = fn; c->no_depth = no_depth;
                c->next = g_capture_stages; g_capture_stages = c;
            } else sh_free(&info);
        }
        if (f) fclose(f);
    }
    return c;
}
static void sh_capture(shader_t *s) {
    feo_gl_capture_args args = {g_capture_dir, s->fn ? NULL : g_capture_compiler, g_capture_stages, capture_temp_dir, capture_load};
    capture_stage *c = feo_gl_capture(args, s->key, s->src, s->len, s->type);
    if (c) { s->si = &c->info; s->fn = c->fn; s->no_depth = c->no_depth; }
}
"#;

const SHADERS: &str = r#"static void prog_free(GLuint pr);
static int program_current(GLuint name);
typedef struct {
    sp_t **entries;
    GLuint count;
    int verbose;
    void (*free_shader)(GLuint), (*free_program)(GLuint);
    int (*is_current)(GLuint);
} feo_gl_objects;
_Static_assert(sizeof(feo_gl_objects) == 40 && __builtin_offsetof(sp_t, is_prog) == 0 &&
               __builtin_offsetof(sp_t, s.type) == 8 && __builtin_offsetof(sp_t, s.refs) == 84 &&
               __builtin_offsetof(sp_t, s.deleted) == 88 && __builtin_offsetof(sp_t, p.vs) == 8 &&
               __builtin_offsetof(sp_t, p.fs) == 12 && __builtin_offsetof(sp_t, p.other) == 16 &&
               __builtin_offsetof(sp_t, p.deleted) == 24, "GL shader and program ABI");
static feo_gl_objects gl_objects(void) {
    return (feo_gl_objects){g_sps, g_nsps, g_log, shader_free, prog_free, program_current};
}
extern GLenum feo_gl_delete_shader(feo_gl_objects, GLuint);
extern GLenum feo_gl_shader_attachment(feo_gl_objects, GLuint, GLuint, int);
extern void feo_gl_release_attachments(feo_gl_objects, GLuint);
extern GLenum feo_gl_delete_program(feo_gl_objects, GLuint);
extern GLenum feo_gl_use_program(feo_gl_objects, GLuint *, GLuint);

GL(glDeleteShader, void, GLuint sh) {
    GLenum e = feo_gl_delete_shader(gl_objects(), sh);
    if (e) gl_error(e);
}
GL(glAttachShader, void, GLuint pr, GLuint sh) {
    GLenum e = feo_gl_shader_attachment(gl_objects(), pr, sh, 1);
    if (e) gl_error(e);
}
GL(glDetachShader, void, GLuint pr, GLuint sh) {
    GLenum e = feo_gl_shader_attachment(gl_objects(), pr, sh, 0);
    if (e) gl_error(e);
}
"#;

const PROGRAMS: &str = r#"    prog_clear(p);
    feo_gl_release_attachments(gl_objects(), pr);
    free(g_sps[pr]); g_sps[pr] = NULL;
}
GL(glDeleteProgram, void, GLuint pr) {
    GLenum e = feo_gl_delete_program(gl_objects(), pr);
    if (e) gl_error(e);
}
GL(glUseProgram, void, GLuint pr) {
    GLenum e = feo_gl_use_program(gl_objects(), &S.prog, pr);
    if (e) gl_error(e);
}
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    let section = text
        .find("static int g_compiles;")
        .context("Missing GL capture section")?;
    for (start, end, replacement) in [
        (
            "#if TARGET_OS_OSX\n// A program holds its stage",
            "GL(glCreateShader,",
            CAPTURE,
        ),
        (
            "static void shader_release(",
            "static void prog_clear(",
            SHADERS,
        ),
        (
            "    prog_clear(p); shader_release(",
            "GL(glGetAttribLocation,",
            PROGRAMS,
        ),
    ] {
        let from = section
            + text[section..]
                .find(start)
                .context("Missing GL capture start")?;
        let to = from + text[from..].find(end).context("Missing GL capture end")?;
        text.replace_range(from..to, replacement);
    }
    Ok(())
}
