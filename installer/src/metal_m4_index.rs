//! Preserve host-owned ARC globals (including teardown) and the entrypoints
//! used by the compiler, prebuild and prewarm workers.
const KEY: &str = r#"// Rust builds both descriptor keys from the same fields and Metal objects.
static os_unfair_lock g_cv_desc_lock = OS_UNFAIR_LOCK_INIT;
static NSMutableDictionary<MTLFunctionConstantValues *, NSString *> *g_cv_desc_cache;
_Static_assert(sizeof(CC_SHA256_CTX) == 104 && sizeof(MTLSize) == 24, "Metal archive key ABI");
extern uint64_t feo_m4_arch_key(MTL4PipelineDescriptor *, int, NSDictionary *(*)(MTLFunctionConstantValues *),
    const void *, os_unfair_lock *, NSMutableDictionary *__strong *);
static uint64_t arch_key_v(MTL4PipelineDescriptor *d, int canonical) {
    return feo_m4_arch_key(d, canonical, fc_lookup, &g_lib_tag, &g_cv_desc_lock, &g_cv_desc_cache);
}
"#;

const LOOKUP: &str = r#"typedef struct {
    int (*prepare)(MTL4PipelineDescriptor *, id<MTLFunction> __strong *);
    void (*used)(id<MTL4Archive>), (*died)(NSError *);
    int (*takes)(id<MTL4Archive>);
    void (*warm)(id<MTL4Archive>, ArchCompat *, int);
    uint64_t (*now)(void);
    _Atomic uint64_t *asks;
    struct { _Atomic uint64_t *n, *ns; } hits[3];
} feo_m4_lookup;
_Static_assert(sizeof(feo_m4_lookup) == 104, "Archive lookup ABI");
static const feo_m4_lookup g_m4_lookup = {
    arch_prep_desc, arch_used, arch_died, arch_compact_takes, arch_warm_kick, bp_now,
    &g_arch_asks, {{&g_arch_hit_comp_n, &g_arch_hit_comp_ns},
        {&g_arch_hit_unopen_n, &g_arch_hit_unopen_ns}, {&g_arch_hit_dir_n, &g_arch_hit_dir_ns}}
};
extern id feo_m4_arch_lookup(const feo_m4_lookup *, id, id, NSArray *, NSArray *, id, int, int *, int *) NS_RETURNS_RETAINED;
static id arch_lookup_ex(MTL4PipelineDescriptor *d, int plain, int *from_run, int *from_bundle) {
    return feo_m4_arch_lookup(&g_m4_lookup, d, arch_index_find(d, NULL), plain ? nil : g_arch4p,
        g_arch4, g_comp4, g_pre_tool, from_run, from_bundle);
}
"#;

const PROBE: &str = r#"extern id feo_m4_bundle_probe(const feo_m4_lookup *, id, NSArray *, int, int) NS_RETURNS_RETAINED;
static id<MTLRenderPipelineState> bundle_render(MTL4RenderPipelineDescriptor *d) {
    return feo_m4_bundle_probe(&g_m4_lookup, d, g_arch_bundles, 0, 0);
}
static id<MTLComputePipelineState> bundle_compute_impl(MTL4ComputePipelineDescriptor *d, int unindexed_only) {
    return feo_m4_bundle_probe(&g_m4_lookup, d, g_arch_bundles, 1, unindexed_only);
}
"#;

const BUNDLE: &str = r#"extern NSUInteger arch_bundle_index(id<MTL4Archive>, NSString *, uint64_t, NSData *, int);
const struct {
    id<MTL4Archive> (*open)(NSString *, NSError **);
    uint64_t (*now)(void);
    void (*log)(const char *);
    id<MTLDevice> __strong *device;
    int *tool;
    NSArray *__strong *archives;
    NSString *__strong *directory;
    int *whole;
    NSMutableArray *__strong *warmed;
    NSUInteger *warm_count;
    int (*room)(uint64_t *, uint64_t *);
} feo_m4_archive_boot = {
    arch_open, bp_now, feo_m4_archive_log, &g_dev, &g_pre_tool, &g_arch_bundles,
    &g_bundle_dir, &g_arch_bundle_whole, &g_prewarm_open, &g_prewarm_files, arch_vm_room
};
_Static_assert(sizeof(feo_m4_archive_boot) == 88, "Archive startup ABI");
extern void pso_bundle_open(NSMutableArray<id<MTL4Archive>> *, ArchPlan *);
"#;

const PREWARM: &str = r#"extern void pso_bundle_open_prewarm(NSMutableArray<id<MTL4Archive>> *, ArchPlan *);
"#;

const ENABLED: &str = r#"// Metal 4 pipeline archives. Host globals stay under ARC for renderer teardown.
_Static_assert(MTLCaptureDestinationDeveloperTools == 1 && MTLCaptureDestinationGPUTraceDocument == 2, "Metal capture ABI");
static void feo_m4_archive_log(const char *message) { MLOG("%s", message); }
extern int feo_m4_pipeline_enabled(void (*)(const char *));
static int pso4_on(void) { return feo_m4_pipeline_enabled(feo_m4_archive_log); }
"#;

const ADMIT: &str = r#"_Static_assert(TASK_VM_INFO == 22 && TASK_VM_INFO_REV2_COUNT == 42 && KERN_INVALID_ADDRESS == 1 &&
    offsetof(task_vm_info_data_t, min_address) == 152 && offsetof(task_vm_info_data_t, max_address) == 160 &&
    TASK_VM_INFO_COUNT <= 128 && VM_REGION_SUBMAP_INFO_COUNT_64 <= 32, "Archive admission ABI");
extern int feo_m4_vm_room(uint64_t *, uint64_t *, mach_port_t, __typeof__(task_info) *, __typeof__(vm_region_recurse_64) *, uint32_t, uint32_t);
static int arch_vm_room(uint64_t *free, uint64_t *largest) {
    return feo_m4_vm_room(free, largest, mach_task_self(), task_info, vm_region_recurse_64, TASK_VM_INFO_COUNT, VM_REGION_SUBMAP_INFO_COUNT_64);
}
extern ArchPlan *arch_plan(NSString *);
extern int arch_admit(ArchPlan *, NSString *);
"#;

const MARKERS: &str = r#"extern NSString *arch_os_build(void), *arch_compact_stamp(void), *arch_trim_stamp(void);
extern int arch_mark_left(NSString *, NSString *);
extern void feo_m4_archive_mark(NSString *, int, int, os_unfair_lock *, int *, int *);
static NSString *arch_compact_marker(void) { return [g_arch_dir stringByAppendingPathComponent:@"compacting"]; }
static NSString *arch_trim_marker(void) { return [g_arch_dir stringByAppendingPathComponent:@"trimming"]; }
static int arch_compact_allowed(void) {
    if (!arch_mark_left(arch_compact_marker(), arch_compact_stamp())) return 1;
    MLOG("[RED] pipeline archive: a compaction did not finish on this system build (issue #342): the files are left as they are"); return 0;
}
static os_unfair_lock g_mark_lock = OS_UNFAIR_LOCK_INIT; static int g_mark_mine[2], g_mark_off;
static void arch_mark_at(int trim, int on) {
    feo_m4_archive_mark(trim ? arch_trim_marker() : arch_compact_marker(), trim, on, &g_mark_lock, &g_mark_mine[trim], &g_mark_off);
}
"#;

const RETIRE: &str = r#"_Static_assert(sizeof(struct tm) <= 64, "Archive local timestamp ABI");
extern int feo_m4_retire(NSString *, NSString *, os_unfair_lock *, int *, NSString *__strong *);
static int arch_retire(NSString *p) {
    return feo_m4_retire(p, g_arch_dir, &g_arch_retire_lk, &g_arch_retire_init, &g_arch_retire_dir);
}
// Files at or above 4 GiB need direct archive lookup. The driver's
// compiler-assisted conversion can silently miss records beyond 32-bit offsets.
"#;

const FAST: &str = r#"extern int arch_fast_begin(ArchCompat *);
extern void arch_fast_end(ArchCompat *, int, int);
extern void arch_path_gone(id<MTL4Archive>);
"#;

const COMPAT: &str = r#"const struct {
    os_unfair_lock *lock;
    pthread_mutex_t *io;
    NSString *__strong *dir;
    NSMutableSet *__strong *entries;
    int *dirty;
    NSString *(*header)(void);
    NSString *__strong *current;
    const void *tag;
} feo_m4_index_cache = {
    &g_arch_compat_lock, &g_arch_compat_io_lock, &g_arch_compat_dir, &g_arch_compat_set,
    &g_arch_compat_dirty, arch_compat_head, &g_arch_dir, &g_arch_compat_tag
};
_Static_assert(sizeof(feo_m4_index_cache) == 64 && ARCH_FAST_MAX_BYTES_SHIFT == 32, "Archive compatibility ABI");
extern NSString *arch_compat_path(void);
extern NSMutableSet<NSString *> *feo_arch_lines(NSString *, NSString *);
extern void feo_arch_save(NSString *, NSString *, NSArray *);
extern void arch_compat_load(void), arch_compat_save(void), arch_compat_mark_ok(ArchCompat *);
extern void arch_compat_note(NSString *, uint64_t);
extern void arch_compat_attach(id<MTL4Archive>, NSString *, uint64_t, int);
"#;

const TABLES: &str = r#"const struct {
    nvn_hmap *host, *canonical;
    const void *bundle, *indexed, *kinds;
    uint64_t (*key)(MTL4PipelineDescriptor *), (*key3)(MTL4PipelineDescriptor *);
} feo_m4_archive_tables = {
    &g_arch_ix, &g_arch_ix3, &g_arch_bundle_tag, &g_arch_indexed_tag, &g_arch_kinds_tag, arch_key, arch_key3
};
_Static_assert(sizeof(feo_m4_archive_tables) == 56, "Archive index ABI");
extern int arch_has_kind(id<MTL4Archive>, uint8_t);
extern id<MTL4Archive> arch_index_find_ex(MTL4PipelineDescriptor *, uint64_t *, uint64_t *);
extern id<MTL4Archive> arch_index_find(MTL4PipelineDescriptor *, uint64_t *);
"#;

const OPEN: &str = r#"static int arch_file_check(NSString *path, arch_reads *rd) { return arch_file_size(path, rd) != 0; }
static int arch_file_ok(NSString *path) { return arch_file_check(path, NULL); }
extern id<MTL4Archive> feo_m4_archive_open(id<MTLDevice>, NSString *, NSError **, const void *) NS_RETURNS_RETAINED;
static id<MTL4Archive> arch_open(NSString *path, NSError **err) {
    return feo_m4_archive_open(g_dev, path, err, &g_arch_kinds_tag);
}
"#;

const SCRIPT: &str = r#"extern void feo_m4_prewarm_script(id<MTL4PipelineDataSetSerializer>, NSString *, void (*)(const char *));
static void prewarm_script(id<MTL4PipelineDataSetSerializer> ser, NSString *path) {
    feo_m4_prewarm_script(ser, path, feo_m4_archive_log);
}
"#;

const SPARSE: &str = r#"_Static_assert(DMSH_SPARSE_OFF_FC == 219, "Archive sparse constant ABI");
extern int feo_m4_sparse_off(MTL4FunctionDescriptor *, __typeof__(&fc_lookup));
extern MTL4FunctionDescriptor *feo_m4_clear_sparse(MTL4FunctionDescriptor *, __typeof__(&fc_lookup),
    const void *, __typeof__(&fc_set_bool), __typeof__(&fn4_spec_desc));
static int fd_sparse_off_true(MTL4FunctionDescriptor *fd) { return feo_m4_sparse_off(fd, fc_lookup); }
static MTL4FunctionDescriptor *fd_sparse_off_false(MTL4FunctionDescriptor *fd) {
    return feo_m4_clear_sparse(fd, fc_lookup, &g_fc_key, fc_set_bool, fn4_spec_desc);
}
"#;

const FALLBACK: &str = r#"extern id feo_m4_sparse_lookup(MTL4PipelineDescriptor *, int, int *, int *, MTL4PipelineDescriptor **,
    __typeof__(&arch_lookup_ex), __typeof__(&mtl4_desc_sparse_off_false));
static id arch_lookup_sparse_ex(MTL4PipelineDescriptor *d, int plain, int *from_run, int *from_bundle, MTL4PipelineDescriptor **fb_used) {
    return feo_m4_sparse_lookup(d, plain, from_run, from_bundle, fb_used, arch_lookup_ex, mtl4_desc_sparse_off_false);
}
"#;

pub(crate) fn apply(source: &str) -> Result<String, String> {
    let mut text = source.to_string();
    for (start, end, replacement) in [
        (
            "static NSError *arch_os_error(",
            "// Snapshot every source before admission",
            OPEN,
        ),
        (
            "// A flush period's captures as a Metal 4 pipelines script",
            "static void pso_bundle_open_prewarm(",
            SCRIPT,
        ),
        (
            "static int fd_sparse_off_true(MTL4FunctionDescriptor *fd) {",
            "extern MTL4PipelineDescriptor *feo_manifest_fallback(",
            SPARSE,
        ),
        (
            "static id arch_lookup_sparse_ex(",
            "static ArchEpoch *g_ep;",
            FALLBACK,
        ),
        (
            "// Keep the crash-recovery guard",
            "static void arch_mark(int on)",
            MARKERS,
        ),
        (
            "// An archive file this host no longer uses",
            "enum { ARCH_FAST_MAX_BYTES_SHIFT",
            RETIRE,
        ),
        (
            "static int arch_fast_begin(ArchCompat *c) {",
            "static os_unfair_lock g_arch_compat_lock",
            FAST,
        ),
        (
            "static NSString *arch_compat_path(void) {",
            "static int err_compiler_died(NSError *e);",
            COMPAT,
        ),
        (
            "// ---- Metal 4 pipelines: a base per pipeline",
            "// g_comp4: the compiler",
            ENABLED,
        ),
        (
            "static ArchPlan *arch_plan(NSString *device) {",
            "// Parses \"<gpu>-part-",
            ADMIT,
        ),
        (
            "static int arch_is_bundle(",
            "static NSArray<id<MTL4Archive>> *g_arch_ixf",
            "extern int arch_is_bundle(id<MTL4Archive>), arch_is_indexed(id<MTL4Archive>);\n",
        ),
        (
            "static int arch_has_kind(",
            "// A pipeline from the archive: the file",
            TABLES,
        ),
        (
            "static NSUInteger arch_bundle_index(",
            "// A pipeline from a file of the bundled archive, or nil",
            BUNDLE,
        ),
        (
            "static void pso_bundle_open_prewarm(",
            "static ArchEpoch *ep_new(",
            PREWARM,
        ),
        (
            "static id arch_lookup_ex(",
            "static id arch_lookup(",
            LOOKUP,
        ),
        (
            "// A pipeline from a file of the bundled archive, or nil",
            "static id<MTLComputePipelineState> bundle_compute(",
            PROBE,
        ),
        (
            "// The archive's index. Each file",
            "static uint64_t arch_key(MTL4PipelineDescriptor *d) {",
            KEY,
        ),
    ] {
        let from = text
            .find(start)
            .ok_or_else(|| format!("Missing Metal archive anchor {start}"))?;
        let to = text[from..]
            .find(end)
            .ok_or_else(|| format!("Missing Metal archive anchor {end}"))?;
        text.replace_range(from..from + to, replacement);
    }
    Ok(text)
}
