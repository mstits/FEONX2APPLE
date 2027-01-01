// SPDX-License-Identifier: MIT
// The reference and port use the same real PSO codec and Foundation objects.
// Stage names, counters and clock samples are synthetic and deterministic.
#import <Foundation/Foundation.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
typedef struct { char key[24]; int stage; } NvShader;
#include "nvn_pso_skey.h"

#define MLOG(...) do { printf(__VA_ARGS__); putchar('\n'); } while (0)
static int g_pre_tool, g_pre_export, g_warm_rec_on;
static uint32_t g_warm_rec_na_lines, g_warm_rec_na_rps, g_warm_rec_na_cps;
static _Atomic uint32_t g_warm_rec_uncacheable;
static os_unfair_lock g_warm_rec_lock = OS_UNFAIR_LOCK_INIT;
static NSMutableData *g_warm_rec_na_text;
static _Atomic uint64_t g_warm_skip_stale, g_mp_n[3];
static _Atomic int g_warm_compile_only, g_warm_capped, g_warm_budget_stop;
static uint64_t tick, avail;
static unsigned samples;
static uint64_t bp_now(void) { return tick; }
static uint64_t warm_avail_bytes(void);
static uint32_t gpu_samples(uint32_t n) { return n > 4 ? 4 : n; }
static NSString *shmap_stage_only(NSString *s) {
    if (!s.length || [s hasSuffix:@"_b"] || [s hasSuffix:@"_bgv"]) return nil;
    switch ([s characterAtIndex:0]) {
        case 'K': return @"compute";
        case 'G': return @"geometry";
        case 'V': return @"vertex";
        case 'F': return @"pixel";
        case 'T': return @"task";
        case 'M': return @"mesh";
        case 'D': return @"domain";
        default: return nil;
    }
}

// Keep real concurrent dispatch groups, with deterministic simulated times
// for progress refresh and final-compile timeouts on both sides.
#include <pthread.h>
@class WarmTask;
typedef NSNumber WarmLater;
typedef struct { long done0, total; uint64_t t0; int workers, shown; } warm_prog_t;
static _Atomic int g_warm_running, g_warm_stop, g_gfx_teardown, g_warm_defer_on;
static _Atomic int g_pre_running, g_pre_flushing, g_pre_next, g_pre_done;
static pthread_mutex_t g_fn_mu = PTHREAD_MUTEX_INITIALIZER;
static int g_pre_tail_ms, g_pre_later_n, deadline, handed, flush, steps, refresh;
static _Atomic int deferred[2], completed, task_hits[64];
static uint64_t g_pb_built, g_pb_archived;
static void warm_later_reset(void) {}
static void warm_task(WarmTask *);
static WarmLater *warm_later_take(int wait) {
    return atomic_fetch_sub(&deferred[wait], 1) > 0 ? @1 : nil;
}
static void warm_run_later(WarmLater *wl) { completed += wl.intValue; }
static int hybrid_on(void) { return 1; }
static void prebuild_skip_sweep(void) { abort(); }
static void arch_batch_begin(void) {}
static void arch_batch_end(void) {}
static void arch_adopt_prebuilt(void) { puts("adopt"); }
static int prepare_workers(void) { return 3; }
static int pso_prebuild(int workers, int mode, int qos) {
    assert(workers == 3 && !mode && qos == QOS_CLASS_USER_INITIATED);
    return 32;
}
static void front_progress(const char *title, long done, long total) {
    printf("%s %ld %ld\n", title ?: "end", done, total);
}
static int step_time(unsigned us) {
    tick += 1000ull * us;
    ++steps;
    assert(steps < 100);
    if (us == 2000) {
        if (steps >= deadline) g_warm_running = 0;
        return 0;
    }
    assert(us == 50000);
    g_pre_next = steps >= handed ? 32 : steps;
    g_pre_done = steps;
    g_pre_later_n = steps == handed;
    g_pre_flushing = steps >= flush;
    if (steps >= deadline) g_pre_running = 0;
    return 0;
}
static long refresh_once(dispatch_group_t group, dispatch_time_t deadline_ns) {
    (void)deadline_ns;
    dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
    return refresh-- > 0;
}
#define usleep step_time
#define dispatch_group_wait refresh_once
#include "entries.h"
#undef dispatch_group_wait
#undef usleep

static void warm_task(WarmTask *t) {
    assert(t->stage >= 0 && t->stage < 64 && g_warm_defer_on);
    ++task_hits[t->stage];
}

static void scheduling(unsigned r) {
    NSMutableArray *a = [NSMutableArray array];
    for (unsigned i = 0; i < r % 64; ++i) {
        WarmTask *t = [WarmTask new];
        t->stage = i;
        [a addObject:t];
    }
    int workers = 1 + r % 4;
    g_warm_budget_active = 0;
    g_warm_budget_stop = r % 17 == 0;
    g_gfx_teardown = r % 11 == 0;
    g_warm_stop = r % 13 == 0;
    g_warm_compile_only = 0;
    tick = (r % 25) * 50000000ull;
    for (int offline = 0; offline <= 1; ++offline) {
        refresh = 1;
        for (unsigned i = 0; i < 64; ++i) task_hits[i] = 0;
        deferred[0] = r % 7;
        deferred[1] = (r * 3) % 11;
        completed = 0;
        g_warm_done = r % 43;
        warm_prog_t prog = {.done0 = r % 6, .total = 32, .workers = workers};
        if (offline) offline_jobs(a, workers);
        else warm_prepare_run(a, &prog);
        printf("jobs %d %d %d %ld ", offline, completed, prog.shown, warm_prog_done(&prog));
        for (unsigned i = 0; i < 64; ++i) printf("%d", task_hits[i]);
        putchar('\n');
    }
    steps = 0;
    g_warm_running = r % 7 != 0;
    deadline = r % 31 + 1;
    int waited = mtl_warm_wait(r % 17 ? (int)(r % 28) : -1);
    printf("wait %d %d\n", waited, steps);
    g_pre_running = r % 11 != 0;
    g_pre_next = g_pre_done = g_pre_later_n = g_pre_flushing = steps = 0;
    g_pre_tail_ms = (r * 11) % 400;
    handed = 1 + r % 17;
    flush = handed + (r % 6);
    prepare_prebuild();
    printf("poll %d\n", steps);
}

static uint64_t sample(void) { ++samples; return avail; }
static uint64_t warm_avail_bytes(void) { return g_warm_avail_fn ? g_warm_avail_fn() : sample(); }

static void guard(unsigned r) {
    const char *limits[] = {NULL, "", "0", "1", "  +321", "12 ", "9a", "-123", "\v80", "9223372036854775807", "9223372036854775808"};
    const char *levels[] = {NULL, "0", "1", "2", "-1", "3", "", "x", "  1!"};
    const char *limit = limits[r % 11], *level = levels[r % 9];
    if (limit) setenv("DM_PSO_WARM_MAX", limit, 1); else unsetenv("DM_PSO_WARM_MAX");
    if (level) setenv("DM_NVN_MEM_PRESSURE", level, 1); else unsetenv("DM_NVN_MEM_PRESSURE");
    const uint64_t gib = 1ull << 30;
    uint64_t ws = r % 4 == 0 ? 0 : r % 4 == 1 ? 6 * gib - 1 : r % 4 == 2 ? 6 * gib : gib * 4;
    g_pre_tool = r % 17 == 0;
    printf("budget %u %ld %llu %d\n", r, warm_max_lines(),
        warm_mac_avail_bytes(ws, gib * (r % 7), (r * 91932957ull) % (8 * gib)),
        warm_skip_community(ws, r % 5, r % 7, r & 1, r % 3, g_pre_tool, r % 11 == 0, r % 13 == 0, r % 19 == 0));
    g_warm_done = r;
    g_mp_n[1] = r; g_mp_n[2] = r + 7;
    uint64_t start = r % 13 == 0 ? 0 : r % 7 == 0 ? gib + 1 : r * 38132511ull;
    avail = start;
    samples = 0;
    tick = 1;
    g_warm_avail_fn = r & 1 ? sample : NULL;
    warm_budget_begin(r % 23 != 0);
    printf("%d %d %llu %llu\n", g_warm_budget_active, g_warm_mp_level, g_warm_avail_floor, g_warm_mp0);
    for (unsigned i = 0; i < 10; ++i) {
        tick += i * 12500000ull;
        if (i == 1 && r % 3 == 1) g_mp_n[1]++;
        if (i == 2 && r % 3 == 2) g_mp_n[2]++;
        avail = i == 1 ? 0 : i == 2 ? g_warm_avail_floor : start / 10 * (10 - i);
        int stop = warm_budget_exceeded();
        printf("%d %d %u %llu\n", stop, g_warm_budget_stop, samples, g_warm_avail_next_ns);
    }
}

static void record(unsigned r) {
    g_warm_rec_on = r % 7 != 0;
    g_warm_rec_na_lines = r % 2 ? (4096 - r % 11) : 0;
    g_warm_rec_na_rps = g_warm_rec_na_cps = g_warm_rec_uncacheable = 0;
    g_warm_rec_na_text = r % 19 ? [NSMutableData data] : nil;
    for (unsigned i = 0; i < 29; ++i) {
        unsigned k = (i + r) % 11;
        NSString *line = k == 0 ? nil : k == 1 ? @"" : k == 2 ? @"\0ignored" :
            [NSString stringWithFormat:@"K%u\tλ%u\n", r, i];
        warm_rec_note_non_arch_line(line, (i + r) % 4);
    }
    printf("record %u %u %u %u %lu\n", g_warm_rec_na_lines, g_warm_rec_na_rps, g_warm_rec_na_cps,
        g_warm_rec_uncacheable, g_warm_rec_na_text.length);
    if (g_warm_rec_na_text.length) fwrite(g_warm_rec_na_text.bytes, 1, g_warm_rec_na_text.length, stdout);
}

static void order(NSArray<WarmTask *> *tasks) {
    NSArray *sorted = warm_order(tasks);
    assert(tasks.count == sorted.count);
    for (WarmTask *t in sorted) printf("%lu ", [tasks indexOfObjectIdenticalTo:t]);
    putchar('\n');
}

static void priorities(unsigned r) {
    NSArray *keys = @[@"V", @"V1", @"V2", @"V3", @"F", @"É", @"E\u0301", @"😀", @"", @"Me", @"T0", @"T1"];
    NSMutableArray *tasks = [NSMutableArray array];
    for (unsigned i = 0; i < (r * 47) % 107; ++i) {
        WarmTask *t = [WarmTask new];
        t->kind = 1 + (i + r * r + i / 5) % 3;
        if ((i + r) % 11) t->key = t->vkey = keys[(r * i + i / 3) % keys.count];
        if ((i + 3 * r) % 7) t->tkey = keys[(i * i + 3 * r) % keys.count];
        t->rs = [NSMutableArray array];
        for (unsigned j = 0; j < (r + 7 * i) % 9; ++j) [t->rs addObject:[NSData data]];
        [tasks addObject:t];
    }
    order(tasks);
}

static NSData *manifest(unsigned r, unsigned rows) {
    NSMutableData *data = [NSMutableData data];
    static const char header[] = "#comment\n\nx\nS\told\nC\t\nC\t\xff\nC\tV\nC\tK1\textra\nC\tK1\nC\tK2_b\nC\t\xef\xbb\xbfK2_b\nC\tK\0N\nC\t?\nM\tT\tF\tG\nR\tbad\n";
    [data appendBytes:header length:sizeof header - 1];
    const char *vs[] = {"V0", "V0_b", "G1_bgv", "G2_bgv", "V1", "V1", "V1", "V0", "?", "V1_bgv", "V2", ""};
    const char *ms[] = {"M0", "M1_b", "M2", "D", "V2", "?"};
    const char *fs[] = {"F0", "F1_b", "", "F0", "F0", "F2", "?", "V1", "\xff"};
    const char *ts[] = {"-", "T0", "T1_b", "", "?", "V1", "T0", "-"};
    for (unsigned i = 0; i < rows; ++i) {
        unsigned j = i + 19 * r;
        int mesh = j % 5 == 0;
        pso_skey sk = {0};
        strcpy(sk.vs, mesh ? ms[(j / 3) % 6] : vs[j % 12]);
        strcpy(sk.fs, fs[(j / 5) % 9]);
        sk.vs_stage = mesh ? (j % 2 ? 7 : 4) : j % 7 == 0;
        sk.fs_stage = 1;
        sk.k.cfmt[0] = j % 17 ? 70 : 999;
        sk.k.samples = (1u << (j % 4));
        sk.k.chmask = j;
        sk.k.a2c = j;
        sk.k.sb_checked = j % 2;
        sk.k.sparse = j % 3;
        sk.k.icb = j % 31 == 0;
        if (j % 41 == 0) { sk.fz = sk.fz_desc.kind = sk.fz_desc.fbmask = 1; sk.k.cfmt[0] = 13; }
        char hex[sizeof sk * 2 + 1], line[sizeof hex + 48];
        pso_skey_hex(&sk, hex);
        if (j % 23 == 0) hex[sizeof sk * 2 - 16] = 0;
        if (j % 47 == 0) hex[100] = 'x';
        int n = mesh ? snprintf(line, sizeof line, "M\t%s\t%s\n", ts[(j / 7) % 8], hex)
                     : snprintf(line, sizeof line, "R\t%s%s\n", hex, j % 4 ? "" : "\tignored");
        [data appendBytes:line length:n];
        if (j % 13 == 0) [data appendBytes:line length:n];
        if (j % 6 == 0) {
            n = snprintf(line, sizeof line, "C\tK%u_b\n", j);
            [data appendBytes:line length:n];
        }
    }
    [data appendBytes:"C\tKend" length:6];
    return data;
}

static void lists(unsigned r) {
    g_warm_skip_stale = 0;
    g_warm_compile_only = r % 3 == 1;
    g_pre_tool = r % 5 == 1;
    g_pre_export = r % 7 == 2;
    WarmSeen *seen = warm_seen_new();
    NSData *first = manifest(r, r % 61 + 7);
    NSData *second = manifest(r + 1, r % 32 == 0 ? 1025 : r % 47 + 5);
    NSArray *files = @[first, [NSData data], second];
    long cap = r % 4 == 0 ? 0 : r % 4 == 1 ? -1 : r % 29 + 1;
    for (unsigned i = 0; i < 3; ++i) {
        long lines = -7, skipped = -11;
        int seed = i == 0 && r % 2;
        NSArray *tasks = warm_parse_datas_ex(i == 0 ? @[first] : files, @[@"a", @"", @"b"], cap, &lines,
                                             &skipped, i == 2 ? nil : seen, seed);
        if (seed) assert(!tasks && lines == -7 && skipped == -11);
        printf("list %u %u %ld %ld %d %llu %lu\n", r, i, lines, skipped, g_warm_capped, g_warm_skip_stale, tasks.count);
        for (WarmTask *t in tasks) {
            printf("%d %d %s %s %s %s %lu\n", t->kind, t->stage, t->key.UTF8String ?: "-",
                   t->vkey.UTF8String ?: "-", t->fkey.UTF8String ?: "-", t->tkey.UTF8String ?: "-", t->rs.count);
            for (NSData *key in t->rs) fwrite(key.bytes, 1, key.length, stdout);
        }
        order(tasks);
    }
}

int main(void) {
    unsetenv("DM_PSO_PREBUILD");
    for (unsigned r = 0; r < 256; ++r) @autoreleasepool {
        scheduling(r);
        guard(r);
        record(r);
        priorities(r);
        lists(r);
    }
    return 0;
}
