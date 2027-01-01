// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Compile the pinned Objective-C functions directly. The encoder records every
// argument, including by-value Metal structs, without opening a GPU device.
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
static void bytes(const void *p, size_t n) { if (n) assert(fwrite(p, 1, n, stdout) == n); }
static void word(uint64_t w) { bytes(&w, sizeof w); }
void dm_log(const char *format, ...) {
    va_list args; va_start(args, format); vprintf(format, args); va_end(args);
    putchar('\n');
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define RED1(...) do { static int once; if (!once++) LOG("[vk] [RED] " __VA_ARGS__); } while (0)
static unsigned round_id, mode, successes[3];
static uint64_t g_enc_id, g_n_draw, g_n_skip;
static id<MTLDevice> g_dev;
static id<MTLDepthStencilState> g_dss_off;

@interface Trace : NSObject
@property NSUInteger tag;
@property NSUInteger length;
@end
static Trace *tokens[16];
static unsigned tag(id obj) { return (unsigned)((Trace *)obj).tag; }
#define CALL() do { const char *name = sel_getName(_cmd); bytes(name, strlen(name) + 1); word(self.tag); } while (0)
@implementation Trace
- (NSUInteger)maxBufferLength { CALL(); return round_id % 29 ? 1ul << 30 : 1; }
- (NSUInteger)threadExecutionWidth { CALL(); return 32 + self.tag; }
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)o {
    CALL(); word(n); word(o); tokens[12].length = n; return round_id % 43 ? (id)tokens[12] : nil;
}
- (id<MTLComputeCommandEncoder>)computeCommandEncoder { CALL(); return round_id % 41 ? (id)tokens[2] : nil; }
- (void)setRenderPipelineState:(id)p { CALL(); word(tag(p)); }
- (void)setDepthStencilState:(id)p { CALL(); word(tag(p)); }
- (void)setTriangleFillMode:(NSUInteger)v { CALL(); word(v); }
- (void)setDepthClipMode:(NSUInteger)v { CALL(); word(v); }
- (void)setCullMode:(NSUInteger)v { CALL(); word(v); }
- (void)setFrontFacingWinding:(NSUInteger)v { CALL(); word(v); }
- (void)setDepthBias:(float)c slopeScale:(float)s clamp:(float)b { CALL(); bytes((float[]){c,s,b}, 12); }
- (void)setDepthTestMinBound:(float)a maxBound:(float)b { CALL(); bytes((float[]){a,b}, 8); }
- (void)setBlendColorRed:(float)r green:(float)g blue:(float)b alpha:(float)a { CALL(); bytes((float[]){r,g,b,a}, 16); }
- (void)setStencilFrontReferenceValue:(uint32_t)f backReferenceValue:(uint32_t)b { CALL(); word(f); word(b); }
- (void)setViewport:(MTLViewport)v { CALL(); bytes(&v, sizeof v); }
- (void)setViewports:(const MTLViewport *)v count:(NSUInteger)n { CALL(); word(n); bytes(v, n * sizeof *v); }
- (void)setScissorRect:(MTLScissorRect)r { CALL(); bytes(&r, sizeof r); }
- (void)setScissorRects:(const MTLScissorRect *)r count:(NSUInteger)n { CALL(); word(n); bytes(r, n * sizeof *r); }
- (void)setVertexBuffer:(id)b offset:(NSUInteger)o atIndex:(NSUInteger)i { CALL(); word(tag(b)); word(o); word(i); }
- (void)setVertexBuffer:(id)b offset:(NSUInteger)o attributeStride:(NSUInteger)s atIndex:(NSUInteger)i {
    CALL(); word(tag(b)); word(o); word(s); word(i);
}
- (void)setBuffer:(id)b offset:(NSUInteger)o atIndex:(NSUInteger)i { CALL(); word(tag(b)); word(o); word(i); }
- (void)setBuffer:(id)b offset:(NSUInteger)o attributeStride:(NSUInteger)s atIndex:(NSUInteger)i {
    CALL(); word(tag(b)); word(o); word(s); word(i);
}
- (void)setComputePipelineState:(id)p { CALL(); word(tag(p)); }
- (void)setStageInRegion:(MTLRegion)r { CALL(); bytes(&r, sizeof r); }
- (void)dispatchThreads:(MTLSize)g threadsPerThreadgroup:(MTLSize)t { CALL(); bytes(&g, sizeof g); bytes(&t, sizeof t); }
- (void)dispatchThreadgroups:(MTLSize)g threadsPerThreadgroup:(MTLSize)t { CALL(); bytes(&g, sizeof g); bytes(&t, sizeof t); }
- (void)memoryBarrierWithScope:(NSUInteger)s { CALL(); word(s); }
- (void)setBytes:(const void *)b length:(NSUInteger)n atIndex:(NSUInteger)i { CALL(); word(n); word(i); bytes(b,n); }
- (void)setTessellationFactorBuffer:(id)b offset:(NSUInteger)o instanceStride:(NSUInteger)s { CALL(); word(tag(b)); word(o); word(s); }
- (void)drawPatches:(NSUInteger)points patchStart:(NSUInteger)start patchCount:(NSUInteger)count
    patchIndexBuffer:(id)buf patchIndexBufferOffset:(NSUInteger)off instanceCount:(NSUInteger)n baseInstance:(NSUInteger)base {
    CALL(); word(points); word(start); word(count); word(tag(buf)); word(off); word(n); word(base); successes[1]++;
}
- (void)setMeshBuffer:(id)b offset:(NSUInteger)o atIndex:(NSUInteger)i { CALL(); word(tag(b)); word(o); word(i); }
- (void)setMeshBytes:(const void *)b length:(NSUInteger)n atIndex:(NSUInteger)i { CALL(); word(n); word(i); bytes(b,n); }
- (void)drawMeshThreadgroups:(MTLSize)g threadsPerObjectThreadgroup:(MTLSize)o threadsPerMeshThreadgroup:(MTLSize)m {
    CALL(); bytes(&g, sizeof g); bytes(&o, sizeof o); bytes(&m, sizeof m); successes[2]++;
}
@end

static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
uint32_t feo_vk_viewports(void) { word(101); return round_id % 8 ? MAX_VIEWPORTS : 1; }
#define max_viewports feo_vk_viewports
int mtl_depth_bounds_hw(void) { word(102); return round_id % 3 != 0; }
static id<MTLDepthStencilState> dss_get(const dss_key_t *k) { word(103); bytes(k, sizeof *k); return (id)tokens[4]; }
static id<MTLBuffer> mem_buf(VkDeviceMemory m) { word(104); return m->buf; }
void *feo_vk_mem_buf(VkDeviceMemory m) { return (__bridge void *)mem_buf(m); }
static void end_rp(rs_t *s, int final) { word(105); word(final); s->re = nil; }
static void end_blit(rs_t *s) { word(106); s->be = nil; }
static void end_comp(rs_t *s) { word(107); s->ce = nil; }
static void resume_rp(rs_t *s) {
    word(108); s->re = round_id % 47 ? (id)tokens[1] : nil;
    s->cut = 0; s->enc_id = ++g_enc_id; re_state_reset(s);
}
int feo_vk_pass_pipe_stores(VkPipeline p) { word(109); return p->stores == 2; }
int feo_vk_pass_samples_target(rs_t *s, VkPipeline p) { word(110); assert(s->pipe == p); return round_id % 3 == 1; }
#define pipe_stores feo_vk_pass_pipe_stores
#define samples_target feo_vk_pass_samples_target
#define BIND(id) do { assert(s->pipe == p); word(id); word(st); word(si ? si->key[0] : 0); } while (0)
void feo_vk_bind_res(rs_t *s, VkPipeline p, const shinfo *si, int st) { BIND(111); }
void feo_vk_bind_push(rs_t *s, VkPipeline p, const shinfo *si, int st) { BIND(112); }
int feo_vk_bind_args(rs_t *s, VkPipeline p, const shinfo *si, int st) { BIND(113); return round_id % 53 != (unsigned)st; }
#define bind_res feo_vk_bind_res
#define bind_push feo_vk_bind_push
#define bind_args feo_vk_bind_args
#include "draw.inc"

static void snapshot(rs_t *s) {
    word(g_n_draw); word(g_n_skip); word(g_enc_id); word(s->enc_id);
    word(tag(s->cur_dss)); word(tag(s->ce)); word(tag(s->re)); word(s->applied == s->pipe);
    word(s->cut); word(s->join_chk); word(s->stored); word(s->pipe && s->pipe->told);
    word(s->d_dirty); word(s->s_dirty); word(s->eds_dirty); word(s->vp_dirty); word(s->sc_dirty);
    word(s->db_live); bytes(s->db_cur, sizeof s->db_cur);
    word(s->vb_dirty); word(s->pc_dirty); word(s->res_dirty);
    word(s->enc_cull); word(s->enc_wind); word(s->enc_fill); word(s->enc_clip);
}

void exercise(rs_t *s, uint32_t count, uint32_t inst, uint32_t first, int32_t base, uint32_t first_inst, int indexed) {
    if (s->pipe) { int fan; word(draw_prim(s, &fan)); word(fan); }
    if (mode == 1) tess_draw(s, count, inst, first, base, first_inst, indexed);
    else if (mode == 2) geom_draw(s, count, inst, first, base, first_inst, indexed);
    else {
        int ok = pre_draw(s);
        word(ok); successes[0] += ok;
        snapshot(s);
        word(pre_draw(s)); // unchanged state, including one-time diagnostics
    }
    snapshot(s);
}

extern void fixture(rs_t *, VkPipeline, VkPipeline, VkDeviceMemory, VkDeviceMemory, unsigned, unsigned);
int main(void) {
    for (unsigned i = 0; i < 16; ++i) { tokens[i] = [Trace new]; tokens[i].tag = i + 1; }
    g_dev = (id)tokens[0]; g_dss_off = (id)tokens[3];
    for (mode = 0; mode < 3; ++mode) {
        for (round_id = 0; round_id < 640; ++round_id) @autoreleasepool {
            word(mode); word(round_id);
            struct VkDeviceMemory_T memory[2] = {{.buf = (id)tokens[13]}, {.buf = (id)tokens[14]}};
            struct VkPipeline_T p = {0}, old = {0};
            rs_t s = {0};
            s.cb = (id)tokens[0]; s.cur_dss = round_id % 2 ? (id)tokens[4] : nil;
            s.re = round_id % 19 ? (id)tokens[1] : nil;
            s.rpd = round_id % 23 ? (id)tokens[5] : nil;
            p.pso = round_id % 37 ? (id)tokens[6] : nil;
            p.dss = round_id % 3 ? (id)tokens[7] : nil;
            for (unsigned i = 0; i < 3; ++i) p.tess_vertex[i] = (id)tokens[8+i];
            p.tess_control = (id)tokens[11];
            if (round_id % 13 == 0) g_tess_scratch = nil;
            fixture(&s, &p, &old, memory, memory + 1, mode, round_id);
        }
        assert(successes[mode] >= 200);
    }
}
