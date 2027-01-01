// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include "types.inc"

extern void check_labels(void);
const char *pinned_label(int table, NSUInteger value) {
    NSString *s = nil;
    switch (table) {
        case 0: s = mtl4_vfmt_str(value); break;
        case 1: s = mtl4_pfmt_str(value); break;
        case 2: s = mtl4_step_str(value); break;
        case 3: s = mtl4_topo_str(value); break;
        case 4: s = mtl4_bfac_str(value); break;
        case 5: s = mtl4_bop_str(value); break;
        case 6: s = mtl4_wmask_str(value); break;
    }
    return s.UTF8String;
}

// Function resolution, archiving and the script writer are outside the
// projection. Supply named placeholders and a fixed, nonzero archive key.
static NSString *mtl4_export_fn(Mtl4Export *ex, MTL4FunctionDescriptor *fd) {
    (void)ex;
    NSString *name = ((MTL4LibraryFunctionDescriptor *)fd).name;
    return name.length ? [@"fnd:" stringByAppendingString:name] : nil;
}
static uint64_t arch_key(MTL4PipelineDescriptor *d) { (void)d; return 13; }
static MTL4PipelineDescriptor *mtl4_desc_sparse_off_false(MTL4PipelineDescriptor *d) { (void)d; return nil; }
static NSString *lib_digest(const void *b, size_t n) { (void)b; (void)n; abort(); }
#define mtl4_export_add pinned
#include "reference.inc"
#undef mtl4_export_add
#include "installed.inc"

static Mtl4Export *make_export(void) {
    Mtl4Export *e = [Mtl4Export new];
    e->seen = [NSMutableSet set];
    e->pipelines = [NSMutableArray array];
    return e;
}
static MTL4FunctionDescriptor *function(NSString *name) {
    MTL4LibraryFunctionDescriptor *fd = [MTL4LibraryFunctionDescriptor new];
    fd.name = name;
    return fd;
}
static void check(MTL4PipelineDescriptor *d) {
    Mtl4Export *a = make_export(), *b = make_export();
    for (int i = 0; i < 2; i++) assert(pinned(a, d) == mtl4_export_add(b, d));
    assert(a->n_mesh == b->n_mesh && a->n_render == b->n_render && a->n_compute == b->n_compute);
    assert([a->seen isEqual:b->seen]);
    NSData *pa = [NSJSONSerialization dataWithJSONObject:a->pipelines options:NSJSONWritingSortedKeys error:NULL];
    NSData *pb = [NSJSONSerialization dataWithJSONObject:b->pipelines options:NSJSONWritingSortedKeys error:NULL];
    assert(pa && [pa isEqualToData:pb]);
}

int main(void) {
    @autoreleasepool { check_labels(); }
    for (unsigned i = 0; i < 512; i++) @autoreleasepool {
        MTL4RenderPipelineDescriptor *r = [MTL4RenderPipelineDescriptor new];
        MTL4MeshRenderPipelineDescriptor *m = [MTL4MeshRenderPipelineDescriptor new];
        MTL4ComputePipelineDescriptor *c = [MTL4ComputePipelineDescriptor new];
        if (i % 31) r.vertexFunctionDescriptor = function(@"vertex");
        if (i % 29) c.computeFunctionDescriptor = function(@"compute");
        if (i % 23) m.meshFunctionDescriptor = function(@"mesh");
        if (i % 2) m.objectFunctionDescriptor = function(@"object");
        if (i % 5) r.fragmentFunctionDescriptor = m.fragmentFunctionDescriptor = function(i % 13 ? @"fragment" : @"");
        c.maxTotalThreadsPerThreadgroup = i;
        c.threadGroupSizeIsMultipleOfThreadExecutionWidth = i & 1;
        m.maxTotalThreadsPerMeshThreadgroup = i % 9;
        m.maxTotalThreadsPerObjectThreadgroup = i % 13;
        m.payloadMemoryLength = 32 * (i % 8);
        m.maxTotalThreadgroupsPerMeshGrid = i % 24;
        m.objectThreadgroupSizeIsMultipleOfThreadExecutionWidth = (i & 4) != 0;
        m.meshThreadgroupSizeIsMultipleOfThreadExecutionWidth = (i & 8) != 0;
        m.maxVertexAmplificationCount = r.maxVertexAmplificationCount = i % 3 + 1;
        m.rasterizationEnabled = r.rasterizationEnabled = i % 3 != 1;
        m.alphaToCoverageState = r.alphaToCoverageState = i & 1;
        m.alphaToOneState = r.alphaToOneState = i >> 1 & 1;
        m.rasterSampleCount = r.rasterSampleCount = 1 << (i % 4);
        m.colorAttachmentMappingState = r.colorAttachmentMappingState = i >> 3 & 1;
        r.inputPrimitiveTopology = i % 4;
        MTLVertexDescriptor *vd = [MTLVertexDescriptor vertexDescriptor];
        unsigned j = i % 31;
        vd.attributes[j].format = i % 43;
        vd.attributes[j].bufferIndex = i % 8;
        vd.attributes[j].offset = i % 47;
        vd.layouts[30-j].stride = i % 21;
        vd.layouts[30-j].stepFunction = i % 5;
        vd.layouts[30-j].stepRate = i % 7;
        if (i % 7) r.vertexDescriptor = vd;
        for (MTL4RenderPipelineColorAttachmentDescriptorArray *ca in @[m.colorAttachments, r.colorAttachments]) {
            MTL4RenderPipelineColorAttachmentDescriptor *a = ca[i % 8];
            a.pixelFormat = i % 11 ? MTLPixelFormatRGBA8Unorm : MTLPixelFormatUnspecialized;
            if (!(i % 17)) a.pixelFormat = MTLPixelFormatDepth32Float;
            a.blendingState = i % 3;
            a.writeMask = i % 17;
            a.sourceRGBBlendFactor = i % 20;
            a.destinationRGBBlendFactor = (i + 6) % 20;
            a.sourceAlphaBlendFactor = (i + 12) % 20;
            a.destinationAlphaBlendFactor = (i + 18) % 20;
            a.alphaBlendOperation = i % 6;
            a.rgbBlendOperation = (i + 2) % 6;
        }
        check(r); check(m); check(c);
    }
    puts("Metal 4 pipeline exports matched 4,207 labels and 512 render, mesh and compute descriptors each");
}
