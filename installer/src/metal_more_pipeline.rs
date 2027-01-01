// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The renderer retains the globals and ARC block captured by bg_async.
//! Rust owns startup, worker selection, prebuild polling and cache trimming.
use super::splice;
use anyhow::Result;

const MEMORY: &str = r#"_Static_assert(TASK_VM_INFO == 22 && TASK_VM_INFO_COUNT <= 128 &&
    offsetof(task_vm_info_data_t, phys_footprint) == 144, "Prewarm task footprint ABI");
const struct {
    __typeof__(&g_dev) device;
    __typeof__(&g_warm_avail_fn) hook;
    __typeof__(&task_info) info;
    __typeof__(&sysctlbyname) sysctl;
    uint32_t count;
} feo_start_memory = {&g_dev, &g_warm_avail_fn, task_info, sysctlbyname, TASK_VM_INFO_COUNT};
"#;

const TRIM: &str = r#"const struct {
    nvn_hmap *base, *archived, *warm, *trimmed;
    os_unfair_lock *lock;
    _Atomic uint32_t *count;
} feo_start_trim = {&g_pbase, &g_pbase_arch, &g_pbase_warm, &g_pbase_trimmed, &g_pbase_lock, &g_pbase_arch_n};
extern uint64_t pbase_trim_archived(void);
"#;

const WORK: &str = r#"_Static_assert(sizeof(warm_prog_t) == 104 && QOS_CLASS_USER_INITIATED == 25, "Prewarm progress ABI");
extern void warm_prog_begin(warm_prog_t *, long), warm_prog_end(const warm_prog_t *, long);
extern void warm_prepare_run(NSArray<WarmTask *> *, warm_prog_t *), warm_prepare(NSArray<WarmTask *> *, long);
"#;

const START: &str = r#"extern void feo_start_warm(void), feo_start_background(NSArray *, long, int);
static void feo_start_submit(dispatch_queue_t queue, NSArray *paths, long max, int skipped) {
    bg_async(queue, ^{ @autoreleasepool { feo_start_background(paths, max, skipped); } });
}
static void feo_start_cache(NSArray *paths, NSString *user, long max, int skipped, const uint8_t *env, uint64_t start) {
    warm_prog_t progress;
    const feo_m5_control api = {
        &g_warm_rps, &g_warm_cps, &g_warm_mps, &g_warm_skip_fz, &g_warm_skip_stale, &g_warm_arch_hits,
        &g_warm_done, &g_warm_stop, &g_warm_capped, &g_warm_budget_stop, &g_pre_warm_failed, &progress,
        warm_keys_load, warm_keys_verify_hit, warm_keys_save, warm_keys_rec_hash, warm_seen_new,
        warm_parse_datas_ex, warm_parse_datas, warm_parse_cap, warm_prepare, warm_prog_begin,
        warm_prepare_run, warm_prog_end, arch_batch_begin, arch_batch_end, warm_rec_begin,
        warm_rec_finish, warm_finish, prepare_prebuild, prepare_workers
    };
    feo_m5_prepare_cache(&api, paths, user, max, skipped, env, start);
}
const struct {
    int *started, *tool, *compacting;
    uint64_t *start;
    NSUInteger *bundled;
    __typeof__(&g_comp4) compiler;
    __typeof__(&g_arch_dir) directory;
    __typeof__(&g_warm_dict) dict;
    __typeof__(&g_warm_loads) loads;
    nvn_hmap *index, *seen;
    os_unfair_lock *seen_lock;
    _Atomic int *capture, *compile, *running, *background, *stop, *teardown, *capped, *sweep;
    _Atomic uint64_t *render, *compute, *mesh;
    _Atomic long *done;
    const feo_warm_guard *guard;
    const feo_warm_state *state;
    __typeof__(&warm_paths) paths;
    __typeof__(&warm_parse_cap) parse;
    __typeof__(&warm_keys_env_hash) environment;
    __typeof__(&warm_task) task;
    __typeof__(&feo_start_submit) submit;
    __typeof__(&feo_start_cache) cache;
    __typeof__(&bp_now) now;
    int *tail_ms;
    _Atomic int *pre_running, *next, *completed, *flushing;
    __typeof__(&pso_prebuild) build;
    int (*pending)(void);
    void (*skip)(void), (*adopt)(void);
} feo_start_host = {
    &g_warm_started, &g_pre_tool, &g_compact_enabled, &g_warm_t0, &g_prewarm_files,
    &g_comp4, &g_arch_dir, &g_warm_dict, &g_warm_loads, &g_arch_ix, &g_warm_seen, &g_warm_seen_lock,
    &g_arch_cap, &g_warm_compile_only, &g_warm_running, &g_warm_bg, &g_warm_stop, &g_gfx_teardown,
    &g_warm_capped, &g_sweep_warm, &g_warm_rps, &g_warm_cps, &g_warm_mps, &g_warm_done,
    &g_warm_guard, &g_warm_state, warm_paths, warm_parse_cap, warm_keys_env_hash, warm_task,
    feo_start_submit, feo_start_cache, bp_now, &g_pre_tail_ms, &g_pre_running, &g_pre_next, &g_pre_done,
    &g_pre_flushing, pso_prebuild, feo_warm_pending, prebuild_skip_sweep, arch_adopt_prebuilt
};
_Static_assert(sizeof feo_start_host == 42 * sizeof(void *), "Prewarm host ABI");
static void warm_start(void) { feo_start_warm(); }
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "extern uint64_t warm_mac_avail_bytes(",
        "// On small working-set devices",
        MEMORY,
    )?;
    splice(
        src,
        "static uint64_t pbase_trim_archived(void) {",
        "// Maximum manifest rows",
        TRIM,
    )?;
    splice(
        src,
        "extern void feo_warm_begin(",
        "static nvn_hmap g_warm_seen =",
        "extern int warm_budget_exceeded(void);\n",
    )?;
    splice(
        src,
        "extern int feo_warm_wait(",
        "// ---- The prepare step:",
        "extern int mtl_warm_wait(int);\n",
    )?;
    splice(
        src,
        "static int prepare_on(void) {",
        "extern int prepare_workers(",
        "extern int feo_start_prepare(void);\nstatic int prepare_on(void) { return feo_start_prepare(); }\n",
    )?;
    splice(
        src,
        "extern void feo_warm_prog_begin(",
        "// Opens newly written archive files",
        WORK,
    )?;
    splice(
        src,
        "extern int feo_warm_poll(",
        "static int feo_warm_pending(",
        "",
    )?;
    splice(
        src,
        "static void prepare_prebuild(void) {",
        "// ---- The prebuild tool:",
        "extern void prepare_prebuild(void);\n",
    )?;
    splice(
        src,
        "static long pre_warm_lists(NSArray<NSString *> *paths,",
        "// The bundle form's output",
        "extern long pre_warm_lists(NSArray<NSString *> *, int);\n",
    )?;
    splice(
        src,
        "static void warm_start(void) {",
        "_Static_assert(sizeof(ds_st) == 8",
        START,
    )
}
