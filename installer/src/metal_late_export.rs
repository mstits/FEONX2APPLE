//! The host resolves function references, deduplicates archive keys and owns
//! the resulting Foundation dictionaries. Rust projects Metal 4 descriptor
//! fields to the pipeline script schema without compiling any pipelines.
use super::splice;
use anyhow::Result;

const EXPORT: &str = r#"// Metal 4 descriptor projection
_Static_assert(MTL4AlphaToCoverageStateEnabled == 1 && MTL4AlphaToOneStateEnabled == 1 &&
    MTL4LogicalToPhysicalColorAttachmentMappingStateInherited == 1 &&
    MTL4BlendStateEnabled == 1 && MTL4BlendStateUnspecialized == 2 &&
    MTLColorWriteMaskUnspecialized == 16 && MTLPixelFormatUnspecialized == 263 &&
    MTLVertexStepFunctionPerVertex == 1 && MTLVertexFormatFloatRG11B10 == 54,
    "Metal pipeline script ABI");
extern void *feo_late_export(void *, void *, int);
void *feo_late_export_function(Mtl4Export *ex, void *fd) {
    return (__bridge_retained void *)mtl4_export_fn(ex, (__bridge MTL4FunctionDescriptor *)fd);
}
static int mtl4_export_add(Mtl4Export *ex, MTL4PipelineDescriptor *d) {
    static NSString *const kinds[] = {@"render_pipeline_descriptors", @"mesh_render_pipeline_descriptors", @"compute_pipeline_descriptors"};
    int index;
    if ([d isKindOfClass:MTL4RenderPipelineDescriptor.class]) index = 0;
    else if ([d isKindOfClass:MTL4MeshRenderPipelineDescriptor.class]) index = 1;
    else if ([d isKindOfClass:MTL4ComputePipelineDescriptor.class]) index = 2;
    else return 0;
    NSString *kind = kinds[index];
    NSMutableDictionary *pd;
    @autoreleasepool {
        pd = (__bridge_transfer NSMutableDictionary *)feo_late_export((__bridge void *)ex, (__bridge void *)d, index);
        if (!pd) return 0;
    }
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static NSString *mtl4_vfmt_str(",
        "@interface Mtl4Export",
        "",
    )?;
    splice(
        src,
        "static NSArray<NSDictionary *> *mtl4_export_colors(",
        "    uint64_t key = arch_key(d);",
        EXPORT,
    )
}
