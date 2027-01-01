// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the renderer's live ARC slots shared with teardown and submission.
//! Task parsing, warm shader publication and archive adoption run in Rust.
use super::splice;
use anyhow::{Context, Result};

const LOAD: &str = r#"const struct {
    __typeof__(&g_warm_dict) dict;
    __typeof__(&g_warm_loads) loads;
    __typeof__(&g_warm_items) items;
    os_unfair_lock *dict_lock, *item_lock, *seen_lock, *base_lock;
    nvn_hmap *seen, *arch, *warm, *trimmed;
    _Atomic uint32_t *arch_count;
    _Atomic long *done;
    _Atomic int *reset[4], *compile_only, *ready;
    _Atomic uint64_t *totals[5], *shaders;
    int *tool;
    __typeof__(&g_dev) device;
    __typeof__(&hm_rel) release;
    __typeof__(&shcache_key) key;
    __typeof__(&pull_load) pull;
    __typeof__(&small_working_set) small;
} feo_pipeline_load = {
    &g_warm_dict, &g_warm_loads, &g_warm_items, &g_warm_dict_lock, &g_warm_lock, &g_warm_seen_lock, &g_pbase_lock,
    &g_warm_seen, &g_pbase_arch, &g_pbase_warm, &g_pbase_trimmed, &g_pbase_arch_n, &g_warm_done,
    {&g_warm_capped, &g_warm_budget_stop, &g_warm_budget_active, &g_warm_mp_level}, &g_warm_compile_only, &g_warm_ready,
    {&g_warm_avail_floor, &g_warm_mp0, &g_warm_avail_next_ns, &g_warm_arch_hits, &g_warm_compiled}, &g_warm_shaders,
    &g_pre_tool, &g_dev, hm_rel, shcache_key, pull_load, small_working_set
};
_Static_assert(sizeof feo_pipeline_load == 31 * 8, "Warm load host ABI");
extern void warm_load_begin(void), warm_enqueue(WarmItem *);
extern NvShader *warm_shader_z(NSString *, int, int, uint32_t);
"#;

const LIST: &str = r#"extern void feo_warm_key_release(const void *);
// The task takes ownership of the normalized key without another 512-byte copy.
static NSData *feo_pipeline_row(const pso_skey *sk) {
    return [[NSData alloc] initWithBytesNoCopy:(void *)sk length:sizeof *sk deallocator:^(void *bytes, NSUInteger n) {
        (void)n;
        feo_warm_key_release(bytes);
    }];
}
const struct {
    _Atomic uint64_t *stale;
    __typeof__(&feo_warm_decode) decode;
    __typeof__(&shmap_stage_only) stage;
    __typeof__(&feo_pipeline_row) row;
    __typeof__(&warm_seen_new) create;
} feo_pipeline_list = {&g_warm_skip_stale, feo_warm_decode, shmap_stage_only, feo_pipeline_row, warm_seen_new};
_Static_assert(sizeof feo_pipeline_list == 5 * 8, "Warm list host ABI");
extern NSArray<WarmTask *> *warm_parse_datas_ex(NSArray *, NSArray *, long, long *, long *, WarmSeen *, int);
"#;

const FINISH: &str = r#"extern void warm_finish(void), mtl_warm_stop(void);
const struct {
    __typeof__(&g_warm_state) state;
    uint64_t *start;
    _Atomic uint64_t *counts[3];
    _Atomic int *sweep, *capture, *background, *running, *stop, *pre_running, *next;
    __typeof__(&g_arch_bundles) bundles;
    __typeof__(&g_arch_q) queue;
    __typeof__(&pbase_trim_archived) trim;
    void (*flush)(void), (*prebuild)(void), (*quit)(void);
} feo_pipeline_finish = {
    &g_warm_state, &g_warm_t0, {&g_warm_rps, &g_warm_cps, &g_warm_mps}, &g_sweep_warm, &g_arch_cap, &g_warm_bg,
    &g_warm_running, &g_warm_stop, &g_pre_running, &g_pre_next, &g_arch_bundles, &g_arch_q,
    pbase_trim_archived, arch_flush, pso_prebuild_bg, gpu_keep_quit
};
_Static_assert(sizeof feo_pipeline_finish == 18 * 8, "Warm completion host ABI");
"#;

const ARCHIVES: &str = r#"const struct {
    __typeof__(&g_arch_dir) dir;
    __typeof__(&g_comp4) compiler;
    __typeof__(&g_arch_opened) opened;
    __typeof__(&g_arch_ixf) indexed, run, prebuilt;
    nvn_hmap *index, *miss;
    os_unfair_lock *base_lock;
    __typeof__(&arch_vm_room) room;
    __typeof__(&arch_map_install) install;
    __typeof__(&arch_open) open;
    __typeof__(&bp_now) now;
    __typeof__(&g_pkg_items) items;
    os_unfair_lock *pkg_lock;
    int *stats[7], *max_retries;
    _Atomic int *lost, *depth, *off;
    __typeof__(&arch_pkg_on) on;
    __typeof__(&arch_pkg_recover) recover;
    __typeof__(&arch_file_ok) valid;
    __typeof__(&prewarm_prefix) prefix;
    __typeof__(&arch_keys_read) read;
} feo_pipeline_archives = {
    &g_arch_dir, &g_comp4, &g_arch_opened, &g_arch_ixf, &g_arch4, &g_arch4p, &g_arch_ix, &g_pbase_miss, &g_pbase_lock,
    arch_vm_room, arch_map_install, arch_open, bp_now, &g_pkg_items, &g_pkg_lock,
    {&g_pkg_last_requested, &g_pkg_last_published, &g_pkg_last_recovered, &g_pkg_last_missing_lost,
     &g_pkg_last_missing_died, &g_pkg_last_rejected, &g_pkg_last_rounds},
    &g_arch_pkg_max_retries, &g_pkg_unkeyed_lost, &g_depth_zero, &g_arch_cap_off,
    arch_pkg_on, arch_pkg_recover, arch_file_ok, prewarm_prefix, arch_keys_read
};
_Static_assert(sizeof feo_pipeline_archives == 31 * 8, "Archive publisher host ABI");
"#;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static NSString *warm_key(",
        "// The prewarm runs the lines",
        "",
    )?;
    splice(
        src,
        "static void warm_load_begin(void) {",
        "static NvShader *warm_shader(",
        LOAD,
    )?;
    splice(
        src,
        "static void warm_enqueue(WarmItem *item) {",
        "_Static_assert(sizeof(pso_skey) == 512",
        "",
    )?;
    splice(
        src,
        "static int feo_warm_stage(",
        "static NSArray<WarmTask *> *warm_parse_datas(",
        LIST,
    )?;
    splice(
        src,
        "static void arch_adopt_files(int prebuilt_only);",
        "// Compile-only prewarm captures",
        "extern void arch_adopt_files(int);\n",
    )?;
    splice(
        src,
        "static void warm_finish(void) {",
        "// Wait for the background warm-up to finish",
        FINISH,
    )?;
    splice(
        src,
        "// Compile-only prewarm task order ",
        "typedef struct {\n    long done0, total;",
        "extern NSArray<WarmTask *> *warm_order(NSArray<WarmTask *> *);\n",
    )?;
    splice(
        src,
        "static void arch_adopt_files(int prebuilt_only) {",
        "static void arch_adopt_prebuilt(",
        ARCHIVES,
    )?;
    let start = src
        .find("static int pre_bundle_out(NSString *out, long lines) {")
        .context("Missing prebuild publisher")?;
    let end = src[start..]
        .find("\n}\n")
        .context("Unterminated prebuild publisher")?;
    src.replace_range(
        start..start + end + 3,
        "extern int pre_bundle_out(NSString *, long);\n",
    );
    Ok(())
}
