// The pinned selectors and ARC calls require Objective-C. All inputs and
// comparisons live in vk_transfer.rs. No Metal object is created here.
#import <Metal/Metal.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <assert.h>
#include <stdarg.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include "types.inc"

static uint64_t *trace, g_n_copy;
static size_t used, capacity;
static unsigned fail;
static void event(const uint64_t *values, size_t n) {
    assert(used + n + 1 <= capacity);
    trace[used++] = n;
    memcpy(trace + used, values, n * sizeof *values);
    used += n;
}
#define RECORD(...) do { uint64_t args[] = {__VA_ARGS__}; event(args, sizeof args / sizeof *args); } while (0)
#define XYZ(p) (p).x, (p).y, (p).z
#define WHD(p) (p).width, (p).height, (p).depth
void dm_log(const char *format, ...) {
    uint64_t msg[96] = {14};
    va_list args;
    va_start(args, format);
    int n = vsnprintf((char *)(msg + 1), sizeof msg - 8, format, args);
    va_end(args);
    assert(n >= 0 && n < (int)sizeof msg - 8);
    event(msg, 1 + (n + 7) / 8);
}
#define RED1(...) do { static int once; if (!once) { once = 1; dm_log("[dm] [vk] [RED] " __VA_ARGS__); } } while (0)

// One selector recorder stands in for all Metal objects. Distinct instances
// distinguish the source, destination, staging allocation and command queue.
@interface Recorder : NSObject
@property NSUInteger pixelFormat, length, maxBufferLength;
@property NSUInteger storageMode, usage, level, slice, resolveLevel, resolveSlice, loadAction, storeAction;
@property(strong) id texture, resolveTexture;
@end
static Recorder *g_dev, *src, *dst, *staging;
static int role(id obj) { return obj == src ? 1 : obj == dst ? 2 : obj == staging ? 3 : obj == g_dev ? 4 : 0; }
@implementation Recorder
+ (instancetype)texture2DDescriptorWithPixelFormat:(NSUInteger)pf width:(NSUInteger)w
                                           height:(NSUInteger)h mipmapped:(BOOL)m {
    RECORD(6, pf, w, h, m);
    return [self new];
}
- (id)newTextureWithDescriptor:(Recorder *)d {
    RECORD(16, d.storageMode, d.usage);
    return fail & 2 ? nil : staging;
}
- (id)newBufferWithLength:(NSUInteger)n options:(NSUInteger)flags {
    RECORD(7, n, flags);
    return fail & 4 ? nil : staging;
}
+ (instancetype)renderPassDescriptor { return [self new]; }
- (Recorder *)colorAttachments { return self; }
- (Recorder *)objectAtIndexedSubscript:(NSUInteger)i { assert(!i); return self; }
- (Recorder *)renderCommandEncoderWithDescriptor:(Recorder *)d {
    RECORD(5, role(d.texture), d.level, d.slice, role(d.resolveTexture), d.resolveLevel,
           d.resolveSlice, d.loadAction, d.storeAction);
    return self;
}
- (void)endEncoding { RECORD(17); }
- (void)copyFromTexture:(id)a sourceSlice:(NSUInteger)sl sourceLevel:(NSUInteger)sm
           sourceOrigin:(MTLOrigin)o sourceSize:(MTLSize)size toTexture:(id)b
       destinationSlice:(NSUInteger)dl destinationLevel:(NSUInteger)dm destinationOrigin:(MTLOrigin)p {
    RECORD(4, role(a), sl, sm, XYZ(o), WHD(size), role(b), dl, dm, XYZ(p));
}
- (void)copyFromBuffer:(id)a sourceOffset:(NSUInteger)off sourceBytesPerRow:(NSUInteger)row
   sourceBytesPerImage:(NSUInteger)slice sourceSize:(MTLSize)size toTexture:(id)b
      destinationSlice:(NSUInteger)dl destinationLevel:(NSUInteger)dm destinationOrigin:(MTLOrigin)p
               options:(MTLBlitOption)opt {
    RECORD(8, role(a), off, row, slice, WHD(size), role(b), dl, dm, XYZ(p), opt);
}
- (void)copyFromTexture:(id)a sourceSlice:(NSUInteger)sl sourceLevel:(NSUInteger)sm
           sourceOrigin:(MTLOrigin)o sourceSize:(MTLSize)size toBuffer:(id)b destinationOffset:(NSUInteger)off
 destinationBytesPerRow:(NSUInteger)row destinationBytesPerImage:(NSUInteger)slice options:(MTLBlitOption)opt {
    RECORD(9, role(a), sl, sm, XYZ(o), WHD(size), role(b), off, row, slice, opt);
}
@end

#define MTLTextureDescriptor Recorder
#define MTLRenderPassDescriptor Recorder
#define MTLRenderPassColorAttachmentDescriptor Recorder
typedef struct { Recorder *cb; } rs_t;
enum { C_BLIT, C_RESOLVE, C_COPYB2I, C_COPYI2B };

static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
static id<MTLBuffer> mem_buf(VkDeviceMemory m) { assert(m); RECORD(13); return (id)g_dev; }
static id<MTLBlitCommandEncoder> blit(rs_t *s, int op) { RECORD(3, op); return (id)s->cb; }
static void split_for_transfer(rs_t *s) { assert(s); RECORD(12); }
static id<MTLTexture> transfer_view(id<MTLTexture> t, NSUInteger mip, NSUInteger l, MTLTextureType type) {
    RECORD(1, role(t), mip, l, type);
    return fail & 1 ? nil : t;
}
static void draw_transfer(rs_t *s, id<MTLTexture> a, id<MTLTexture> b, uint32_t mip, uint32_t layer,
                          VkOffset3D left, VkOffset3D right, MTLViewport v, int variant, VkFilter filter) {
    assert(s);
    RECORD(2, role(a), role(b), mip, layer, XYZ(left), XYZ(right), v.originX, v.originY,
           v.width, v.height, v.znear, v.zfar, variant, filter);
    ++g_n_copy;
}
static id<MTLComputePipelineState> conv_copy_pso(int pack) {
    RECORD(10, pack);
    return fail & 8 ? nil : (id)g_dev;
}
static void conv_copy_dispatch(rs_t *s, id<MTLComputePipelineState> pso,
                               id<MTLBuffer> a, id<MTLBuffer> b, const conv_copy_params_t *p) {
    assert(s && pso);
    RECORD(11, role(a), role(b), p->pack_off, p->pack_bpr, p->pack_bpi, p->exp_bpr, p->exp_bpi,
           p->conv, p->w, p->h, p->d, p->ob, p->pad);
}
#define blit_image original_blit
#define resolve_image original_resolve
#include "reference.inc"
#undef blit_image
#undef resolve_image
#include "installed.inc"

typedef struct { uint32_t format, type, width, height, depth, mips, layers; } Shape;
typedef struct {
    Shape a, b;
    uint32_t op, filter, failures, count;
    uint64_t offset, length, maximum;
} Trial;
static void fill(VkImage im, Shape d, Recorder *t) {
    im->f = fmt_of(d.format);
    assert(im->f);
    t.pixelFormat = im->f->pf;
    im->tex = (id)t; im->fmt = d.format; im->type = d.type;
    im->w = d.width; im->h = d.height; im->d = d.depth; im->mips = d.mips; im->layers = d.layers;
}

size_t transfer_trial(const Trial *t, const void *regions, int installed, uint64_t *out, size_t space) {
    @autoreleasepool {
        used = g_n_copy = 0; capacity = space; trace = out; fail = t->failures;
        g_dev.length = t->length; g_dev.maxBufferLength = t->maximum;
        rs_t state = {g_dev}, *s = &state;
        struct VkImage_T a = {0}, b = {0};
        fill(&a, t->a, fail & 16 ? nil : src);
        fill(&b, t->b, fail & 32 ? nil : dst);
        struct VkBuffer_T buf = {.off = t->offset, .mem = fail & 64 ? NULL : (VkDeviceMemory)&state};
        uint64_t storage[96] = {0};
        void *c = storage;
        assert(t->count <= 8);
        if (t->op == C_BLIT) {
            c_blit *x = c;
            x->src = &a; x->dst = &b; x->filter = t->filter; x->n = t->count;
            memcpy(x->r, regions, x->n * sizeof *x->r);
            if (installed) blit_image(s, x); else original_blit(s, x);
        } else if (t->op == C_RESOLVE) {
            c_resolve *x = c;
            x->src = &a; x->dst = &b; x->n = t->count;
            memcpy(x->r, regions, x->n * sizeof *x->r);
            if (installed) resolve_image(s, x); else original_resolve(s, x);
        } else {
            if (t->op == C_COPYB2I) {
                c_copyb2i *x = c;
                x->src = &buf; x->dst = &b; x->n = t->count;
                memcpy(x->r, regions, x->n * sizeof *x->r);
            } else {
                c_copyi2b *x = c;
                x->src = &a; x->dst = &buf; x->n = t->count;
                memcpy(x->r, regions, x->n * sizeof *x->r);
            }
            struct { int op; } header = {t->op}, *h = &header;
            if (installed) switch (h->op) {
#include "adapted.inc"
            } else switch (h->op) {
#include "commands.inc"
            }
        }
        RECORD(15, g_n_copy);
        return used;
    }
}
extern void test_transfers(void);
int main(void) {
    @autoreleasepool {
        g_dev = [Recorder new]; src = [Recorder new]; dst = [Recorder new]; staging = [Recorder new];
        test_transfers();
        g_dev = src = dst = staging = nil;
    }
}
