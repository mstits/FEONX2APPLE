// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <CommonCrypto/CommonDigest.h>
#import <objc/runtime.h>
#include <assert.h>
#include "nvn_owner.h"

static char g_lib_sha256, g_lib_file;
static uint64_t trial;
static MTL4PipelineDescriptor *fallback;
static uint64_t arch_key(MTL4PipelineDescriptor *d) {
    return d == fallback ? trial + 17 : trial % 3 ? trial * 3457 : 0;
}
static MTL4PipelineDescriptor *mtl4_desc_sparse_off_false(MTL4PipelineDescriptor *d) {
    (void)d;
    return trial % 5 ? fallback : nil;
}
static NSDictionary *fc_lookup(MTLFunctionConstantValues *cv) {
    (void)cv;
    return trial % 23 ? @{@31: @[@"Bool", @YES], @2: @[@"UInt", @(trial)]} : nil;
}
static struct { ds_st ds; uint32_t st_vmask[2], st_wmask[2]; } S;
static nvn_hmap g_dss, rust_dss;
@interface DescriptorDevice : NSObject
- (id)newDepthStencilStateWithDescriptor:(MTLDepthStencilDescriptor *)desc;
@end
@implementation DescriptorDevice
- (id)newDepthStencilStateWithDescriptor:(MTLDepthStencilDescriptor *)desc { return desc; }
@end
static DescriptorDevice *g_dev;
#include "pinned.inc"
#include "installed.inc"

static Mtl4Export *expected;
void feo_m5_loaded(void) {}
id feo_m5_descriptors(id task) NS_RETURNS_RETAINED { return task; }
int feo_m5_write(NSDictionary *doc, id directory, long lines, const NSUInteger *totals, uint64_t start) {
    (void)directory; (void)start;
    assert([doc[@"lines"] longValue] == lines && [doc[@"format"] intValue] == 1);
    assert([doc[@"chain"] isEqual:@"fixture"] && [doc[@"depth"] isEqual:@"near=0"]);
    assert(totals[0] == expected->n_render && totals[1] == expected->n_mesh &&
           totals[2] == expected->n_compute && totals[3] == expected->n_skipped);
    assert([doc[@"libraries"] isEqual:expected->libs_arr]);
    NSDictionary *functions = doc[@"function_descriptors"];
    assert([functions[@"library_function_descriptors"] isEqual:expected->lfns_arr]);
    assert([(functions[@"specialized_function_descriptors"] ?: @[]) isEqual:expected->sfns_arr]);
    assert([doc[@"pipelines"] isEqual:expected->pipelines]);
    return 1;
}
static void check_export(void) {
    Mtl4Export *e = expected = [Mtl4Export new];
    e->libs_map = [NSMutableDictionary dictionary]; e->lfns_map = [NSMutableDictionary dictionary]; e->sfns_map = [NSMutableDictionary dictionary];
    e->libs_arr = [NSMutableArray array]; e->lfns_arr = [NSMutableArray array]; e->sfns_arr = [NSMutableArray array];
    e->pipelines = [NSMutableArray array]; e->seen = [NSMutableSet set];
    id lib = [NSObject new];
    if (trial % 11) objc_setAssociatedObject(lib, &g_lib_sha256, @(trial).stringValue, OBJC_ASSOCIATION_COPY_NONATOMIC);
    if (trial % 2) objc_setAssociatedObject(lib, &g_lib_file, @"test.metallib", OBJC_ASSOCIATION_COPY_NONATOMIC);
    MTL4LibraryFunctionDescriptor *ld = [MTL4LibraryFunctionDescriptor new];
    ld.library = lib; ld.name = trial % 19 ? @"main" : @"";
    MTL4SpecializedFunctionDescriptor *sd = [MTL4SpecializedFunctionDescriptor new];
    sd.functionDescriptor = ld; sd.constantValues = [MTLFunctionConstantValues new];
    if (trial % 7) sd.specializedName = @"variant";
    MTL4RenderPipelineDescriptor *r = [MTL4RenderPipelineDescriptor new];
    r.vertexFunctionDescriptor = ld; r.fragmentFunctionDescriptor = sd;
    MTL4MeshRenderPipelineDescriptor *m = [MTL4MeshRenderPipelineDescriptor new];
    m.meshFunctionDescriptor = ld;
    MTL4ComputePipelineDescriptor *c = [MTL4ComputePipelineDescriptor new];
    c.computeFunctionDescriptor = sd; c.maxTotalThreadsPerThreadgroup = trial;
    NSArray *tasks = @[@[c, r], @[m, r], @[], @[m,c]];
    for (NSArray *batch in tasks) for (id d in batch) if (!mtl4_export_add(e, d)) ++e->n_skipped;
    assert(feo_m5_export(tasks, 1 + (int)(trial % 5), 6, @"fixture", @"near=0", nil, 0) == 1);
}
static void check_face(MTLStencilDescriptor *a, MTLStencilDescriptor *b) {
    assert((!a) == (!b) && a.stencilCompareFunction == b.stencilCompareFunction &&
        a.stencilFailureOperation == b.stencilFailureOperation && a.depthFailureOperation == b.depthFailureOperation &&
        a.depthStencilPassOperation == b.depthStencilPassOperation && a.readMask == b.readMask && a.writeMask == b.writeMask);
}
static void release_entry(void *value) { CFRelease(value); }

int main(void) {
    @autoreleasepool {
        g_dev = [DescriptorDevice new]; fallback = [MTL4ComputePipelineDescriptor new];
        for (trial = 0; trial < 512; ++trial) @autoreleasepool {
            check_export();
            unsigned i = (unsigned)trial;
            S.ds = (ds_st){i&1, i>>1&1, 1+(i>>2)%8, i>>5&1, 1+i%8, 1+(i+3)%8, 1+(i+5)%8, 1+(i+6)%8, 1+(i+7)%8, 1+(i+2)%8, 1+(i+1)%8, 1+(i+4)%8};
            S.st_vmask[0] = i; S.st_vmask[1] = ~i; S.st_wmask[0] = i*9; S.st_wmask[1] = i*37;
            for (int j = 0; j < 4; ++j) {
                id a = dss_get(j&1,j>>1);
                MTLDepthStencilDescriptor *b = feo_m5_depth(g_dev, &rust_dss, S.ds, S.st_vmask, S.st_wmask, j&1, j>>1);
                MTLDepthStencilDescriptor *p = a;
                assert(p.depthCompareFunction == b.depthCompareFunction && p.depthWriteEnabled == b.depthWriteEnabled);
                check_face(p.frontFaceStencil,b.frontFaceStencil);
                check_face(p.backFaceStencil,b.backFaceStencil);
                assert(b == feo_m5_depth(g_dev, &rust_dss, S.ds, S.st_vmask, S.st_wmask, j&1, j>>1));
            }
        }
        nvn_hm_clear(&g_dss,release_entry); nvn_hm_clear(&rust_dss,release_entry);
    }
    puts("Metal 4 exports matched 512 batches, including dedup and fallback keys, and 2048 depth/stencil states.");
}
