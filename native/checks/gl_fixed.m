// Synthetic GL state transitions and draw arguments. No Metal device is created.
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint32_t GLenum, GLuint;
typedef int32_t GLint, GLsizei;
typedef float GLfloat;
typedef double GLdouble;
typedef struct { GLuint name; void *obj; } buf_bind_t;
#include "layout.inc"

typedef struct { GLint minf; } samp_p;
typedef struct { samp_p sp; } so_t;
typedef struct {
    int made, fmt, levels, slevels, defined, maxlv, ifmt;
    uint32_t w, h;
    uint64_t use;
    samp_p sp;
    id<MTLTexture> tex;
} tex_t;
static struct {
    int unit;
    float psize;
    buf_bind_t array_buf;
    struct { struct { tex_t *obj; } t2d; struct { so_t *obj; } samp; } units[1];
} S;

typedef struct {
    vao_t vao;
    unsigned buffers, logs, errors;
    GLenum error;
    char diagnostic[192], function[64];
    ff_vu v;
    ff_fu f;
    unsigned phase, texture, sampler, samples;
} capture;
static capture left, right, *active;

static vao_t *cur_vao(void) { return &active->vao; }
static void buf_bind_set(buf_bind_t *slot, GLuint name, void *obj) {
    slot->name = name;
    slot->obj = obj;
    active->buffers++;
}
static void gl_error_at(GLenum error, const char *fn) {
    active->errors++;
    if (!active->error) active->error = error;
    strlcpy(active->function, fn, sizeof active->function);
}
#define gl_error(e) gl_error_at(e, __func__)
#define RED1(...) do { static int once; if (!once) { once = 1; active->logs++; \
    snprintf(active->diagnostic, sizeof active->diagnostic, __VA_ARGS__); } } while (0)

static uint64_t g_serial;
static id<MTLRenderCommandEncoder> g_enc;
static id<MTLTexture> g_tex0, image;
static id<MTLSamplerState> g_samp0, sample;
static id<MTLSamplerState> tex_sampler(tex_t *t, so_t *so) {
    assert(t == S.units[0].t2d.obj && so == S.units[0].samp.obj);
    assert(active->phase == 0);
    active->samples++;
    return sample;
}
@interface RecordingEncoder : NSObject
@end
@implementation RecordingEncoder
- (void)setVertexBytes:(const void *)bytes length:(NSUInteger)len atIndex:(NSUInteger)i {
    assert(active->phase == 0 && !i && len == sizeof active->v);
    memcpy(&active->v, bytes, len);
    active->phase++;
}
- (void)setFragmentBytes:(const void *)bytes length:(NSUInteger)len atIndex:(NSUInteger)i {
    assert(active->phase == 1 && !i && len == sizeof active->f);
    memcpy(&active->f, bytes, len);
    active->phase++;
}
- (void)setFragmentTexture:(id<MTLTexture>)texture atIndex:(NSUInteger)i {
    assert(active->phase == 2 && !i && (texture == g_tex0 || texture == image));
    active->texture = texture == image;
    active->phase++;
}
- (void)setFragmentSamplerState:(id<MTLSamplerState>)sampler atIndex:(NSUInteger)i {
    assert(active->phase == 3 && !i && (sampler == g_samp0 || sampler == sample));
    active->sampler = sampler == sample;
    active->phase++;
}
@end

static __typeof__(F) baseline;
#define F baseline
#define GL(name, ret, ...) static ret r_##name(__VA_ARGS__)
#define ff_init ref_init
#define ff_texture_complete ref_complete
#define ff_bind ref_bind
#define ff_pointer ref_pointer
#define client_state ref_state
#include "reference.inc"
#undef client_state
#undef ff_pointer
#undef ff_bind
#undef ff_texture_complete
#undef ff_init
#undef GL
#undef F
#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#include "adapter.inc"

static uint32_t seed = 0x3edfba47;
static uint32_t next(void) { seed = seed * 1664525u + 1013904223u; return seed; }
static float number(void) { return (int32_t)next() / 0x1.0p29f; }
static unsigned round_id, calls, draws, textures;
static void check(const char *name) {
    // Normalize the reference entry prefix used for this translation unit.
    if (!strncmp(left.function, "r_gl", 4)) left.function[0] = 'h';
    if (!strncmp(left.diagnostic, "r_gl", 4)) left.diagnostic[0] = 'h';
    if (memcmp(&baseline, &F, sizeof F)) {
        const uint8_t *a = (const uint8_t *)&baseline, *b = (const uint8_t *)&F;
        size_t i = 0;
        while (i + 1 < sizeof F && a[i] == b[i]) ++i;
        fprintf(stderr, "round %u %s: state byte %zu expected %#x got %#x\n", round_id, name, i, a[i], b[i]);
        abort();
    }
    if (memcmp(&left, &right, sizeof left)) {
        fprintf(stderr, "round %u %s: callback mismatch, errors %#x/%#x at %s/%s, diagnostics %s/%s\n",
                round_id, name, left.error, right.error, left.function, right.function,
                left.diagnostic, right.diagnostic);
        abort();
    }
    left.error = right.error = 0;
    calls++;
}
#define BOTH(name, ...) do { \
    active = &left; r_##name(__VA_ARGS__); \
    active = &right; h_##name(__VA_ARGS__); \
    check(#name); \
} while (0)

static void reset(void) {
    memset(&baseline, 0x55, sizeof baseline);
    memset(&F, 0xaa, sizeof F);
    ref_init(&baseline);
    ff_init(&F);
    check("ff_init");
}

static void stack_limits(void) {
    for (unsigned mode = GL_MODELVIEW; mode <= GL_TEXTURE; ++mode) {
        BOTH(glMatrixMode, mode);
        for (S.unit = 0; S.unit < FF_UNITS; ++S.unit) {
            for (int i = 0; i < FF_DEPTH + 2; ++i) {
                BOTH(glPushMatrix);
                BOTH(glTranslatef, i, -i, S.unit);
            }
            for (int i = 0; i < FF_DEPTH + 2; ++i) BOTH(glPopMatrix);
        }
    }
    S.unit = FF_UNITS;
    BOTH(glRotatef, 30, 0, 0, 0);
    BOTH(glLoadMatrixf, NULL);
    BOTH(glMultMatrixf, NULL);
    BOTH(glTexEnviv, GL_TEXTURE_ENV, GL_TEXTURE_ENV_COLOR, NULL);
    BOTH(glTexEnvfv, 0, GL_TEXTURE_ENV_MODE, NULL);
    // Even when a context was restored with an unsupported client unit,
    // touching its array must produce a diagnostic and leave the VAO alone.
    baseline.client_unit = F.client_unit = FF_UNITS;
    BOTH(glTexCoordPointer, 3, GL_FLOAT, 0, NULL);
    BOTH(glDisableClientState, GL_TEXTURE_COORD_ARRAY);
}

static void matrices(unsigned i) {
    S.unit = i % 11;
    BOTH(glMatrixMode, GL_MODELVIEW + i % 3);
    BOTH(glMatrixMode, i & 1 ? GL_TEXTURE + 1 : GL_MODELVIEW - 1);
    float a[16], b[16];
    for (int j = 0; j < 16; ++j) { a[j] = number(); b[j] = number(); }
    BOTH(glLoadIdentity);
    uint8_t bytes[1 + sizeof a];
    memcpy(bytes + 1, a, sizeof a);
    BOTH(glLoadMatrixf, (const float *)(bytes + 1));
    BOTH(glMultMatrixf, b);
    BOTH(glPushMatrix);
    BOTH(glTranslatef, a[1], a[2], a[3]);
    BOTH(glRotatef, a[0] * 90, a[4], a[5], a[6]);
    BOTH(glRotatef, 0, 1, 0, 0);
    BOTH(glScalef, a[7], a[8], a[9]);
    BOTH(glPopMatrix);
    double n = fabs(a[10]) + 0.001, f = n + fabs(b[10]) + 1.;
    BOTH(glOrtho, a[4], a[5], b[4], b[5], n, f);
    BOTH(glOrthof, a[0], a[1], b[0], b[1], a[2], b[2]);
    BOTH(glFrustum, a[6], a[7], b[6], b[7], n, f);
    BOTH(glFrustum, -1, 1, 1, -1, -n, f);
    BOTH(glFrustum, -1, 1, 1, -1, n, 0);
    BOTH(glOrtho, 1, 1, 1, 2, 0, 1);
    BOTH(glOrthof, 1, 2, 1, 1, 0, 1);
    BOTH(glOrtho, 1, 2, 1, 2, 1, 1);
}

#define COUNT(a) (sizeof(a) / sizeof(*(a)))
static void clients(unsigned i) {
    static const GLint sizes[] = {-1, 0, 1, 2, 3, 4, 5, GL_BGRA};
    static const GLenum types[] = {GL_FLOAT, GL_HALF_FLOAT, GL_DOUBLE, GL_SHORT, GL_UNSIGNED_SHORT,
                                    GL_INT, GL_UNSIGNED_INT, GL_BYTE, GL_UNSIGNED_BYTE, UINT32_MAX};
    GLenum type = types[(i / COUNT(sizes)) % COUNT(types)];
    GLint size = sizes[i % COUNT(sizes)];
    GLsizei stride = i % 17 == 0 ? -1 : i % 3 ? 0 : (GLsizei)i;
    const void *ptr = (void *)(uintptr_t)next();
    S.array_buf.name = i % 3;
    S.array_buf.obj = S.array_buf.name ? &seed : NULL;
    BOTH(glClientActiveTexture, GL_TEXTURE0 + (i / 3) % FF_UNITS);
    BOTH(glClientActiveTexture, i & 1 ? GL_TEXTURE0 - 1 : GL_TEXTURE0 + FF_UNITS);
    BOTH(glVertexPointer, size, type, stride, ptr);
    BOTH(glColorPointer, size, type, stride, ptr);
    BOTH(glNormalPointer, type, stride, ptr);
    BOTH(glTexCoordPointer, size, type, stride, ptr);
    for (int a = GL_VERTEX_ARRAY; a <= GL_TEXTURE_COORD_ARRAY + 1; ++a) {
        BOTH(glEnableClientState, a);
        BOTH(glDisableClientState, a);
    }
    float v[] = {number(), number(), number(), number()};
    BOTH(glColor3f, v[0], v[1], v[2]);
    BOTH(glColor4f, v[3], v[0], v[1], v[2]);
    uint8_t bytes[1 + sizeof v];
    memcpy(bytes + 1, v, sizeof v);
    BOTH(glColor4fv, (const float *)(bytes + 1));
    uint32_t a = next(), b = next(), c = next(), d = next();
    BOTH(glColor4ub, a, b, c, d);
}

static void environment(unsigned i) {
    static const GLint modes[] = {GL_MODULATE, GL_REPLACE, GL_DECAL, GL_BLEND, GL_ADD, 0x8570, -1};
    static const float edge[] = {-0.f, 0, 1, -INFINITY, INFINITY, NAN, -1, 0.75f, 1.5f};
    GLint m = modes[i % COUNT(modes)];
    float mf = modes[(i + 1) % COUNT(modes)];
    float v[] = {number(), number(), edge[i % COUNT(edge)], 0.25f};
    GLint iv[] = {(GLint)next(), INT32_MAX, INT32_MIN, 0};
    S.unit = i % 2 ? 0 : (i / 2) % 10;
    BOTH(glTexEnvf, GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, mf + 0.5f);
    BOTH(glTexEnvf, GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, NAN);
    BOTH(glTexEnvf, GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, mf);
    BOTH(glTexEnvi, GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, m);
    BOTH(glTexEnvi, GL_TEXTURE_ENV, GL_TEXTURE_ENV_COLOR, m);
    mf = modes[(i + 2) % COUNT(modes)];
    m = modes[(i + 3) % COUNT(modes)];
    BOTH(glTexEnvfv, GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, &mf);
    BOTH(glTexEnviv, GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, &m);
    BOTH(glTexEnvfv, GL_TEXTURE_ENV, GL_TEXTURE_ENV_COLOR, v);
    BOTH(glTexEnviv, GL_TEXTURE_ENV, GL_TEXTURE_ENV_COLOR, iv);
    BOTH(glAlphaFunc, GL_NEVER + i % 8, v[2]);
    BOTH(glAlphaFunc, i & 1 ? GL_NEVER - 1 : GL_NEVER + 8, v[0]);
}

static void draw(tex_t *t, so_t *so) {
    S.units[0].t2d.obj = t;
    S.units[0].samp.obj = so;
    S.psize = number();
    g_serial++;
    left.phase = right.phase = 0;
    uint64_t before = t ? t->use : 0;
    active = &left;
    ref_bind();
    uint64_t after = t ? t->use : 0;
    if (t) t->use = before;
    active = &right;
    ff_bind();
    assert(!t || t->use == after);
    assert(left.phase == 4 && right.phase == 4);
    check("ff_bind");
    draws++;
}

static void textures_and_draws(unsigned i) {
    static const int formats[] = {F_RGBA8, F_A8, F_L8, F_BC1_RGB, -1};
    static const GLint internal[] = {GL_RGB, GL_RGB8, GL_RGB565, 3, GL_RGBA, GL_RGBA8};
    static const int maxlevels[] = {-2, -1, 0, 1, 6, 14, 15, 16, 1000};
    static const int filters[] = {GL_LINEAR, GL_NEAREST, GL_NEAREST_MIPMAP_LINEAR, -1};
    tex_t t = {.fmt = formats[i % COUNT(formats)], .ifmt = internal[(i / 5) % COUNT(internal)],
               .w = 1u << (i % 32), .h = next() % 513, .defined = (int)next(),
               .maxlv = maxlevels[i % COUNT(maxlevels)], .made = i % 3 == 0,
               .levels = (int)(i % 19), .slevels = i % 3 == 1 ? (int)(i % 18) : 0,
               .sp.minf = GL_NEAREST_MIPMAP_LINEAR, .tex = image};
    so_t so = {.sp.minf = GL_LINEAR};
    baseline.tex2d = F.tex2d = i % 5 ? 1 : 0x80000002u;
    baseline.atest = F.atest = (i / 2) & 1;
    for (unsigned j = 0; j < COUNT(filters); ++j) {
        assert(ref_complete(&t, filters[j]) == ff_texture_complete(&t, filters[j]));
        textures++;
    }
    draw(&t, NULL);
    draw(&t, &so);
    t.defined = 1;
    t.w = t.h = 1;
    draw(&t, &so);
    t.tex = nil;
    draw(&t, &so);
    draw(NULL, NULL);
    for (unsigned j = 0; j <= 16; ++j) {
        t.w = i % 33 == 0 ? 0 : 1u << (i % 32);
        t.defined = (1 << j) - 1;
        t.made = t.slevels = 0;
        assert(ref_complete(&t, t.sp.minf) == ff_texture_complete(&t, t.sp.minf));
        textures++;
    }
}

int main(void) {
    @autoreleasepool {
        g_enc = (id)[RecordingEncoder new];
        g_tex0 = (id)[NSObject new]; image = (id)[NSObject new];
        g_samp0 = (id)[NSObject new]; sample = (id)[NSObject new];
        reset();
        stack_limits();
        assert(!ref_complete(NULL, GL_LINEAR) && !ff_texture_complete(NULL, GL_LINEAR));
        for (round_id = 0; round_id < 512; ++round_id) {
            if (round_id % 17 == 0) reset();
            matrices(round_id);
            clients(round_id);
            environment(round_id);
            textures_and_draws(round_id);
        }
        assert(left.samples && left.buffers && left.logs && left.errors);
        printf("GL fixed function: %u rounds, %u state comparisons, %u texture checks, %u recorded draws\n",
               round_id, calls, textures, draws);
    }
    return 0;
}
