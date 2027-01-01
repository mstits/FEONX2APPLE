// The reference sends typed Metal messages. Run the same selectors against
// NSObject instances and pass their arguments to the Rust comparison.
#import <Metal/Metal.h>
#include <objc/runtime.h>
#include <stdatomic.h>
#include <vulkan/vulkan_core.h>

extern void observe(const char *, uint64_t, uint64_t, uint64_t, uint64_t);
extern void payload(const void *, size_t);
static unsigned faults, length, live;
static id<MTLDevice> g_dev;
static MTLArgumentBuffersTier g_ab_tier;

@interface VkSamplerMetal : NSObject
@property NSUInteger tag;
@property(readonly) id<MTLSamplerState> state;
- (id<MTLSamplerState>)argumentSampler;
@end
NSUInteger mock_tag(void *p) { return ((__bridge VkSamplerMetal *)p).tag; }
static NSUInteger tag(id object) { return [(VkSamplerMetal *)object tag]; }
static VkSamplerMetal *make(NSUInteger value) {
    VkSamplerMetal *object = [VkSamplerMetal new];
    object.tag = value;
    ++live;
    return object;
}
#define EVENT(a,b,c) observe(sel_getName(_cmd), self.tag, a, b, c)
@implementation VkSamplerMetal
- (void)dealloc { --live; }
- (MTLTextureUsage)usage { return self.tag & 1 ? MTLTextureUsageShaderWrite : MTLTextureUsageShaderRead; }
- (id<MTLSamplerState>)state { return faults & 8 ? nil : (id)self; }
- (id<MTLSamplerState>)argumentSampler { return faults & 4 && self.tag == 3001 ? nil : (id)self; }
- (NSUInteger)encodedLength { return length; }
- (id<MTLArgumentEncoder>)newArgumentEncoderWithBufferIndex:(NSUInteger)i {
    EVENT(i, 0, 0);
    return faults & 1 ? nil : (id)make(4000 + i);
}
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)o {
    EVENT(n, o, 0);
    return faults & 2 ? nil : (id)make(5000);
}
- (void)setArgumentBuffer:(id)b offset:(NSUInteger)o { EVENT(tag(b), o, 0); }
#define STAGE(buf,tex,smp,bytes) \
- (void)buf:(id)b offset:(NSUInteger)o atIndex:(NSUInteger)i { EVENT(tag(b), o, i); } \
- (void)tex:(id)t atIndex:(NSUInteger)i { EVENT(tag(t), i, 0); } \
- (void)smp:(id)s atIndex:(NSUInteger)i { EVENT(tag(s), i, 0); } \
- (void)bytes:(const void *)p length:(NSUInteger)n atIndex:(NSUInteger)i { EVENT(n, i, 0); payload(p, n); }
STAGE(setBuffer, setTexture, setSamplerState, setBytes)
STAGE(setVertexBuffer, setVertexTexture, setVertexSamplerState, setVertexBytes)
STAGE(setFragmentBuffer, setFragmentTexture, setFragmentSamplerState, setFragmentBytes)
STAGE(setMeshBuffer, setMeshTexture, setMeshSamplerState, setMeshBytes)
- (void)useResources:(id<MTLResource> const __unsafe_unretained *)rs count:(NSUInteger)n usage:(MTLResourceUsage)u {
    EVENT(n, u, 0);
    for (NSUInteger i = 0; i < n; ++i) EVENT(i, tag(rs[i]), 0);
}
- (void)useResources:(id<MTLResource> const __unsafe_unretained *)rs count:(NSUInteger)n usage:(MTLResourceUsage)u stages:(MTLRenderStages)st {
    EVENT(n, u, st);
    for (NSUInteger i = 0; i < n; ++i) EVENT(i, tag(rs[i]), 0);
}
@end

void *mock_new(NSUInteger value) { return (__bridge_retained void *)make(value); }
void configure(unsigned f, unsigned n, unsigned tier) {
    faults = f; length = n; g_ab_tier = tier;
    if (!g_dev) g_dev = (id)make(99);
}
unsigned remaining(void) { g_dev = nil; return live; }
void record_keep(void *raw) {
    NSArray *keep = (__bridge NSArray *)raw;
    observe("keep", keep.count, 0, 0, 0);
    for (id o in keep) observe("held", tag(o), 0, 0, 0);
}
static id<MTLBuffer> vk_arena_alloc(uint64_t serial, size_t n, NSUInteger *off) {
    observe("arena", serial, n, 0, 0);
    if (faults & 2) return nil;
    *off = serial * 256;
    return (id)make(5001);
}
void dm_log(const char *format, ...) {
    va_list args; va_start(args, format);
    char s[512]; vsnprintf(s, sizeof s, format, args); va_end(args);
    observe(s, 0, 0, 0, 0);
}
#define RED1(...) do { static int once; if (!once) { once = 1; dm_log("[dm] [vk] [RED] " __VA_ARGS__); } } while (0)
#define die(...) abort()
static uint32_t umin(uint32_t x, uint32_t y) { return x < y ? x : y; }
static uint32_t umax(uint32_t x, uint32_t y) { return x > y ? x : y; }
#include "types.inc"
#define ab_init ref_init
#define argbuf_ok ref_ok
#include "original.inc"
typedef struct {
    __typeof__(&ab_init) init;
    __typeof__(&argbuf_ok) ok;
    __typeof__(&ab_free) release;
    __typeof__(&bind_res) resources;
    __typeof__(&bind_push) push;
    __typeof__(&bind_args) arguments;
    __typeof__(&ab_encode) encode;
} Api;
const Api reference = {ab_init, argbuf_ok, ab_free, bind_res, bind_push, bind_args, ab_encode};
#undef ab_init
#undef argbuf_ok
#include "installed.inc"
const Api installed = {ab_init, argbuf_ok, ab_free, bind_res, bind_push, bind_args, ab_encode};
