//! Keep renderer-private globals, including the cells reset by nvn_teardown.inc,
//! accessible through typed callback tables. All builders are synchronous
//! unless Rust owns a dispatch-group lifetime for the work.
fn replace(source: &mut String, from: &str, to: &str, body: &str) -> Result<(), String> {
    let at = source
        .find(from)
        .ok_or_else(|| format!("Missing Metal compiler entry {from}"))?;
    let end = source[at..]
        .find(to)
        .ok_or_else(|| format!("Missing Metal compiler boundary {to}"))?;
    source.replace_range(at..at + end, body);
    Ok(())
}
pub(crate) fn apply(source: &str) -> Result<String, String> {
    let mut src = source.to_owned();
    replace(
        &mut src,
        "static void pre_later_put(const PreLater *l) {",
        "static void *pso_get_(__unsafe_unretained NvProg *pr, int pm_override, uint32_t vbuf_bias);",
        PREBUILD,
    )?;
    replace(
        &mut src,
        "// d into the flush period, in the background:",
        "// Waits until every capture queued on the harvest queue",
        COMPUTE,
    )?;
    replace(
        &mut src,
        "// A function the border corrections' constant specializes:",
        "static id<MTLComputePipelineState> cps_new_b_a(",
        BUILD,
    )?;
    replace(
        &mut src,
        "    id<MTLLibrary> vlib = shader->ulib;",
        "// Writes one or a wave of completed flush periods",
        VISIBLE,
    )?;
    replace(
        &mut src,
        "// Writes one or a wave of completed flush periods",
        "static void pso_col4(",
        WAVE,
    )?;
    Ok(src)
}

const PREBUILD: &str = r#"static _Atomic int g_pre_nolib; static NSString *g_pre_nolib_file;
static int msl_has(NSString *path) { romfs_img *m; return !access(path.fileSystemRepresentation, F_OK) || msl_image_file(path, &m) != NULL || msl_trailer_has_path(path); }
static int arch_index_has(MTL4PipelineDescriptor *d, int plain, int *need_compact, uint64_t *key_out);
static int arch_index_has_sparse(MTL4PipelineDescriptor *d, int plain, int *need_compact, uint64_t *key_out, MTL4PipelineDescriptor **fb_used);
static int feo_m4_fits(void) { return sw_on(sb_fits_mode()); }
_Static_assert(FN_BUSY_MAX == 256 && QOS_CLASS_UTILITY == 0x11 && QOS_CLASS_USER_INITIATED == 0x19, "Pipeline scheduling ABI");
_Static_assert(MTLPixelFormatUnspecialized == 263 && MTLColorWriteMaskUnspecialized == 16 && MTL4BlendStateUnspecialized == 2 &&
    MTLBlendFactorUnspecialized == 19 && MTLBlendOperationUnspecialized == 5, "Pipeline attachment ABI");
typedef struct {
    _Atomic int *running, *flushing, *next, *done, *built, *archived, *skipped, *failed, *deferred, *known_count, *absent;
    _Atomic int *stop, *teardown, *depth, *sweep, *capture, *cap_off;
    _Atomic uint64_t *discarded;
    NSDictionary *__strong *known; NSMutableArray *__strong *fails; NSString *__strong *missing; os_unfair_lock *fail_lock;
    PreLater **later; int *pending, *capacity;
    pthread_mutex_t *mutex; pthread_cond_t *cv; int *busy_count;
    id<MTL4Compiler> __strong *compiler; NSArray *__strong *bundles; NSString *__strong *bundle_dir; int *whole;
    NSString *__strong *archive_dir, *__strong *map_path;
    uint64_t (*clock)(void); dispatch_group_t (*group)(void);
    void (*map)(void), (*init)(void), (*sweep_files)(void), (*flush)(void), (*flush_wait)(void);
    int (*package)(void), (*recover)(void), (*prepare)(void), (*hybrid)(void);
    const char *(*chain)(void); NSString *(*os)(void);
    __typeof__(&fn_busy) busy; __typeof__(&fn_ids) ids;
    __typeof__(&msl_lib_index) library_index; __typeof__(&msl_dir_at) library_dir;
    __typeof__(&msl_has) exists; __typeof__(&msl_data) data; __typeof__(&lib_from_file) library;
    __typeof__(&fn4_spec_desc) specialize; int (*fits)(void);
    feo_m4_constants constants;
    __typeof__(&arch_index_has_sparse) indexed; __typeof__(&arch_capture_sparse_try) build;
    __typeof__(&bundle_render) render; __typeof__(&mtl4_desc_sparse_off_false) fallback;
} feo_m4_pre_host;
static const feo_m4_pre_host feo_m4_pre = {
    &g_pre_running, &g_pre_flushing, &g_pre_next, &g_pre_done, &g_pre_built, &g_pre_archived, &g_pre_skipped, &g_pre_failed,
    &g_pre_deferred, &g_pre_known_n, &g_pre_nolib, &g_warm_stop, &g_gfx_teardown, &g_depth_zero, &g_sweep_pairs,
    &g_arch_cap, &g_arch_cap_off, &g_arch_discarded, &g_pre_known, &g_pre_fails, &g_pre_nolib_file, &g_pre_fail_lock,
    &g_pre_later, &g_pre_later_n, &g_pre_later_cap, &g_fn_mu, &g_fn_cv, &g_fn_nbusy,
    &g_comp4, &g_arch_bundles, &g_bundle_dir, &g_arch_bundle_whole, &g_arch_dir, &g_shmap_path,
    bp_now, bg_group, shmap_load, pso4_init, arch_sweep, arch_flush, arch_flush_wait, arch_pkg_on, arch_pkg_recover,
    prepare_on, hybrid_on, dm_sh_chain, arch_os_build, fn_busy, fn_ids, msl_lib_index, msl_dir_at, msl_has, msl_data,
    lib_from_file, fn4_spec_desc, feo_m4_fits, {fc_host_mask, fc_set_bool, fc_set_uint, fc_set_mwa},
    arch_index_has_sparse, arch_capture_sparse_try, bundle_render, mtl4_desc_sparse_off_false
};
extern int feo_m4_compile_tasks(id<MTLDevice>);
extern int feo_m4_prebuild(const feo_m4_pre_host *, int, int, dispatch_qos_class_t);
extern void feo_m4_prebuild_bg(const feo_m4_pre_host *, int);
static void prebuild_skip_sweep(void) { feo_m4_prebuild_bg(&feo_m4_pre, 1); }
static int compile_tasks(void) { return feo_m4_compile_tasks(g_dev); }
static int pso_prebuild(int threads, int wait, dispatch_qos_class_t qos) { return feo_m4_prebuild(&feo_m4_pre, threads, wait, qos); }
static void pso_prebuild_bg(void) { feo_m4_prebuild_bg(&feo_m4_pre, 0); }
"#;

const COMPUTE: &str = r#"typedef struct {
    __typeof__(&fc_host_mask) mask; __typeof__(&fc_set_bool) boolean;
    __typeof__(&fc_set_uint) uint_value; __typeof__(&fc_set_mwa) mwa;
} feo_m4_constants;
_Static_assert(FN_OFF_SPARSE == 8 && MTLFunctionOptionCompileToBinary == 1, "Compute pipeline ABI");
static void feo_m4_residency(id<MTLVisibleFunctionTable> table) { res_add(table); }
typedef struct {
    _Atomic uint64_t *archived, *run, *built, *lookup_ns, *build_ns;
    _Atomic int *warm, *teardown, *bad, *harvests, *compacted, *wide;
    int *compact, *tool; id<MTL4Compiler> __strong *compiler; NSArray *__strong *bundles; id<MTLDevice> __strong *device;
    uint64_t (*clock)(void); void (*init)(void);
    __typeof__(&fn4_of_b_sb) descriptor; __typeof__(&fn_dev_b_sb) specialize;
    __typeof__(&arch_lookup_sparse_ex) lookup; __typeof__(&bundle_compute_unindexed) unindexed;
    __typeof__(&mtl4_desc_sparse_off_false) fallback; __typeof__(&arch_capture_cs_sparse) capture;
    __typeof__(&arch_capture_sparse) capture_render;
    int (*capturing)(void); void (*note_new)(void); __typeof__(&arch_flush_from) flush;
    dispatch_group_t (*group)(void); dispatch_queue_t (*queue)(void);
    __typeof__(&fd_sparse_off_true) sparse; __typeof__(&sparse_stage_known_bad) known_bad;
    __typeof__(&sparse_stage_mark_bad) mark_bad; __typeof__(&err_compiler_died) died;
    __typeof__(&dev_cps) compile; __typeof__(&fn_dev) fn;
    __typeof__(&feo_m4_residency) residency; feo_m4_constants constants;
} feo_m4_compute_host;
static const feo_m4_compute_host feo_m4_cps = {
    &g_cps_arch, &g_cps_run, &g_cps_built, &g_cps_look_ns, &g_cps_build_ns, &g_warm_running, &g_gfx_teardown,
    &g_compact_bad, &g_compact_harvests, &g_compacted, &g_gmem_need_radix, &g_compact_enabled, &g_pre_tool,
    &g_comp4, &g_arch_bundles, &g_dev, bp_now, pso4_init, fn4_of_b_sb, fn_dev_b_sb, arch_lookup_sparse_ex,
    bundle_compute_unindexed, mtl4_desc_sparse_off_false, arch_capture_cs_sparse, arch_capture_sparse, arch_capturing,
    arch_note_new, arch_flush_from, bg_group, arch_harvest_q, fd_sparse_off_true, sparse_stage_known_bad,
    sparse_stage_mark_bad, err_compiler_died, dev_cps, fn_dev, feo_m4_residency, {fc_host_mask, fc_set_bool, fc_set_uint, fc_set_mwa}
};
extern void feo_m4_harvest(const feo_m4_compute_host *, MTL4PipelineDescriptor *, int);
static void arch_harvest(MTL4PipelineDescriptor *d, int compact) { feo_m4_harvest(&feo_m4_cps, d, compact); }
"#;
const BUILD: &str = r#"extern int feo_m4_host_fc(const feo_m4_compute_host *, MTL4FunctionDescriptor *);
extern id<MTLComputePipelineState> feo_m4_compute(const feo_m4_compute_host *, id<MTLFunction>, int, uint32_t, NSError **, int *);
extern id<MTLComputePipelineState> feo_m4_visible(const feo_m4_compute_host *, id<MTLLibrary>, id<MTLFunction>, NSString *, NSArray *,
    NSIndexSet *, NSMutableArray *, id<MTLComputePipelineState> __strong *, id<MTLVisibleFunctionTable> __strong *, NSError **);
static int fd_host_fc(MTL4FunctionDescriptor *fd) { return feo_m4_host_fc(&feo_m4_cps, fd); }
static id<MTLComputePipelineState> cps_new_b_sb(id<MTLFunction> f, int off, uint32_t sb_mask, NSError **e, int *archived_out) {
    return feo_m4_compute(&feo_m4_cps, f, off, sb_mask, e, archived_out);
}
"#;
const VISIBLE: &str = r#"    return feo_m4_visible(&feo_m4_cps, shader->ulib, shader->fn, name, visNames, want, binsCache, baseCpsIO, outVft, error);
}
"#;

const WAVE: &str = r#"static int g_arch_trim = -1;
static _Atomic int g_warm_flush_ms = -1, g_warm_flushes;
_Static_assert(ARCH_FLUSH_INTERVAL_S == 10 && ARCH_PKG_PENDING == 0 && ARCH_PKG_WRITTEN == 1 &&
    ARCH_PKG_LOST_BUILDABLE == 2 && ARCH_PKG_LOST_UNCONFIRMED == 3 && ARCH_PKG_REJECTED == 4, "Archive wave ABI");
const struct {
    ArchEpoch *__strong *epoch; dispatch_queue_t __strong *queue; dispatch_group_t __strong *pending;
    NSString *__strong *dir; NSMutableArray *__strong *batch; NSString *__strong *output;
    id<MTL4Compiler> __strong *warm_compiler, *compiler;
    NSArray *__strong *files, *__strong *run, *__strong *archives; NSMutableDictionary *__strong *ledger;
    unsigned char **selected; const void *usage;
    os_unfair_lock *epoch_lock, *sweep_lock, *ledger_lock;
    int *seq, *trim, *tool, *compact, *rounds, *retries;
    _Atomic int *interval, *warm, *bg, *teardown, *scheduled, *active, *added, *added_vd, *batching;
    _Atomic int *flushes, *periods, *closed, *bad, *compacted, *harvests, *lost;
    _Atomic uint64_t *since, *deaths, *discarded, *generation, *holds, *held_ns;
    uint64_t (*clock)(void); int (*limit)(void), (*recent)(void), (*window)(void);
    ArchEpoch *(*create)(void);
    int (*begin)(void), (*try_begin)(void);
    void (*end)(void), (*plain_begin)(void), (*plain_end)(void), (*died)(NSError *);
    __typeof__(&prewarm_script) script; __typeof__(&arch_pkg_period_done) period;
    void (*save)(void); __typeof__(&arch_compat_note) note;
    __typeof__(&arch_keys_path) key_path; __typeof__(&arch_keys_write) write_keys;
    void (*mark)(int), (*mark_at)(int, int);
    NSString *(*marker)(void), *(*stamp)(void);
    __typeof__(&arch_mark_left) left; __typeof__(&arch_open) open; __typeof__(&arch_prep_desc) prepare;
    __typeof__(&arch_path_gone) gone; __typeof__(&arch_compact_low_drop) drop_names;
    __typeof__(&arch_harvest_wait) harvest;
    int (*package)(void), (*capturing)(void);
    __typeof__(&arch_capture) capture; __typeof__(&arch_capture_cs) capture_cs;
} feo_m4_wave = {
    &g_ep, &g_arch_q, &g_arch_pending, &g_arch_dir, &g_arch_batch, &g_pre_out, &g_arch_warm_comp, &g_comp4,
    &g_compact_files, &g_arch_run, &g_arch4, &g_pkg_items, &g_compact_state, &g_arch_use_tag,
    &g_ep_lock, &g_arch_sweep_lock, &g_pkg_lock, &g_arch_seq, &g_arch_trim, &g_pre_tool, &g_compact_enabled,
    &g_pkg_last_rounds, &g_arch_pkg_max_retries, &g_warm_flush_ms, &g_warm_running, &g_warm_bg, &g_gfx_teardown,
    &g_arch_sched, &g_arch_cap, &g_arch_new, &g_arch_new_vd, &g_arch_batching, &g_warm_flushes, &g_compact_periods,
    &g_compact_closed, &g_compact_bad, &g_compacted, &g_compact_harvests, &g_pkg_unkeyed_lost,
    &g_ep_t0, &g_arch_deaths, &g_arch_discarded, &g_arch_flush_gen, &g_ser_holds, &g_ser_held_ns,
    bp_now, arch_batch_limit, arch_recent_present, mtl_has_window, ep_new,
    ser_begin, ser_try_begin, ser_end, plain_compile_begin, plain_compile_end, arch_died,
    prewarm_script, arch_pkg_period_done, arch_compat_save, arch_compat_note, arch_keys_path, arch_keys_write,
    arch_mark, arch_mark_at, arch_trim_marker, arch_trim_stamp, arch_mark_left, arch_open, arch_prep_desc,
    arch_path_gone, arch_compact_low_drop, arch_harvest_wait, arch_pkg_on, arch_capturing, arch_capture, arch_capture_cs
};
extern void feo_m4_batch(int), feo_m4_flush(ArchEpoch *, int), feo_m4_note_new(void), arch_flush_wait(void);
extern int feo_m4_recover(void);
static void arch_batch_begin(void) { feo_m4_batch(1); }
static void arch_batch_end(void) { feo_m4_batch(0); }
static void arch_flush_from(ArchEpoch *only) { feo_m4_flush(only, 0); }
static void arch_flush_full(ArchEpoch *only) { feo_m4_flush(only, 1); }
static void arch_flush(void) { arch_flush_from(nil); }
static void arch_note_new(void) { feo_m4_note_new(); }
static int arch_pkg_recover(void) { return feo_m4_recover(); }
static void arch_at_exit(void) { mtl_warm_stop(); mtl_arch_save(MTL_QUIT_ARCH_MS, 1); }
"#;
