// Objective-C boundary for the renderer snippets extracted by gl_capture.sh.
// Only the Metal objects, process and current-context selections are synthetic.
#import <Metal/Metal.h>
#include <assert.h>
#include <crt_externs.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <sys/wait.h>
#include <unistd.h>

void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    putchar('\n');
}
#define GLOG(...) dm_log("[dm] [gl] " __VA_ARGS__)
#define RED1(...) do { static int once; if (!once++) GLOG("[RED] " __VA_ARGS__); } while (0)
#define OLOG(...) do { if (g_log) GLOG(__VA_ARGS__); } while (0)
#define GL(name, ret, ...) ret name(__VA_ARGS__)
static int g_log;
static const char *g_capture_dir, *g_capture_compiler;
static void *zalloc(size_t size) { void *p = calloc(1, size); assert(p); return p; }
#include "types.inc"

static struct { GLuint prog; } S;
static GLuint other_context;
static int program_current(GLuint name) { return S.prog == name || other_context == name; }
static id<MTLLibrary> sh_library(const char *path) {
    return access(path, F_OK) == 0 ? (id<MTLLibrary>)[NSObject new] : nil;
}
static id<MTLFunction> sh_function(id<MTLLibrary> lib, const shinfo *info, id<MTLFunction> __strong *alt) {
    if (!lib) return nil;
    if (info->depth_output) *alt = (id<MTLFunction>)[NSObject new];
    return (id<MTLFunction>)[NSObject new];
}
extern int feo_gl_shader_capture(FILE *, shinfo *);
extern int fixture_gl_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *, const posix_spawnattr_t *, char *const[], char *const[]);
extern pid_t fixture_gl_wait(pid_t, int *, int);
#define posix_spawnp fixture_gl_spawn
#define waitpid fixture_gl_wait
#include FIXTURE

// Check the spawn attributes from both implementations without starting a child.
void check_spawn(const posix_spawnattr_t *attr, char *const env[]) {
    sigset_t defaults;
    short flags;
    assert(!posix_spawnattr_getsigdefault(attr, &defaults));
    assert(!posix_spawnattr_getflags(attr, &flags));
    assert(flags == POSIX_SPAWN_SETSIGDEF && sigismember(&defaults, SIGTERM));
    assert(env == *_NSGetEnviron());
}

const void *capture(const char *directory, const char *compiler, const char *key,
                    const char *src, size_t size, int frag, int ready) {
    @autoreleasepool {
        g_capture_dir = directory;
        g_capture_compiler = compiler;
        shader_t s = {.src = (char *)src, .len = size, .type = frag ? GL_FRAGMENT_SHADER : GL_VERTEX_SHADER};
        if (ready) s.fn = (id<MTLFunction>)[NSObject new];
        strlcpy(s.key, key, sizeof s.key);
        sh_capture(&s);
        if (s.si) assert(s.fn && s.si->frag == frag && !strcmp(s.si->key, key));
        printf("capture %s %d %d %d %d\n", key, frag, !!s.fn, !!s.no_depth, !!s.si);
        return s.si;
    }
}

void snapshot(void) {
    printf("current=%u,%u error=%x", S.prog, other_context, g_gl_error);
    for (GLuint i = 1; i < g_nsps; ++i) {
        const prog_t *p = prog_of(i);
        const shader_t *s = shader_of(i);
        if (p) printf(" P%u=%u,%u,%u,%d", i, p->vs, p->fs, p->other, p->deleted);
        if (s) printf(" S%u=%x,%d,%d", i, s->type, s->refs, s->deleted);
    }
    putchar('\n');
    g_gl_error = 0;
}
void change_context(void) { GLuint old = S.prog; S.prog = other_context; other_context = old; }
void reset_objects(int verbose) {
    g_log = verbose;
    S.prog = other_context = g_gl_error = 0;
    for (GLuint i = 1; i < g_nsps; ++i) if (prog_of(i)) prog_free(i);
    for (GLuint i = 1; i < g_nsps; ++i) if (shader_of(i)) shader_free(i);
    free(g_sps); g_sps = NULL; g_nsps = g_capsps = 0;
    while (g_capture_stages) {
        capture_stage *c = g_capture_stages;
        g_capture_stages = c->next;
        sh_free(&c->info);
        c->fn = c->no_depth = nil;
        free(c);
    }
    fflush(stdout);
}
