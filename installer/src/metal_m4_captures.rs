// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Keep the host's resettable cells, driver callbacks and NSData mapping
//! guard. Rust owns the serialization gate, compiler and archive lifecycle.

const GATE: &str = r#"extern ArchEpoch *ep_new(void), *ep_enter(void);
extern void ep_leave(ArchEpoch *);
extern _Atomic uint64_t dm_present_ns;
enum { ARCH_FLUSH_INTERVAL_S = 10, SER_WAIT_MS = 2000, SER_TOOL_WAIT_MS = 120000 };
static pthread_mutex_t g_ser_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_ser_cv = PTHREAD_COND_INITIALIZER;
static int g_ser_compiles, g_ser_plain, g_ser_want;
static _Atomic uint64_t g_ser_held_ns, g_ser_holds;
static int g_ser_wait_ms = SER_WAIT_MS, g_ser_tool_wait_ms = SER_TOOL_WAIT_MS;
enum { FN_BUSY_MAX = 256, FN_WAIT_MS = 2000 };
static int g_fn_wait_ms = FN_WAIT_MS, g_fn_guard = 1;
static pthread_mutex_t g_fn_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_fn_cv = PTHREAD_COND_INITIALIZER;
static uint64_t g_fn_busy[FN_BUSY_MAX]; static int g_fn_nbusy;
static _Atomic int g_fn_waits, g_fn_plain;
_Static_assert(CLOCK_REALTIME == 0 && ETIMEDOUT == 60 && sizeof(struct timespec) == 16, "Darwin wait ABI");
const struct {
    pthread_mutex_t *ser_mu; pthread_cond_t *ser_cv;
    int *compiles, *plain, *want; _Atomic uint64_t *held_ns, *holds;
    int *wait_ms, *tool_wait_ms, *tool;
    pthread_mutex_t *fn_mu; pthread_cond_t *fn_cv;
    uint64_t *busy; int *nbusy, *guard; _Atomic int *waits, *gave_up;
    int *fn_wait_ms; uint64_t (*uptime)(void), (*now)(void);
} feo_m4_gate = {
    &g_ser_mu, &g_ser_cv, &g_ser_compiles, &g_ser_plain, &g_ser_want, &g_ser_held_ns, &g_ser_holds,
    &g_ser_wait_ms, &g_ser_tool_wait_ms, &g_pre_tool, &g_fn_mu, &g_fn_cv, g_fn_busy, &g_fn_nbusy,
    &g_fn_guard, &g_fn_waits, &g_fn_plain, &g_fn_wait_ms, bp_now, now_ns
};
extern int arch_recent_present(void), ser_begin(void), ser_try_begin(void);
extern void ser_end(void), feo_m4_enter(int), feo_m4_leave(int);
static void __attribute__((unused)) ser_compile_begin(void) { feo_m4_enter(0); }
static void __attribute__((unused)) ser_compile_end(void) { feo_m4_leave(0); }
static void plain_compile_begin(void) { feo_m4_enter(1); }
static void plain_compile_end(void) { feo_m4_leave(1); }
"#;

const CAPTURE: &str = r#"extern int feo_m4_died(NSError *);
extern void feo_m4_arch_died(NSError *);
static int err_compiler_died(NSError *e) { return feo_m4_died(e); }
static void arch_died(NSError *e) { feo_m4_arch_died(e); }
extern id<MTLRenderPipelineState> plain_rps(MTL4PipelineDescriptor *, NSError **);
extern id<MTLComputePipelineState> plain_cps(MTL4ComputePipelineDescriptor *, NSError **);
extern id<MTLRenderPipelineState> plain_spec(MTL4RenderPipelineDescriptor *, id<MTLRenderPipelineState>, NSError **);
extern uint64_t feo_m4_function(MTL4FunctionDescriptor *, const void *);
static uint64_t fn_id(MTL4FunctionDescriptor *fd) { return feo_m4_function(fd, &g_lib_tag); }
"#;

const COMPACT: &str = r#"_Static_assert(PSO_ARCH_COMPACT == 8, "Archive compaction tiers");
extern int arch_tier(NSString *), feo_m4_takes(id<MTL4Archive>);
extern NSString *arch_compact_low_path(void);
extern NSSet<NSString *> *arch_compact_low_load(void);
extern void arch_compact_low_save(NSArray *), arch_compact_low_drop(NSSet *), arch_compact_pick(NSArray *);
static int arch_compact_takes(id<MTL4Archive> a) { return feo_m4_takes(a); }
static os_unfair_lock g_arch_sweep_lock = OS_UNFAIR_LOCK_INIT;
extern void arch_sweep(void);
"#;

const CLAIM: &str = r#"extern int fn_busy(const uint64_t *, int), fn_claim(const uint64_t *, int, int), fn_wait_ms(void);
extern void fn_release(const uint64_t *, int);
static int arch_pkg_on(void) { return g_pre_tool || g_pre_out != nil; }
extern void arch_pkg_reset(void);
"#;

const ARCHIVE: &str = r#"extern void arch_pkg_period_done(ArchEpoch *, int);
static int arch_pkg_recover(void);
extern id<MTLRenderPipelineState> arch_capture_try(MTL4PipelineDescriptor *, NSError **, int, int *, int, int *);
extern id<MTLComputePipelineState> arch_capture_cs_try(MTL4ComputePipelineDescriptor *, NSError **, int *, int, int *);
extern id<MTLRenderPipelineState> arch_capture(MTL4PipelineDescriptor *, NSError **, int, int *);
extern id<MTLComputePipelineState> arch_capture_cs(MTL4ComputePipelineDescriptor *, NSError **, int *);
"#;

const SPARSE: &str = r#"static os_unfair_lock g_sparse_bad_lock = OS_UNFAIR_LOCK_INIT;
static nvn_hmap g_sparse_bad = {.klen = sizeof(uint64_t)};
extern int sparse_stage_known_bad(MTL4FunctionDescriptor *, MTL4FunctionDescriptor *, MTL4FunctionDescriptor *);
extern void sparse_stage_mark_bad(MTL4FunctionDescriptor *, MTL4FunctionDescriptor *, MTL4FunctionDescriptor *);
extern int sparse_desc_known_bad(MTL4PipelineDescriptor *);
extern void sparse_desc_mark_bad(MTL4PipelineDescriptor *);
extern id<MTLRenderPipelineState> arch_capture_sparse_try(MTL4PipelineDescriptor *, NSError **, int, int *, int, int *, MTL4PipelineDescriptor **);
extern id<MTLComputePipelineState> arch_capture_cs_sparse_try(MTL4ComputePipelineDescriptor *, NSError **, int *, int, int *, MTL4ComputePipelineDescriptor **);
extern id<MTLRenderPipelineState> arch_capture_sparse(MTL4PipelineDescriptor *, NSError **, int, int *);
extern id<MTLComputePipelineState> arch_capture_cs_sparse(MTL4ComputePipelineDescriptor *, NSError **, int *);
_Static_assert(ARCH_PKG_PENDING == 0 && ARCH_PKG_WRITTEN == 1 && ARCH_PKG_LOST_BUILDABLE == 2 &&
    ARCH_PKG_LOST_UNCONFIRMED == 3 && ARCH_PKG_REJECTED == 4 && MTL4PipelineDataSetSerializerConfigurationCaptureBinaries == 2,
    "Metal archive capture constants");
const struct {
    id<MTLDevice> __strong *dev; id<MTL4Compiler> __strong *compiler;
    ArchEpoch *__strong *ep; os_unfair_lock *ep_lock;
    _Atomic uint64_t *deaths; _Atomic int *enabled, *disabled, *added, *added_vd;
    int *limit; os_unfair_lock *pkg_lock; NSMutableDictionary *__strong *items; _Atomic int *lost;
    int (*packaging)(void), (*ids)(MTL4PipelineDescriptor *, uint64_t *);
    uint64_t (*key)(MTL4PipelineDescriptor *);
    void (*flush)(ArchEpoch *), (*full)(ArchEpoch *);
    MTL4PipelineDescriptor *(*fallback)(MTL4PipelineDescriptor *);
    nvn_hmap *sparse; os_unfair_lock *sparse_lock; int (*is_sparse)(MTL4FunctionDescriptor *);
    uint64_t (*stage_id)(MTL4FunctionDescriptor *);
    int *summary[7];
} feo_m4_capture = {
    &g_dev, &g_comp4, &g_ep, &g_ep_lock, &g_arch_deaths, &g_arch_cap, &g_arch_cap_off,
    &g_arch_new, &g_arch_new_vd, &g_arch_period_max, &g_pkg_lock, &g_pkg_items, &g_pkg_unkeyed_lost,
    arch_pkg_on, fn_ids, arch_key, arch_flush_from, arch_flush_full, mtl4_desc_sparse_off_false,
    &g_sparse_bad, &g_sparse_bad_lock, fd_sparse_off_true, fn_id,
    {&g_pkg_last_requested, &g_pkg_last_published, &g_pkg_last_recovered, &g_pkg_last_missing_lost,
     &g_pkg_last_missing_died, &g_pkg_last_rejected, &g_pkg_last_rounds}
};
"#;

const STORAGE: &str = r#"extern void arch_warm_one(id<MTL4Archive>, ArchCompat *), arch_warm_drain(void);
extern void arch_warm_bg_all(int), feo_m4_warm_kick(id<MTL4Archive>, ArchCompat *, int);
static void arch_warm_kick(id<MTL4Archive> a, ArchCompat *c, int hi) { feo_m4_warm_kick(a, c, hi); }
static void feo_m4_hold_clock(int active) { guest_clock_freeze_for(4, active); }
_Static_assert(MTLLanguageVersion4_0 == (4 << 16) && ARCH_FAST_LOCKED == 2 && FEO_ARCH_RUN == 0, "Archive warmup ABI");
extern void pso4_init(void), pso4_init_once(void);
const struct {
    id<MTL4Compiler> __strong *warm_compiler;
    _Atomic int *stop, *warm, *pairs; _Atomic uint64_t *started;
    os_unfair_lock *sweep_lock;
    NSString *__strong *dir, *__strong *output;
    NSArray *__strong *bundles, *__strong *indexed, *__strong *run, *__strong *usage;
    NSMutableArray *__strong *prewarm;
    NSArray *__strong *archives, *__strong *pull;
    NSMutableSet *__strong *opened;
    char *use_tag, *compat_tag; nvn_hmap *index; int *seq;
    int (*fast)(ArchCompat *); void (*end)(ArchCompat *, int, int);
    dispatch_queue_t __strong *hi, *background;
    void (*gone)(id<MTL4Archive>); int (*retire)(NSString *);
    int *compact; unsigned char **selected; NSArray *__strong *files; int (*allowed)(void);
    int (*enabled)(void); ArchPlan *(*plan)(NSString *); int (*admit)(ArchPlan *, NSString *);
    void (*load)(void), (*install)(void), (*on_exit)(void);
    void (*bundle)(NSMutableArray *, ArchPlan *), (*preload)(NSMutableArray *, ArchPlan *);
    id<MTL4Archive> (*open)(NSString *, NSError **);
    void (*attach)(id<MTL4Archive>, NSString *, uint64_t, int);
    os_unfair_lock *init_lock; int *done, *lock_fd;
    dispatch_queue_t __strong *writer; dispatch_group_t __strong *pending;
    _Atomic int *teardown; dispatch_group_t (*group)(void); void (*clock)(int);
} feo_m4_storage = {
    &g_arch_warm_comp, &g_warm_stop, &g_sweep_warm, &g_sweep_pairs, &g_ep_t0, &g_arch_sweep_lock,
    &g_arch_dir, &g_pre_out, &g_arch_bundles, &g_arch_ixf, &g_arch_run, &g_arch_use, &g_prewarm_open,
    &g_arch4, &g_arch4p, &g_arch_opened, &g_arch_use_tag, &g_arch_compat_tag, &g_arch_ix, &g_arch_seq,
    arch_fast_begin, arch_fast_end, &g_arch_warm_hi_q, &g_arch_warm_bg_q, arch_path_gone, arch_retire,
    &g_compact_enabled, &g_compact_state, &g_compact_files, arch_compact_allowed,
    pso4_on, arch_plan, arch_admit, arch_compat_load, arch_map_install, arch_at_exit,
    pso_bundle_open, pso_bundle_open_prewarm, arch_open, arch_compat_attach,
    &g_pso4_lk, &g_pso4_done, &g_arch_lock_fd, &g_arch_q, &g_arch_pending, &g_gfx_teardown, bg_group, feo_m4_hold_clock
};
"#;

pub(crate) fn apply(source: &str) -> Result<String, String> {
    let mut src = source.to_owned();
    for (start, end, replacement) in [
        (
            "static ArchEpoch *ep_new(void) {",
            "enum { ARCH_PERIOD_MAX =",
            GATE,
        ),
        (
            "// A run file's size tier",
            "static _Atomic int g_arch_cap_off;",
            COMPACT,
        ),
        (
            "// The capture refused a pipeline",
            "extern int feo_manifest_ids(",
            CAPTURE,
        ),
        (
            "static int fn_busy(",
            "static void arch_pkg_note_entered(",
            CLAIM,
        ),
        (
            "static void arch_pkg_note_entered(",
            "// In-process memory of stages",
            ARCHIVE,
        ),
        (
            "// In-process memory of stages",
            "// Metal opens a pipeline archive",
            SPARSE,
        ),
        (
            "static MTL4ComputePipelineDescriptor *arch_warm_desc(",
            "static int pso4_compiler(void) {",
            STORAGE,
        ),
    ] {
        let first = src
            .find(start)
            .ok_or_else(|| format!("Missing Metal capture anchor {start}"))?;
        let last = src[first..]
            .find(end)
            .ok_or_else(|| format!("Missing Metal capture end {end}"))?;
        src.replace_range(first..first + last, replacement);
    }
    Ok(src)
}
