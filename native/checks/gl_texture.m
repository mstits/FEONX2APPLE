// ARC is part of this comparison. A mock device returns the descriptor as
// its texture. It must stay alive through pending writes and mip expansion.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef void buf_t;
#include "types.inc"

typedef struct {
    unsigned requests, released, writes, clears, blits, copies, mips, passes, commits, logs, count;
    uint64_t serial, events[1024];
    char message[192];
} Trace;
static Trace reference, staged, *trace;
static tex_t left, right;
static unsigned round_id, steps, writes, descriptors, expansions, failures;
static int fail_at, swizzle;
static uint64_t g_serial;
static int g_n_blit;
#define EVENT(...) do { const uint64_t v[] = {__VA_ARGS__}; \
    assert(trace->count + sizeof v / sizeof *v <= 1024); \
    memcpy(trace->events + trace->count, v, sizeof v); trace->count += sizeof v / sizeof *v; \
} while (0)
#define GLOG(...) do { trace->logs++; snprintf(trace->message, sizeof trace->message, __VA_ARGS__); } while (0)
#define OLOG GLOG
#define RED1(...) do { static int warned; if (!warned) { warned = 1; GLOG(__VA_ARGS__); } } while (0)

@interface Descriptor : NSObject
@property(nonatomic) NSUInteger width, height, depth, arrayLength, mipmapLevelCount;
@property(nonatomic) MTLTextureType textureType;
@property(nonatomic) MTLPixelFormat pixelFormat;
@property(nonatomic) MTLTextureUsage usage;
@property(nonatomic) MTLStorageMode storageMode;
@property(nonatomic) MTLTextureSwizzleChannels swizzle;
@property(nonatomic) Trace *owner;
@end
@implementation Descriptor
- (instancetype)init {
    if ((self = [super init])) {
        _depth = _arrayLength = 1;
        _swizzle = MTLTextureSwizzleChannelsDefault;
    }
    return self;
}
- (void)dealloc { _owner->released++; }
@end
#define MTLTextureDescriptor Descriptor

@interface Device : NSObject
@end
@implementation Device
- (id<MTLTexture>)newTextureWithDescriptor:(Descriptor *)d {
    d.owner = trace;
    ++trace->requests;
    EVENT(1,d.textureType,d.pixelFormat,d.width,d.height,d.depth,d.arrayLength,d.mipmapLevelCount,d.usage,d.storageMode,
          d.swizzle.red,d.swizzle.green,d.swizzle.blue,d.swizzle.alpha);
    if (trace->requests == (unsigned)fail_at) { ++failures; return nil; }
    return (id)d;
}
@end
static Device *g_dev;

@interface Commands : NSObject
@property(nonatomic, copy) NSString *label;
@end
@implementation Commands
- (id<MTLCommandBuffer>)commandBuffer { EVENT(2); return (id)self; }
- (id<MTLBlitCommandEncoder>)blitCommandEncoder { EVENT(3); return (id)self; }
- (void)copyFromTexture:(id<MTLTexture>)src sourceSlice:(NSUInteger)s sourceLevel:(NSUInteger)l
              toTexture:(id<MTLTexture>)dst destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl
             sliceCount:(NSUInteger)count levelCount:(NSUInteger)n {
    assert(src && dst && src != dst && src.width == dst.width && src.height == dst.height);
    EVENT(4,s,l,ds,dl,count,n);
    ++trace->copies;
}
- (void)generateMipmapsForTexture:(id<MTLTexture>)t {
    assert(t && t.mipmapLevelCount > 1);
    EVENT(5,t.mipmapLevelCount);
    ++trace->mips;
}
- (void)endEncoding { EVENT(6); }
@end
static Commands *g_q;
static id<MTLCommandBuffer> g_cb;
static void pass_end(void) { EVENT(7); ++trace->passes; }
static id<MTLCommandBuffer> cb_get(void) { EVENT(8); return g_cb; }
static void dm_gfx_enter(void) { EVENT(9); }
static void cb_commit_one(id<MTLCommandBuffer> cb) { assert(cb != g_cb); EVENT(10); ++trace->commits; }
static void dm_gfx_leave(void) { EVENT(11); }
static void tex_clear_flush(const tex_t *t) { assert(t); ++trace->clears; EVENT(12); }
static MTLTextureSwizzleChannels tex_swz(const tex_t *t) {
    return swizzle ? MTLTextureSwizzleChannelsMake(2,2,2,3) : g_fmt[t->fmt].swz;
}
static void tex_write(tex_t *t, int face, int lv, uint32_t x, uint32_t y, uint32_t z, uint32_t w, uint32_t h, const void *data, size_t pitch) {
    assert(t->tex && data);
    size_t count = pitch * fmt_rows(t->fmt, h);
    const uint8_t *bytes = data;
    uint64_t digest = 0;
    for (size_t i = 0; i < count; i++) digest = (digest ^ bytes[i]) * 1099511628211ull;
    EVENT(13,face,lv,x,y,z,w,h,pitch,digest,t->use);
    ++trace->writes;
}

#define tex_drop ref_drop
#define tex_make ref_make
#define tex_image ref_image
#define tex_storage_set ref_storage
#define tex_generate_mipmap ref_mipmap
#include "original.inc"
#undef tex_generate_mipmap
#undef tex_storage_set
#undef tex_image
#undef tex_make
#undef tex_drop
#include "adapter.inc"

static void start(Trace *t) {
    trace = t;
    g_serial = trace->serial;
    g_n_blit = (int)trace->blits;
}
static void finish(void) {
    trace->serial = g_serial;
    trace->blits = (unsigned)g_n_blit;
}
static void check(const char *step) {
    ++steps;
    assert(left.target == right.target && left.fmt == right.fmt && left.ifmt == right.ifmt);
    assert(left.w == right.w && left.h == right.h && left.d == right.d);
    assert(left.defined == right.defined && left.slevels == right.slevels && left.levels == right.levels);
    assert(left.made == right.made && !!left.tex == !!right.tex && left.smp_dirty == right.smp_dirty);
    assert(left.gen == right.gen && left.use == right.use);
    for (int f = 0; f < 6; ++f) for (int l = 0; l < MAXLV; ++l) {
        level_t *a = &left.pend[f][l], *b = &right.pend[f][l];
        assert(a->w == b->w && a->h == b->h && a->d == b->d);
        assert(a->pitch == b->pitch && a->size == b->size && !!a->data == !!b->data);
        if (a->data) assert(!memcmp(a->data, b->data, a->size));
    }
    if (memcmp(&reference, &staged, sizeof staged)) {
        fprintf(stderr, "texture round %u step %s, events %u/%u, logs %s/%s\n",
                round_id, step, reference.count, staged.count, reference.message, staged.message);
        abort();
    }
}
#define BOTH(orig, port) do { \
    start(&reference); @autoreleasepool { orig; } finish(); \
    start(&staged); @autoreleasepool { port; } finish(); \
    check(#orig); \
} while (0)

static void image(GLenum target, int level, int format, uint32_t w, uint32_t h, uint32_t d, int data) {
    size_t pitch = fmt_pitch(format,w), size = pitch * fmt_rows(format,h) * d;
    void *a = NULL, *b = NULL;
    if (data) {
        a = malloc(size+1); b = malloc(size+1); assert(a && b);
        for (size_t i = 0; i < size; ++i) ((uint8_t *)a)[i] = (uint8_t)(round_id + 3*i + 17*target + level);
        memcpy(b,a,size);
    }
    BOTH(ref_image(&left,target,level,GL_RGBA8,format,w,h,d,a,pitch),
         tex_image(&right,target,level,GL_RGBA8,format,w,h,d,b,pitch));
}
static void make(int rt) {
    int a, b;
    BOTH(a = ref_make(&left,rt), b = tex_make(&right,rt));
    assert(a == b);
}
static void reset(GLenum target) {
    assert(!left.tex && !right.tex);
    left = right = (tex_t){.target=target, .fmt=-1, .use=12};
    reference = staged = (Trace){.serial=11};
}
static void release_all(void) {
    BOTH(ref_drop(&left), tex_drop(&right));
    assert(reference.released == reference.requests);
    descriptors += reference.requests;
    writes += reference.writes;
    expansions += reference.copies;
}

static void trial(unsigned n) {
    static const GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_3D, GL_TEXTURE_2D_ARRAY};
    static const int formats[] = {F_RGBA8,F_RG8,F_BC1,F_D16,F_D32FS8,F_L8,F_RGBA16F,F_RGBA32F};
    GLenum target = targets[n%4];
    int f = formats[(n / 4) % 8], faces = target == GL_TEXTURE_CUBE_MAP ? 6 : 1;
    uint32_t w = 1u << (n / 7 % 5), h = faces == 6 ? w : 1 + n / 9 % 12;
    uint32_t d = target == GL_TEXTURE_3D || target == GL_TEXTURE_2D_ARRAY ? 1 + n / 11 % 4 : 1;
    int rt = (n / 5) & 1;
    swizzle = n % 17 == 0;
    fail_at = n % 23 == 0 ? 1 : n % 19 == 0 ? 2 : 0;
    reset(target);
    make(rt);
    if (n % 3 == 0) {
        int levels = (int)(n / 3 % 23) + 1;
        BOTH(ref_storage(&left,levels,GL_RGBA8,f,w,h,d), tex_storage_set(&right,levels,GL_RGBA8,f,w,h,d));
    }
    for (int l = 0; l < 1 + (int)(n / 3 % 4); ++l) {
        uint32_t lw = umax(1,w >> l), lh = umax(1,h >> l);
        uint32_t ld = target == GL_TEXTURE_3D ? umax(1,d >> l) : d;
        if (l == 1 && n % 13 == 0) lw++;
        if (l == 1 && n % 17 == 0) continue;
        for (int k = 0; k < faces; ++k) {
            if (k == 5 && n % 19 == 0) continue;
            GLenum face = faces == 6 ? GL_TEXTURE_CUBE_MAP_POSITIVE_X + k : target;
            image(face,l,f,lw,lh,ld,(n+l+k)%3!=0);
        }
    }
    GLenum face = faces == 6 ? GL_TEXTURE_CUBE_MAP_POSITIVE_X : target;
    image(face,1,f == F_R8 ? F_RGBA8 : F_R8,1,1,1,1);
    image(face,16,f,1,1,1,1);
    make(rt); make(!rt);
    image(face,0,f,w,h,d,1);
    image(face,15,f,1,1,1,1);
    if (n % 2) left.use = right.use = 15;
    BOTH(ref_mipmap(&left), tex_generate_mipmap(&right));
    if (n % 7) image(face,0,f,w+1,h+1,d,0);
    else BOTH(ref_storage(&left,1,GL_RGBA8,f,w,h,d), tex_storage_set(&right,1,GL_RGBA8,f,w,h,d));
    make(rt);
    release_all();
}
int main(void) {
    @autoreleasepool {
        g_dev = [Device new]; g_q = [Commands new]; g_cb = (id)[Commands new];
        for (round_id = 0; round_id < 4096; ++round_id) trial(round_id);
        assert(writes > 200 && expansions > 200 && failures > 200);
        printf("GL texture lifecycle matched %u rounds, %u steps, %u descriptors, %u writes, %u mip expansions\n",
               round_id,steps,descriptors,writes,expansions);
        g_dev = nil; g_q = nil; g_cb = nil;
    }
}
