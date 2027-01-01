// Replay the pinned GL handlers and record every argument to the mock Metal
// encoder, including slice offsets, pass transitions and deferred PBO writes.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include "types.inc"

typedef struct {
    uint64_t words[256];
    size_t count;
    unsigned warnings;
    char diagnostic[256];
    GLint query;
    uint64_t uses[4];
    uint8_t destination[32768];
} Trace;
static Trace reference, adapted, *trace;
static uint8_t source[32768];
static unsigned round_id, fault;
static unsigned direct, staged, copies, slices, compute, clipped, failed, queries;
static unsigned g_n_blit;
static const uint64_t g_serial = 55;
static struct { GLuint read_fb; buf_bind_t pack_buf; int pack_align; struct { int pack_align; } transfer; } S;
static struct { int bits; } g_pend_clear;
#define RECORD(...) do { \
    uint64_t items[] = {__VA_ARGS__}; \
    assert(trace->count + sizeof items / sizeof *items <= sizeof trace->words / sizeof *trace->words); \
    memcpy(trace->words + trace->count, items, sizeof items); trace->count += sizeof items / sizeof *items; \
} while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; trace->warnings++; \
    snprintf(trace->diagnostic, sizeof trace->diagnostic, __VA_ARGS__); } } while (0)
#define gl_error(e) RECORD(2, (e))
static void gl_error_at(GLenum e, const char *fn) {
    RECORD(1,e); ++failed;
    snprintf(trace->diagnostic, sizeof trace->diagnostic, "%s", fn);
}
static void clears_flush(void) { RECORD(3); g_pend_clear.bits = 0; }
static void pass_end(void) { RECORD(4); }
static void dm_gfx_enter(void) { RECORD(5); }
static void dm_gfx_leave(void) { RECORD(6); }
static void cb_commit(void) { RECORD(7); }

@interface Surface : NSObject
@property NSUInteger width, height, depth, arrayLength, mipmapLevelCount, sampleCount;
@property MTLTextureType textureType;
@property MTLPixelFormat pixelFormat;
@end
@implementation Surface
@end
@interface Buffer : NSObject
@property void *contents;
@property NSUInteger length;
@end
@implementation Buffer
@end
static Surface *src, *dst;
static Buffer *transient, *pack;
static tex_t textures[2];
static rb_t render;
static buf_t pixels;
static int level, slice;
static tex_t *tex_of(GLuint name) { return name < 2 ? &textures[name] : NULL; }
static rb_t *rb_of(GLuint name) { return name == 2 ? &render : NULL; }
static tex_t *bound_tex(GLenum target) { (void)target; return fault == 1 ? NULL : &textures[1]; }
static int tex_make(tex_t *t, int use) {
    RECORD(8, use, t == &textures[1]);
    if (fault == 2) return 0;
    t->made = 1; return 1;
}
static id<MTLTexture> fb_color(GLuint fb, int draw, int *lv, int *sl) {
    RECORD(9, fb, draw);
    *lv = level; *sl = slice;
    return fault == 3 ? nil : (id<MTLTexture>)src;
}
static id<MTLBuffer> arena_alloc(size_t bytes, size_t *off) {
    *off = 256; RECORD(10, bytes);
    if (fault == 4) return nil;
    transient.length = *off + bytes;
    return (id<MTLBuffer>)transient;
}

@interface Recorder : NSObject
@end
@implementation Recorder
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)options {
    RECORD(11,n,options);
    if (fault == 5) return nil;
    assert(n <= sizeof source);
    transient.length = n;
    return (id<MTLBuffer>)transient;
}
- (id<MTLFunction>)newFunctionWithName:(NSString *)name {
    assert([name isEqualToString:@"read_bc_rgba8"]);
    RECORD(12);
    return fault == 6 ? nil : (id<MTLFunction>)self;
}
- (id<MTLComputePipelineState>)newComputePipelineStateWithFunction:(id<MTLFunction>)fn error:(NSError **)error {
    (void)error; assert(fn == (id<MTLFunction>)self);
    RECORD(13);
    return (id<MTLComputePipelineState>)self;
}
- (id<MTLBlitCommandEncoder>)blitCommandEncoder { RECORD(14); return (id<MTLBlitCommandEncoder>)self; }
- (id<MTLComputeCommandEncoder>)computeCommandEncoder { RECORD(15); return (id<MTLComputeCommandEncoder>)self; }
- (MTLCommandBufferStatus)status {
    return fault == 7 ? MTLCommandBufferStatusError : MTLCommandBufferStatusCompleted;
}
- (void)waitUntilCompleted { RECORD(16); }
- (void)endEncoding { RECORD(17); }
- (void)copyFromTexture:(id<MTLTexture>)t sourceSlice:(NSUInteger)ss sourceLevel:(NSUInteger)sl
           sourceOrigin:(MTLOrigin)o sourceSize:(MTLSize)s toTexture:(id<MTLTexture>)d
       destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl destinationOrigin:(MTLOrigin)doff {
    assert(t && d);
    ++copies;
    RECORD(18, ss, sl, o.x, o.y, o.z, s.width, s.height, s.depth, ds, dl, doff.x, doff.y, doff.z);
}
- (void)copyFromTexture:(id<MTLTexture>)t sourceSlice:(NSUInteger)ss sourceLevel:(NSUInteger)sl
           sourceOrigin:(MTLOrigin)o sourceSize:(MTLSize)s toBuffer:(id<MTLBuffer>)b
      destinationOffset:(NSUInteger)off destinationBytesPerRow:(NSUInteger)pitch destinationBytesPerImage:(NSUInteger)image {
    assert(t && b);
    if (b == (id<MTLBuffer>)pack) ++direct;
    else ++staged;
    RECORD(19, ss, sl, o.x, o.y, o.z, s.width, s.height, s.depth, b == (id<MTLBuffer>)pack, off, pitch, image);
}
- (void)copyFromBuffer:(id<MTLBuffer>)b sourceOffset:(NSUInteger)off sourceBytesPerRow:(NSUInteger)pitch
   sourceBytesPerImage:(NSUInteger)image sourceSize:(MTLSize)s toTexture:(id<MTLTexture>)d
      destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl destinationOrigin:(MTLOrigin)o {
    assert(b == (id<MTLBuffer>)transient && d);
    ++slices;
    RECORD(20, off, pitch, image, s.width, s.height, s.depth, ds, dl, o.x, o.y, o.z);
}
- (void)setComputePipelineState:(id<MTLComputePipelineState>)p {
    assert(p == (id<MTLComputePipelineState>)self); RECORD(21);
}
- (void)setTexture:(id<MTLTexture>)t atIndex:(NSUInteger)i { assert(t); RECORD(22, i); }
- (void)setBuffer:(id<MTLBuffer>)b offset:(NSUInteger)off atIndex:(NSUInteger)i {
    assert(b == (id<MTLBuffer>)transient); RECORD(23, off, i);
}
- (void)setBytes:(const void *)bytes length:(NSUInteger)len atIndex:(NSUInteger)i {
    const uint32_t *v = bytes; RECORD(24, len, i);
    for (size_t k = 0; k < len / sizeof *v; ++k) RECORD(v[k]);
}
- (void)dispatchThreads:(MTLSize)n threadsPerThreadgroup:(MTLSize)t {
    ++compute; RECORD(25, n.width, n.height, n.depth, t.width, t.height, t.depth);
}
@end
static Recorder *recorder;
#define g_dev ((id<MTLDevice>)recorder)
#define g_util ((id<MTLLibrary>)recorder)
static id<MTLCommandBuffer> cb_get(void) { RECORD(26); return (id<MTLCommandBuffer>)recorder; }

#include "lookup.inc"
#define GLB GL
#define BIGSTUB(fn)
#define GL(name, ret, ...) static ret original_##name(__VA_ARGS__)
// copy_image_extent compares previously validated signed coordinates with unsigned dimensions.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wsign-compare"
#include "original.inc"
#pragma clang diagnostic pop
#undef GL
#define GL(name, ret, ...) static ret staged_##name(__VA_ARGS__)
#define copy_image_impl new_copy_image
#define tex_copy new_tex_copy
#define g_read_bc_pso new_read_pso
#define readpix_impl new_readpix
#include "staged.inc"
#undef copy_image_impl
#undef tex_copy
#undef g_read_bc_pso
#undef readpix_impl

#define N(a) (sizeof(a) / sizeof *(a))
static void begin(int version) {
    trace = version ? &adapted : &reference;
    memset(trace, 0, __builtin_offsetof(Trace, destination));
    memset(trace->destination, 0xac, sizeof trace->destination);
    pack.contents = trace->destination;
    pack.length = sizeof trace->destination;
    transient.contents = source;
    pixels.mb = fault == 8 ? nil : (id<MTLBuffer>)pack;
    pixels.size = pack.length;
    pixels.use = 0; pixels.write_use = 9;
    textures[0].use = textures[1].use = 0;
    textures[0].made = textures[1].made = round_id % 3 != 1;
    g_n_blit = 0;
    g_pend_clear.bits = round_id % 2;
    S.pack_buf.obj = NULL;
    g_read_bc_pso = new_read_pso = nil;
}

static void finish(int version, const char *phase) {
    RECORD(27, g_n_blit, g_pend_clear.bits, textures[0].made, textures[1].made);
    trace->uses[0] = textures[0].use; trace->uses[1] = textures[1].use;
    trace->uses[2] = pixels.use; trace->uses[3] = pixels.write_use;
    if (version && memcmp(&reference, &adapted, sizeof reference)) {
        fprintf(stderr, "%s mismatch in round %u\n", phase, round_id);
        abort();
    }
}
static void setup(unsigned i, GLenum target, int f, unsigned w, unsigned h, unsigned d) {
    Surface *image = i ? dst : src;
    image.width = w; image.height = h; image.depth = d; image.arrayLength = d;
    image.mipmapLevelCount = 6; image.sampleCount = 1; image.pixelFormat = g_fmt[f].pf;
    image.textureType = target == GL_TEXTURE_3D ? MTLTextureType3D : MTLTextureType2D;
    tex_t *t = &textures[i];
    t->levels = 6; t->slevels = 0; t->defined = 1;
    t->target = target; t->fmt = f; t->ifmt = 0x8058; t->w = w; t->h = h; t->d = d;
    t->tex = (id<MTLTexture>)image;
}
static void test_copy(unsigned n) {
    static const GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_3D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_2D_ARRAY};
    GLenum st = targets[n % 4], dt = targets[(n / 4) % 4];
    int sf = F_RGBA8, df = F_RGBA8;
    switch ((n / 16) % 7) {
        case 0: sf = F_BC1; df = F_RGBA16F; break;
        case 1: sf = F_RGBA32F; df = F_BC3; break;
        case 2: sf = df = F_BC4; break;
        case 3: sf = F_BGRA8; break;
        case 4: sf = F_BC1; break;
        case 5: sf = df = F_BC3; break;
    }
    setup(0, st, sf, 31, 29, 9);
    setup(1, dt, df, 32, 32, 7);
    render.tex = (id<MTLTexture>)src; render.fmt = sf;
    copy_image_args a = {{0, st, 0, 0, 0, 0}, {1, dt, 0, 0, 0, 0}, 8, 8, 1};
    switch ((n / 112) % 17) {
        case 0: a.src = (copy_image_t){2, GL_RENDERBUFFER, 0, 0, 0, 0}; break;
        case 1: a.src.x = 2; a.src.y = 3; break;
        case 2: a.w = 31; a.h = 29; break;
        case 3: a.w = 32; a.h = 32; break;
        case 4: a.w = 1; a.h = 2; break;
        case 5: a.src.level = 2; a.dst.level = 1; break;
        case 6: a.d = 4; break;
        case 7: a.src.z = 2; a.dst.z = 1; a.d = 2; break;
        case 8: a.src.x = -1; break;
        case 9: a.dst.level = 6; break;
        case 10: a.dst.x = 28; break;
        case 11: a.dst.z = 7; break;
        case 12: dst.sampleCount = 4; break;
        case 13: a.h = -1; break;
        case 14: a.d = 0; break;
        case 15: a.src.x = 24; a.src.y = 24; break;
    }
    for (int v = 0; v < 2; ++v) {
        begin(v); (v ? new_copy_image : copy_image_impl)(&a); finish(v,"copy");
    }
}
static void test_slice(unsigned n) {
    static const GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY, GL_TEXTURE_CUBE_MAP_POSITIVE_X + 3};
    GLenum target = targets[n % N(targets)];
    setup(0, n % 3 ? GL_TEXTURE_2D : GL_TEXTURE_3D, F_RGBA8, 63, 47, 5);
    setup(1, target, n % 21 ? F_RGBA8 : F_RGBA16F, 51, 37, 4);
    level = (n / 4) % 3; slice = n % 5;
    int lv = (n / 13) % 8 - 1;
    int zo = target == GL_TEXTURE_3D || target == GL_TEXTURE_2D_ARRAY ? n % 6 : 0;
    int x = (int)(n % 33) - 15, y = (int)(n % 27) - 12;
    for (int v = 0; v < 2; ++v) {
        begin(v);
        (v ? new_tex_copy : tex_copy)(target, lv, n % 9, n % 5, zo, x, y, 17 + n % 8, 23);
        if (g_n_blit) ++clipped;
        finish(v,"slice");
    }
}
static void test_read(unsigned n) {
    static const struct { int f; GLenum format, type; } cases[] = {
        {F_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE}, {F_SRGBA8, GL_RGBA, GL_UNSIGNED_BYTE},
        {F_BGRA8, GL_RGBA, GL_UNSIGNED_BYTE}, {F_RGBA16F, GL_RGBA, GL_HALF_FLOAT},
        {F_RGBA32F, GL_RGBA, GL_FLOAT}, {F_R16UI, GL_RED_INTEGER, GL_UNSIGNED_SHORT},
        {F_RG32UI, GL_RG_INTEGER, GL_UNSIGNED_INT}, {F_RGBA32UI, GL_RGBA_INTEGER, GL_UNSIGNED_INT},
        {F_BC1, GL_RGBA, GL_UNSIGNED_BYTE}, {F_BC2, GL_RGBA, GL_UNSIGNED_BYTE},
        {F_BC3, GL_RGBA, GL_UNSIGNED_BYTE}, {F_BC4, GL_RGBA, GL_UNSIGNED_BYTE},
        {F_RGBA8, GL_RED, GL_UNSIGNED_BYTE}, {F_BC7, GL_RGBA, GL_UNSIGNED_BYTE},
        {F_RGBA8, GL_RGBA, GL_HALF_FLOAT}, {F_BGRA8, GL_RGBA, GL_UNSIGNED_BYTE}
    };
    unsigned k = n % N(cases);
    int w = (n / N(cases)) % 63 + 1, h = (n / 13) % 11 + 1;
    setup(0, GL_TEXTURE_2D, cases[k].f, w, h, 1);
    setup(1, GL_TEXTURE_2D, cases[k].f, w, h, 1);
    if (n % 41 == 0) src.textureType = MTLTextureType3D;
    level = n % 2; slice = n % 5;
    GLenum target = n % 11 ? 0 : GL_TEXTURE_2D;
    if (n % 7 == 0) target = GL_TEXTURE_CUBE_MAP_POSITIVE_X + (n % 6);
    if (n % 61 == 0) target = GL_TEXTURE_2D_ARRAY;
    for (int v = 0; v < 2; ++v) {
        begin(v);
        readpix_args a = {1,2,w,h,cases[k].format,cases[k].type,trace->destination+3,target,(int)(n % 6)};
        if (n % 17 == 0) a.level = -1;
        if (n % 37 == 0) a.w = 0;
        S.pack_align = S.transfer.pack_align = 1 << ((n / 29) % 4);
        if (n % 3 == 0) {
            S.pack_buf.obj = &pixels;
            a.data = (void *)(uintptr_t)(n % 17);
            if (n % 9 == 0) pixels.size = n % 431;
            if (n % 57 == 0) a.data = (void *)UINTPTR_MAX;
        } else if (n % 151 == 0) a.data = NULL;
        (v ? new_readpix : readpix_impl)(&a);
        finish(v,"read");
    }
}
static void test_level(unsigned n) {
    static const GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP_POSITIVE_X+2, GL_TEXTURE_2D_ARRAY, GL_TEXTURE_3D};
    static const GLenum params[] = {0x1000, 0x1001, 0x8071, 0x1003, 0x86a1, 0x86a0, 0};
    GLenum target = targets[n % 4];
    int f = (n / 4) % F_N;
    setup(1, target, f, 1 + n % 61, 3 + n % 13, 1 + n % 5);
    int lv = (int)((n / 7) % 19)-1;
    textures[1].slevels = n % 10;
    textures[1].defined = 1 << (n % 16);
    for (int v = 0; v < 2; ++v) {
        begin(v);
        for (size_t k = 0; k < N(params); ++k) {
            trace->query = -13;
            (v ? staged_glGetTexLevelParameteriv : original_glGetTexLevelParameteriv)(target, lv, params[k], &trace->query);
            RECORD(28, trace->query);
            if (v) ++queries;
        }
        finish(v,"level");
    }
    for (int v = 0; v < 2; ++v) {
        begin(v);
        (v ? staged_glGetCompressedTexImage : original_glGetCompressedTexImage)(target, lv, n % 23 ? trace->destination : NULL);
        finish(v,"compressed");
    }
}

// The original compressed path only has a usable CPU destination. Compare
// that path with the same destination reached via a pack-buffer offset, then
// verify the bridge rejects invalid ranges before issuing any commands.
static void test_compressed_buffer(unsigned n) {
    GLenum target = n % 3 == 0 ? GL_TEXTURE_2D_ARRAY :
                    n % 3 == 1 ? GL_TEXTURE_2D : GL_TEXTURE_CUBE_MAP_POSITIVE_X + n % 6;
    int f = n % 2 ? F_BC1 : F_BC3;
    int lv = (n / 3) % 5;
    setup(1, target, f, 13 + n % 27, 5 + n % 17, 1 + n % 4);
    size_t offset = n % 4 ? n % 127 : 0;
    size_t length = fmt_pitch(f, umax(1, textures[1].w >> lv)) *
                    fmt_rows(f, umax(1, textures[1].h >> lv)) *
                    (target == GL_TEXTURE_2D_ARRAY ? textures[1].d : 1);
    fault = n % 31 == 0 ? 7 : n % 37 == 0 ? 5 : 0;
    begin(0);
    original_glGetCompressedTexImage(target, lv, trace->destination + offset);
    if (!fault) pixels.write_use = 0;
    finish(0, "pack");
    begin(1);
    S.pack_buf.obj = &pixels;
    pixels.size = offset + length;
    staged_glGetCompressedTexImage(target, lv, (void *)offset);
    finish(1, "pack");

    fault = 0;
    begin(1);
    S.pack_buf.obj = &pixels;
    pixels.size = offset + length - 1;
    switch (n % 5) {
        case 0: pixels.mb = nil; break;
        case 1: offset = UINTPTR_MAX; break;
        case 2: pack.contents = NULL; ++pixels.size; break;
        case 3: pack.length = pixels.size; ++pixels.size; break;
        default: break;
    }
    staged_glGetCompressedTexImage(target, lv, (void *)offset);
    assert(trace->count == 2 && trace->words[0] == 2 && trace->words[1] == GL_INVALID_OPERATION);
    assert(pixels.write_use == 9);
    for (size_t i = 0; i < sizeof trace->destination; ++i) assert(trace->destination[i] == 0xac);
}

int main(void) {
    @autoreleasepool {
        src = [Surface new]; dst = [Surface new];
        transient = [Buffer new]; pack = [Buffer new]; recorder = [Recorder new];
        for (size_t i = 0; i < sizeof source; ++i) source[i] = (uint8_t)(i * 197 + i / 271);
        for (round_id = 0; round_id < 8192; ++round_id) {
            fault = round_id % 37;
            test_copy(round_id);
            test_slice(round_id);
            test_read(round_id);
            test_level(round_id);
        }
        for (unsigned i = 0; i < 512; ++i) test_compressed_buffer(i);
        assert(direct && staged && copies && slices && compute && clipped && failed);
        printf("GL image transfers matched %u rounds, %u queries, %u texture copies, %u block blits, %u direct PBO writes and %u compute calls\n",
               round_id,queries,copies/2,slices/2,direct/2,compute/2);
    }
}
