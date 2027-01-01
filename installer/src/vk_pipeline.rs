// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Leave Metal descriptor writes, ARC and shader compilation on the host side.
//! The pinned host and Rust share only plain data for the pipeline plans.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"
_Static_assert(sizeof(struct VkPipelineCache_T) == 4 && sizeof(struct VkPipeline_T) == 2232 &&
    __builtin_offsetof(struct VkPipeline_T, vb_stride) == 52 &&
    __builtin_offsetof(struct VkPipeline_T, pc_size) == 216 &&
    __builtin_offsetof(struct VkPipeline_T, prim) == 352 &&
    __builtin_offsetof(struct VkPipeline_T, keys) == 484 &&
    __builtin_offsetof(struct VkPipeline_T, vp0) == 560 &&
    __builtin_offsetof(struct VkPipeline_T, logic) == 2124 &&
    __builtin_offsetof(struct VkPipeline_T, sf) == 2164, "Vulkan pipeline handles");
_Static_assert(sizeof(VkGraphicsPipelineCreateInfo) == 144 && sizeof(VkComputePipelineCreateInfo) == 96 &&
    sizeof(VkPipelineVertexInputStateCreateInfo) == 48 && sizeof(VkPipelineInputAssemblyStateCreateInfo) == 32 &&
    sizeof(VkPipelineDynamicStateCreateInfo) == 32 && sizeof(VkPipelineRasterizationStateCreateInfo) == 64 &&
    sizeof(VkPipelineColorBlendStateCreateInfo) == 56 && sizeof(VkPipelineMultisampleStateCreateInfo) == 48 &&
    sizeof(VkPipelineDepthStencilStateCreateInfo) == 104 && sizeof(VkPipelineViewportStateCreateInfo) == 48 &&
    sizeof(VkPipelineRenderingCreateInfo) == 40 && sizeof(VkSpecializationInfo) == 32, "Vulkan pipeline inputs");
_Static_assert(sizeof(shres) == 10 && sizeof(tess_layout) == 24 &&
    sizeof(dss_key_t) == 16 && sizeof(dss_ent_t) == 32 && sizeof(abuf_t) == 104 &&
    EDS_CULL == 1 && EDS_SOP == 2048 && VK_DYNAMIC_STATE_CULL_MODE == 1000267000 &&
    VK_DYNAMIC_STATE_STENCIL_OP == 1000267011 && MTLPixelFormatRGB9E5Float == 93, "Vulkan pipeline ABI");

typedef struct { uint32_t format, offset, slot; } feo_vk_attr;
typedef struct { NSUInteger stride, step; } feo_vk_layout;
typedef struct {
    feo_vk_attr attr[31];
    feo_vk_layout layout[31];
    uint32_t dyn;
} feo_vk_vertex_plan;
typedef struct {
    uint32_t active, pixel, mask, blend, src, dst, op, src_a, dst_a, op_a;
} feo_vk_color;
typedef struct {
    uint32_t topology, discard, samples, coverage, depth, stencil;
    feo_vk_color color[8];
} feo_vk_raster_plan;
_Static_assert(sizeof(feo_vk_vertex_plan) == 880 && sizeof(feo_vk_raster_plan) == 344, "Vulkan pipeline plans");

extern int feo_vk_pipe_dual(const VkPipelineColorBlendStateCreateInfo *);
extern int feo_vk_pipe_constant(const VkSpecializationInfo *, uint32_t, NSUInteger, uint32_t *);
extern MTLCullMode feo_vk_pipe_cull(VkCullModeFlags);
extern MTLViewport feo_vk_pipe_viewport(const VkViewport *);
extern MTLPrimitiveType feo_vk_pipe_primitive(VkPrimitiveTopology, int *);
extern int feo_vk_pipe_match(const tess_layout *, const tess_layout *);
extern int feo_vk_pipe_dss(const dss_key_t *, const dss_ent_t *, uint32_t *);
extern int feo_vk_pipe_vertex(VkPipeline, const VkGraphicsPipelineCreateInfo *, int, const shres *, int, feo_vk_vertex_plan *);
extern void feo_vk_pipe_raster(VkPipeline, const VkGraphicsPipelineCreateInfo *, VkPrimitiveTopology, feo_vk_raster_plan *);
extern int feo_vk_pipe_views(VkPipeline, const VkPipelineViewportStateCreateInfo *, uint32_t, uint32_t);

void *feo_vk_pipe_alloc(size_t n) { return zalloc(n); }
void feo_vk_pipe_init(void) { dev_init(); }
void feo_vk_pipe_track(VkPipeline p) { vk_live_add(p, dtor_pipe); }
int feo_vk_pipe_untrack(VkPipeline p) { return vk_live_del(p); }
void feo_vk_pipe_release(VkPipeline p) { dtor_pipe(p); }
void feo_vk_pipe_diagnostic(unsigned what, const char *keys, uint32_t a, uint32_t b) {
    switch (what) {
    case 0: RED1("primitive topology %d not implemented", (int)a); break;
    case 1: RED1("dynamic state %d not implemented (the imports have no matching set function)", (int)a); break;
    case 2: LOG("[vk] [RED] vertex attribute %u format %d not mapped", a, (int)b); break;
    case 3: LOG("[vk] [RED] vertex binding %u over 13", a); break;
    case 4: LOG("[vk] [RED] pipeline %s has no free Metal buffer slot for vertex input %u", keys, a); break;
    case 5: RED1("pipeline uses subpass %u", a); break;
    case 6: RED1("dynamic rendering multiview (viewMask %#x) not implemented", a); break;
    case 7: RED1("dynamic rendering pipeline with %u color attachments (limit 8)", a); break;
    case 8: LOG("[vk] [RED] pipeline %s has unsupported viewport/scissor counts %u/%u", keys, a, b); break;
    }
}

"#;

const VERTEX: &str = r#"        feo_vk_vertex_plan vertex = {0};
        if (!feo_vk_pipe_vertex(p, ci, tess || geom, p->vs ? p->vs->res : NULL, p->vs ? p->vs->nres : 0, &vertex)) return p;
        MTLVertexDescriptor *vd = [MTLVertexDescriptor vertexDescriptor];
        for (unsigned i = 0; i < 31; i++) {
            const feo_vk_attr *a = &vertex.attr[i];
            if (a->format) {
                vd.attributes[i].format = (MTLVertexFormat)a->format;
                vd.attributes[i].offset = a->offset;
            }
            if (a->slot) vd.attributes[i].bufferIndex = a->slot;
            const feo_vk_layout *l = &vertex.layout[i];
            if (l->stride) {
                vd.layouts[i].stride = l->stride;
                vd.layouts[i].stepFunction = (MTLVertexStepFunction)l->step;
                vd.layouts[i].stepRate = !!l->step;
            }
        }
"#;

const RASTER: &str = r#"        feo_vk_raster_plan state = {0};
        feo_vk_pipe_raster(p, ci, topology, &state);
        if (state.topology) pd.inputPrimitiveTopology = (MTLPrimitiveTopologyClass)state.topology;
        if (p->fan) g_fan_pipes++;
        if (state.discard) pd.rasterizationEnabled = NO;
        pd.rasterSampleCount = state.samples;
        pd.alphaToCoverageEnabled = state.coverage != 0;
        for (unsigned i = 0; i < 8; i++) {
            const feo_vk_color *c = &state.color[i];
            if (!c->active) continue;
            MTLRenderPipelineColorAttachmentDescriptor *ca = pd.colorAttachments[i];
            ca.pixelFormat = (MTLPixelFormat)c->pixel;
            if (c->mask != UINT32_MAX) ca.writeMask = (MTLColorWriteMask)c->mask;
            if (!c->blend) continue;
            ca.blendingEnabled = YES;
            ca.sourceRGBBlendFactor = (MTLBlendFactor)c->src;
            ca.destinationRGBBlendFactor = (MTLBlendFactor)c->dst;
            ca.rgbBlendOperation = (MTLBlendOperation)c->op;
            ca.sourceAlphaBlendFactor = (MTLBlendFactor)c->src_a;
            ca.destinationAlphaBlendFactor = (MTLBlendFactor)c->dst_a;
            ca.alphaBlendOperation = (MTLBlendOperation)c->op_a;
        }
        if (p->has_depth) pd.depthAttachmentPixelFormat = (MTLPixelFormat)state.depth;
        if (p->has_stencil) pd.stencilAttachmentPixelFormat = (MTLPixelFormat)state.stencil;
        if ((p->has_depth || p->has_stencil) && ci->pDepthStencilState) {
            MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new];
            if (p->has_depth && p->dtest) { dd.depthCompareFunction = p->dcmp; dd.depthWriteEnabled = p->dwrite != 0; }
            if (p->has_stencil && p->stencil) { dd.frontFaceStencil = stencil_d(&p->sf); dd.backFaceStencil = stencil_d(&p->sb); }
            p->dss = [g_dev newDepthStencilStateWithDescriptor:dd];
        } else p->dss = g_dss_off;
        if (!feo_vk_pipe_views(p, ci->pViewportState, vertex.dyn, max_viewports())) return p;
"#;

pub(crate) fn apply(text: &mut String) -> Result<()> {
    for (start, end, expected) in [
        (
            "VK(vkCreatePipelineCache,",
            "static MTLBlendFactor blend_f(",
            4,
        ),
        (
            "VKB(vkCreateGraphicsPipelines,",
            "// A compute pipeline uses",
            1,
        ),
        (
            "VKB(vkCreateComputePipelines,",
            "// ---------- Command buffers: recording",
            2,
        ),
    ] {
        let from = text.find(start).context("Missing Vulkan pipeline entry")?;
        let to = text.find(end).context("Missing Vulkan pipeline boundary")?;
        let mut declarations = String::new();
        let mut n = 0;
        for line in text
            .get(from..to)
            .context("Vulkan pipeline section")?
            .lines()
        {
            if line.starts_with("VK(") || line.starts_with("VKB(") {
                let (sig, _) = line.split_once(" {").context("Vulkan pipeline signature")?;
                declarations.push_str(&sig.replacen('(', "_RUST(", 1));
                declarations.push_str(";\n");
                n += 1;
            }
        }
        ensure!(n == expected, "Vulkan pipeline entry count at {start}");
        text.replace_range(from..to, &declarations);
    }
    for (start, end, replacement) in [
        (
            "static MTLBlendFactor blend_f(",
            "static MTLStencilDescriptor *stencil_d(",
            BRIDGE,
        ),
        (
            "static MTLViewport vp_of(",
            "// Specialization constants:",
            "",
        ),
        (
            "            const VkSpecializationMapEntry *e =",
            "            if (c.type == MTLDataTypeBool)",
            "            uint32_t w;\n            if (!feo_vk_pipe_constant(si, i, c.index, &w)) continue;\n",
        ),
        (
            "static void pipe_layout_hold(",
            "static id<MTLDepthStencilState> dss_get(",
            "",
        ),
        (
            "    uint32_t h = 2166136261u; const uint8_t *p = (const uint8_t *)k;",
            "    MTLDepthStencilDescriptor *dd =",
            "    uint32_t slot;\n    if (feo_vk_pipe_dss(k, g_dss_cache, &slot)) return g_dss_cache[slot].dss;\n",
        ),
        (
            "static int tess_layout_matches(",
            "static int capture_vertex_build(",
            "",
        ),
        (
            "static VkPipeline pipe_make(",
            "    @autoreleasepool {",
            "VkPipeline feo_vk_pipe_graphics(VkPipeline p, const VkGraphicsPipelineCreateInfo *ci) {\n",
        ),
        (
            "        const VkPipelineDynamicStateCreateInfo *dy =",
            "        id<MTLFunction> geom_vtx_fn",
            VERTEX,
        ),
        (
            "        if (topology == VK_PRIMITIVE_TOPOLOGY_POINT_LIST)",
            "        NSError *err = nil;",
            RASTER,
        ),
        (
            "static VkPipeline cpipe_make(",
            "    const VkPipelineShaderStageCreateInfo *st = &ci->stage;",
            "VkPipeline feo_vk_pipe_compute(VkPipeline p, const VkComputePipelineCreateInfo *ci) {\n",
        ),
    ] {
        let from = text
            .find(start)
            .with_context(|| format!("Missing Vulkan pipeline marker {start}"))?;
        let to = from
            + text[from..]
                .find(end)
                .with_context(|| format!("Missing Vulkan pipeline end {end}"))?;
        text.replace_range(from..to, replacement);
    }
    for (before, after) in [
        ("dual_source(", "feo_vk_pipe_dual("),
        ("prim_of(", "feo_vk_pipe_primitive("),
        ("cull_mtl(", "feo_vk_pipe_cull("),
        ("vp_of(", "feo_vk_pipe_viewport("),
        ("tess_layout_matches(", "feo_vk_pipe_match("),
    ] {
        ensure!(
            text.contains(before),
            "Missing Vulkan pipeline caller {before}"
        );
        *text = text.replace(before, after);
    }
    Ok(())
}
