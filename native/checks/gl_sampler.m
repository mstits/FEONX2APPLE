// Exercise the pinned GL calls and their installed replacements. The mock
// retains the descriptor itself as its state. No device or GPU is opened.
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint32_t GLenum, GLuint;
typedef int32_t GLint, GLsizei;
typedef float GLfloat;
#include "layout.inc"

typedef struct {
    GLenum target;
    int levels, made, fmt;
    samp_p sp;
    GLint maxlv, swz[4];
    int smp_dirty, gen_mip;
    __strong id<MTLSamplerState> smp;
} tex_t;
static struct { MTLTextureSwizzleChannels swz; } g_fmt[1];

typedef struct {
    struct { struct { uintptr_t texture[10]; so_bind_t samp; } units[NUNITS]; } contexts[2];
    tex_t texture;
    so_t **names;
    GLuint count, capacity;
    unsigned requests, released, errors, logs;
    GLenum error;
    char diagnostic[128], function[48];
} State;
static State left, right, *active;
static unsigned context;
#define S active->contexts[context]
#define g_sos active->names
#define g_nsos active->count
#define g_capsos active->capacity
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
#include "objects.inc"
static tex_t *tex_of(GLuint name) { return name == 1 ? &active->texture : NULL; }
static tex_t *bound_tex(GLenum target) { return target == active->texture.target ? &active->texture : NULL; }
static void gl_error_at(GLenum e, const char *fn) {
    active->errors++;
    active->error = e;
    strlcpy(active->function, fn, sizeof active->function);
}
#define gl_error(e) gl_error_at(e, __func__)
#define RED1(...) do { static int once; if (!once) { once = 1; active->logs++; \
    snprintf(active->diagnostic, sizeof active->diagnostic, __VA_ARGS__); } } while (0)

@interface TestDescriptor : NSObject
@property(nonatomic) BOOL supportArgumentBuffers;
@property(nonatomic) NSUInteger minFilter, magFilter, mipFilter;
@property(nonatomic) NSUInteger sAddressMode, tAddressMode, rAddressMode;
@property(nonatomic) NSUInteger borderColor, maxAnisotropy, compareFunction;
@property(nonatomic) float lodMinClamp, lodMaxClamp, lodBias;
@property(nonatomic) unsigned serial;
@property(nonatomic) State *owner;
@end
@implementation TestDescriptor
- (instancetype)init {
    if ((self = [super init])) _compareFunction = NSUIntegerMax;
    return self;
}
- (void)dealloc { self.owner->released++; }
@end

static int fail_creation;
@interface TestDevice : NSObject
@end
@implementation TestDevice
- (id<MTLSamplerState>)newSamplerStateWithDescriptor:(TestDescriptor *)d {
    d.serial = ++active->requests;
    d.owner = active;
    return fail_creation ? nil : (id)d;
}
@end
static TestDevice *g_dev;
#define MTLSamplerDescriptor TestDescriptor

#define GL(name, ret, ...) static ret r_##name(__VA_ARGS__)
#define tex_sampler ref_sampler
#define tex_swz ref_swz
#define g_samp_cache ref_cache
#define g_nsamp_cache nref
#define so_param ref_param
#include "original.inc"
static void release_reference(void) {
#include "release.inc"
}
#undef so_param
#undef g_nsamp_cache
#undef g_samp_cache
#undef tex_swz
#undef tex_sampler
#undef GL
#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#include "adapter.inc"
static void release_adapter(void) {
#include "release.inc"
}

#define LENGTH(a) (sizeof(a) / sizeof((a)[0]))
static uint32_t seed = 0x980745af;
static uint32_t next(void) { seed = 1664525u * seed + 1013904223u; return seed; }
static unsigned calls, selections, rounds;
static void compare_object(so_t *a, so_t *b) {
    assert((!a) == (!b));
    if (a) assert(a->refs == b->refs && !memcmp(&a->sp, &b->sp, sizeof a->sp));
}
static void check(void) {
    ++calls;
    tex_t *a = &left.texture, *b = &right.texture;
    assert(!memcmp(&a->sp, &b->sp, sizeof a->sp));
    assert(a->maxlv == b->maxlv && a->gen_mip == b->gen_mip && a->smp_dirty == b->smp_dirty);
    assert(!memcmp(a->swz, b->swz, sizeof a->swz));
    MTLTextureSwizzleChannels x = ref_swz(a), y = tex_swz(b);
    assert(!memcmp(&x, &y, sizeof x));
    assert(left.count == right.count);
    for (GLuint i = 1; i < left.count; i++) compare_object(left.names[i], right.names[i]);
    assert(left.error == right.error && left.errors == right.errors && left.logs == right.logs);
    assert(!strcmp(left.diagnostic, right.diagnostic));
    if (!strncmp(left.function, "r_gl", 4)) left.function[0] = 'h';
    assert(!strcmp(left.function, right.function));
}

#define BOTH(name, ...) do { \
    active = &left; r_##name(__VA_ARGS__); \
    active = &right; h_##name(__VA_ARGS__); \
    check(); \
} while (0)

static void bindings(void) {
    for (int i = 0; i < 2; i++) {
        for (int u = 0; u < NUNITS; u++) {
            so_bind_t *a = &left.contexts[i].units[u].samp, *b = &right.contexts[i].units[u].samp;
            assert(a->name == b->name);
            compare_object(a->obj, b->obj);
            if (a->name) assert((left.names[a->name] == a->obj) == (right.names[b->name] == b->obj));
        }
    }
}
static void generate(void) {
    GLuint a[6], b[6];
    active = &left; r_glGenSamplers(6, a);
    active = &right; h_glGenSamplers(6, b);
    assert(!memcmp(a, b, sizeof a));
    for (size_t i = 0; i < LENGTH(a); i++) assert(a[i] == i + 1);
    check();
}
static void test_objects(void) {
    generate();
    const GLuint erase[] = {0, 1, 2, 2, UINT32_MAX, 3, 4, 5, 6};
    for (unsigned k = 0; k < 512; k++) {
        context = k & 1;
        for (int j = 0; j < 8; j++) {
            unsigned unit = next() % (NUNITS + 3), name = (next() >> 10) % 9;
            BOTH(glBindSampler, unit, name);
            bindings();
        }
        BOTH(glBindSampler, 95, 2);
        context ^= 1;
        BOTH(glBindSampler, 95, 2);
        BOTH(glDeleteSamplers, -1, NULL);
        BOTH(glDeleteSamplers, (GLsizei)LENGTH(erase), erase);
        bindings();
        assert(!left.contexts[context].units[95].samp.obj);
        assert(left.contexts[context ^ 1].units[95].samp.obj);
        for (GLuint name = 0; name < 8; ++name) {
            active = &left;
            uint32_t x = r_glIsSampler(name);
            active = &right;
            assert(h_glIsSampler(name) == x && !x);
        }
        generate();
        bindings();
    }
}

static void test_parameters(void) {
    const GLenum params[] = {
        GL_TEXTURE_MIN_FILTER, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_WRAP_S, GL_TEXTURE_WRAP_T,
        GL_TEXTURE_WRAP_R, GL_TEXTURE_MAX_ANISOTROPY, GL_TEXTURE_COMPARE_MODE, GL_TEXTURE_COMPARE_FUNC,
        GL_TEXTURE_LOD_BIAS, GL_TEXTURE_MIN_LOD, GL_TEXTURE_MAX_LOD, GL_TEXTURE_BORDER_COLOR,
        GL_TEXTURE_MAX_LEVEL, 0x813c, GL_GENERATE_MIPMAP, GL_TEXTURE_SWIZZLE_R,
        GL_TEXTURE_SWIZZLE_R + 1, GL_TEXTURE_SWIZZLE_R + 2, GL_TEXTURE_SWIZZLE_A,
        GL_TEXTURE_SWIZZLE_RGBA, 0, UINT32_MAX
    };
    for (unsigned k = 0; k < 256; ++k) {
        GLuint name = k % 11 ? 1 : 9, sampler = k % 7;
        GLenum target = k % 17 == 0 ? GL_TEXTURE_BUFFER : k % 13 ? GL_TEXTURE_2D : 0;
        left.texture.target = right.texture.target = target;
        left.texture.made = right.texture.made = k & 1;
        g_fmt[0].swz = MTLTextureSwizzleChannelsMake(k % 6, (k / 3) % 6, (k / 7) % 6, (k / 17) % 6);
        for (size_t j = 0; j < LENGTH(params); j++) {
            GLenum p = params[j];
            GLfloat f[4];
            GLint v[4];
            for (unsigned c = 0; c < 4; ++c) {
                v[c] = (int)(next() % 120000) - 60000;
                f[c] = (int32_t)next() / 0x1p26f;
                if (p >= GL_TEXTURE_SWIZZLE_R && p <= GL_TEXTURE_SWIZZLE_RGBA)
                    f[c] = (GLfloat)(v[c] = (k + c) % 6 < 4 ? GL_RED + (int)((k + c) % 4) : k % 2);
            }
            left.texture.smp_dirty = right.texture.smp_dirty = 0;
            BOTH(glTexParameteri, GL_TEXTURE_2D, p, v[0]);
            BOTH(glTexParameterf, GL_TEXTURE_2D, p, f[0]);
            BOTH(glTexParameterfv, GL_TEXTURE_2D, p, f);
            BOTH(glTexParameteriv, GL_TEXTURE_2D, p, v);
            BOTH(glTextureParameteri, name, p, v[0]);
            BOTH(glTextureParameterf, name, p, f[0]);
            BOTH(glTextureParameterfv, name, p, f);
            BOTH(glSamplerParameteri, sampler, p, v[0]);
            BOTH(glSamplerParameterf, sampler, p, f[0]);
            BOTH(glSamplerParameterfv, sampler, p, f);
            BOTH(glSamplerParameteriv, sampler, p, v);
        }
    }
    left.texture.target = right.texture.target = GL_TEXTURE_2D;
    const GLint extremes[] = {INT32_MIN, INT32_MAX, 0, 0x1000001};
    BOTH(glTexParameteriv, GL_TEXTURE_2D, GL_TEXTURE_SWIZZLE_RGBA, extremes);
    BOTH(glTexParameteriv, GL_TEXTURE_2D, GL_TEXTURE_BORDER_COLOR, extremes);
    BOTH(glSamplerParameteriv, 1, GL_TEXTURE_BORDER_COLOR, extremes);
}

static uint32_t bits(float x) { uint32_t v; memcpy(&v, &x, sizeof v); return v; }
static void compare_descriptor(id<MTLSamplerState> x, id<MTLSamplerState> y) {
    TestDescriptor *a = (id)x, *b = (id)y;
    assert((!a) == (!b));
    if (!a) return;
    assert(a.serial == b.serial && a.supportArgumentBuffers && b.supportArgumentBuffers);
    assert(a.magFilter == b.magFilter && a.minFilter == b.minFilter && a.mipFilter == b.mipFilter);
    assert(a.sAddressMode == b.sAddressMode && a.tAddressMode == b.tAddressMode && a.rAddressMode == b.rAddressMode);
    assert(a.borderColor == b.borderColor && a.maxAnisotropy == b.maxAnisotropy && a.compareFunction == b.compareFunction);
    assert(bits(a.lodMinClamp) == bits(b.lodMinClamp) && bits(a.lodMaxClamp) == bits(b.lodMaxClamp));
    assert(bits(a.lodBias) == bits(b.lodBias));
}
static void choose(int bound) {
    ++selections;
    @autoreleasepool {
        active = &left;
        id<MTLSamplerState> a = ref_sampler(&active->texture, bound ? so_of(1) : NULL);
        active = &right;
        id<MTLSamplerState> b = tex_sampler(&active->texture, bound ? so_of(1) : NULL);
        assert(left.requests == right.requests && nref == g_nsamp_cache);
        compare_descriptor(a, b);
        compare_descriptor(left.texture.smp, right.texture.smp);
        if (nref) {
            int i = nref - 1;
            assert(sizeof(skey) == sizeof g_sampler_keys.keys[0]);
            assert(!memcmp(&ref_cache[i].k, g_sampler_keys.keys[i], sizeof(skey)));
            compare_descriptor(ref_cache[i].s, g_samp_cache[i].s);
        }
        check();
    }
    assert(left.released == right.released);
}

static void reset(void) {
    left.texture.smp = nil;
    right.texture.smp = nil;
    release_reference();
    release_adapter();
    assert(nref == 0 && g_nsamp_cache == 0);
    assert(left.requests == left.released && right.requests == right.released);
}
static void test_cache(void) {
    static const int filters[] = {GL_NEAREST, GL_LINEAR, GL_NEAREST_MIPMAP_NEAREST, GL_NEAREST_MIPMAP_LINEAR,
                                  GL_LINEAR_MIPMAP_LINEAR, GL_LINEAR_MIPMAP_NEAREST, 0xbeef};
    static const int wraps[] = {GL_CLAMP, GL_CLAMP_TO_BORDER, GL_CLAMP_TO_EDGE, GL_REPEAT, GL_MIRRORED_REPEAT, -1};
    static const float edge[] = {0.f, -0.f, 0.5f, 0.5001f, 0.9f, 2.f, 14.7f, 17.f, -18.f, INFINITY, -INFINITY, NAN};
    for (rounds = 0; rounds < 2048; ++rounds) {
        if (rounds % 400 == 0) reset();
        samp_p p = SAMP_P0;
        p.minf = filters[rounds % LENGTH(filters)];
        p.magf = filters[rounds / 7 % LENGTH(filters)];
        p.ws = wraps[rounds % LENGTH(wraps)];
        p.wt = wraps[rounds / 6 % LENGTH(wraps)];
        p.wr = wraps[rounds / 36 % LENGTH(wraps)];
        p.cmode = rounds & 1;
        p.cfunc = GL_NEVER + rounds / 2 % 8;
        p.minlod = edge[(next() >> 16) % LENGTH(edge)];
        p.maxlod = edge[(next() >> 16) % LENGTH(edge)];
        p.aniso = edge[(next() >> 16) % LENGTH(edge)];
        p.lodbias = edge[(next() >> 16) % LENGTH(edge)];
        p.border[3] = edge[rounds % LENGTH(edge)];
        p.border[0] = edge[rounds / LENGTH(edge) % LENGTH(edge)];
        left.texture.target = right.texture.target = rounds % 3 ? GL_TEXTURE_2D : GL_TEXTURE_CUBE_MAP;
        left.texture.levels = right.texture.levels = rounds % 17;
        left.texture.maxlv = right.texture.maxlv = (int)(rounds % 13) - 2;
        left.texture.sp = right.texture.sp = p;
        left.texture.smp_dirty = right.texture.smp_dirty = 1;
        left.names[1]->sp = right.names[1]->sp = p;
        fail_creation = rounds % 41 == 1;
        choose(0); // Texture selected, including nil on device failure.
        choose(0); // Reuse unless nil.
        choose(1); // A distinct sampler object sharing the same key.
        BOTH(glSamplerParameterf, 1, GL_TEXTURE_LOD_BIAS, 0.375f);
        choose(1); // The texture keeps its own sampling state.
        choose(0);
    }
    reset();
    fail_creation = 0;
    for (int cycle = 0; cycle < 256; ++cycle) {
        // Same clamped range on single- and multi-level textures shares
        // the original cache slot, even with differing mip filters.
        left.texture.maxlv = right.texture.maxlv = 0;
        left.texture.levels = right.texture.levels = 1;
        left.names[1]->sp = right.names[1]->sp = SAMP_P0;
        choose(1);
        left.texture.levels = right.texture.levels = 3;
        choose(1);
        assert(nref == 1);
        BOTH(glSamplerParameterf, 1, GL_TEXTURE_LOD_BIAS, -0.f);
        choose(1);
        assert(nref == 2);
        reset();
    }
}


static void test_collisions(void) {
    // Distinct raw filter pairs with the same initial hash bucket. Even a
    // full cache must find existing states and leave new misses uncached.
    unsigned before = left.requests;
    for (int pass = 0; pass < 3; pass++) {
        for (int j = 0; j < 300; j++) {
            int i = pass & 1 ? 299 - j : j;
            samp_p p = SAMP_P0;
            p.minf = GL_NEAREST ^ i;
            p.magf = GL_LINEAR ^ (i << 7);
            left.names[1]->sp = right.names[1]->sp = p;
            choose(1);
        }
        assert(nref == 256 && left.requests == before + 300 + (unsigned)pass * 44);
    }
    reset();
}
int main(void) {
    @autoreleasepool {
        g_dev = [TestDevice new];
        test_objects();
        test_parameters();
        test_cache();
        test_collisions();
        const GLuint all[] = {1, 2, 3, 4, 5, 6};
        BOTH(glDeleteSamplers, 6, all);
        for (context = 0; context < 2; ++context) {
            for (GLuint u = 0; u < NUNITS; ++u) BOTH(glBindSampler, u, 0);
        }
        bindings();
        free(left.names);
        free(right.names);
        g_dev = nil;
    }
    printf("GL samplers: %u state comparisons, %u selections, %u descriptor requests, 512 shared-context rounds matched\n",
           calls, selections, left.requests);
}
