// SPDX-License-Identifier: MIT
// Replay the same inputs against both observers, saving callback order,
// frame indices, exact floating-point values and history at each callback.
#include <assert.h>
#include <limits.h>
#include <math.h>
#include <stdio.h>
#include "nvn_obj.h"

extern void test_display(uint64_t frame, uint64_t slot, uint64_t period);
uint64_t g_t0_ns;
static uint8_t g_hold_ring[16];
static double g_ext_ms_ring[16];
static FILE *g_tsv;
static int fstep_hz(void);
#include "expected.inc"
_Static_assert(TWIN == 300, "presentation history length");

typedef struct {
    char name[32];
    uint64_t number;
    double value;
    unsigned count;
    double last, expected, interval;
} event;

typedef struct {
    unsigned count;
    double expected[TWIN], interval[TWIN], last;
} history;

typedef struct {
    unsigned size;
    event calls[32];
} trace;

static history h;
static trace logbook;
static struct {
    uint64_t ticket;
    double shown, previous, queue, target, lead, gap;
    int ticks, slow, queue_ready, link_ready, hz, fps;
} in;

static void note(const char *name, uint64_t number, double value) {
    assert(logbook.size < 32 && strlen(name) < sizeof(logbook.calls[0].name));
    event *e = &logbook.calls[logbook.size++];
    strcpy(e->name, name);
    e->number = number;
    e->value = value;
    e->count = h.count;
    e->last = h.last;
    unsigned index = (h.count - 1) % TWIN;
    e->expected = h.expected[index];
    e->interval = h.interval[index];
}

static int fstep_hz(void) {
    note("refresh", 0, in.hz);
    return in.hz;
}
int mtl_fps_target(void) {
    note("fps", 0, in.fps);
    return in.fps;
}
double mtl_presented_time(uint64_t n) {
    assert(n == in.ticket || n == in.ticket - 1);
    double value = n == in.ticket ? in.shown : in.previous;
    note("time", n, value);
    return value;
}
void mtl_ub_present(double interval) { note("ub", 0, interval); }
void dm_perf_present(double interval) { note("perf", 0, interval); }
int mtl_present_queue_ms(uint64_t n, double *out) {
    note("queue", n, in.queue_ready);
    if (in.queue_ready) *out = in.queue;
    return in.queue_ready;
}
int mtl_link_tick(uint64_t n, double *target, double *lead, int *ticks, double *gap) {
    note("tick", n, in.link_ready);
    if (in.link_ready) {
        *target = in.target;
        *lead = in.lead;
        *ticks = in.ticks;
        *gap = in.gap;
    }
    return in.link_ready;
}
static int slow_on(void) {
    note("slow_on", 0, in.slow);
    return in.slow;
}
static int frame_rec(void) {
    note("record", 0, 0);
    return g_tsv || slow_on();
}
static void trow(uint64_t f, const char *name, double value) { note(name, f, value); }
static void slow_emit(uint64_t f) { note("slow_emit", f, 0); }

#define g_presn h.count
#define g_pres_exp h.expected
#define g_pres_iv h.interval
#define g_pres_exp_last h.last
static void reference(uint64_t f, uint64_t slot, uint64_t period) {
    uint64_t pn = f + 1;
#include "reference.inc"
}

#include "accessors.inc"

static uint32_t seed = 0xad91ac53;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static void configure(unsigned round, unsigned step, uint64_t f) {
    unsigned k = round + step;
    in.ticket = f + 1 - 8;
    in.hz = round % 2 ? 120 : 60;
    const int fps[] = {30, 40, 60, 120};
    in.fps = fps[(k / 3) % 4];
    in.slow = !!(round & 1);
    g_tsv = (round & 2) ? stdout : NULL;
    in.queue_ready = k % 3 ? 1 : 0;
    in.link_ready = k % 5 ? 1 : 0;
    in.queue = next() / 1e8;
    in.target = g_t0_ns / 1e9 + next() / 1e7;
    in.lead = (int32_t)next() / 1e8;
    in.gap = next() / 1e8;
    in.ticks = step % 3 ? (int)next() : INT_MIN;
    in.shown = in.target + next() / 1e11;
    in.previous = in.shown - next() / 1e11;
    switch (k % 11) {
        case 0: in.shown = -1; break;
        case 1: in.shown = 0; break;
        case 2: in.previous = 0; break;
        case 3: in.previous = -1; break;
        case 4: in.previous = in.shown; break;
        case 5: in.previous = in.shown + 0.05; break;
        case 6: in.shown = NAN; break;
        case 7: in.previous = NAN; break;
        default: break;
    }
    for (unsigned i = 0; i < 16; ++i) {
        g_hold_ring[i] = (uint8_t)(next() >> 30);
        g_ext_ms_ring[i] = (k + i) % 3 ? next() / 1e8 : 0;
    }
}

static int compare(unsigned round, unsigned step, uint64_t frame, uint64_t slot, uint64_t period) {
    // Preserve padding in the structs as well as every measurement.
    history before, expected;
    trace calls;
    memcpy(&before, &h, sizeof before);
    memset(&logbook, 0, sizeof logbook);
    reference(frame, slot, period);
    memcpy(&expected, &h, sizeof expected);
    memcpy(&calls, &logbook, sizeof calls);
    memcpy(&h, &before, sizeof h);
    memset(&logbook, 0, sizeof logbook);
    test_display(frame, slot, period);
    if (memcmp(&expected, &h, sizeof h) || memcmp(&calls, &logbook, sizeof calls)) {
        fprintf(stderr, "display mismatch at session %u step %u, count %u / %u\n",
                round, step, expected.count, h.count);
        for (unsigned i = 0; i < 32; ++i) {
            event *a = &calls.calls[i], *b = &logbook.calls[i];
            if (!memcmp(a, b, sizeof *a)) continue;
            fprintf(stderr, "event %u %s %llu %a / %s %llu %a\n", i, a->name,
                    a->number, a->value, b->name, b->number, b->value);
            break;
        }
        return 1;
    }
    return 0;
}

int main(void) {
    for (unsigned round = 0; round < 256; ++round) {
        g_t0_ns = (uint64_t)next() * 1000000;
        g_t0_ns += next();
        uint64_t slot = g_t0_ns;
        memset(&h, 0, sizeof h);
        const unsigned starts[] = {0, 298, 300, UINT_MAX - 2};
        h.count = starts[(round / 4) % 4];
        for (unsigned step = 0; step < 48; ++step) {
            uint64_t f = step;
            if (step >= 16) f = (uint64_t)round * 300 + step;
            if (step >= 46) f = UINT64_MAX - (step - 46);
            uint64_t period = step % 5 ? 1000000000u / (30 + next() % 100) : 0;
            slot += period;
            if (step == 20) slot = 0;
            if (step == 22) slot = UINT64_MAX - 10;
            configure(round, step, f);
            if (compare(round, step, f, slot, period)) return 1;
        }
    }
    puts("NVN display timing matched 256 synthetic sessions and 12,288 observation steps");
}
