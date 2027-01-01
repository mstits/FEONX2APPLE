//! Use the warmup task ABI for the offline descriptor and archive exporter.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static NSArray<MTL4PipelineDescriptor *> *pre_export_task(",
        "void feo_m5_loaded(void)",
        r#"extern id feo_next_binding_descriptors(const feo_warm_ops *, const feo_warm_task_args *) NS_RETURNS_RETAINED;
id feo_m5_descriptors(WarmTask *t) NS_RETURNS_RETAINED {
    return feo_next_binding_descriptors(&g_warm_ops, &(feo_warm_task_args){
        t, t->key, t->vkey, t->fkey, t->tkey, t->rs, PSO_FACE, PSO_WHOLE, t->kind,
        atomic_load(&g_depth_zero), atomic_load(&g_depth_dev_gen), 0, 0, 0, 0
    });
}
"#,
    )?;
    splice(
        src,
        "static int pre_export_lists(",
        "typedef struct {\n    uint8_t env[32], file[32];",
        r#"typedef struct {
    int *tool, *exporting;
    NSString *__strong *output;
    id<MTL4Compiler> __strong *compiler;
    _Atomic int *capture, *zero, *waits, *plain;
    void (*load_map)(void), (*begin)(void), (*end)(void), (*load_begin)(void);
    int (*workers)(void), (*recover)(void);
    __typeof__(&pso_prebuild) prebuild;
    __typeof__(&warm_paths) paths;
    __typeof__(&warm_parse) parse;
    __typeof__(&pre_warm_lists) warm;
    __typeof__(&pre_bundle_out) bundle;
} feo_binding_tool;
_Static_assert(sizeof(feo_binding_tool) == 19 * sizeof(void *) && QOS_CLASS_USER_INITIATED == 0x19,
               "prebuild tool ABI");
extern int feo_next_binding_tool(const feo_binding_tool *);
int mtl_pso_prebuild_tool(void) {
    const feo_binding_tool api = {
        &g_pre_tool, &g_pre_export, &g_pre_out, &g_comp4, &g_arch_cap, &g_depth_zero,
        &g_fn_waits, &g_fn_plain, shmap_load, arch_batch_begin, arch_batch_end, warm_load_begin,
        compile_tasks, arch_pkg_recover, pso_prebuild, warm_paths, warm_parse, pre_warm_lists, pre_bundle_out
    };
    return feo_next_binding_tool(&api);
}
"#,
    )
}
