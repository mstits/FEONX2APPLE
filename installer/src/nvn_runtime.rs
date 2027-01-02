//! Switch private NVN recording, sparse memory and frame services after
//! nvn_objects. Keep the same queue include, object layouts and bridge order.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const RECORD_IMPORTS: &str = r#"_Static_assert(sizeof(cmd_t) == 152 && offsetof(cmd_t, own_back) == 148, "NVN recording ABI");
_Static_assert(sizeof(hostseg_t) == 56 && offsetof(hostseg_t, org_lo) == 32, "NVN segment ABI");
_Static_assert(REC_EXPAND_MAX == 4096 && CTL_CHUNK_MAX == 1048560, "NVN record limits");
const struct {
    hostseg_t **segments;
    size_t *count, *capacity;
    uint64_t *bytes;
    _Atomic int *held;
    pthread_mutex_t *mutex;
} feo_nvn_record_pool = { &g_hostseg, &g_nhostseg, &g_caphostseg, &g_hostseg_bytes, &g_hostseg_held, &g_hostseg_mu };
extern size_t feo_nvn_record_size(const cmd_t *, int, size_t);
extern uint8_t *feo_nvn_record_alloc(cmd_t *, uint32_t);
extern void feo_nvn_record_dump(void);
extern void feo_nvn_record_reset(void);
extern size_t feo_nvn_record_expand(op_hdr, const uint8_t *, uint8_t *);
extern int feo_nvn_sync_record(const void *, uint64_t, const uint8_t *, const uint8_t *, op_hdr *);
#define hostseg_size feo_nvn_record_size
#define cmd_alloc feo_nvn_record_alloc
#define cs_dump feo_nvn_record_dump
#define rec_expand_h feo_nvn_record_expand
#define nvn_piece_record feo_nvn_sync_record
"#;

const VM_IMPORTS: &str = r#"extern int feo_nvn_vm_first(uint64_t);
extern void feo_nvn_vm_pages(struct vpool *, uint64_t, uint64_t, const uint8_t *);
extern void feo_nvn_vm_runs(struct vpool *, uint64_t, uint64_t, int);
#define vpool_first_ending_after feo_nvn_vm_first
#define vpt_set feo_nvn_vm_pages
#define vrun_set feo_nvn_vm_runs
extern void feo_nvn_vm_reset(void);
"#;

const VM_SHADOW: &str = r#"extern void feo_nvn_shadow_drop(struct vshadow *, uint64_t);
#define vshadow_snap_drop feo_nvn_shadow_drop
"#;

const SPARSE_IMPORTS: &str = r#"int nvn_host_readable(uint64_t a, uint64_t n);
int nvn_sparse_alias(uint64_t lo, uint64_t hi);
int nvn_sparse_read_alias(uint64_t lo, uint64_t hi);
uint64_t nvn_sparse_backing_span(uint64_t addr, uint64_t size);
int nvn_sparse_ranges_overlap(uint64_t a, uint64_t na, uint64_t b, uint64_t nb);
int nvn_sparse_pool(const void *pool);
uint64_t nvn_sparse_gen(void);
int nvn_sparse_notes(uint64_t *seen, uint64_t (*out)[2], int max);
uint64_t nvn_sparse_shadow_gen(void);
int nvn_sparse_shadow_notes(uint64_t *seen, uint64_t (*out)[2], int max);
int nvn_sparse_shadow_since(const void *pool, uint64_t a, uint64_t n, uint64_t stamp);
uint64_t nvn_sparse_copy(const void *pool, void *dst, uint64_t a, uint64_t n);
int nvn_sparse_backing_hits(const void *pool, uint64_t a, uint64_t n, nvn_buffer_range_test hits);
int nvn_sparse_backing_address_hits(uint64_t a, uint64_t n, nvn_buffer_range_test hits);
void nvn_buffer_write_ranges(uint64_t a, uint64_t n, nvn_buffer_range_fn note);
int nvn_sparse_since(const void *pool, uint64_t a, uint64_t n, uint64_t gen, uint64_t stamp);
int nvn_sparse_dirty_info(const void *pool, uint64_t a, uint64_t n, uint64_t gen, uint64_t stamp, uint32_t out[5]);
int nvn_sparse_mapped(const void *pool, uint64_t a, uint64_t n);
int nvn_sparse_protect(const void *pool, uint64_t a, uint64_t n);
int nvn_sparse_pages(const void *pool, uint64_t a, uint64_t n, const uint8_t **out);
const uint8_t **nvn_sparse_buffer_pages(uint64_t a, uint64_t *n, uint64_t direct_end);
uint64_t nvn_vpool_mapped_span(uint64_t a);
void nvn_sparse_protect_tile(const void *pool, uint64_t a, uint64_t n);
const uint8_t *nvn_sparse_tile_phys(const void *pool, uint64_t a);
int nvn_sparse_copy_tbuf(const void *pool, uint64_t a, uint64_t n, uint8_t *dst, uint64_t *mapped_end_out);
uint64_t nvn_sparse_log_seq(const void *pool);
int nvn_sparse_log_read(const void *pool, uint64_t *seq, uint64_t (*out)[2], int max);
int nvn_sparse_tile_state(const void *pool, uint64_t a, uint64_t n, uint64_t gen, uint64_t stamp);
"#;

const UPLOAD_IMPORTS: &str = r#"extern void nvn_ft_poll(void);
"#;

const SCHEDULER_IMPORTS: &str = r#"void dm_gfx_enter(void);
void dm_gfx_leave(void);
#define gfx_enter dm_gfx_enter
#define gfx_leave dm_gfx_leave
void nvn_acq_ref(uint64_t handle);
uint64_t nvn_acq_unref_take_ticket(uint64_t handle, uint64_t *next);
void nvn_acq_snapshot(uint64_t handle, uint64_t *ticket, uint64_t *next);
"#;

const SCHEDULER_DET: &str = r#"static _Atomic int g_det_pace = -1;
static _Atomic uint64_t g_det_step, g_det_last;
static int fps_step_cap(void);
"#;

const RT_IMPORTS: &str = r#"void feo_nvn_rt_acquire(uint64_t period_ns);
void feo_nvn_rt_line(char *b, size_t n);
#define rt_acquire feo_nvn_rt_acquire
#define rt_line feo_nvn_rt_line
static _Atomic double g_rt_comp_ms;
"#;

const RT_STATICS: &str = r#"static int g_rt_stall_warn;
#ifndef RT_STALL_NO_TIMER
static dispatch_source_t g_rt_stall_timer;
static int g_rt_stall_inited;
#endif
"#;

// Only fstep_tick and the presenting thread's mode switch touch the
// controller histories. Keep the layout of those private C records opaque.
const FRAME_STEP: &str = r#"
_Atomic int *feo_nvn_restart_step(win_t *window) {
    memset(&g_fs, 0, sizeof g_fs);
    memset(&g_fg, 0, sizeof g_fg);
    memset(&g_fscr, 0, sizeof g_fscr);
    atomic_store(&g_fs_k, 0);
    if (atomic_exchange(&g_fs_fine, 0)) mtl_set_fstep_fine(0);
    window->pace = 0;
    return atomic_load(&feo_auto_hz) ? &g_hz : NULL;
}
"#;

// These tables share existing host-owned storage and locks with replay.
const SHARED: &str = r#"
_Static_assert(sizeof(struct vpool) == 144 && offsetof(struct vpool, pt) == 72 && offsetof(struct vpool, sh) == 120, "NVN VM reservation ABI");
_Static_assert(sizeof(vpte) == 32 && sizeof(struct vshadow) == 120 && offsetof(struct vshadow, snap) == 64 && offsetof(struct vshadow, snap_fence) == 80 && VPT_LEAF == 512, "NVN VM page ABI");
_Static_assert(VNOTE_N == 8192 && VLOG_N == 4096 && VUNMAP_N == 4096, "NVN VM event storage");
const struct feo_nvn_vm_bindings {
    struct vpool ***pools;
    int *count, *capacity, *oversized;
    _Atomic int *published;
    _Atomic uint64_t *sequence, *min_lo, *max_hi, *overlap, *unaddressed;
    vp_backing_span **backing;
    int *backing_count, *backing_capacity;
    void *notes, *deferred;
    _Atomic uint64_t *shadow_bytes, *snap_generation, *shadow_generation;
    void *shadow_notes;
    _Atomic uint64_t *snap_bytes, *current_fence, *current_sub;
} feo_nvn_vm_state = {
    &g_vp, &g_nvp, &g_cvp, &g_nvp_oversized, &g_nvp_count,
    &g_vp_bbox_seq, &g_vp_min_lo, &g_vp_max_hi, &g_vp_overlap_gen, &g_unaddr_gen,
    &g_vp_backing, &g_vp_backing_n, &g_vp_backing_cap, g_vnote, g_vun,
    &g_sh_bytes, &g_sh_snap_gen, &g_vsh_gen, g_vsh_note,
    &g_sh_snap_bytes, &g_sh_cur_fence, &g_sh_cur_sub
};
void feo_nvn_vm_free_shadow(struct vshadow *e) { vshadow_free(e); }
void feo_nvn_vm_cut(struct vpool *v, uint64_t lo, uint64_t hi) { vshadow_cut(v, lo, hi); }
uint64_t feo_nvn_vm_app_pool(void) { return DM_GAME_APP_POOL; }

const struct feo_nvn_sparse_bindings {
    os_unfair_lock *lock;
    struct vpool ***pools;
    const int *count, *oversized;
    const _Atomic int *published;
    const _Atomic uint64_t *sequence, *min_lo, *max_hi, *overlap;
    vp_backing_span **backing;
    const int *backing_count;
    const _Atomic uint64_t *mapping, *shadow;
    const void *mapping_notes, *shadow_notes;
} feo_nvn_sparse_state = {
    &g_vp_mu, &g_vp, &g_nvp, &g_nvp_oversized, &g_nvp_count,
    &g_vp_bbox_seq, &g_vp_min_lo, &g_vp_max_hi, &g_vp_overlap_gen,
    &g_vp_backing, &g_vp_backing_n, &g_vp_gen, &g_vsh_gen, g_vnote, g_vsh_note
};
void feo_nvn_sparse_written(struct vpool *v, uint64_t lo, uint64_t hi) { vshadow_written(v, lo, hi); }


_Static_assert(sizeof(acq_wait_t) == 48 && offsetof(acq_wait_t, refs) == 32 && offsetof(acq_wait_t, done) == 40, "NVN deferred wait ABI");
_Static_assert(sizeof(win_t) == 208 && offsetof(win_t, follow) == 188, "NVN display follow ABI");
const struct feo_nvn_scheduler {
    void *susp_mu, *susp_cv;
    int *susp, *inflight, *background, *draining;
    uint64_t *generation;
    _Atomic int *archive;
    _Atomic(const char *) *step;
    void *acq_mu, *acq_cv;
    _Atomic int *det_pace;
    _Atomic uint64_t *det_step, *det_last, *screen_at, *acq_wait_ns, *pq_wait_ns, *settle_seq;
    uint64_t *start, *wait, *drain, *drain_late, *focus_at, *settle_at;
} feo_nvn_scheduler = {
    &g_susp_mu, &g_susp_cv, &g_susp, &g_inflight_api, &g_background, &g_draining,
    &g_drain_generation, &g_archive_handoff, &g_drain_step, &acq_mu, &acq_cv,
    &g_det_pace, &g_det_step, &g_det_last, &g_screen_at, &g_acq_wait_ns, &g_pq_wait_ns, &g_fs_settle_seq,
    &g_fs_start, &g_fs_wait, &g_fs_drain, &g_fs_drain_late, &g_fs_focus_at, &g_fs_settle_at
};
void *feo_nvn_scheduler_group(void) { return susp_bg_group(); }
int feo_nvn_scheduler_unpaced(const win_t *w) { return present_unpaced(w); }
int feo_nvn_scheduler_ready(const win_t *w) { return link_ready(w); }
int feo_nvn_scheduler_wait(const win_t *w, uint64_t timeout) { return link_wait(w, timeout); }
void feo_nvn_scheduler_sleep(uint64_t deadline) { sleep_until_ns(deadline); }

_Static_assert(sizeof(rt_thr) == 1112 && offsetof(rt_thr, r) == 32 && offsetof(rt_thr, frames) == 1080, "NVN scheduling ABI");
const struct feo_nvn_rt_state {
    rt_thr *slots;
    _Atomic int *count;
    _Atomic uint64_t *period, *frame;
    void *mutex;
    int *warnings;
    void *timer;
    int *initialized;
} feo_nvn_rt_state = {
    g_rtt, &g_rtt_n, &g_rt_frame_ns, &g_frame, &g_rt_mu, &g_rt_stall_warn,
#ifndef RT_STALL_NO_TIMER
    &g_rt_stall_timer, &g_rt_stall_inited
#else
    NULL, NULL
#endif
};
void feo_nvn_rt_comp(double ms) { atomic_store(&g_rt_comp_ms, ms); }
uint64_t feo_nvn_rt_cycles(void) { uint64_t i, c; thr_counts(&i, &c); return c; }

"#;

fn replace(text: &mut String, first: &str, after: &str, new: &str) -> Result<()> {
    let at = text
        .find(first)
        .with_context(|| format!("Missing NVN runtime block {first}"))?;
    let end = text[at..]
        .find(after)
        .with_context(|| format!("Missing NVN runtime boundary {after}"))?;
    text.replace_range(at..at + end, new);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let nvn = tree.join("dm/gfx/nvn");
    let path = nvn.join("hle_nvn.c");
    let end = nvn.join("hle_nvn_teardown.inc");
    let mut code = pinned(
        &path,
        "7fed39f2b294f611856ba917ad4fb3e5746c3f40f59abb7691d2070905f565a5",
    )?;
    let mut cleanup = pinned(
        &end,
        "361447524d66510593e5226a1dc4cf35c1c2b252a3661bea0b5d631897b48924",
    )?;
    pinned(
        &nvn.join("nvn_queue.inc"),
        "6a10187500ddf4d857c8e49bafb918ef359bd987cf6af06c787cc6b50c1fa5b2",
    )?;
    // metal_helpers has already pinned and adapted the replay hash headers.
    pinned(
        &nvn.join("nvn_dirty.h"),
        "2182eb6452e0bbb2bac7239f3998222323096d919e589b1a09347b5bd024adce",
    )?;
    // Command segments and replay expansion
    for (first, after, replacement) in [
        (
            "static uint8_t *align8(uint8_t *p) { return (uint8_t *)(((uintptr_t)p + 7) & ~(uintptr_t)7); }",
            "#define HOSTSEG_SZ (256u << 10)",
            "",
        ),
        (
            "static size_t hostseg_size(const cmd_t *o, int empty_pool, size_t want) {",
            "#pragma push_macro(\"NVN\")",
            RECORD_IMPORTS,
        ),
        (
            "// Get space for one record; if not enough, call back into the game per the NVN convention to add command memory. The record joins the recording's open piece of the control list",
            "#pragma push_macro(\"NVN\")",
            "",
        ),
        (
            "typedef struct { const uint8_t *e; int done; } ctl_iter;",
            "#pragma push_macro(\"NVN\")",
            "",
        ),
        (
            "static size_t rec_expand(const uint8_t *rec_, uint8_t *out);",
            "#pragma push_macro(\"NVN\")",
            "",
        ),
        (
            "// A compact record's canonical records, written to out (at least REC_EXPAND_MAX bytes); returns their bytes",
            "#pragma push_macro(\"NVN\")",
            "",
        ),
        (
            "void feo_nvn_sync_written(const cmd_t *c, const uint8_t *p, uint64_t n) { hostseg_written(c, p, n); }",
            "void *feo_nvn_acquire_mu(void) { return &acq_mu; }",
            "",
        ),
        (
            "uint8_t *feo_nvn_commands_alloc(NVNcommandBuffer *c, uint32_t op, uint32_t size) {",
            "int feo_nvn_commands_origin(NVNcommandBuffer *c) { return ((dev_t_ *)CB(c)->dev)->origin; }",
            "",
        ),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    replace(
        &mut cleanup,
        "    pthread_mutex_lock(&g_hostseg_mu);",
        "    pthread_mutex_lock(&g_ft_poll_mu);",
        "    feo_nvn_record_reset();\n\n",
    )?;
    // Virtual pool lifetimes, runs and page mappings
    for (first, after, replacement) in [
        (
            "static uint8_t *vpool_reserve(pool_t *o);",
            "static void vshadow_drop_phys(",
            "",
        ),
        (
            "static void vpool_bbox_update_locked(",
            "static os_unfair_lock g_vp_mu",
            VM_IMPORTS,
        ),
        (
            "static int vpool_first_ending_after(",
            "_Atomic uint64_t g_nvn_vp_gen;",
            "",
        ),
        (
            "static void vpool_note_backing(",
            "// Every mapping request's host range",
            "",
        ),
        (
            "// An address in the pool's own range has left",
            "static void vshadow_free(struct vshadow *e);",
            "",
        ),
        (
            "static void vpool_drop(pool_t *o) {",
            "static int g_nvun;",
            "",
        ),
        (
            "static void vpool_release(pool_t *o) {",
            "static const vpte *vpt_get(",
            "",
        ),
        (
            "void nvn_vpool_note(uint64_t a, char *note, size_t n) {",
            "enum { VUNMAP_N = 4096 };",
            "",
        ),
        (
            "static void vunmap_defer(",
            "// Per-run shadow copies for misaligned",
            "",
        ),
        ("static int vpool_map(", "#pragma push_macro(\"NVN\")", ""),
        (
            "uint8_t *feo_nvn_vpool_reserve(",
            "void feo_nvn_vshadow_drop_phys(",
            "",
        ),
        (
            "void feo_nvn_vpool_taken(",
            "void *feo_nvn_submit_mutex(",
            "",
        ),
        ("void feo_nvn_map_drop(", "int feo_nvn_map_shadow(", ""),
        ("int feo_nvn_map_apply(", "\n", ""),
        (
            "static __attribute__((unused)) void nvn_vp_teardown_extra(void) {",
            "#include \"hle_nvn_teardown.inc\"",
            "",
        ),
        (
            "static void vshadow_snap_drop(",
            "static void vshadow_free(struct vshadow *e) {",
            VM_SHADOW,
        ),
        ("void nvn_shadow_sub_begin(", "static void wb_locked(", ""),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    replace(
        &mut cleanup,
        "    os_unfair_lock_lock(&g_vp_mu);",
        "    feo_nvn_record_reset();",
        "    feo_nvn_vm_reset();\n",
    )?;
    // Sparse lookups, reads and change tracking
    for (first, after, replacement) in [
        (
            "int nvn_host_readable(uint64_t a, uint64_t n) {",
            "#pragma push_macro(\"NVN\")",
            SPARSE_IMPORTS,
        ),
        (
            "static const uint8_t *vpte_mem(",
            "static void vshadow_written(",
            "",
        ),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    // Texture upload and flush tracking
    for (first, after, replacement) in [
        ("#include \"nvn_ft_hash.h\"", "\n", ""),
        (
            "// Textures the CPU fills in place",
            "#pragma push_macro(\"NVN\")",
            UPLOAD_IMPORTS,
        ),
        ("void feo_nvn_fl_add(", "int feo_nvn_logging(", ""),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    replace(
        &mut cleanup,
        "static void ft_cell_free_cb(",
        "void nvn_hle_teardown(void)",
        "extern void feo_nvn_reset_upload(void);\n\n",
    )?;
    replace(
        &mut cleanup,
        "    pthread_mutex_lock(&g_ft_poll_mu);",
        "    feo_nvn_reset_programs();",
        "    feo_nvn_reset_upload();\n",
    )?;
    // Graphics scheduling and deferred acquisition
    for (first, after, replacement) in [
        (
            "static int acq_wait_run(acq_wait_t *aw, uint64_t timeout_ns, int *waited);",
            "// A long wait that expires",
            "",
        ),
        (
            "static void gfx_enter(void) {",
            "__attribute__((weak)) void dm_vk_drain(void)",
            SCHEDULER_IMPORTS,
        ),
        (
            "static void gfx_resume_locked(void) {",
            "_Static_assert(DM_QUIT_ARCH_MS",
            "",
        ),
        (
            "static void nvn_acq_ref(uint64_t handle);",
            "#include \"nvn_queue.inc\"",
            "",
        ),
        (
            "static int g_det_pace = -1;",
            "#pragma push_macro(\"NVN\")",
            SCHEDULER_DET,
        ),
        (
            "int feo_nvn_sync_acquire(acq_wait_t *aw,",
            "_Atomic uint64_t *feo_nvn_sync_ns(void)",
            "",
        ),
        (
            "void feo_nvn_acquire_unref(acq_wait_t *aw) { acq_wait_unref(aw); }",
            "\n",
            "",
        ),
        (
            "void feo_nvn_acquire_pace(win_t *w, uint64_t at)",
            "int feo_nvn_shader_id(",
            "",
        ),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    // Real-time scheduling
    for (first, after, replacement) in [
        (
            "static void rt_acquire(uint64_t period_ns);",
            "static void sleep_until_ns(uint64_t dl);",
            RT_IMPORTS,
        ),
        ("static int rt_on(void) {", "#define RT_THREADS 8", ""),
        (
            "static void rt_init(rt_thr *t,",
            "static void sleep_until_ns(uint64_t dl) {",
            RT_STATICS,
        ),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    // Texture and sync access from the movie host
    for (first, after, replacement) in [
        (
            "// The storage of one level of one layer",
            "#pragma push_macro(\"NVN\")",
            "",
        ),
        ("extern void feo_nvn_write_texels(", "\n", ""),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    // Acquisition and the display link also read the clock. Publish rate
    // changes atomically and distinguish an explicit clock (even 0) from
    // the default that follows the frame-step unit. Until present_cfg has
    // run, leave its sentinel alone so the interval mode is still read.
    for (first, after, replacement) in [
        (
            "static int g_hz = -1, g_display_mode;",
            "\n",
            "static _Atomic int g_hz = -1, g_display_mode, feo_auto_hz;",
        ),
        (
            "    const int *hz;\n    uint8_t *holds;",
            "\n    uint8_t *holds;",
            "    const _Atomic int *hz;",
        ),
        (
            "g_hz = hz; g_display_mode = display_mode;",
            " }",
            "feo_auto_hz = 0; g_hz = hz; g_display_mode = display_mode;",
        ),
        (
            "g_hz = e ? atoi(e) : fstep_hz();",
            "\n",
            "feo_auto_hz = !e; g_hz = e ? atoi(e) : fstep_hz();",
        ),
        // A new controller also starts a fresh time sample and speed log.
        // The guest's cumulative step counter keeps running.
        (
            "    uint64_t span = prev && st > prev",
            "uint64_t span = prev && st > prev",
            "    if (!g_fs.k) { prev = t0 = v0 = fixed_sum = drain_before = drain_n = drain_cut = 0; memset(held, 0, sizeof held); }\n    ",
        ),
        (
            "    if (settled) screen_since = pres;",
            "\n",
            "    if (settled || !g_fs.k) screen_since = pres;",
        ),
    ] {
        replace(&mut code, first, after, replacement)?;
    }
    code.push_str(FRAME_STEP);
    code.push_str(SHARED);
    fs::write(end, cleanup)?;
    Ok(fs::write(path, code)?)
}
