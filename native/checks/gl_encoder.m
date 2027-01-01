// No Metal objects or GPU. Only SDK enums and plain value types are shared.
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef void buf_t, rb_t, tex_t, so_t;
#include "layout.inc"
static gl_state S = GL_STATE_DEFAULT;
static vao_t vao;
static vao_t *cur_vao(void) { return &vao; }
typedef struct { char key[17]; int na; shattr *a; } shinfo;
typedef struct {
    const shinfo *si[2];
    id<MTLFunction> fn[2], no_depth;
    pent_t *pc;
    int npc, cappc;
    int8_t amap[16];
} prog_t;
static prog_t g_ffp, program;
static unsigned g_n_pso, round_id, depth_count, pipeline_count, calls, diagnostics;

static void record(const void *data, size_t size) {
    if (fwrite(data, 1, size, stdout) != size) abort();
}
#define SAVE(value) do { __auto_type entry = (value); record(&entry, sizeof entry); } while (0)
#define GLOG(...) do { ++diagnostics; if (0) fprintf(stderr, __VA_ARGS__); } while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; GLOG(__VA_ARGS__); } } while (0)

// Generic CPU stand-in for descriptor subobjects and their indexed arrays.
@interface Descriptor : NSObject
@property(nonatomic, strong) id<MTLFunction> vertexFunction, fragmentFunction;
@property(nonatomic, strong) Descriptor *vertexDescriptor, *frontFaceStencil, *backFaceStencil;
@property(nonatomic, readonly) NSArray<Descriptor *> *attributes, *layouts, *colorAttachments;
@property(nonatomic) NSUInteger format, offset, bufferIndex, stride, stepFunction, stepRate;
@property(nonatomic) NSUInteger pixelFormat, writeMask, blendingEnabled, readMask;
@property(nonatomic) NSUInteger sourceRGBBlendFactor, destinationRGBBlendFactor;
@property(nonatomic) NSUInteger sourceAlphaBlendFactor, destinationAlphaBlendFactor;
@property(nonatomic) NSUInteger rgbBlendOperation, alphaBlendOperation;
@property(nonatomic) NSUInteger depthAttachmentPixelFormat, stencilAttachmentPixelFormat;
@property(nonatomic) NSUInteger depthCompareFunction, depthWriteEnabled, stencilCompareFunction;
@property(nonatomic) NSUInteger stencilFailureOperation, depthFailureOperation, depthStencilPassOperation;
+ (instancetype)vertexDescriptor;
@end
@implementation Descriptor {
    NSArray *_attrs, *_layouts, *_colors;
}
+ (instancetype)vertexDescriptor { return [self new]; }
- (instancetype)init {
    if ((self = [super init])) {
        _stepRate = 1;
        _writeMask = MTLColorWriteMaskAll;
        _depthCompareFunction = MTLCompareFunctionAlways;
    }
    return self;
}
static NSArray *make_list(int count) {
    NSMutableArray *items = [NSMutableArray new];
    while (count--) [items addObject:[Descriptor new]];
    return items;
}
- (NSArray *)attributes { if (!_attrs) _attrs = make_list(16); return _attrs; }
- (NSArray *)layouts { if (!_layouts) _layouts = make_list(31); return _layouts; }
- (NSArray *)colorAttachments { if (!_colors) _colors = make_list(NGL_COLORS); return _colors; }
@end
#define MTLVertexDescriptor Descriptor
#define MTLRenderPipelineDescriptor Descriptor
#define MTLRenderPipelineColorAttachmentDescriptor Descriptor
#define MTLDepthStencilDescriptor Descriptor
#define MTLStencilDescriptor Descriptor

static NSMutableArray *states;
static id<MTLFunction> fragment, without_depth;
@interface Device : NSObject
@end
@implementation Device
- (id<MTLRenderPipelineState>)newRenderPipelineStateWithDescriptor:(Descriptor *)pd error:(NSError **)error {
    assert(error && !*error);
    ++pipeline_count;
    SAVE(pd.fragmentFunction == fragment);
    SAVE(pd.fragmentFunction == without_depth);
    SAVE(pd.depthAttachmentPixelFormat);
    SAVE(pd.stencilAttachmentPixelFormat);
    Descriptor *vd = pd.vertexDescriptor;
    for (int i = 0; i < 16; ++i) {
        Descriptor *a = vd.attributes[i], *b = vd.layouts[30-i];
        SAVE(a.format); SAVE(a.offset); SAVE(a.bufferIndex);
        SAVE(b.stride); SAVE(b.stepFunction); SAVE(b.stepRate);
    }
    for (Descriptor *c in pd.colorAttachments) {
        SAVE(c.pixelFormat); SAVE(c.writeMask); SAVE(c.blendingEnabled);
        SAVE(c.sourceRGBBlendFactor); SAVE(c.destinationRGBBlendFactor);
        SAVE(c.sourceAlphaBlendFactor); SAVE(c.destinationAlphaBlendFactor);
        SAVE(c.rgbBlendOperation); SAVE(c.alphaBlendOperation);
    }
    // A failed pipeline is cached too.
    return round_id % 29 ? (id)[NSObject new] : nil;
}
- (id<MTLDepthStencilState>)newDepthStencilStateWithDescriptor:(Descriptor *)d {
    ++depth_count;
    SAVE(d.depthCompareFunction); SAVE(d.depthWriteEnabled);
    for (int i = 0; i < 2; ++i) {
        Descriptor *s = i ? d.backFaceStencil : d.frontFaceStencil;
        SAVE(s != nil); SAVE(s.stencilCompareFunction);
        SAVE(s.stencilFailureOperation); SAVE(s.depthFailureOperation);
        SAVE(s.depthStencilPassOperation); SAVE(s.readMask); SAVE(s.writeMask);
    }
    // Retain stable identities for cache-full cases as well.
    [states addObject:[NSObject new]];
    return (id)states.lastObject;
}
@end
static Device *g_dev;

static void command(uint8_t tag) { SAVE(tag); ++calls; }
@interface Encoder : NSObject
@end
@implementation Encoder
- (void)setViewport:(MTLViewport)vp { command(1); SAVE(vp); }
- (void)setScissorRect:(MTLScissorRect)sc { command(2); SAVE(sc); }
- (void)setCullMode:(MTLCullMode)c { command(3); SAVE(c); }
- (void)setFrontFacingWinding:(MTLWinding)w { command(4); SAVE(w); }
- (void)setTriangleFillMode:(MTLTriangleFillMode)mode { command(5); SAVE(mode); }
- (void)setDepthBias:(float)b slopeScale:(float)s clamp:(float)c { command(6); SAVE(b); SAVE(s); SAVE(c); }
- (void)setStencilFrontReferenceValue:(uint32_t)f backReferenceValue:(uint32_t)b { command(7); SAVE(f); SAVE(b); }
- (void)setBlendColorRed:(float)r green:(float)g blue:(float)b alpha:(float)a {
    command(8); SAVE(r); SAVE(g); SAVE(b); SAVE(a);
}
- (void)setDepthStencilState:(id<MTLDepthStencilState>)state {
    command(9);
    NSUInteger index = [states indexOfObjectIdenticalTo:state];
    assert(index != NSNotFound);
    SAVE(index);
}
@end
static id<MTLRenderCommandEncoder> g_enc;
#include "entries.inc"

static int build(prog_t *p, pkey_t *out) {
#include "key.inc"
    *out = k;
    return 1;
}

#define COUNT(a) (sizeof(a) / sizeof(*(a)))
static uint32_t seed = 0xfda98147;
static uint32_t word(void) { seed = seed * 1664525u + 1013904223u; return seed; }
static float number(void) { return (int32_t)word() / 0x1.0p30f; }

static uint8_t active;
static unsigned failed, clears, quads, flushed;
static void fb_size(GLuint fb, uint32_t *w, uint32_t *h) {
    assert(fb == S.fb);
    *w = P.w; *h = P.h;
}
static uint8_t draw_colors(void) { return active; }
static void pass_begin(int i) {
    command(10); SAVE(i);
    P.open = !(failed & (1u << i));
}
static int pass_ensure(void) {
    command(11);
    P.open = !(failed & 1);
    return P.open;
}
static void pass_end(void) { command(12); P.open = 0; }
static void clears_flush(void) {
    command(13);
    if (g_pend_clear.bits) {
        ++flushed;
        record(&g_pend_clear, sizeof g_pend_clear);
        memset(&g_pend_clear, 0, sizeof g_pend_clear);
        P.open = 0;
    }
}
static void clear_quad(int bits, const GLfloat *color, unsigned cmask) {
    command(14); ++quads;
    SAVE(bits); SAVE(cmask); record(color, 16);
#include "quad.inc"
    SAVE(pf); SAVE(key); SAVE(d_clr); SAVE(s_clr); SAVE(dkey);
}
#include "clear.inc"

static void clear_cases(unsigned i) {
    const uint8_t outputs[] = {0, 1, 2, 3, 0x80, 0xaa, 0xff};
    for (unsigned j = 0; j < 4; ++j) {
        float color[4] = {number(), number(), number(), number()};
        S.fb = j < 2 ? i % 3 : (i + 1) % 3;
        S.clear_d = number(); S.clear_s = (int)word();
        S.dmask = (i >> 1) & 1;
        // A full-size box with a partial stencil or color write mask
        // must still use a quad. The last case clips the box itself.
        S.st[0].wmask = j == 2 && (i & 1) ? word() >> 8 : UINT32_MAX;
        S.scissor = j != 0;
        S.sc[0] = j == 3 ? 12 : -10;
        S.sc[1] = -5;
        S.sc[2] = (int)P.w + 10;
        S.sc[3] = (int)P.h + 5;
        for (int k = 0; k < NGL_COLORS; k++)
            S.cmask[k] = j < 2 || (j == 2 && (i & 1)) ? 15 : (word() >> 8) & 15;
        active = outputs[(i + j) % COUNT(outputs)];
        P.open = (i + j) & 1;
        failed = i % 17 == 0 ? 0xff : word() & 511;
        uint32_t mask = (i & 1 ? GL_STENCIL_BUFFER_BIT : 0) |
                        (i & 4 ? GL_DEPTH_BUFFER_BIT : 0) | GL_COLOR_BUFFER_BIT;
        uint8_t colors = j & 1 ? (uint8_t)(word() >> 8) : UINT8_MAX;
        clear_buffers(mask, colors, color);
        ++clears;
        SAVE(P.open);
        record(&g_pend_clear, sizeof g_pend_clear);
    }
}

static void set_state(unsigned n) {
    static const GLenum faces[] = {GL_FRONT, GL_BACK, GL_FRONT_AND_BACK, 0};
    static const GLenum op[] = {GL_KEEP, 0, GL_REPLACE, GL_INCR, GL_DECR, GL_INVERT, GL_INCR_WRAP, GL_DECR_WRAP, UINT32_MAX};
    static const GLenum factors[] = {0, 1, GL_SRC_COLOR, GL_ONE_MINUS_SRC_COLOR, GL_SRC_ALPHA,
        GL_ONE_MINUS_SRC_ALPHA, GL_DST_ALPHA, GL_ONE_MINUS_DST_ALPHA, GL_DST_COLOR,
        GL_ONE_MINUS_DST_COLOR, GL_SRC_ALPHA_SATURATE, 0x8001, 0x8002, 0x8003, 0x8004, UINT32_MAX};
    static const GLenum eq[] = {GL_FUNC_ADD, GL_FUNC_SUBTRACT, GL_FUNC_REVERSE_SUBTRACT, GL_MIN, GL_MAX, 0};
    static const MTLPixelFormat colors[] = {MTLPixelFormatInvalid, MTLPixelFormatRGBA8Unorm, MTLPixelFormatR16Uint,
        MTLPixelFormatRG32Uint, MTLPixelFormatRGBA32Uint, MTLPixelFormatRGBA16Float, MTLPixelFormatBGRA8Unorm};
    P.w = n == 0 ? 0 : 1 + word() % 8192;
    P.h = 1 + word() % 4096;
    P.dpf = n % 3 ? MTLPixelFormatDepth32Float : MTLPixelFormatInvalid;
    P.spf = n % 5 ? MTLPixelFormatStencil8 : MTLPixelFormatInvalid;
    for (int i = 0; i < NGL_COLORS; ++i) {
        P.cpf[i] = n % 19 ? colors[(n + i) % COUNT(colors)] : 0;
        S.cmask[i] = (uint8_t)(n + i);
    }
    S.dmask = n & 1;
    S.depth = n % 4 != 1;
    S.dfunc = GL_NEVER + ((n / 3) & 7);
    S.stencil = n % 7 != 1;
    for (unsigned i = 0; i < 2; ++i) {
        S.st[i] = (stface_t){GL_NEVER + ((n + i) & 7), op[(n+i)%COUNT(op)], op[(n+i+2)%COUNT(op)],
            op[(n+i+4)%COUNT(op)], (int)word(), word() >> 16, word() >> 16};
    }
    S.blend = n % 5 != 2;
    S.bsrc = factors[n % COUNT(factors)];
    S.bdst = factors[(n + 2) % COUNT(factors)];
    S.bsa = factors[(n + 4) % COUNT(factors)];
    S.bda = factors[(n + 1) % COUNT(factors)];
    S.eqc = eq[n % COUNT(eq)];
    S.eqa = eq[(n / 3) % COUNT(eq)];
    S.clip_origin = n & 1 ? GL_UPPER_LEFT : GL_LOWER_LEFT;
    S.front = n & 2 ? GL_CW : GL_CCW;
    S.cull = n % 3 != 0;
    S.cull_face = faces[(n / 7) % COUNT(faces)];
    S.lines = (n >> 2) & 1;
    S.poffset_line = (n >> 3) & 1;
    S.poffset = (n >> 4) & 1;
    S.pfactor = number(); S.punits = number();
    S.scissor = n % 4 != 0;
    for (int k = 0; k < 4; ++k) {
        S.blend_c[k] = number();
        S.vp[k] = (int)(word() % 16384) - (k < 2 ? 4096 : 0);
        S.sc[k] = (int)(word() % 16384) - (k < 2 ? 8192 : 1024);
    }
    if (n % 5 == 0) S.vp[2] = S.vp[3] = 0;
    if (n % 11 == 0) S.vp[2] = 0;
    S.dnear = n % 41 == 0 ? NAN : number();
    S.dfar = n % 43 == 0 ? -0.f : number();
    if (n % 13 == 0) S.blend_c[2] = NAN;
}

static void pipeline(unsigned n) {
    static const GLenum types[] = {GL_BYTE, GL_UNSIGNED_BYTE, GL_SHORT, GL_UNSIGNED_SHORT, GL_INT,
        GL_UNSIGNED_INT, GL_FLOAT, GL_HALF_FLOAT, GL_INT_2_10_10_10_REV, GL_UNSIGNED_INT_2_10_10_10_REV, UINT32_MAX};
    static const GLsizei strides[] = {0, 1, 2, 3, 4, 8, 13, 16, 64, 65532, 65533, 65535, 65536, 65537};
    prog_t *p = n & 1 ? &g_ffp : &program;
    shattr inputs[16] = {0};
    shinfo info = {.na = n % 17, .a = n % 17 ? inputs : NULL};
    p->si[0] = p->si[1] = &info;
    p->fn[1] = n % 5 ? fragment : nil;
    p->no_depth = n & 2 ? without_depth : nil;
    for (unsigned i = 0; i < 16; ++i) {
        inputs[i].slot = (i + n) % 16;
        p->amap[i] = (int8_t)((15 - i + n) % 16);
        vao.a[i] = (vattr_t){.on = (n + i) % 9 != 0, .size = (n + i) % 7,
            .norm = (n >> (i % 5)) & 1, .bind = (n+i)%3 ? 0 : (i+3)%16+1,
            .type = types[(n+3*i)%COUNT(types)]};
        vao.b[i] = (vbind_t){.stride = strides[(n+i)%COUNT(strides)], .div = i % 3 ? word() >> 24 : 0,
            .client = (n + i + 1) & 1};
    }
    pkey_t key;
    assert(build(p, &key));
    SAVE(key);
    id<MTLRenderPipelineState> result = pso_get(p, &key);
    assert((result == nil) == (n % 29 == 0));
    assert(pso_get(p, &key) == result && p->npc == 1);
    if (p->pc[0].pso) (void)CFBridgingRelease(p->pc[0].pso);
    p->npc = 0;
}

static void update(void) {
    int before = g_ndss_cache;
    enc_state();
    // The first two fields contain process-local ARC object identities.
    record(&E.cull, sizeof E - __builtin_offsetof(__typeof__(E), cull));
    SAVE(g_ndss_cache);
    if (before < g_ndss_cache) record(&g_dss_cache[before].k, sizeof(dkey));
    SAVE(calls); SAVE(diagnostics);
}

int main(void) {
    @autoreleasepool {
        states = [NSMutableArray new];
        g_dev = [Device new]; g_enc = (id)[Encoder new];
        fragment = (id)[NSObject new]; without_depth = (id)[NSObject new];
        for (unsigned i = 0; i < 512; i++) {
            SAVE(mtl_color_mask(i));
            SAVE(color_is_uint((MTLPixelFormat)i));
        }
        for (round_id = 0; round_id < 512; ++round_id) @autoreleasepool {
            SAVE(round_id);
            if (round_id % 19 == 0) enc_reset();
            set_state(round_id);
            pipeline(round_id);
            update();
            update();
            S.st[0].ref ^= 0x123;
            S.st[1].mask ^= 0xffff0000u;
            S.clip_origin = S.clip_origin == GL_LOWER_LEFT ? GL_UPPER_LEFT : GL_LOWER_LEFT;
            S.scissor ^= 1;
            update();
            S.blend ^= 1; S.lines ^= 1;
            S.cull_face = GL_BACK;
            update();
            clear_cases(round_id);
        }
        assert(clears == 2048 && quads > 200 && flushed > 200);
        assert(pipeline_count == round_id && g_n_pso == 494);
        assert(g_ndss_cache == 128 && depth_count > 128 && diagnostics > 0);
        SAVE(depth_count); SAVE(g_n_pso);
        free(g_ffp.pc); free(program.pc);
    }
    return 0;
}
