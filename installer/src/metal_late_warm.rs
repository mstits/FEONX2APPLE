// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Startup pipeline lists. Foundation owns the source data, strings and jobs.
//! The Rust module owns manifest state, scheduling and memory pressure policy.
use super::splice;
use anyhow::Result;

pub(super) fn apply(src: &mut String) -> Result<()> {
    splice(
        src,
        "static uint64_t warm_mac_avail_bytes(",
        "static uint64_t warm_avail_bytes(",
        "extern uint64_t warm_mac_avail_bytes(uint64_t, uint64_t, uint64_t);\n",
    )?;
    splice(
        src,
        "static int warm_skip_community(",
        "static NSArray<NSString *> *warm_filter_paths(",
        "extern int warm_skip_community(uint64_t, int, uint32_t, int, NSUInteger, int, int, int, int);\n",
    )?;
    splice(
        src,
        "static long warm_max_lines(",
        "static nvn_hmap g_warm_seen =",
        BUDGET,
    )?;
    splice(
        src,
        "static void warm_rec_note_non_arch_line(",
        "static int warm_hash_dir_msl(",
        RECORD,
    )?;
    splice(
        src,
        "// A prewarm list may name shaders of another version",
        "static NvShader *warm_shader_z(",
        "",
    )?;
    splice(
        src,
        "// Maximum accepted rows per same-pair grouping",
        "static NSArray<WarmTask *> *warm_parse_datas(",
        PARSE,
    )?;
    splice(
        src,
        "static NSArray<WarmTask *> *warm_order(",
        "typedef struct {\n    long done0, total;",
        ORDER,
    )?;
    splice(
        src,
        "int mtl_warm_wait(int timeout_ms) {",
        "// ---- The prepare step:",
        WAIT,
    )?;
    splice(
        src,
        "static long warm_prog_done(",
        "static void warm_prepare_run(",
        WORKERS,
    )?;
    splice(
        src,
        "    long n = (long)ordered.count;\n    warm_later_reset();",
        "    while (dispatch_group_wait(g, dispatch_time(DISPATCH_TIME_NOW, 50 *",
        "    dispatch_group_t g = feo_warm_launch(ordered, prog->workers, 0);\n",
    )?;
    splice(
        src,
        "        double rest = done ? (double)el *",
        "            prog->shown = 1;",
        "        if (!prog->shown && feo_warm_show(el, done, prog->total)) {\n",
    )?;
    splice(
        src,
        "static void prepare_prebuild(void) {",
        "    const char *e = getenv(\"DM_PSO_PREBUILD\");",
        PREBUILD,
    )?;
    splice(
        src,
        "    uint64_t t0 = bp_now(); int shown = 0;\n    // every pair handed",
        "    arch_batch_end();\n    int left =",
        POLL,
    )?;
    splice(
        src,
        "    uint64_t t0 = bp_now(), built0 = g_pb_built, arch0 = g_pb_archived; __block _Atomic long next = 0;",
        "    while (dispatch_group_wait(g, dispatch_time(DISPATCH_TIME_NOW, 10 *",
        "    uint64_t t0 = bp_now(), built0 = g_pb_built, arch0 = g_pb_archived;\n    dispatch_group_t g = feo_warm_launch(tasks, threads, 1);\n",
    )
}

const BUDGET: &str = r#"extern long feo_warm_max(const char *);
typedef struct {
    _Atomic int *stop, *active, *level;
    _Atomic uint64_t *events, *initial, *floor, *next;
} feo_warm_guard;
static const feo_warm_guard g_warm_guard = {
    &g_warm_budget_stop, &g_warm_budget_active, &g_warm_mp_level, g_mp_n,
    &g_warm_mp0, &g_warm_avail_floor, &g_warm_avail_next_ns
};
extern void feo_warm_begin(const feo_warm_guard *, int, int, const char *, uint64_t (*)(void));
extern int feo_warm_exceeded(const feo_warm_guard *, int, uint64_t (*)(void), uint64_t (*)(void), void (*)(int, uint64_t, uint64_t));
static long warm_max_lines(void) {
    return g_pre_tool ? 0 : feo_warm_max(getenv("DM_PSO_WARM_MAX"));
}
static void warm_budget_begin(int active) {
    int on = active && !g_pre_tool;
    feo_warm_begin(&g_warm_guard, on, TARGET_OS_IPHONE, on ? getenv("DM_NVN_MEM_PRESSURE") : NULL, warm_avail_bytes);
}
static void feo_warm_log_stop(int reason, uint64_t avail, uint64_t floor) {
    long lines = atomic_load(&g_warm_done);
    if (reason == 1) MLOG("pipeline prewarm: stopping early on OS memory pressure (%ld lines done)", lines);
    else MLOG("pipeline prewarm: stopping early at %llu MB memory headroom (floor %llu MB, %ld lines done)",
              (unsigned long long)(avail >> 20), (unsigned long long)(floor >> 20), lines);
}
static int warm_budget_exceeded(void) {
    return feo_warm_exceeded(&g_warm_guard, g_warm_avail_fn != NULL, bp_now, warm_avail_bytes, feo_warm_log_stop);
}
"#;

const RECORD: &str = r#"extern size_t feo_warm_rec_line(const char *, int, int, uint32_t *, uint32_t *, uint32_t *, _Atomic uint32_t *);
static void warm_rec_note_non_arch_line(NSString *line, int kind) {
    const char *u = line.UTF8String;
    os_unfair_lock_lock(&g_warm_rec_lock);
    size_t n = feo_warm_rec_line(u, kind, g_warm_rec_on && g_warm_rec_na_text, &g_warm_rec_na_lines,
                                 &g_warm_rec_na_rps, &g_warm_rec_na_cps, &g_warm_rec_uncacheable);
    if (n) [g_warm_rec_na_text appendBytes:u length:n];
    os_unfair_lock_unlock(&g_warm_rec_lock);
}
"#;

const PARSE: &str = r#"_Static_assert(sizeof(pso_skey) == 512 && offsetof(pso_skey, vs) == 0 && sizeof(((pso_skey *)0)->vs) == 24 &&
               offsetof(pso_skey, fs) == 24 && sizeof(((pso_skey *)0)->fs) == 24 && offsetof(pso_skey, vs_stage) == 48,
               "prewarm normalized row layout");
extern void *feo_warm_seen_new(void);
extern void feo_warm_seen_free(void *);
@interface WarmSeen : NSObject { @public void *state; } @end
@implementation WarmSeen
- (void)dealloc { feo_warm_seen_free(state); }
@end
static WarmSeen *warm_seen_new(void) {
    WarmSeen *s = [WarmSeen new];
    s->state = feo_warm_seen_new();
    return s;
}
static int feo_warm_decode(int mesh, const char *hex, pso_skey *sk) {
    if (mesh ? pso_mesh_skey_parse(hex, sk) :
        (pso_skey_parse(hex, sk) || !pso_formats_valid(sk->k.cfmt, sk->k.dfmt, sk->k.sfmt) || !pso_fz_valid(sk))) return 0;
    if (!g_pre_export) sk->k.samples = gpu_samples(sk->k.samples);
    return 1;
}
static int feo_warm_stage(const char *name, size_t len) {
    NSString *s = shmap_stage_only([[NSString alloc] initWithBytes:name length:len encoding:NSUTF8StringEncoding]);
    if (!s) return 0;
    if ([s isEqualToString:@"compute"]) return 1;
    if ([s isEqualToString:@"pixel"]) return 2;
    if ([s isEqualToString:@"geometry"]) return 3;
    if ([s isEqualToString:@"task"]) return 4;
    return [s isEqualToString:@"mesh"] ? 5 : 6;
}
extern void feo_warm_key_release(const void *);
static void feo_warm_emit(void *out, size_t i, int kind, const char *name, size_t len, const pso_skey *sk) {
    NSMutableArray<WarmTask *> *tasks = (__bridge NSMutableArray *)out;
    NSData *data = sk ? [[NSData alloc] initWithBytesNoCopy:(void *)sk length:sizeof *sk deallocator:^(void *bytes, NSUInteger n) {
        (void)n;
        feo_warm_key_release(bytes);
    }] : nil;
    if (i < tasks.count) { [tasks[i]->rs addObject:data]; return; }
    WarmTask *t = [WarmTask new];
    t->kind = kind;
    NSString *key = name ? [[NSString alloc] initWithBytes:name length:len encoding:NSUTF8StringEncoding] : nil;
    if (kind == 2) { t->key = key; t->stage = 5; }
    else {
        t->vkey = warm_key(sk->vs, sizeof sk->vs);
        t->fkey = warm_key(sk->fs, sizeof sk->fs);
        t->tkey = key;
        t->rs = [NSMutableArray arrayWithObject:data];
    }
    [tasks addObject:t];
}
typedef struct {
    void *out;
    _Atomic uint64_t *stale;
    long max, lines, skipped;
    size_t count;
    int seed, whole, capped;
    int (*decode)(int, const char *, pso_skey *);
    int (*stage)(const char *, size_t);
    void (*emit)(void *, size_t, int, const char *, size_t, const pso_skey *);
} feo_warm_list;
extern size_t feo_warm_parse(void *, feo_warm_list *, const void *, size_t, int);
static NSArray<WarmTask *> *warm_parse_datas_ex(NSArray<NSData *> *datas, NSArray<NSString *> *labels, long max_lines, long *lines, long *skipped, WarmSeen *seen, int seed_only) {
    NSMutableArray *tasks = seed_only ? nil : [NSMutableArray array];
    __attribute__((objc_precise_lifetime)) WarmSeen *s = seen ?: warm_seen_new();
    feo_warm_list list = {.out = (__bridge void *)tasks, .stale = &g_warm_skip_stale, .max = max_lines, .seed = seed_only,
        .whole = g_pre_tool || atomic_load_explicit(&g_warm_compile_only, memory_order_relaxed),
        .decode = feo_warm_decode, .stage = feo_warm_stage, .emit = feo_warm_emit};
    for (NSUInteger i = 0; i < datas.count && !list.capped; ++i) @autoreleasepool {
        NSData *data = datas[i];
        unsigned long n = feo_warm_parse(s->state, &list, data.bytes, data.length, i == 0);
        NSString *label = i < labels.count ? labels[i] : nil;
        if (!seed_only && label.length) MLOG("pipeline prewarm list %s: %lu lines", label.UTF8String, n);
    }
    if (!seed_only) {
        atomic_store(&g_warm_capped, list.capped);
        if (lines) *lines = list.lines;
        if (skipped) *skipped = list.skipped;
    }
    return tasks;
}
"#;

const ORDER: &str = r#"typedef struct {
    __unsafe_unretained NSString *shader, *task;
    NSUInteger rows, index;
    int kind;
} feo_warm_item;
extern void feo_warm_order(feo_warm_item *, size_t, long (*)(NSString *, NSString *, int));
static long feo_warm_cmp(NSString *a, NSString *b, int literal) {
    return literal ? [a compare:b options:NSLiteralSearch] : [a compare:b];
}
static NSArray<WarmTask *> *warm_order(NSArray<WarmTask *> *tasks) {
    NSUInteger n = tasks.count;
    if (n <= 1) return tasks;
    feo_warm_item *jobs = calloc(n, sizeof *jobs);
    if (!jobs) return tasks;
    for (NSUInteger i = 0; i < n; ++i) {
        WarmTask *t = tasks[i];
        jobs[i] = (feo_warm_item){t->kind == 2 ? t->key : t->vkey, t->tkey, t->rs.count, i, t->kind};
    }
    feo_warm_order(jobs, n, feo_warm_cmp);
    NSMutableArray *out = [NSMutableArray arrayWithCapacity:n];
    for (NSUInteger i = 0; i < n; ++i) [out addObject:tasks[jobs[i].index]];
    free(jobs);
    return out;
}
"#;

const WAIT: &str = r#"extern int feo_warm_wait(int, _Atomic int *, uint64_t (*)(void), int (*)(unsigned));
int mtl_warm_wait(int timeout_ms) {
    return feo_warm_wait(timeout_ms, &g_warm_running, bp_now, usleep);
}
"#;

const WORKERS: &str = r#"extern long feo_warm_done(long, long, long);
extern int feo_warm_show(uint64_t, long, long);
extern void feo_warm_worker(void *, long, int, _Atomic long *, _Atomic int *, _Atomic int *,
                            int (*)(void), int (*)(int), void (*)(void *, size_t));
static long warm_prog_done(const warm_prog_t *p) {
    return feo_warm_done(atomic_load(&g_warm_done), p->done0, p->total);
}
static int feo_warm_deferred(int wait) {
    WarmLater *wl = warm_later_take(wait);
    if (wl) warm_run_later(wl);
    return wl != nil;
}
static void feo_warm_run(void *ctx, size_t i) {
    warm_task(((__bridge NSArray *)ctx)[i]);
}
static dispatch_group_t feo_warm_launch(NSArray *tasks, int workers, int offline) {
    warm_later_reset();
    atomic_store(&g_warm_defer_on, 1);
    __block _Atomic long next = 0;
    dispatch_group_t g = dispatch_group_create();
    for (int w = 0; w < workers; ++w) dispatch_group_async(g, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        feo_warm_worker((__bridge void *)tasks, tasks.count, offline, &next, &g_gfx_teardown, &g_warm_stop,
                        warm_budget_exceeded, feo_warm_deferred, feo_warm_run);
    });
    return g;
}
"#;

const PREBUILD: &str = r#"extern int feo_warm_poll(uint64_t, int, int, _Atomic int *, _Atomic int *, _Atomic int *, _Atomic int *, _Atomic int *,
                          int (*)(void), uint64_t (*)(void), int (*)(unsigned), void (*)(const char *, long, long));
static int feo_warm_pending(void) {
    pthread_mutex_lock(&g_fn_mu);
    int n = g_pre_later_n;
    pthread_mutex_unlock(&g_fn_mu);
    return n;
}
static void prepare_prebuild(void) {
"#;

const POLL: &str = r#"    uint64_t t0 = bp_now();
    int shown = feo_warm_poll(t0, n, g_pre_tail_ms, &g_pre_running, &g_warm_stop, &g_pre_next, &g_pre_done,
                              &g_pre_flushing, feo_warm_pending, bp_now, usleep, front_progress);
"#;
