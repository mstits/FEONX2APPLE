// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include "nvn_dbnd.h"
@class VkSamplerMetal;
typedef void fmt_t;
enum { MAX_VIEWPORTS = 16 };
#include "types.inc"

static unsigned round_id;
static uint32_t seed = 0x92a4;
static uint32_t rnd(void) { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; return seed; }
static void bytes(const void *p, size_t n) { assert(fwrite(p, 1, n, stdout) == n); }
static void trace_word(uint64_t v) { bytes(&v, sizeof v); }
#define RED1(...) trace_word(0xdead)
#define LOG(...) abort()
#define die(...) abort()
#define FENCE_NONE UINT64_MAX
_Noreturn void feo_vk_record_oom(size_t n) { (void)n; abort(); }
static id<MTLDevice> g_dev;
static uint32_t g_fan_pipes;
static _Atomic uint64_t g_done, g_n_draw;

@interface Trace : NSObject
@property NSMutableData *data;
@end
@implementation Trace
- (NSUInteger)length { return self.data.length; }
- (void *)contents { return self.data.mutableBytes; }
- (NSUInteger)maxBufferLength { return round_id % 31 ? 1 << 20 : 1300; }
- (id)newBufferWithLength:(NSUInteger)len options:(NSUInteger)opts {
    trace_word(len); trace_word(opts); Trace *b = [Trace new]; b.data = [NSMutableData dataWithLength:len]; return b;
}
- (id)computeCommandEncoder { return self; }
- (id)newFunctionWithName:(NSString *)name { (void)name; return self; }
- (id)newComputePipelineStateWithFunction:(id)f error:(NSError **)e { (void)f; (void)e; return self; }
- (NSUInteger)threadExecutionWidth { return 32; }
- (void)setComputePipelineState:(id)p { assert(p); }
- (void)setBuffer:(id)b offset:(NSUInteger)o atIndex:(NSUInteger)i { assert(b); trace_word(o); trace_word(i); }
- (void)setBytes:(const void *)b length:(NSUInteger)n atIndex:(NSUInteger)i { trace_word(i); bytes(b, n); }
- (void)dispatchThreads:(MTLSize)d threadsPerThreadgroup:(MTLSize)t { trace_word(d.width); trace_word(t.width); }
- (void)endEncoding { trace_word(0xf0); }
- (void)drawIndexedPrimitives:(NSUInteger)p indexType:(NSUInteger)t indexBuffer:(id)b indexBufferOffset:(NSUInteger)o
        indirectBuffer:(id)a indirectBufferOffset:(NSUInteger)off {
    assert(b && a); trace_word(p); trace_word(t); trace_word(o); trace_word(off);
}
- (void)drawIndexedPrimitives:(NSUInteger)p indexCount:(NSUInteger)n indexType:(NSUInteger)t indexBuffer:(id<MTLBuffer>)b
        indexBufferOffset:(NSUInteger)o instanceCount:(NSUInteger)i baseVertex:(NSInteger)v baseInstance:(NSUInteger)j {
    trace_word(p); trace_word(t); trace_word(o); trace_word(i); trace_word(v); trace_word(j); bytes(b.contents, n * 4);
}
- (void)copyFromBuffer:(id<MTLBuffer>)b sourceOffset:(NSUInteger)o toBuffer:(id)d destinationOffset:(NSUInteger)off size:(NSUInteger)n {
    assert(d); trace_word(o); trace_word(off); trace_word(n); bytes((uint8_t *)b.contents + o, n);
}
@end
#define host_msl_lib(...) ((id<MTLLibrary>)g_dev)
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
static void *zalloc(size_t n) { return calloc(1, n); }
static id<MTLBuffer> mem_buf(VkDeviceMemory m) { return m->buf; }
static void split_submit(rs_t *s) { trace_word(0xfeed); g_done = s->sq->v; }
static void wait_done(uint64_t n) { trace_word(n); g_done = n; }
static id<MTLBlitCommandEncoder> blit(rs_t *s, uint32_t op) { trace_word(op); return s->be; }
static void end_rp(rs_t *s, int final) { (void)s; trace_word(final); }
static int pre_draw(rs_t *s) { trace_word(s->cut); return round_id % 17; }
#include "fan.inc"

typedef struct { chdr h; union { c_drawi draw; c_pipe pipe; c_ib ib; c_eds eds; }; } Command;
int main(void) {
    g_dev = (id)[Trace new];
    for (round_id = 0; round_id < 512; round_id++) @autoreleasepool {
        struct VkPipeline_T pipe = {.fan = 1, .restart = round_id & 1, .eds = round_id & EDS_PRIM};
        struct VkDeviceMemory_T mem = {.buf = [g_dev newBufferWithLength:2048 options:0]};
        struct VkBuffer_T ib = {.mem = &mem, .off = round_id % 29};
        subq_t sq = {.v = 13};
        Command cmds[64] = {0};
        rs_t s = {.cb = (id)g_dev, .re = (id)g_dev, .be = (id)g_dev, .cmd_end = (void *)(cmds + 64),
            .pipe = &pipe, .ib = &ib, .ibo = rnd(), .isz = 2, .sq = &sq};
        g_fan_pipes = round_id % 23;
        for (unsigned i = 0; i < 64; i++) {
            Command *c = &cmds[i];
            c->h = (chdr){C_DRAWI, sizeof *c};
            if (i == 53) c->h.op = 1 + round_id % 37;
            if (i == 4 || c->h.op == C_PIPE) { c->h.op = C_PIPE; c->pipe = (c_pipe){&pipe, rnd() & 1}; }
            else if (i == 7 || c->h.op == C_IB) { c->h.op = C_IB; c->ib = (c_ib){&ib, rnd(), rnd() & 1}; }
            else if (i == 13 || c->h.op == C_EDS) { c->h.op = C_EDS; c->eds = (c_eds){.what = EDS_PRIM, .a = rnd() % 7}; }
            else c->draw = (c_drawi){rnd() % 65, rnd() % 6, rnd(), (int32_t)rnd(), rnd()};
        }
        fan_prepare(&s, &cmds[0].h);
        trace_word(s.nfj); trace_word(s.fjcap); trace_word((uintptr_t)s.fan_to - (uintptr_t)cmds);
        for (int i = 0; i < 64; ++i) if (cmds[i].h.op == C_DRAWI) fan_indexed(&s, &cmds[i].draw);
        for (int indexed = 0; indexed <= 1; indexed++) {
            c_drawind x = {&ib, rnd() % 16, rnd() % 39, 20 + rnd() % 16, indexed};
            for (unsigned i = 0; i < x.count; i++) {
                c_drawi v = {rnd() % 84, rnd() % 4, rnd(), (int32_t)rnd(), rnd()};
                memcpy((uint8_t *)mem.buf.contents + ib.off + x.o + i * x.stride, &v, sizeof v);
            }
            g_fan_tris = 0; fan_indirect(&s, &x); trace_word(g_n_draw);
        }
        _Atomic uint64_t val[32], ticket[32];
        struct VkQueryPool_T pool = {.n = 32, .val = val, .ticket = ticket};
        for (int i = 0; i < 32; i++) { val[i] = ((uint64_t)rnd() << 32) | rnd(); ticket[i] = rnd() % 5 ? rnd() % 14 : UINT64_MAX; }
        c_qcopy q = {&pool, rnd() % 35, rnd() % 44, &ib, rnd(), rnd(), round_id % 16};
        g_done = rnd() % 12; copy_queries(&s, &q); free(s.fj);
    }
}
