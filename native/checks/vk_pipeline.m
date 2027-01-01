// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include "nvn_dbnd.h"

static void bytes(const void *p, size_t n) { if (n) assert(fwrite(p, 1, n, stdout) == n); }
static void word(uint64_t v) { bytes(&v, sizeof v); }
static uint32_t seed = 0xdadabcd;
static uint32_t rnd(void) {
    seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; return seed;
}
static void trace(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vprintf(fmt, args);
    va_end(args);
    putchar('\n');
}
#define die(...) do { trace(__VA_ARGS__); abort(); } while (0)
#ifdef FEO_VK_DEVICE
// The production bridge rate-limits diagnostics. Compare the actual encoded
// descriptors and results here, independently of diagnostic verbosity.
#define LOG(...) do { if (0) trace(__VA_ARGS__); } while (0)
#define OLOG(...) ((void)0)
#define RED1(...) ((void)0)
#else
#define LOG(...) trace(__VA_ARGS__)
#define OLOG(...) trace(__VA_ARGS__)
#define RED1(...) trace(__VA_ARGS__)
#endif
#define VK(name, ret, ...) static ret h_##name(__VA_ARGS__)
#define VKB VK
#define VK_RUST(name, ret, ...) extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(PFN_##name, __typeof__(&h_##name)), #name)
#define VKB_RUST VK_RUST

@class VkSamplerMetal;
typedef void vk_rt_mod;
#include "types.inc"
static void dsl_put(VkDescriptorSetLayout s) { if (s) assert(atomic_fetch_sub(&s->refs, 1) > 1); }
#include "release.inc"
static VkPipeline live[8];
static unsigned nlive, builds, depth_builds, captures, constants, round_id;
static unsigned limit;
static void vk_live_add(void *p, void (*dtor)(void *)) {
    assert(p && dtor == dtor_pipe && nlive < 8);
    live[nlive++] = p;
}
static int vk_live_del(void *p) {
    for (unsigned i = 0; i < nlive; i++)
        if (live[i] == p) { live[i] = live[--nlive]; return 1; }
    return 0;
}

// The original and adapted builds see the same Metal descriptors. Record all
// fields the planner writes before returning a synthetic state or a refusal.
@interface Device : NSObject
@property MTLFunctionType functionType;
+ (id)function:(MTLFunctionType)type;
@end
@implementation Device
#if defined(FEO_VK_DEVICE) && defined(ADAPTED)
static bool initializing;
- (MTLReadWriteTextureTier)readWriteTextureSupport { return MTLReadWriteTextureTierNone; }
- (MTLArgumentBuffersTier)argumentBuffersSupport { return MTLArgumentBuffersTier1; }
- (NSUInteger)maxArgumentBufferSamplerCount { return 16; }
- (id<MTLCommandQueue>)newCommandQueueWithMaxCommandBufferCount:(NSUInteger)n { assert(n == 64); return nil; }
- (id<MTLSharedEvent>)newSharedEvent { return nil; }
- (BOOL)supportsCounterSampling:(MTLCounterSamplingPoint)p { assert(!p); return NO; }
- (BOOL)supportsFamily:(MTLGPUFamily)family { assert(family == MTLGPUFamilyApple5); return limit > 1; }
- (id<MTLLibrary>)newLibraryWithURL:(NSURL *)url error:(NSError **)error {
    (void)error; assert([url.lastPathComponent isEqual:@"vk_shaders.metallib"]); return (id)self;
}
#endif
+ (id)function:(MTLFunctionType)type { Device *d = [self new]; d.functionType = type; return d; }
- (NSUInteger)maxTotalThreadsPerThreadgroup { return 256; }
- (id<MTLComputePipelineState>)newComputePipelineStateWithFunction:(id<MTLFunction>)fn error:(NSError **)error {
    (void)fn; (void)error;
    return round_id % 17 ? (id)self : nil;
}
- (id<MTLComputePipelineState>)newComputePipelineStateWithDescriptor:(MTLComputePipelineDescriptor *)d
    options:(MTLPipelineOption)opts reflection:(MTLComputePipelineReflection **)reflection error:(NSError **)error {
    (void)opts; (void)reflection; (void)error;
    word(++captures);
    MTLStageInputOutputDescriptor *input = d.stageInputDescriptor;
    word(input.indexBufferIndex); word(input.indexType);
    for (unsigned i = 0; i < 31; i++) {
        MTLAttributeDescriptor *a = input.attributes[i];
        MTLBufferLayoutDescriptor *l = input.layouts[i];
        word(a.format); word(a.offset); word(a.bufferIndex);
        word(l.stride); word(l.stepFunction); word(l.stepRate);
    }
    return (id)self;
}
- (id<MTLDepthStencilState>)newDepthStencilStateWithDescriptor:(MTLDepthStencilDescriptor *)d {
#if defined(FEO_VK_DEVICE) && defined(ADAPTED)
    if (initializing) return nil; // Default disabled depth state in this double.
#endif
    word(++depth_builds); word(d.depthCompareFunction); word(d.depthWriteEnabled);
    MTLStencilDescriptor *faces[2] = {d.frontFaceStencil, d.backFaceStencil};
    for (unsigned i = 0; i < 2; i++) {
        MTLStencilDescriptor *s = faces[i];
        word(s.stencilCompareFunction); word(s.stencilFailureOperation);
        word(s.depthFailureOperation); word(s.depthStencilPassOperation);
        word(s.readMask); word(s.writeMask);
    }
    return (id)self;
}
- (id<MTLRenderPipelineState>)newRenderPipelineStateWithDescriptor:(MTLRenderPipelineDescriptor *)d error:(NSError **)error {
    (void)error;
    word(++builds);
    word(d.inputPrimitiveTopology); word(d.rasterizationEnabled);
    word(d.rasterSampleCount); word(d.alphaToCoverageEnabled);
    word(d.depthAttachmentPixelFormat); word(d.stencilAttachmentPixelFormat);
    for (unsigned i = 0; i < 8; ++i) {
        MTLRenderPipelineColorAttachmentDescriptor *c = d.colorAttachments[i];
        word(c.pixelFormat); word(c.writeMask); word(c.blendingEnabled);
        word(c.sourceRGBBlendFactor); word(c.destinationRGBBlendFactor); word(c.rgbBlendOperation);
        word(c.sourceAlphaBlendFactor); word(c.destinationAlphaBlendFactor); word(c.alphaBlendOperation);
    }
    for (unsigned i = 0; i < 31; ++i) {
        MTLVertexAttributeDescriptor *a = d.vertexDescriptor.attributes[i];
        MTLVertexBufferLayoutDescriptor *l = d.vertexDescriptor.layouts[i];
        word(a.format); word(a.offset); word(a.bufferIndex);
        word(l.stride); word(l.stepFunction); word(l.stepRate);
    }
    return round_id % 29 ? (id)self : nil;
}
#ifdef FEO_VK_DEVICE
static unsigned meshes;
- (id<MTLRenderPipelineState>)newRenderPipelineStateWithMeshDescriptor:(MTLMeshRenderPipelineDescriptor *)d
    options:(MTLPipelineOption)opts reflection:(MTLAutoreleasedRenderPipelineReflection *)reflection error:(NSError **)error {
    (void)error; assert(opts == 0 && !reflection);
    word(++meshes); word(d.meshFunction.functionType); word(d.fragmentFunction.functionType);
    word(d.rasterSampleCount); word(d.alphaToCoverageEnabled); word(d.alphaToOneEnabled);
    word(d.depthAttachmentPixelFormat); word(d.stencilAttachmentPixelFormat);
    for (unsigned i = 0; i < 8; ++i) {
        MTLRenderPipelineColorAttachmentDescriptor *c = d.colorAttachments[i];
        word(c.pixelFormat); word(c.writeMask); word(c.blendingEnabled);
    }
    return round_id % 19 ? (id)self : nil;
}
#endif
- (NSDictionary *)functionConstantsDictionary { return @{@"k": self}; }
- (NSUInteger)index { return round_id % 7; }
- (MTLDataType)type { return round_id % 3 ? MTLDataTypeUInt : MTLDataTypeBool; }
- (NSString *)name { return @((int)self.functionType).stringValue; }
- (id<MTLFunction>)newFunctionWithName:(NSString *)name { trace("%s", name.UTF8String);
    return [Device function:[name hasSuffix:@"_tv"] ? MTLFunctionTypeKernel :
        [name hasSuffix:@"_d"] ? MTLFunctionTypeFragment : MTLFunctionTypeVertex];
}
- (id<MTLFunction>)newFunctionWithName:(NSString *)name constantValues:(MTLFunctionConstantValues *)values error:(NSError **)error {
    (void)values; (void)error; return [Device function:name.integerValue];
}
@end

@interface Constants : MTLFunctionConstantValues
@end
@implementation Constants
- (void)setConstantValue:(const void *)value type:(MTLDataType)type atIndex:(NSUInteger)index {
    word(++constants); word(index); word(type);
    bytes(value, type == MTLDataTypeBool ? 1 : 4);
}
@end

static id<MTLDevice> g_dev;
static id<MTLLibrary> g_lib;
static id<MTLDepthStencilState> g_dss_off;
static _Atomic uint32_t g_fan_pipes;
static _Atomic uint64_t g_n_pso;
static MTLArgumentBuffersTier g_ab_tier;
#if !defined(FEO_VK_DEVICE) || !defined(ADAPTED)
NSUInteger feo_vk_texture_tier(void) { return 0; }
#endif
static void dev_init(void) {
#ifndef FEO_VK_DEVICE
    word(nlive);
#endif
}
static uint32_t max_viewports(void) { return limit; }
static uint32_t umin(uint32_t x, uint32_t y) { return x < y ? x : y; }
static uint32_t umax(uint32_t x, uint32_t y) { return x > y ? x : y; }
static int ab_init(VkPipeline p, int st, id<MTLFunction> fn, const shinfo *si) {
    (void)p; (void)st; (void)fn; (void)si; return round_id % 37 != 0;
}
static int argbuf_ok(const shinfo *si) { (void)si; return 1; }
static const shinfo *shader_entry(VkShaderModule m, const VkPipelineShaderStageCreateInfo *s) { (void)s; return m->si; }
static const char *shader_metal_key(VkShaderModule m, const shinfo *s) { (void)s; return m->key; }
static id<MTLFunction> shader_function(VkShaderModule m, const shinfo *si) { (void)si; return m->fn; }
static id<MTLLibrary> shader_lib(VkShaderModule m, const shinfo *si) { (void)m; (void)si; return g_lib; }
static id<MTLFunction> rt_dual_function(vk_rt_mod *m, const shinfo *si, id<MTLLibrary> *lib) {
    (void)m; (void)si; (void)lib; abort();
}
#define MTLFunctionConstantValues Constants
#if defined(FEO_VK_DEVICE) && defined(ADAPTED)
void *mtl_device_classic(void) { return (__bridge void *)g_dev; }
void dm_log(const char *fmt, ...) { (void)fmt; }
void feo_vk_dsl_put(VkDescriptorSetLayout layout) { dsl_put(layout); }
int feo_vk_ab_init(VkPipeline p, int stage, void *fn, const shinfo *si) {
    return ab_init(p, stage, (__bridge id<MTLFunction>)fn, si);
}
void feo_vk_ab_free(VkPipeline p) { ab_free(p); }
int feo_vk_argbuf_ok(const shinfo *si, NSUInteger tier) { assert(!tier); return argbuf_ok(si); }
extern void feo_vk_pipe_init(void);
extern MTLViewport feo_vk_pipe_viewport(const VkViewport *);
extern MTLPrimitiveType feo_vk_pipe_primitive(VkPrimitiveTopology, int *);
extern MTLCullMode feo_vk_pipe_cull(VkCullModeFlags);
extern int feo_vk_pipe_match(const tess_layout *, const tess_layout *);
extern unsigned check_live_count(void);
extern unsigned check_fan_count(void);
extern uint64_t check_pipeline_count(void);
extern int check_dss(const dss_key_t *);
#define nlive check_live_count()
#define g_n_pso check_pipeline_count()
#define g_fan_pipes check_fan_count()
#endif
#include "pipeline.inc"

static void record(VkPipeline p) {
    word(p->input_points); word(!!p->tess_control); word(!!p->tess_vertex[2]);
    word(!!p->pso); word(!!p->dss); word(!!p->cpso); bytes(&p->wg, sizeof p->wg);
    word(p->vb_mask); bytes(p->vb_slot, sizeof p->vb_slot); bytes(p->vb_stride, sizeof p->vb_stride);
    word(p->pc_size); word(p->nset); bytes(p->compat, sizeof p->compat);
    for (unsigned i = 0; i < p->nset; i++) word(p->set[i] ? atomic_load(&p->set[i]->refs) : 0);
    // The following regions contain only scalars initialized by zalloc.
    bytes(&p->prim, offsetof(struct VkPipeline_T, vp0) - offsetof(struct VkPipeline_T, prim));
    bytes(&p->logic, offsetof(struct VkPipeline_T, dss_dyn) - offsetof(struct VkPipeline_T, logic));
    word(!!p->vp); word(!!p->sc); word(p->vp == &p->vp0); word(p->sc == &p->sc0);
    if (p->vp) bytes(p->vp, p->nviewport * sizeof *p->vp);
    if (p->sc) bytes(p->sc, p->nviewport * sizeof *p->sc);
}

static void caches(void) {
    uint32_t arbitrary[8] = {rnd(), rnd(), rnd()};
    VkPipelineCacheCreateInfo ci = { .flags = rnd(), .initialDataSize = rnd() % sizeof arbitrary, .pInitialData = arbitrary };
    VkPipelineCache a, b;
    word(h_vkCreatePipelineCache(NULL, &ci, NULL, &a));
    word(h_vkCreatePipelineCache(NULL, NULL, NULL, &b));
    assert(a && b && a != b);
    word(h_vkMergePipelineCaches(NULL, a, round_id % 2, &b));
    size_t n = rnd() % sizeof arbitrary;
    word(h_vkGetPipelineCacheData(NULL, a, &n, round_id % 2 ? arbitrary : NULL));
    word(n); bytes(arbitrary, sizeof arbitrary);
    h_vkDestroyPipelineCache(NULL, a, NULL); h_vkDestroyPipelineCache(NULL, b, NULL);

    dss_key_t k = { .dtest = rnd() & 1, .dwrite = rnd() & 1, .dcmp = rnd() % 8, .stest = 1,
        .f_cmp = rnd() & 7, .f_rmask = rnd(), .b_wmask = rnd(), .b_fail = rnd() & 7 };
    if (round_id % 19 == 0) k = (dss_key_t){0};
#if defined(FEO_VK_DEVICE) && defined(ADAPTED)
    int slot = check_dss(&k);
    assert(slot == check_dss(&k));
    if (slot >= 0) word(slot);
#else
    (void)dss_get(&k); (void)dss_get(&k);
    for (unsigned i = 0; i < 256; i++) {
        if (g_dss_cache[i].used && !memcmp(&k, &g_dss_cache[i].k, sizeof k)) word(i);
    }
#endif
    tess_layout a1 = {rnd() % 5, "hello"}, b1 = a1;
    b1.signature[rnd() % 17] = 'X';
    if (round_id % 7 == 0) ++b1.stride;
    VkViewport v = {rnd() % 11, rnd() % 23, 47, -(float)(rnd() % 97), 0.2f, 0.8f};
    int fan;
#ifdef ADAPTED
    MTLViewport vp = feo_vk_pipe_viewport(&v);
    word(feo_vk_pipe_primitive(round_id % 11, &fan)); word(feo_vk_pipe_cull(round_id % 5));
    word(feo_vk_pipe_match(&a1, &b1));
#else
    MTLViewport vp = vp_of(&v);
    word(prim_of(round_id % 11, &fan)); word(cull_mtl(round_id % 5));
    word(tess_layout_matches(&a1, &b1));
#endif
    bytes(&vp, sizeof vp); word(fan);
}

static VkStencilOpState stencil(void) {
    return (VkStencilOpState){rnd() % 8, rnd() % 8, rnd() % 8, rnd() % 8, rnd(), rnd(), rnd()};
}

static void pipelines(unsigned r) {
    struct VkDescriptorSetLayout_T sets[2] = {0};
    sets[0].refs = sets[1].refs = 1;
    struct VkPipelineLayout_T layout = {.nset = rnd() % 9, .pc_size = rnd() % 257};
    for (unsigned i = 0; i < 8; i++) {
        layout.set[i] = rnd() % 3 ? &sets[rnd() % 2] : NULL;
        layout.compat[i] = ((uint64_t)rnd() << 32) | rnd();
    }

    shres res[16] = {0};
    for (unsigned i = 0; i < 16; i++)
        res[i] = (shres){.kind = "UBTSpqubtos"[rnd() % 11], .slot = rnd() % 35, .count = rnd() % 10};
    if (r % 13 == 0) res[0] = (shres){.kind = 'b', .slot = 0, .count = 31};
    shinfo vs = {.res = res, .nres = 1 + rnd() % 16};
    shinfo fs = {.frag = 1}, cs = {.comp = 1, .wg = {1 + rnd() % 16, 1 + rnd() % 16, 1 + rnd() % 4}};
    struct VkShaderModule_T modules[3] = {
        {.si = &vs, .fn = [Device function:MTLFunctionTypeVertex], .key = "vertex"},
        {.si = &fs, .fn = r % 41 ? [Device function:MTLFunctionTypeFragment] : nil, .key = "fragment"},
        {.si = &cs, .fn = [Device function:MTLFunctionTypeKernel], .key = "compute"},
    };
    VkSpecializationMapEntry entries[10];
    uint32_t data[4] = {rnd(),rnd(),rnd(),rnd()};
    for (unsigned i = 0; i < 10; i++) entries[i] = (VkSpecializationMapEntry){i % 7, rnd() % 20, rnd() % 8};
    VkSpecializationInfo spec = {10, entries, sizeof data, data};
    VkPipelineShaderStageCreateInfo stages[2] = {
        {.stage = VK_SHADER_STAGE_VERTEX_BIT, .module = &modules[0], .pSpecializationInfo = &spec},
        {.stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = &modules[1]},
    };
    VkDynamicState states[22];
    for (unsigned i = 0; i < 22; i++) states[i] = i < 9 ? i : VK_DYNAMIC_STATE_CULL_MODE + i - 9;
    unsigned first = rnd() % 22;
    VkPipelineDynamicStateCreateInfo dy = {.dynamicStateCount = 1 + rnd() % (22 - first), .pDynamicStates = states + first};
    VkVertexInputBindingDescription bindings[16];
    VkVertexInputAttributeDescription attributes[32];
    for (unsigned i = 0; i < 16; i++)
        bindings[i] = (VkVertexInputBindingDescription){i, 4 * (rnd() % 12), rnd() % 2};
    for (unsigned i = 0; i < 32; i++)
        attributes[i] = (VkVertexInputAttributeDescription){i, rnd() % 16, i % 3 ? 37 : rnd() % 190, rnd() % 32};
    VkPipelineVertexInputStateCreateInfo vi = {.vertexBindingDescriptionCount = rnd() % 17, .pVertexBindingDescriptions = bindings,
        .vertexAttributeDescriptionCount = rnd() % 33, .pVertexAttributeDescriptions = attributes};
    VkPipelineInputAssemblyStateCreateInfo ia = {.topology = r % 10, .primitiveRestartEnable = rnd() & 1};
    VkPipelineRasterizationStateCreateInfo rs = {.depthClampEnable = rnd() & 1, .rasterizerDiscardEnable = !(rnd() % 5),
        .polygonMode = rnd() % 3, .cullMode = rnd() % 5, .frontFace = rnd() & 1, .depthBiasEnable = rnd() & 1,
        .depthBiasConstantFactor = rnd() % 7, .depthBiasClamp = rnd() % 8, .depthBiasSlopeFactor = rnd() % 9};
    VkPipelineMultisampleStateCreateInfo ms = {.rasterizationSamples = 1 << (rnd() % 4), .alphaToCoverageEnable = rnd() & 1};
    float bounds[] = {-1, -0.f, 0.f, 0.125f, 0.75f, 1.f, 2.f, NAN};
    VkPipelineDepthStencilStateCreateInfo ds = {.depthTestEnable = rnd() & 1, .depthWriteEnable = rnd() & 1,
        .depthCompareOp = rnd() % 8, .depthBoundsTestEnable = rnd() & 1, .stencilTestEnable = rnd() & 1,
        .front = stencil(), .back = stencil(), .minDepthBounds = bounds[rnd() % 8], .maxDepthBounds = bounds[rnd() % 8]};
    VkPipelineColorBlendAttachmentState blends[8];
    for (unsigned i = 0; i < 8; i++) blends[i] = (VkPipelineColorBlendAttachmentState){
        rnd() & 1, rnd() % 22, rnd() % 22, rnd() % 5, rnd() % 22, rnd() % 22, rnd() % 5, rnd() % 16};
    VkPipelineColorBlendStateCreateInfo cb = {.logicOpEnable = rnd() & 1, .logicOp = rnd() % 16,
        .attachmentCount = rnd() % 9, .pAttachments = blends, .blendConstants = {r, 0.5f, 1, -1}};

    VkViewport vp[18]; VkRect2D sc[18];
    for (unsigned i = 0; i < 18; i++) {
        vp[i] = (VkViewport){rnd() % 100, rnd() % 300, 100 + i, -(float)i, 0, 1};
        sc[i] = (VkRect2D){{(int32_t)rnd(), (int32_t)rnd()}, {rnd(), rnd()}};
    }
    limit = r % 6 ? 16 : 1;
    unsigned views = r % 3 ? 1 + rnd() % 16 : 1;
    VkPipelineViewportStateCreateInfo viewport = {.viewportCount = views, .pViewports = vp,
        .scissorCount = r % 5 ? views : rnd() % 19, .pScissors = sc};
    VkFormat colors[10] = {37, 123, 41, 0, 70, 13, 108, 9999};
    VkFormat depth[] = {0, 124, 126, 127, 129, 130};
    VkPipelineRenderingCreateInfo rendering = {.sType = VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
        .viewMask = r % 23 ? 0 : rnd(), .colorAttachmentCount = rnd() % 11,
        .pColorAttachmentFormats = r % 17 ? colors : NULL,
        .depthAttachmentFormat = depth[rnd() % 6], .stencilAttachmentFormat = depth[rnd() % 6]};
    VkBaseInStructure head = {.pNext = (void *)&rendering};
    struct VkRenderPass_T pass = {.ncol = rnd() % 9, .natt = 9, .depth = r % 7 ? 8 : -1};
    for (unsigned i = 0; i < 8; i++) { pass.att[i].fmt = colors[i]; pass.col[i] = rnd() % 5 ? i : -1; }
    pass.att[8].fmt = depth[rnd() % 6];
    // A captured vertex stage reserves two Metal slots before assigning bindings.
    vs.tess_input = (tess_layout){16, "in"};
    shinfo tc = {.tess_domain = 1, .tess_points = 3, .tess_input = vs.tess_input};
    shinfo te = {.tess_domain = 1};
    if (r % 11 == 0) ++tc.tess_input.stride;
    struct VkShaderModule_T control = {.si = &tc, .fn = [Device function:MTLFunctionTypeKernel], .key = "control"};
    struct VkShaderModule_T eval = {.si = &te, .key = "eval"};
    VkPipelineShaderStageCreateInfo tess_stages[] = {stages[0],
        {.stage = VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT, .module = &control},
        {.stage = VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT, .module = &eval}};
    VkPipelineTessellationStateCreateInfo tess = {.patchControlPoints = r % 35};
    VkPipelineInputAssemblyStateCreateInfo patches = {.topology = VK_PRIMITIVE_TOPOLOGY_PATCH_LIST};
    VkGraphicsPipelineCreateInfo ci[3] = {
        {.stageCount = 2, .pStages = stages, .layout = &layout, .pDynamicState = &dy,
         .pVertexInputState = &vi, .pInputAssemblyState = &ia, .pRasterizationState = &rs,
         .pMultisampleState = &ms, .pDepthStencilState = &ds, .pColorBlendState = &cb,
         .pViewportState = &viewport, .pNext = &head},
        {.stageCount = 1, .pStages = stages, .pVertexInputState = &vi, .pInputAssemblyState = &ia,
         .pDepthStencilState = &ds, .pColorBlendState = &cb, .pViewportState = &viewport,
         .renderPass = &pass, .subpass = r % 7 ? 0 : 1},
        {.stageCount = 3, .pStages = tess_stages, .pTessellationState = &tess,
         .pVertexInputState = &vi, .pInputAssemblyState = &patches, .pDynamicState = &dy}
    };
    if (r % 11 == 0) ci[1] = (VkGraphicsPipelineCreateInfo){ .stageCount = 1, .pStages = stages };
    VkComputePipelineCreateInfo compute[2] = {
        {.stage = {.stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = &modules[2]}, .layout = &layout},
        {.stage = stages[0]}
    };
    VkPipeline out[5] = {0};
    word(h_vkCreateGraphicsPipelines(NULL, NULL, 3, ci, NULL, out));
    word(h_vkCreateComputePipelines(NULL, NULL, 2, compute, NULL, out + 3));
    assert(nlive == 5);
    word(g_n_pso); word(g_fan_pipes);
    for (unsigned i = 0; i < 5; i++) {
        record(out[i]);
        h_vkDestroyPipeline(NULL, out[i], NULL);
    }
#ifdef FEO_VK_DEVICE
    // Alternate vertex-to-mesh capture and geometry viewport lowering.
    vs.geom_vtx.stride = 16 + 4 * (r % 8);
    shinfo gs = {.geom_vp = r % 2 ? (int)(r % 32 + 1) : 0, .geom_in = 3};
    struct VkShaderModule_T mesh = {.si = &gs, .fn = [Device function:MTLFunctionTypeMesh], .key = "geometry"};
    VkPipelineShaderStageCreateInfo geo[] = {stages[0], stages[1],
        {.stage = VK_SHADER_STAGE_GEOMETRY_BIT, .module = &mesh}};
    ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    VkGraphicsPipelineCreateInfo desc = ci[0];
    desc.stageCount = 3; desc.pStages = geo; desc.pVertexInputState = NULL;
    desc.pDynamicState = NULL; desc.pViewportState = NULL;
    word(h_vkCreateGraphicsPipelines(NULL, NULL, 1, &desc, NULL, out));
    word(out[0]->geom); record(out[0]);
    h_vkDestroyPipeline(NULL, out[0], NULL);
#endif
    h_vkDestroyPipeline(NULL, NULL, NULL);
    assert(!nlive && sets[0].refs == 1 && sets[1].refs == 1);
}

int main(void) {
    g_lib = (id)[Device new]; g_dev = (id)g_lib;
#if defined(FEO_VK_DEVICE) && defined(ADAPTED)
    initializing = true;
    feo_vk_pipe_init();
    initializing = false;
#endif
    for (round_id = 0; round_id < 640; round_id++) @autoreleasepool {
        word(round_id); caches(); pipelines(round_id);
    }
#ifdef FEO_VK_DEVICE
    assert(meshes >= 300);
#endif
    assert(builds > 640 && depth_builds > 640 && constants > 200 && captures > 600);
}
