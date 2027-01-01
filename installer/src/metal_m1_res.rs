//! Preserve the ARC strong slots and the pinned teardown's queue ownership.
//! The descriptor is read-only. Its pointers refer to the renderer's original
//! storage, so the Metal recorder and Rust share exactly the same locks.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static int c0_ssbo_base(",
        "static uint64_t c2_handle(",
        r#"_Static_assert(DMSH_C0_SSBO_VS == 0x110 && DMSH_C0_SSBO_PS == 0x510 && DMSH_C0_SSBO_GS == 0x410 &&
    DMSH_C0_SSBO_TS == 0x670 && DMSH_C0_SSBO_MS == 0x770 && DMSH_C0_SSBO_DS == 0x310 && DMSH_C0_SSBO_CS == 0x310 &&
    NTEX == 256 && DMSH_C2_IMG_SLOTS == 8, "Unexpected shader binding layout");
extern int c0_ssbo_base(int, int);
extern uint64_t tex_slot_h(const uint64_t *, const uint64_t *, unsigned);
"#,
    )?;
    splice(
        src,
        "static id<MTLComputePipelineState> dev_cps(",
        "// The shaders the host writes itself",
        COMPILER,
    )?;
    splice(
        src,
        "static inline uint64_t q4_commit_elapsed(",
        "static void gpu_tag_commit(",
        r#"extern uint64_t feo_m1_commit_elapsed(id, const id<MTL4CommandBuffer> *, NSUInteger, id);
static inline uint64_t q4_commit_elapsed(const id<MTL4CommandBuffer> *buffers, NSUInteger count, MTL4CommitOptions *options) {
    return feo_m1_commit_elapsed(g_q4, buffers, count, options);
}
"#,
    )?;
    splice(
        src,
        "// Recycled texture memory (GitHub",
        "static int small_working_set(",
        "",
    )?;
    splice(
        src,
        "extern uint64_t rh_new_heap_size(",
        "static _Atomic uint64_t g_rh_made",
        "",
    )?;
    splice(
        src,
        "// A heap whose texture was freed waits",
        "@interface NvRecycledHeap",
        "extern void rh_wait(id<MTLHeap>);\n",
    )?;
    splice(
        src,
        "static inline NvImageHeap *fam_owner(",
        "static inline int fam_is_valid(",
        r#"extern NvImageHeap *feo_m1_family_owner(id<MTLTexture>, uint64_t *, const void *);
static inline NvImageHeap *fam_owner(id<MTLTexture> t, uint64_t *wh) {
    if (!t || !atomic_load_explicit(&g_image_heap_n, memory_order_relaxed)) return nil;
    return feo_m1_family_owner(t, wh, &g_image_heap_owner_key);
}
"#,
    )?;
    splice(
        src,
        "// A waiting heap can cover",
        "static int rh_fits(",
        HEAPS,
    )?;
    splice(
        src,
        "static sys_mem_t sys_mem(void)",
        "static _Atomic int g_mp_want;",
        r#"extern sys_mem_t sys_mem(void);
_Static_assert(HOST_VM_INFO64 == 4 && sizeof(sys_mem_t) == 56 &&
    offsetof(vm_statistics64_data_t, free_count) == 0 && offsetof(vm_statistics64_data_t, wire_count) == 12 &&
    offsetof(vm_statistics64_data_t, compressor_page_count) == 128 && offsetof(vm_statistics64_data_t, external_page_count) == 136 &&
    offsetof(vm_statistics64_data_t, purgeable_count) == 88, "Unexpected Darwin VM statistics ABI");
"#,
    )?;
    splice(
        src,
        "static int mp_act_level(void)",
        "static dispatch_source_t g_mp_src;",
        PRESSURE,
    )?;
    splice(
        src,
        "void dm_gfx_memtrim(void) {",
        "// Going on helps nobody",
        "extern void dm_gfx_memtrim(void);\n",
    )?;
    splice(
        src,
        "// Shared render targets another one drew over",
        "typedef struct { own_use stamp;",
        "",
    )?;
    splice(
        src,
        "static tu_rec *tu_find(id o)",
        "enum { TEX_WF_N = 4096 };",
        "",
    )?;
    splice(
        src,
        "static inline size_t tex_wf_slot(",
        "// When a submission begins: heaps that waited",
        TEXTURES,
    )?;
    splice(
        src,
        "// When a submission begins: heaps that waited",
        "static void rh_trim(void)",
        "extern uint64_t rh_trim_n(int, unsigned *);\n",
    )?;
    splice(
        src,
        "// Deferred release has two meanings",
        "// Associated with a second mapping",
        DEFER,
    )?;
    splice(
        src,
        "static inline id<MTLBuffer> tex_root_buf(",
        "// A drain off the submit thread",
        "extern id<MTLBuffer> tex_root_buf(id);\nextern void defer_drain_buffers(CFSetRef);\n",
    )?;
    splice(
        src,
        "// Diagnostic only: inclusive wall/CPU",
        "#define AP_B ",
        PHASES,
    )?;
    splice(
        src,
        "// Metal 4 reports a commit's error as",
        "static void gpu_lost_check(",
        r#"_Static_assert(MTL4CommandQueueErrorAccessRevoked == 5, "Unexpected Metal error domain code");
extern int gpu_err_has(NSError *, NSInteger, int);
extern int gpu_err_only_victim(NSError *, int, int);
"#,
    )?;
    splice(
        src,
        "static const char *const ws_name[WS_N]",
        "static int ws_on(void)",
        WAITS,
    )?;
    splice(
        src,
        "static inline void ws_put(int site,",
        "static _Atomic uint64_t g_sub_cmt;",
        r#"extern void ws_put(int, uint64_t, int);
extern void ws_wake(uint64_t);
extern void ws_fb(uint64_t, double);
extern void ws_report(uint64_t, uint64_t);
"#,
    )?;
    splice(
        src,
        "// Residency changes wait in g_res_q",
        "typedef struct { CFTypeRef o; int add; } res_op;",
        "",
    )?;
    splice(
        src,
        "// Residency by command buffer (PR",
        "static _Atomic uint64_t g_res_names",
        "",
    )?;
    splice(
        src,
        "static void res_name(id cb,",
        "static void cb_end(id cb,",
        "extern void res_name(id cb, id<MTLResidencySet> also);\n",
    )?;
    splice(
        src,
        "static inline int on_feedback_q(void)",
        "static inline uint64_t commit_now",
        "",
    )?;
    splice(
        src,
        "static uint64_t slow_commit_log_number(",
        "extern uint64_t feo_m1_commit_elapsed",
        "",
    )?;
    splice(
        src,
        "static void q4_commit_slow(",
        "#include \"nvn_rec.h\"",
        "extern void q4_commit_slow(uint64_t, const char *);\n",
    )?;
    splice(
        src,
        "// Bytes an allocation adds to residency",
        "static int small_working_set(",
        RESIDENCY,
    )?;
    splice(
        src,
        "// Applies and commits every change made before",
        "static int pool_res_note(id<MTLBuffer>",
        r#"extern void res_commit_retiring(NSArray<id<MTLAllocation>> *);
static void res_commit(void) { res_commit_retiring(nil); }
extern void snap_res_add_many(__unsafe_unretained id<MTLAllocation> const *, int);
extern void snap_res_add(id<MTLAllocation>);
extern void snap_res_remove_many(NSArray<id<MTLAllocation>> *);
extern int res_pending(void);
"#,
    )?;
    splice(
        src,
        "static void res_check(id r,",
        "extern void res_commit_retiring(",
        r#"_Static_assert(MTLHeapTypePlacement == 1, "Unexpected Metal heap type");
extern void feo_m1_check(id, const char *, int, void (*)(id, const char *));
static void res_check(id r, const char *what, int reg) {
    if (g_res_check_on && r) feo_m1_check(r, what, reg, res_use_note);
}
"#,
    )?;
    splice(
        src,
        "// What the residency set holds:",
        "void mem_census(const char *why);",
        r#"extern void feo_m1_res_top(const char *, id, int (*)(id<MTLBuffer>, char *, size_t));
static void res_top(const char *why) { feo_m1_res_top(why, g_dev, pool_res_note); }
"#,
    )?;
    splice(
        src,
        "// Since the last call: residency commits",
        "@interface NvDeferredRelease",
        "extern void mtl_res_stats(char *, size_t);\n\n",
    )?;
    Ok(())
}

const RESIDENCY: &str = r#"typedef struct { void *p; size_t n; } fwire_t;
static fwire_t *g_fwire;
static size_t g_nfwire, g_cfwire;
static uint64_t g_fwire_n, g_fwire_bytes, g_fwire_ns;
static _Atomic uint64_t g_fwire_fail;
typedef struct { res_op **data; size_t *count, *capacity; } feo_res_queue;
typedef struct { fwire_t **data; size_t *count, *capacity; } feo_wire_queue;
const struct {
    os_unfair_lock *commit, *producer;
    id<MTLResidencySet> __strong *sets[3];
    NSHashTable *__strong *members[2];
    _Atomic uint64_t *bytes[3];
    feo_res_queue queues[2];
    feo_wire_queue wires;
    _Atomic uint64_t *want, *done;
    void *sites;
    uint64_t *removed, *commits, *elapsed, *wired, *wire_bytes, *wire_ns;
    _Atomic uint64_t *wire_fail, *names, *name_ns, *name_max;
    uint64_t *slow_limit;
    _Atomic uint64_t *slow_res, *slow_queue;
    char *feedback_key;
} feo_m1_res = {
    &g_res_commit_mu, &g_res_mu, {&g_res, &g_tmp_res, &g_snap_res},
    {&g_res_objects, &g_tmp_res_objects}, {&g_res_alloc_bytes, &g_tmp_res_alloc_bytes, &g_snap_res_alloc_bytes},
    {{&g_res_q, &g_res_qn, &g_res_qcap}, {&g_tmp_res_q, &g_tmp_res_qn, &g_tmp_res_qcap}},
    {&g_fwire, &g_nfwire, &g_cfwire}, &g_res_want, &g_res_done, g_rs_site,
    &g_rs_rm, &g_rs_commits, &g_rs_commit_ns, &g_fwire_n, &g_fwire_bytes, &g_fwire_ns, &g_fwire_fail,
    &g_res_names, &g_res_name_ns, &g_res_name_max, &g_slow_commit_ns, &g_slow_res_commits, &g_slow_queue_commits, &g_feedback_key,
};
_Static_assert(sizeof(feo_m1_res) == 36*8 && sizeof(res_op) == 16 && sizeof(fwire_t) == 16 &&
    sizeof(g_rs_site) == 16*24 && MTLStorageModeShared == 0, "Unexpected Metal residency ABI");
_Static_assert(sizeof(vm_region_submap_info_data_64_t) >= 84 && offsetof(vm_region_submap_info_data_64_t, external_pager) == 46 &&
    offsetof(vm_region_submap_info_data_64_t, is_submap) == 48, "Unexpected Darwin VM region ABI");
extern uint64_t res_bytes(id<MTLAllocation>);
extern void file_unwire(fwire_t *, size_t);
extern int res_has_locked(id<MTLAllocation>);
extern void res_add_at(id<MTLAllocation>, int);
extern void tmp_res_add_at(id<MTLAllocation>, int);
extern void res_remove(id<MTLAllocation>);
#define res_add(r) res_add_at((r), __LINE__)
#define tmp_res_add(r) tmp_res_add_at((r), __LINE__)
"#;

const PHASES: &str = r#"typedef struct { uint64_t wall, cpu; } cp_stamp;
typedef struct { uint64_t wall[8], cpu[8], calls[8], last, waited, safe; } feo_cp_window;
static _Thread_local feo_cp_window cp_window;
#define g_cp_geo_waited cp_window.waited
#define g_cp_geo_safe cp_window.safe
#define g_cp_wall cp_window.wall
#define g_cp_cpu cp_window.cpu
#define g_cp_calls cp_window.calls
#define g_cp_last cp_window.last
_Static_assert(sizeof(feo_cp_window) == 216 && CLOCK_MONOTONIC_RAW == 4 && CLOCK_THREAD_CPUTIME_ID == 16 &&
    CLOCK_UPTIME_RAW == 8, "Unexpected CPU profiling ABI");
extern cp_stamp feo_m1_clock_begin(void);
extern void feo_m1_clock_end(feo_cp_window *, int, cp_stamp);
extern void feo_m1_clock_report(feo_cp_window *);
static int cp_on(void) { static _Thread_local int on = -1; if (on < 0) { const char *e = getenv("DM_NVN_CPUPROF"); on = e && atoi(e); } return on; }
static cp_stamp cp_begin(void) { return cp_on() ? feo_m1_clock_begin() : (cp_stamp){0}; }
static void cp_end(int phase, cp_stamp start) { if (start.wall) feo_m1_clock_end(&cp_window, phase, start); }
static void cp_report(void) { if (cp_on()) feo_m1_clock_report(&cp_window); }
"#;

const WAITS: &str = r#"struct {
    _Atomic uint64_t calls[WS_N], blocked[WS_N], nanos[WS_N];
    struct { _Atomic uint64_t fence, wfence, gpu_end, fb, wake; _Atomic int done; } feedback[64];
    _Atomic uint64_t wakes, delay, latency, posts[5];
} feo_m1_wait;
_Static_assert(WS_N == 17 && sizeof(feo_m1_wait) == 3544, "Unexpected wait ledger ABI");
#define g_fend feo_m1_wait.feedback
#define g_ws_n feo_m1_wait.calls
#define g_ws_blk feo_m1_wait.blocked
#define g_ws_ns feo_m1_wait.nanos
#define g_ws_wake_n feo_m1_wait.wakes
#define g_ws_wake_ns feo_m1_wait.delay
#define g_ws_fb_ns feo_m1_wait.latency
#define g_ws_post feo_m1_wait.posts
"#;

const DEFER: &str = r#"static void defer_kick(void);
static int on_sub_thread(void);
static id<MTL4CommandBuffer> g_up_cb;
static void gsb_tmp_drain(void);
static inline id<MTLBuffer> rows_alias_src(id);
typedef struct { id __strong *object; uint64_t *fence; int *keep; } feo_ticket;
static feo_ticket feo_ticket_at(NvDeferredRelease *d) {
    return (feo_ticket){&d->object, &d->fence, &d->keep_resident};
}
const struct {
    NSMutableArray *__strong *queue;
    pthread_mutex_t *mutex;
    pthread_cond_t *changed;
    unsigned *active;
    os_unfair_lock *owner_lock;
    _Atomic uint64_t *done, *fence, *open;
    id __strong *command;
    id<MTL4CommandBuffer> __strong *upload;
    int *checking;
    NSMapTable *__strong *last_use;
    uint64_t *late;
    int *missing;
    feo_ticket (*ticket)(NvDeferredRelease *);
    int (*on_submit)(void);
    void (*kick)(void), (*drain_temporary)(void);
    int (*retire)(id);
    id<MTLBuffer> (*rows_source)(id);
} feo_m1_defer = {
    &g_deferred, &g_deferred_mu, &g_deferred_cv, &g_deferred_draining, &g_smu,
    &g_done, &g_fence, &g_sub_open, &g_cb, &g_up_cb, &g_res_check_on, &g_res_last_use, &g_res_late, &g_res_missing,
    feo_ticket_at, on_sub_thread, defer_kick, gsb_tmp_drain, own_retire_locked, rows_alias_src,
};
_Static_assert(sizeof(feo_m1_defer) == 160 && sizeof(feo_ticket) == 24, "Unexpected deferred queue ABI");
extern void defer_obj_at(id, int, uint64_t);
extern void defer_objs_at(void *const *, size_t, int, uint64_t);
extern uint64_t defer_fence_now(void);
static void defer_obj_release(id obj) { defer_obj_at(obj, 0, defer_fence_now()); }
static void defer_obj_unref(id obj) { defer_obj_at(obj, 1, defer_fence_now()); }
extern int defer_drain(void);
extern void defer_drain_wait(void);
"#;

const TEXTURES: &str = r#"static id g_cb;
static void col_cc_inv_all(void);
const struct {
    os_unfair_lock *lock;
    nvn_hmap *records, *gone;
    uint32_t *time, *pass;
    uint64_t *remade;
    id __strong *command;
    _Atomic uint64_t *fence, *writes, *images;
    NvImageHeap *(*family_owner)(id<MTLTexture>, uint64_t *);
    void (*invalidate)(void);
} feo_m1_textures = {
    &g_tu_lk, &g_tu, &g_tu_gone, &g_tu_now, &g_tu_pass_no, &g_tu_remade, &g_cb, &g_fence,
    g_tex_wfence, &g_tex_wfence_rw_img, fam_owner, col_cc_inv_all,
};
_Static_assert(sizeof(feo_m1_textures) == 96 && sizeof(tu_rec) == 32 && offsetof(tu_rec, pass) == 24 &&
    offsetof(own_use, shared_storage) == 8 && offsetof(own_use, unheld_only) == 16, "Unexpected texture use ABI");
extern tu_rec *tu_find(id);
extern void tu_stamp(id, int);
extern size_t tex_wf_slot(const void *);
extern void tex_wf_note_tex(__unsafe_unretained id<MTLTexture>);
extern void tex_wf_note_id(__unsafe_unretained id);
extern void tex_wf_note_rw_img(void);
extern void tu_wrote(__unsafe_unretained id<MTLTexture>);
extern void tu_register(id<MTLTexture>, uint64_t, int);
extern void tu_upgrade(id, id);
"#;

const PRESSURE: &str = r#"const struct {
    _Atomic int *want, *current;
    _Atomic uint64_t *events, *trims, *freed, *idle, *idle_bytes;
    int *level;
} feo_m1_pressure = {
    &g_mp_want, &g_mp_cur, g_mp_n, &g_mp_trims, &g_mp_freed, &g_sweep_n, &g_sweep_bytes, &g_mp_act_lv,
};
_Static_assert(sizeof(feo_m1_pressure) == 64, "Unexpected memory-pressure ABI");
extern int mp_act_level(void);
extern void mem_pressure_said(char *, size_t);
extern void mem_pressure_event(int);
"#;

const HEAPS: &str = r#"static int feo_recycle_enabled(void) { return sw_on(rh_mode()); }
static void feo_attach_heap(id<MTLTexture> texture, id<MTLHeap> heap) {
    NvRecycledHeap *owner = [NvRecycledHeap new];
    owner->heap = heap;
    objc_setAssociatedObject(texture, &g_rh_owner_key, owner, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}
const struct {
    id<MTLDevice> __strong *device;
    feo_heap_cache *cache;
    _Atomic int *teardown;
    _Atomic uint64_t *made, *reused, *trimmed;
    _Atomic int *dirty;
    int (*enabled)(void);
    void (*attach)(id<MTLTexture>, id<MTLHeap>);
} feo_m1_heaps = {
    &g_dev, &recycled, &g_gfx_teardown, &g_rh_made, &g_rh_reused, &g_rh_trimmed,
    &g_ad_ext_dirty, feo_recycle_enabled, feo_attach_heap,
};
_Static_assert(sizeof(feo_m1_heaps) == 72 && sizeof(MTLSizeAndAlign) == 16 && MTLStorageModePrivate == 2 &&
    MTLTextureTypeTextureBuffer == 9 && CLOCK_MONOTONIC == 6, "Unexpected placement heap ABI");
extern id<MTLHeap> rh_heap(uint64_t, MTLStorageMode, MTLCPUCacheMode, MTLHazardTrackingMode, int *) __attribute__((ns_returns_retained));
extern id<MTLTexture> rh_place(MTLTextureDescriptor *) __attribute__((ns_returns_retained));
"#;

const COMPILER: &str = r#"const struct {
    id<MTLDevice> __strong *device;
    void (*begin)(void), (*end)(void), (*failure)(NSError *);
    id (*missing)(NSString *, NSError **);
} feo_m1_compiler = {&g_dev, plain_compile_begin, plain_compile_end, arch_died, missing_pipeline_function};
_Static_assert(sizeof(feo_m1_compiler) == 40 && MTLPipelineOptionNone == 0, "Unexpected pipeline ABI");
extern void *feo_m1_compile(int, id, id, id, NSError **);
static id<MTLComputePipelineState> dev_cps(id<MTLFunction> f, NSError **e) { return CFBridgingRelease(feo_m1_compile(0, f, nil, nil, e)); }
static id<MTLRenderPipelineState> dev_rps(MTLRenderPipelineDescriptor *d, NSError **e) { return CFBridgingRelease(feo_m1_compile(1, d, nil, nil, e)); }
static id<MTLRenderPipelineState> dev_mps(MTLMeshRenderPipelineDescriptor *d, NSError **e) { return CFBridgingRelease(feo_m1_compile(2, d, nil, nil, e)); }
static id<MTLFunction> dev_fn(id<MTLLibrary> l, NSString *n, MTLFunctionConstantValues *v, NSError **e) { return CFBridgingRelease(feo_m1_compile(3, l, n, v, e)); }
static id<MTLLibrary> dev_lib(NSString *s, NSError **e) { return CFBridgingRelease(feo_m1_compile(4, s, nil, nil, e)); }
"#;
