//! Install the NVN object and command handlers after nvn_state. Keep each
//! registration in its original location so the ARM32 bridge scanner and
//! the Mach-O section see identical names, signatures and registration order.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{fs, path::Path};

const IMPORTS: &str = r#"
extern void feo_nvn_reset_pools(void);
extern void feo_nvn_reset_programs(void);
extern void feo_nvn_reset_resources(void);
extern void feo_nvn_write_texels(const tex_t *, const view_t *, const NVNcopyRegion *, const uint8_t *, size_t, size_t);
#define FEO_IMPORT_UNCHECKED(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    DM_REGISTER("swnvn", nvn_impl, e_##name, {#name, (void *)h_##name})
#define FEO_IMPORT_CHECKED(name, ret, ...) \
    FEO_IMPORT_UNCHECKED(name, ret, __VA_ARGS__); \
    static const NVNT_##name chk_##name __attribute__((unused)) = h_##name
"#;

const BEGIN: &str = r#"#pragma push_macro("NVN")
#pragma push_macro("NVN_NOPROTO")
#undef NVN
#undef NVN_NOPROTO
#define NVN FEO_IMPORT_CHECKED
#define NVN_NOPROTO FEO_IMPORT_UNCHECKED
"#;
const END: &str = r#"#pragma pop_macro("NVN_NOPROTO")
#pragma pop_macro("NVN")
"#;

// These are private to hle_nvn.c. Keep one owner for the submission lock,
// scheduler counter, sparse pool lifetime and command memory allocator.
const ACCESSORS: &str = r#"
int feo_nvn_sync_gpu_point(const sync_t *s, uint64_t *serial, int *origin) { return nvn_sync_gpu_point(s, serial, origin); }
int feo_nvn_sync_acquire(acq_wait_t *aw, uint64_t timeout, int *waited) {
    int ok = acq_wait_run(aw, timeout, waited);
    acq_wait_unref(aw);
    return ok;
}
_Atomic uint64_t *feo_nvn_sync_ns(void) { return &g_sync_ns; }
void feo_nvn_sync_written(const cmd_t *c, const uint8_t *p, uint64_t n) { hostseg_written(c, p, n); }
int feo_nvn_sync_next(ctl_iter *it, uint64_t *entry) { return ctl_next(it, entry); }
int feo_nvn_sync_record(const void *list, uint64_t v, const uint8_t *p, const uint8_t *end, op_hdr *h) {
    return nvn_piece_record(list, v, p, end, h);
}
void feo_nvn_sync_segment(cmd_t *c, uint8_t *p, size_t n, int empty_pool) {
    if (cs_on()) {
        pthread_mutex_lock(&g_cs_mu);
        if (!p) g_cs.hostseg++;
        else {
            g_cs.grants++; g_cs.grant_bytes += n;
            if (!g_cs.grant_min || n < g_cs.grant_min) g_cs.grant_min = n;
            if (n > g_cs.grant_max) g_cs.grant_max = n;
        }
        pthread_mutex_unlock(&g_cs_mu);
    }
    if (!p) { n = hostseg_size(c, empty_pool, n); p = hostseg_take(c, n, NULL, 0); }
    cmd_new_segment(c, p, n);
}
uint8_t *feo_nvn_sync_copy_alloc(cmd_t *c, uint32_t op, uint32_t size) { uint8_t *p = cmd_alloc(c, size); cs_op(op, size); return p; }
void *feo_nvn_acquire_mu(void) { return &acq_mu; }
void *feo_nvn_acquire_cv(void) { return &acq_cv; }
_Atomic uint64_t *feo_nvn_acquire_wait_ns(void) { return &g_pq_wait_ns; }
void feo_nvn_acquire_unref(acq_wait_t *aw) { acq_wait_unref(aw); }
void feo_nvn_acquire_rt(const win_t *w) { rt_acquire(rt_period_ns(w, present_period(w))); }
void feo_nvn_acquire_pace(win_t *w, uint64_t at) {
    int waited = 0;
    acq_pace_do(w, at, UINT64_MAX, UINT64_MAX, &waited);
}
int feo_nvn_shader_id(const NVNshaderData *stage, int mapped, uint8_t *out) { return keys_hash(stage, mapped, out); }
void feo_nvn_backtrace(void) { dm_backtrace((uint64_t)__builtin_frame_address(0)); }
uint8_t *feo_nvn_vpool_reserve(void *p) { return vpool_reserve(p); }
void feo_nvn_vpool_release(void *p) { vpool_release(p); }
void feo_nvn_vshadow_drop_phys(const uint8_t *p, uint64_t n) { vshadow_drop_phys(p, n); }
void feo_nvn_fl_add(const uint8_t *p, uint64_t n) { fl_add(p, n); }
void feo_nvn_fl_drop(const uint8_t *p, uint64_t n) { fl_drop(p, n); }
void feo_nvn_ft_flush(const uint8_t *p, uint64_t n) { ft_flush(p, n); }
void feo_nvn_ft_drop_pool(const void *p) { ft_drop_pool(p); }
void feo_nvn_ft_add(const void *p) { ft_add(p); }
void feo_nvn_ft_del(uint64_t s) { ft_del(s); }
int feo_nvn_logging(void) { return g_log; }
void feo_nvn_vpool_taken(const void *p) { vpool_taken(p); }
void *feo_nvn_submit_mutex(void) { return &g_sub_mu; }
void feo_nvn_lock_submit(int enter) {
    if (enter) dm_host_mutex_lock(&g_sub_mu); else pthread_mutex_unlock(&g_sub_mu);
}
void feo_nvn_host_work(int delta) { dm_host_work += delta; }
void *feo_nvn_device_lookup(const char *name) { return nvn_lookup(name); }
uint64_t feo_nvn_buffer_generation(void) { return atomic_load_explicit(&g_unaddr_gen, memory_order_relaxed); }
void feo_nvn_buffer_flush(const void *p, ptrdiff_t offset, size_t size) {
    h_nvnMemoryPoolFlushMappedRange(p, offset, size);
}
int feo_nvn_queue_window_interval(const win_t *window) { return window_interval(window); }
_Atomic uint64_t *feo_nvn_queue_interval_changes(void) { return &g_itv_changes; }
uint8_t *feo_nvn_commands_alloc(NVNcommandBuffer *c, uint32_t op, uint32_t size) {
    uint8_t *p = cmd_alloc(CB(c), size);
    put_hdr(p, op, size);
    return p + sizeof(op_hdr);
}
int feo_nvn_commands_origin(NVNcommandBuffer *c) { return ((dev_t_ *)CB(c)->dev)->origin; }
int feo_nvn_commands_compact(void) { return g_rec_compact; }
"#;

// The sparse page mapper, acquire mutex and diagnostic files are shared
// with the C scheduler. Expose their storage and existing helper calls.
const FRAME_ACCESSORS: &str = r#"
_Static_assert(sizeof g_hold_ring == 16 && sizeof g_ext_ms_ring == 16 * sizeof(double), "NVN present history ABI");
const struct feo_nvn_present_clock {
    _Atomic uint64_t *screen_at;
    const int *hz;
    uint8_t *holds;
    double *extended_ms;
} feo_nvn_present_timing = { &g_screen_at, &g_hz, g_hold_ring, g_ext_ms_ring };
void feo_nvn_present_dump(void) { dump_frame(); }
void feo_nvn_present_summary(uint64_t frame) { tsummary(frame); }
uint64_t feo_nvn_present_period(const void *w) { return present_period(w); }
int feo_nvn_present_interval(const void *w) { return present_itv(w); }
int feo_nvn_present_native_120(void) { return native_120(); }
void feo_nvn_present_row(uint64_t f, const char *name, double value) { trow(f, name, value); }
int feo_nvn_present_record(void) { return frame_rec(); }

const struct feo_nvn_map_bindings {
    os_unfair_lock *lock;
    int *pending;
    _Atomic uint64_t *waits, *kept, *released, *lost;
} feo_nvn_map_state = { &g_vp_mu, &g_nvun, &g_vp_waits, &g_vp_kept, &g_vp_released, &g_vp_unmap_lost };
void feo_nvn_map_drop(pool_t *o) { vpool_drop(o); }
void feo_nvn_map_collect(void) { vunmap_run(0); }
int feo_nvn_map_shadow(struct vpool *v, const map_req *r, const uint8_t *src) { return vshadow_map(v, r, src); }
int feo_nvn_map_apply(struct vpool *v, const map_req *r) { return vpool_map(v, r); }

uint64_t feo_nvn_pc_movie_next(void) { return __atomic_add_fetch(&g_movie_presents, 1, __ATOMIC_RELAXED); }
int feo_nvn_pc_fps_high(void) { return fps_high(); }
void feo_nvn_pc_high_cap_tick(void) { high_cap_tick(); }
int feo_nvn_pc_fps_step_cap(void) { return fps_step_cap(); }
int feo_nvn_pc_thermal_capped(void) { return thermal_capped(); }
int feo_nvn_pc_fstep_kmax(int cap, const char **why) { return fstep_kmax(cap, why); }
int feo_nvn_pc_fstep_t120(void) { return fstep_t120(); }
void feo_nvn_pc_fstep_tick(const win_t *window, int cap) { fstep_tick(window, cap); }
void feo_nvn_pc_present_cfg(const win_t *window) { present_cfg(window); }

_Static_assert(TWIN == 300, "NVN presentation history length");
typedef struct {
    unsigned *count;
    double *expected, *interval, *last;
} feo_nvn_pd_history;
const feo_nvn_pd_history *feo_nvn_pd_storage(void) {
    static const feo_nvn_pd_history history = {&g_presn, g_pres_exp, g_pres_iv, &g_pres_exp_last};
    return &history;
}
double feo_nvn_pd_expected(uint64_t n) { return pres_expect_ms(n); }
int feo_nvn_pd_tsv(void) { return g_tsv != NULL; }
int feo_nvn_pd_slow(void) { return slow_on(); }
void feo_nvn_pd_emit(uint64_t frame) { slow_emit(frame); }

_Static_assert(NVN_NFUNC == 743 && TWIN == 300 && HRN == 1024, "NVN present stats ABI");
typedef struct {
    _Atomic uint64_t *nvn, *sync, *acquire, *queue, *wall, *cpu, *instructions;
    double (*samples)[TWIN];
    unsigned *counts;
    double *gpu;
    uint64_t *gpu_count;
} feo_nvn_ps_storage_t;
const feo_nvn_ps_storage_t feo_nvn_ps_storage = {
    &g_nvn_ns, &g_sync_ns, &g_acq_wait_ns, &g_pq_wait_ns,
    &g_sub_wall_ns, &g_sub_cpu_ns, &g_sub_instr, g_tw, g_tn, g_hr, &g_hn
};
uint64_t feo_nvn_ps_thread_ns(uintptr_t *thread) {
    uint64_t cpu = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
    *thread = (uintptr_t)pthread_self();
    return cpu;
}
void feo_nvn_ps_usage(uint64_t *seconds, uint64_t *microseconds) {
    struct rusage ru = {0};
    getrusage(RUSAGE_SELF, &ru);
    *seconds = (uint64_t)(ru.ru_utime.tv_sec + ru.ru_stime.tv_sec);
    *microseconds = (uint64_t)(ru.ru_utime.tv_usec + ru.ru_stime.tv_usec);
}
"#;

const CONTROL_IMPORTS: &str = r#"
extern void feo_nvn_ctl_chunk_close(cmd_t *);
extern void feo_nvn_ctl_push(cmd_t *, uint64_t);
extern void feo_nvn_ctl_flush(cmd_t *);
#define ctl_chunk_close feo_nvn_ctl_chunk_close
#define ctl_push feo_nvn_ctl_push
#define ctl_flush feo_nvn_ctl_flush
"#;

fn replace_range(source: &mut String, first: &str, after: &str, replacement: &str) -> Result<()> {
    let start = source
        .find(first)
        .with_context(|| format!("Missing NVN block {first}"))?;
    let end = source[start..]
        .find(after)
        .with_context(|| format!("Missing NVN boundary {after}"))?;
    source.replace_range(start..start + end, replacement);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let nvn = tree.join("dm/gfx/nvn");
    let path = nvn.join("hle_nvn.c");
    let source = pinned(
        &path,
        "e7df625488531fcb0f851f28b2ea7883dfc0c94e3470a794d2f4e261be817c01",
    )?;
    let teardown = nvn.join("hle_nvn_teardown.inc");
    let mut cleanup = pinned(
        &teardown,
        "542f30af9a663b5681fbd7f1b50598fef0b1fb8a802f18c173bef14b95725ea9",
    )?;
    pinned(
        &tree.join("dm/host/dm.h"),
        "90efc845b4086ec77a07a6e8799882953a57f4e1dd3bffb3a9710047429d7ce0",
    )?;
    pinned(
        &tree.join("dm/host/game_profile.h"),
        "e8a9d7d96e71129c6966e269c65db467492185a6c9e7a1da5276fab7b4554f5d",
    )?;
    for (name, hash) in [
        (
            "nvn_fstep.h",
            "7daf684fe4ea0e34b3fac1ae753915bcbf514f49c8cd4874503de897e50d4a94",
        ),
        (
            "dmsh_abi.h",
            "6c5f6c080ad692d18095d082efc2e6ec8a8428b59cbca7107f5b92bb81afb5a4",
        ),
        (
            "include/nvn.h",
            "4a3bd6602959449cbe5449cd45adf300db77e19542c35cde276a07632ea6d6a3",
        ),
        (
            "nvn_obj.h",
            "3d284ca8cf516bf55c38adc81fe2491b5c0acd344df76472a76cad5d96356db9",
        ),
        (
            "nvn_protos.h",
            "35bae852916d1a2aa8845dc37b4ea13a18887c279402e9cfaa76450565b84c59",
        ),
        (
            "nvn_queue.h",
            "6cc580ec213a825e36543c6a7f789d5d0b1d0b731f000544ad971e0d71da39c4",
        ),
        (
            "nvn_tex.h",
            "6345a38478027fa9eb2ea0a6c29bf887a7c746fe67df1e7ed42b66c9c8880ccd",
        ),
        (
            "nvn_mtl.h",
            "508646fbf8c18bd42ed906ee13cc1694d7e7ab20717e5a604f7fc6c4e13a5e98",
        ),
        (
            "nvn_rec.h",
            "223ce42ab6f57d4c351b468c3151c1e1f262453b1ff8e9db41c31567d867d118",
        ),
        (
            "nvn_raytrace.h",
            "d7775219accedf35ba836bc99f48dde100cf8b204b2fba68c4f223cbdfe0839d",
        ),
        (
            "nvn_accel.h",
            "4301609b9ba62b4d13819076be7d8700643dfc04ca44e54cf6defdc3b86bc389",
        ),
        (
            "nvn_timestamp.h",
            "90cd7838f2597acb81d5d1a789280a6c95a566804cd5b7c2026de5fd7acfc89e",
        ),
    ] {
        pinned(&nvn.join(name), hash)?;
    }

    // A few prototypes span two lines. Only the signature is retained. Each
    // range also removes the helpers and state owned by its Rust counterpart.
    let signature = Regex::new(r"(?m)^((?:NVN|NVN_NOPROTO)\(nvn\w+,[^)]*\)) \{")?;
    let mut output = String::with_capacity(source.len());
    let mut remaining = source.as_str();
    let mut total = 0;
    for (first, after, count) in [
        (
            "NVN(nvnDeviceBuilderSetDefaults,",
            "__attribute__((weak)) int dm_sdk_major",
            6,
        ),
        ("static void nvn_api(", "static uint8_t *vpool_reserve(", 21),
        (
            "// Host-page-aligned re-backing records",
            "static _Atomic uint64_t g_unaddr_gen",
            3,
        ),
        ("static void pool_mark_addressed(", "#define TX(t)", 36),
        (
            "static uint64_t g_tex_reinit_warned;",
            "// mapped = 1: computed only",
            55,
        ),
        ("int prog_key(", "static _Atomic uint64_t g_sync_ns;", 9),
        (
            "NVN_NOPROTO(nvnSyncCreateGLSync,",
            "typedef struct acq_wait acq_wait_t;",
            2,
        ),
        (
            "static NVNsyncWaitResult sync_expired(",
            "#define CB(c)",
            35,
        ),
        (
            "NVN(nvnCommandBufferInitialize,",
            "static uint8_t *align8(",
            4,
        ),
        (
            "NVN(nvnCommandBufferAddCommandMemory,",
            "// Get space for one record;",
            2,
        ),
        (
            "NVN(nvnCommandBufferBeginRecording,",
            "typedef struct { const uint8_t *e; int done; } ctl_iter;",
            3,
        ),
        ("static void cmd_emit_sync(", "static size_t rec_expand(", 2),
        (
            "NVN(nvnCommandBufferWaitEvent,",
            "static int g_rec_compact = 1;",
            8,
        ),
        ("static void copy_view(", "// ---------- State objects:", 61),
        (
            "NVN(nvnMultisampleStateSetSampleLocations,",
            "#pragma push_macro(\"NVN\")",
            1,
        ),
        (
            "NVN(nvnQueueSubmitCommands,",
            "// Commands that only affect GPU state",
            1,
        ),
        ("#define WB(b)", "static _Atomic uint64_t g_itv_changes", 8),
        ("static int itv_log(", "static void trow(", 3),
        (
            "NVN(nvnWindowAcquireTexture,",
            "// Frame boundary: on each present,",
            3,
        ),
        (
            "NVN(nvnQueuePresentTexture,",
            "// ---------- State-only interfaces",
            1,
        ),
        ("#define BB(b)", "// Virtual pool (flags 0x200)", 26),
        (
            "NVN(nvnMemoryPoolMapVirtual,",
            "// Samplers: the getters",
            1,
        ),
        (
            "NVN(nvnSamplerBuilderSetReductionFilter,",
            "// Color state: alpha test function,",
            28,
        ),
        (
            "NVN(nvnBufferBuilderGetSize,",
            "// Transform feedback (vertex outputs",
            23,
        ),
        (
            "NVN(nvnCommandBufferBindTransformFeedbackBuffer,",
            "typedef struct { NVNbufferAddress data; const void *control; uint64_t ext; } shader_data_ext;",
            34,
        ),
        (
            "NVN_NOPROTO(nvnProgramSetShadersExt,",
            "// ---------- Native images",
            28,
        ),
        (
            "static inline int dlss_ceil_div(",
            "// Whether the host can read",
            58,
        ),
        (
            "NVN(nvnCommandBufferDrawElementsIndirect,",
            "// ---------- NVN2's DirtyTileMap",
            6,
        ),
        (
            "NVN_NOPROTO(nvnDirtyTileMapParametersSetDefaults,",
            "// The storage of one level of one layer,",
            44,
        ),
        (
            "NVN(nvnTextureFlushTexels,",
            "static __attribute__((unused)) void nvn_vp_teardown_extra(",
            1,
        ),
    ] {
        let start = remaining
            .find(first)
            .with_context(|| format!("Missing NVN block {first}"))?;
        output.push_str(&remaining[..start]);
        if total == 0 {
            output.push_str(IMPORTS);
        }
        let block = &remaining[start..];
        let end = block
            .find(after)
            .with_context(|| format!("Missing NVN boundary {after}"))?;
        output.push_str(BEGIN);
        let mut found = 0;
        for capture in signature.captures_iter(&block[..end]) {
            output.push_str(&capture[1]);
            output.push_str(";\n");
            found += 1;
        }
        ensure!(
            found == count,
            "Expected {count} NVN declarations starting at {first}"
        );
        total += found;
        output.push_str(END);
        remaining = &block[end..];
    }
    ensure!(total == 513, "Incomplete NVN object bindings");
    output.push_str(remaining);
    // Control-memory tokens are emitted in Rust, including the ones that
    // close segments from inside the C command allocator.
    replace_range(
        &mut output,
        "static void ctl_chunk_close(cmd_t *o);",
        "\n",
        CONTROL_IMPORTS,
    )?;
    replace_range(
        &mut output,
        "static _Atomic uint32_t g_rec_serial;",
        "\n",
        "",
    )?;
    replace_range(
        &mut output,
        "static int ctl_handle_ok(",
        "// The record at p in a piece",
        "",
    )?;
    replace_range(
        &mut output,
        "static inline __attribute__((always_inline)) uint8_t *crec_raw(",
        "// A compact record's canonical records",
        "",
    )?;
    replace_range(
        &mut output,
        "write_texels(t, NULL,",
        "&r, src, row, 0);",
        "feo_nvn_write_texels(t, NULL, ",
    )?;
    // Rust owns crop selection, the late-frame history, and the sparse
    // request planner. Retain the actual page remap and shared host state.
    for (first, after) in [
        (
            "// The crop a present shows:",
            "static uint64_t g_movie_presents;",
        ),
        (
            "// Per-frame ring for the long-frame log",
            "__attribute__((weak)) void dm_longframe_note",
        ),
        ("static void tpush(int k, double v)", "\n"),
        ("static struct vpool *vpool_of(", "\n"),
        ("static int vpool_overwrites(", "static int vpool_map("),
    ] {
        replace_range(&mut output, first, after, "")?;
    }
    output.push_str(ACCESSORS);
    output.push_str(FRAME_ACCESSORS);

    // The program catalog, descriptor pools and physical backing records
    // now live in Rust. Retain the original host teardown order.
    replace_range(
        &mut cleanup,
        "static void pk_free_cb(",
        "static void ft_cell_free_cb(",
        "",
    )?;
    replace_range(&mut cleanup, "    g_tex_reinit_warned = 0;", "\n", "")?;
    replace_range(
        &mut cleanup,
        "    pthread_mutex_lock(&g_pk_mu);",
        "    pthread_mutex_lock(&g_rt_mu);",
        "    feo_nvn_reset_programs();\n    feo_nvn_reset_pools();\n\n",
    )?;
    replace_range(
        &mut cleanup,
        "    pthread_mutex_lock(&g_reback_mu);",
        "    atomic_store(&g_acq_wait_ns,",
        "    feo_nvn_reset_resources();\n\n",
    )?;
    fs::write(teardown, cleanup)?;
    Ok(fs::write(path, output)?)
}
