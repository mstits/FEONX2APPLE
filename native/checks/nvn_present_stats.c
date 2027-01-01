// SPDX-License-Identifier: MIT
// Deterministic synthetic timing sources. Compare floating point rows bit for
// bit, as well as their order, rate counters, rings, logs and phase samples.
#include <assert.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <time.h>
#include "nvn_count.h"
#include "nvn_obj.h"
#include "nvn_dirty.h"
#include "timing.inc"

extern uint64_t port_collect(void *window, uint64_t t0);
extern void port_complete(uint64_t now);
const char *nvn_names[NVN_NFUNC];
void *nvn_real[NVN_NFUNC];
_Atomic uint64_t nvn_prof_ticks[NVN_NFUNC];
uint64_t g_t0_ns = 11000000000ull;

static _Atomic uint64_t g_frame, g_nvn_ns, g_sync_ns, g_acq_wait_ns, g_pq_wait_ns;
static _Atomic uint64_t g_sub_wall_ns, g_sub_cpu_ns, g_sub_instr;
static _Atomic uint64_t *const counters[] = {
    &g_nvn_ns, &g_sync_ns, &g_acq_wait_ns, &g_pq_wait_ns, &g_sub_wall_ns, &g_sub_cpu_ns, &g_sub_instr,
};
static unsigned trial;
static win_t window;
static uint64_t t0;
static pthread_t main_thread, other_thread;
static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;

typedef struct {
    uint64_t frame;
    char name[32];
    double value;
} row_t;
typedef struct {
    double samples[6][TWIN];
    unsigned counts[6];
    double heat[HRN];
    uint64_t heat_count;
} rings_t;
typedef struct {
    uint64_t result, counters[7], ticks[NVN_NFUNC];
    unsigned rows, clocks, packages, calls;
    uint8_t operations[80];
    row_t table[64];
    char profile[1280], note[512];
    int phase;
    uint64_t gpu_frame;
    double gpu, elapsed;
    rings_t rings;
} trace_t;
static trace_t trace, expected;

static void operation(uint8_t code) {
    assert(trace.calls < sizeof(trace.operations));
    trace.operations[trace.calls++] = code;
}

static void trow(uint64_t f, const char *name, double value) {
    assert(trace.rows < 64 && strlen(name) < 32);
    row_t *r = &trace.table[trace.rows++];
    r->frame = f;
    strcpy(r->name, name);
    r->value = value;
}

void dm_log(const char *fmt, ...) {
    assert(!trace.profile[0]);
    va_list args;
    va_start(args, fmt);
    int n = vsnprintf(trace.profile, sizeof(trace.profile), fmt, args);
    va_end(args);
    assert(n > 0 && (size_t)n < sizeof(trace.profile));
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
void dm_longframe_note(const char *message) {
    assert(!trace.note[0] && strlen(message) < sizeof(trace.note));
    strcpy(trace.note, message);
}

uint64_t now_ns(void) {
    operation(1);
    return t0 + 37000 + (trial % 71) * 19000 + 31017 * trace.clocks++;
}
uint64_t dm_nvn_frame_count(void) { return g_frame; }
static int frame_rec(void) {
    operation(2);
    return trial % 4 != 1;
}
static int present_itv(const win_t *w) {
    assert(w == &window);
    operation(3);
    return w->interval;
}

static uint64_t sample_clock(clockid_t clock) {
    assert(clock == CLOCK_THREAD_CPUTIME_ID);
    operation(4);
    return (uint64_t)trial * 1315129 + 31;
}
static pthread_t sample_thread(void) {
    operation(5);
    return trial % 17 < 4 ? other_thread : main_thread;
}
static int sample_usage(int who, struct rusage *out) {
    assert(who == RUSAGE_SELF);
    operation(6);
    uint64_t user = (uint64_t)trial * 9931, system = (uint64_t)trial * 811;
    out->ru_utime.tv_sec = user / 1000000;
    out->ru_utime.tv_usec = user % 1000000;
    out->ru_stime.tv_sec = system / 1000000;
    out->ru_stime.tv_usec = system % 1000000;
    return 0;
}

static uint64_t total(unsigned factor) {
    // The few deliberate discontinuities exercise unsigned counter resets.
    uint64_t frame = trial + 1;
    return frame * factor + trial % 11 + (trial == 876 ? UINT64_MAX / 3 : 0);
}

void mtl_stats(uint64_t *passes, uint64_t *draws) {
    operation(7);
    *passes = total(11);
    *draws = total(5621);
}
void mtl_bw(uint64_t *load, uint64_t *store, uint64_t *full) {
    operation(8);
    *load = total(48175997);
    *store = total(912339);
    *full = total(23);
}
uint64_t mtl_udc_saved_bytes(void) {
    operation(9);
    return total(7890717);
}
void mtl_args_stats(uint64_t *enc, uint64_t *reuse, uint64_t *patch) {
    operation(10);
    *enc = total(713); *reuse = total(17); *patch = total(60);
}
void mtl_use_stats(uint64_t *calls, uint64_t *skip) {
    operation(11);
    *calls = total(2433); *skip = total(976);
}
void nvn_dirty_stats(uint64_t *faults, uint64_t *preps) {
    operation(12);
    *faults = total(433); *preps = total(534);
}
void nvn_dirty_mp_stats(uint64_t *calls, uint64_t *pages, uint64_t *ns) {
    operation(13);
    *calls = total(47); *pages = total(611); *ns = total(653125);
}
void mtl_pkg_stats(uint64_t *uploads, uint64_t *reuploads) {
    operation(14);
    // Counters can advance between the TSV row and long-frame snapshot.
    unsigned further = trace.packages++ * (trial % 8);
    *uploads = total(81) + further; *reuploads = total(24) + 2 * further;
}
uint64_t mtl_upload_ns_take(void) { operation(15); return 8933 * (trial % 127); }
uint64_t mtl_upload_gpu_ns_take(void) { operation(16); return 39221 * (trial % 61); }
uint64_t mtl_drawable_ns_take(void) { operation(17); return 18931 * (trial % 31); }
void mtl_create_stats(uint64_t *lib, uint64_t *pso) {
    operation(18);
    *lib = total(67); *pso = total(144);
}
void mtl_create_ns(uint64_t *lib, uint64_t *pso) {
    operation(19);
    *lib = total(109251); *pso = total(2594421);
}
uint64_t mtl_upload_bytes(void) { operation(20); return total(4064443); }
void mtl_hybrid_stats(uint64_t *hybrid, uint64_t *made, uint64_t *none) {
    operation(21);
    *hybrid = total(121); *made = total(351); *none = total(63);
}
double mtl_gpu_ms(uint64_t frame) {
    operation(22);
    assert(frame + 8 == g_frame);
    if (trial % 19 == 1) return -1;
    if (trial % 41 == 2) return 72.625;
    if (trial % 83 == 3) return 16.7;
    return 3.0 + (trial % 31) / 4.0;
}
void mtl_ab_gpu(uint64_t frame, double gpu, double elapsed) {
    operation(23);
    assert(frame + 8 == g_frame && gpu >= 0 && !trace.phase);
    trace.phase = 1;
    trace.gpu_frame = frame;
    trace.gpu = gpu;
    trace.elapsed = elapsed;
}
int mtl_gpu_span(uint64_t frame, uint64_t *start, uint64_t *end) {
    operation(24);
    assert(frame + 8 == g_frame);
    *start = t0 - 113005123;
    *end = *start + 1553331;
    return trial % 5 != 0;
}
double mtl_gpu_queue_ms(uint64_t frame) {
    operation(25);
    assert(frame + 8 == g_frame);
    return trial % 7 == 1 ? -1 : (trial % 13) / 3.0;
}

#define clock_gettime_nsec_np sample_clock
#define pthread_self sample_thread
#define getrusage sample_usage
#include "accessors.inc"
static uint64_t reference(win_t *o, uint64_t t0) {
#include "collect.inc"
    return f;
}
static void reference_complete(void) {
#include "complete.inc"
}
#undef getrusage
#undef pthread_self
#undef clock_gettime_nsec_np

static void read_rings(rings_t *out) {
    memcpy(out->samples, g_tw, sizeof(g_tw));
    memcpy(out->counts, g_tn, sizeof(g_tn));
    memcpy(out->heat, g_hr, sizeof(g_hr));
    out->heat_count = g_hn;
}
static void restore_rings(const rings_t *in) {
    memcpy(g_tw, in->samples, sizeof(g_tw));
    memcpy(g_tn, in->counts, sizeof(g_tn));
    memcpy(g_hr, in->heat, sizeof(g_hr));
    g_hn = in->heat_count;
}

static void run(int port) {
    memset(&trace, 0, sizeof(trace));
    for (unsigned i = 0; i < 7; ++i)
        atomic_store(counters[i], trial * 28447ull + 157733 * i);
    for (unsigned i = 0; i < NVN_NFUNC; ++i) {
        uint64_t ticks;
        if (trial < 300) {
            // Equal high totals must stay in slot order.
            ticks = i >= 12 && i < 19 ? 93001 : 19;
        } else if (trial < 600) {
            ticks = i == 42 ? 5219 : 0;
        } else {
            ticks = (i * 21871ull + trial * 16127ull) % 129897;
        }
        if (trial == 1234 && i == 59) ticks = UINT64_MAX;
        atomic_store(&nvn_prof_ticks[i], ticks);
    }
    if (port) {
        trace.result = port_collect(&window, t0);
        port_complete(now_ns());
    } else {
        trace.result = reference(&window, t0);
        reference_complete();
    }
    for (unsigned i = 0; i < 7; ++i) trace.counters[i] = atomic_load(counters[i]);
    for (unsigned i = 0; i < NVN_NFUNC; ++i) trace.ticks[i] = atomic_load(&nvn_prof_ticks[i]);
    read_rings(&trace.rings);
}

static void compare(void) {
    if (!memcmp(&expected, &trace, sizeof(trace))) return;
    fprintf(stderr, "present stats mismatch at round %u, frame %llu\n", trial, g_frame);
    for (unsigned i = 0; i < 64; ++i) {
        row_t *a = &expected.table[i], *b = &trace.table[i];
        if (memcmp(a, b, sizeof(*a)))
            fprintf(stderr, "row %u expected %s %a received %s %a\n", i, a->name, a->value, b->name, b->value);
    }
    if (strcmp(expected.profile, trace.profile))
        fprintf(stderr, "profile expected <%s> received <%s>\n", expected.profile, trace.profile);
    if (strcmp(expected.note, trace.note))
        fprintf(stderr, "long frame expected <%s> received <%s>\n", expected.note, trace.note);
    exit(1);
}

// Keep two valid Darwin thread identifiers alive while selecting the
// presenting thread deterministically. Neither thread performs real work.
static void *idle(void *unused) {
    (void)unused;
    assert(!pthread_mutex_lock(&gate));
    assert(!pthread_mutex_unlock(&gate));
    return NULL;
}

int main(int argc, char **argv) {
    assert(argc == 2);
    int submit = atoi(argv[1]);
    static char names[NVN_NFUNC][48];
    for (int i = 0; i < NVN_NFUNC; ++i) {
        snprintf(names[i], sizeof(names[i]), "nvnSynthetic%03d", i);
        nvn_names[i] = i == submit ? "nvnQueueSubmitCommands" : names[i];
    }
    main_thread = pthread_self();
    assert(!pthread_mutex_lock(&gate));
    assert(!pthread_create(&other_thread, NULL, idle, NULL));
    t0 = g_t0_ns + 250000000;
    unsigned profiles = 0, warnings = 0;
    static rings_t start;
    for (trial = 0; trial < 2048; ++trial) {
        // Exercise both steady 30/60 Hz runs and isolated CPU/GPU delays.
        uint64_t step = trial % 23 == 3 ? 71234567 :
                        trial % 503 >= 243 ? 33333333 : 16666667;
        t0 += step + (trial * 3187) % 30004;
        g_frame = trial + (trial >= 777 ? 11 : 0);
        window.interval = (int)(trial % 6);
        int enabled = trial % 11 != 0 || (g_frame + 1) % TWIN == 0;
        nvn_real[0] = enabled && (trial & 1) ? &window : NULL;
        nvn_real[1] = enabled && !(trial & 1) ? &window : NULL;

        read_rings(&start);
        run(0);
        memcpy(&expected, &trace, sizeof(expected));
        restore_rings(&start);
        run(1);
        compare();
        profiles += trace.profile[0] != 0;
        warnings += trace.note[0] != 0;
    }
    assert(profiles == 6 && g_hn > HRN);
    const char *setting = getenv("DM_LONGFRAME");
    if (setting && !strcmp(setting, "0")) assert(!warnings);
    else assert(warnings > 100);
    assert(!pthread_mutex_unlock(&gate));
    assert(!pthread_join(other_thread, NULL));
}
