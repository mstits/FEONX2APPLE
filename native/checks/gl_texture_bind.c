// Exercise the pinned GL names and binding records with two sharing contexts.
// Storage, buffer attachments and framebuffer detaches use recording mocks.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint32_t GLenum, GLuint;
typedef int32_t GLint, GLsizei;
#include "enums.inc"

typedef struct { GLuint name; } buf_t;
typedef struct {
    GLenum target;
    unsigned refs, serial;
    int fmt, ifmt;
    GLuint buffer;
} tex_t;
typedef struct { GLuint name; tex_t *obj; } tex_bind_t;
typedef struct {
    tex_t **names;
    GLuint count, capacity;
    struct {
        int unit;
        GLuint fb, read_fb;
        struct { tex_bind_t t2d, tcube, t3d, t2da, tbuf; uintptr_t sampler[2]; } units[NUNITS];
    } contexts[2];
    unsigned serial, frees, detachments, attachments, errors, logs;
    uint32_t events;
    GLenum last_error;
    char function[64], diagnostic[128];
} State;
static State left, right, *active;
static int context;
#define g_texs active->names
#define g_ntexs active->count
#define g_captexs active->capacity
#define S active->contexts[context]
static void *zalloc(size_t size) {
    tex_t *t = calloc(1, size);
    assert(t && size == sizeof *t);
    t->serial = ++active->serial;
    return t;
}
#include "objects.inc"
static void record(uint32_t value) {
    active->events = active->events * 16777619u ^ value;
}
static void tex_release(tex_t *t) {
    if (!t) return;
    assert(t->refs);
    record(t->serial);
    if (!--t->refs) {
        active->frees++;
        free(t);
    }
}
static void tex_init_params(tex_t *t, GLenum target) {
    assert(t && !t->target);
    t->target = target;
    t->fmt = -1;
    record(target);
}
static void fb_detach_obj(GLuint fb, int kind, const void *obj) {
    const tex_t *x = obj;
    assert(kind == 1 && x->refs && fb);
    active->detachments++;
    record(fb);
    record(x->serial);
}
static buf_t *buf_of(GLuint name) {
    static buf_t b = {7};
    return name == 7 ? &b : NULL;
}
static void texture_buffer_attach(tex_t *t, buf_t *b) {
    active->attachments++;
    t->buffer = b ? b->name : 0;
    record(t->serial);
    record(t->buffer);
}
static void gl_error_at(GLenum error, const char *fn) {
    active->errors++;
    active->last_error = error;
    record(error);
    strlcpy(active->function, fn, sizeof active->function);
}
#define gl_error(e) gl_error_at(e, __func__)
#define RED1(...) do { static int once; if (!once) { once = 1; active->logs++; \
    snprintf(active->diagnostic, sizeof active->diagnostic, __VA_ARGS__); } } while (0)

#define GLB GL
#define GL(name, ret, ...) static ret r_##name(__VA_ARGS__)
#define tex_buffer_set ref_buffer_set
#include "original.inc"
#undef tex_buffer_set
#undef GL
#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#include "adapter.inc"

static unsigned calls;
static void compare(const tex_t *a, const tex_t *b) {
    assert((!a) == (!b));
    if (a) assert(!memcmp(a, b, sizeof *a));
}
static void binding(tex_bind_t a, tex_bind_t b) {
    assert(a.name == b.name);
    compare(a.obj, b.obj);
}
static void check(void) {
    ++calls;
    assert(left.count == right.count && left.capacity == right.capacity);
    assert(left.serial == right.serial && left.frees == right.frees && left.events == right.events);
    assert(left.detachments == right.detachments && left.attachments == right.attachments);
    assert(left.errors == right.errors && left.logs == right.logs && left.last_error == right.last_error);
    if (!strncmp(left.function, "r_gl", 4)) left.function[0] = 'h';
    if (!strcmp(left.function, "ref_buffer_set")) strlcpy(left.function, "tex_buffer_set", sizeof left.function);
    assert(!strcmp(left.function, right.function) && !strcmp(left.diagnostic, right.diagnostic));
    for (GLuint i = 1; i < left.count; i++) compare(left.names[i], right.names[i]);
    for (int c = 0; c < 2; ++c) {
        assert(left.contexts[c].unit == right.contexts[c].unit);
        for (int i = 0; i < NUNITS; ++i) {
#define SLOT(k) binding(left.contexts[c].units[i].k, right.contexts[c].units[i].k)
            SLOT(t2d); SLOT(tcube); SLOT(t3d); SLOT(t2da); SLOT(tbuf);
#undef SLOT
        }
    }
}

#define BOTH(name, ...) do { \
    active = &left; r_##name(__VA_ARGS__); \
    active = &right; h_##name(__VA_ARGS__); \
    check(); \
} while (0)
#define LENGTH(a) (sizeof(a) / sizeof((a)[0]))
static uint32_t seed = 0x839a133f;
static uint32_t pick(uint32_t n) { seed = seed * 1664525u + 1013904223u; return (seed >> 8) % n; }

static GLuint create(GLenum target, int n) {
    GLuint a = 0, b = 0;
    active = &left; r_glCreateTextures(target, n, &a);
    active = &right; h_glCreateTextures(target, n, &b);
    assert(a == b);
    check();
    return a;
}
static void generated(void) {
    GLuint a[3], b[3];
    active = &left; r_glGenTextures(3, a);
    active = &right; h_glGenTextures(3, b);
    assert(!memcmp(a, b, sizeof a));
    check();
    for (int i = 0; i < 3; ++i) {
        active = &left; assert(!r_glIsTexture(a[i]));
        active = &right; assert(!h_glIsTexture(b[i]));
    }
    BOTH(glBindTextures, 0, 3, a);
    BOTH(glBindTexture, GL_TEXTURE_2D, a[1]);
    active = &left; assert(r_glIsTexture(a[1]));
    active = &right; assert(h_glIsTexture(b[1]));
    BOTH(glDeleteTextures, 3, a);
}

int main(void) {
    const GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY, GL_TEXTURE_BUFFER,
        0xde0, 0x8c18, 0x84f5, 0x9009, 0x9100, 0x9102, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, UINT32_MAX};
    const GLenum formats[] = {GL_R32F, GL_RG32F, GL_RGBA32F, GL_R8, GL_RGBA8, 0, UINT32_MAX};
    const GLuint buffers[] = {0, 7, 99};
    for (unsigned k = 0; k < 512; ++k) {
        context = k & 1;
        GLuint fb = pick(4), read = pick(4);
        left.contexts[context].fb = right.contexts[context].fb = fb;
        left.contexts[context].read_fb = right.contexts[context].read_fb = read;
        GLenum unit = GL_TEXTURE0 + pick(NUNITS + 5);
        BOTH(glActiveTexture, unit);
        generated();
        GLuint names[8] = {0};
        for (unsigned i = 0; i < 5; ++i) names[i] = create(targets[i], 1);
        create(targets[k % LENGTH(targets)], -(int)(k % 2));
        create(targets[5 + k % 9], 1);
        GLuint ungenerated = 20 + pick(300);
        names[5] = ungenerated;
        names[6] = UINT32_MAX;
        BOTH(glBindTexture, GL_TEXTURE_3D, ungenerated);
        BOTH(glBindTexture, GL_TEXTURE_2D, (1u << 20) + 1);
        BOTH(glBindTexture, targets[5 + k % 9], names[1]);
        BOTH(glBindTexture, GL_TEXTURE_BUFFER, names[4]);
        GLenum format = formats[k % LENGTH(formats)];
        GLuint buffer = buffers[(k / LENGTH(formats)) % LENGTH(buffers)];
        BOTH(glTexBuffer, GL_TEXTURE_BUFFER, format, buffer);
        BOTH(glTextureBuffer, names[4], format, buffer);
        BOTH(glTexBuffer, GL_TEXTURE_2D, format, buffer);
        BOTH(glTextureBuffer, names[0], format, buffer);
        GLuint first = pick(NUNITS + 3);
        BOTH(glBindTextures, first, 8, names);
        BOTH(glBindTextures, first, -1, NULL);
        BOTH(glBindTextures, NUNITS, 0, NULL);
        BOTH(glBindTextures, UINT32_MAX, 1, NULL);
        BOTH(glBindTextures, 0, 8, names);
        // Faces can be initialized by another GL path, as can unsupported targets.
        left.names[ungenerated]->target = right.names[ungenerated]->target = k % 2 ? GL_TEXTURE_CUBE_MAP_NEGATIVE_Z : 0x9100;
        BOTH(glBindTextures, 0, 8, names);
        context ^= 1;
        BOTH(glBindTextures, 0, 8, names);
        context ^= 1;
        BOTH(glDeleteTextures, 8, names);
        BOTH(glDeleteTextures, 8, names);
        assert(left.contexts[context ^ 1].units[0].t2d.obj);
        GLuint replacement = create(GL_TEXTURE_2D, 1);
        assert(replacement == names[0]);
        BOTH(glDeleteTextures, 1, &replacement);
        BOTH(glBindTextures, 0, NUNITS, NULL);
        context ^= 1;
        BOTH(glBindTextures, 0, NUNITS, NULL);
        assert(left.frees == left.serial);
    }
    free(left.names);
    free(right.names);
    printf("GL texture bindings: %u state checks, %u names, %u framebuffer detaches, %u buffer attachments matched\n",
           calls, left.serial, left.detachments, left.attachments);
}
