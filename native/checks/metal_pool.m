// SPDX-License-Identifier: MIT
// Synthetic instances of the renderer's actual pool table. No device objects.
#include <assert.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

@protocol MTLBuffer;
void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vfprintf(stderr, format, args);
    va_end(args);
}
#ifndef FEO_HOST
static void *realloc_or_die(void *p, size_t bytes, const char *what) {
    void *out = realloc(p, bytes);
    if (!out) {
        dm_log("allocation failed for %s", what);
        abort();
    }
    return out;
}
#endif
#include "pool.h"

enum { LIMIT = 512, ROUNDS = 256 };
static uint64_t state;
static uint32_t next(void) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return (uint32_t)(state >> 8);
}
static void append(uintptr_t lo, uintptr_t hi, int reach) {
    assert(g_npool < g_cap);
    g_pools[g_npool++] = (pool_ent){.lo = lo, .hi = hi, .reach = reach};
    pidx_insert_locked(g_npool - 1);
}
static void erase(int index) {
    pidx_before_swap_remove_locked(index, g_npool - 1);
    g_pools[index] = g_pools[--g_npool];
}
static void reset(void) {
    free(g_pidx);
    free(g_pidx_maxhi);
    free(g_pools);
    g_pidx = NULL;
    g_pidx_maxhi = NULL;
    g_pools = NULL;
    g_npool = g_cap = g_pidx_cap = g_pidx_ok = 0;
}
static void emit(uint64_t value) {
    assert(fwrite(&value, sizeof value, 1, stdout) == 1);
}
static void check(int snapshot) {
    emit(g_pidx_ok);
    emit(g_pidx_cap);
    emit(g_npool);
    if (!g_pidx_ok) return;
    assert(g_pidx_cap >= g_npool);
    uintptr_t high = 0;
    int seen[LIMIT] = {0};
    for (int k = 0; k < g_npool; ++k) {
        int id = g_pidx[k];
        assert(id >= 0 && id < g_npool && !seen[id]++);
        const pool_ent *p = &g_pools[id];
        if (k) {
            const pool_ent *prev = &g_pools[g_pidx[k - 1]];
            assert(prev->lo < p->lo || (prev->lo == p->lo && prev->hi >= p->hi));
        }
        if (p->hi > high) high = p->hi;
        assert(g_pidx_maxhi[k] == high);
    }
    if (snapshot && g_npool) {
        assert(fwrite(g_pidx, sizeof *g_pidx, g_npool, stdout) == (size_t)g_npool);
        assert(fwrite(g_pidx_maxhi, sizeof *g_pidx_maxhi, g_npool, stdout) == (size_t)g_npool);
    }
    emit(pidx_first_base_overlap(0));
    emit(pidx_first_base_overlap(UINTPTR_MAX));
    if (!g_npool) return;
    const pool_ent *p = &g_pools[next() % g_npool];
    emit(pidx_first_base_overlap(p->lo));
    emit(pidx_first_base_overlap(p->lo - 1));
    emit(pidx_first_base_overlap(p->hi));
    emit(pidx_first_base_overlap(p->hi - 1));
}
static void lifecycle(unsigned round) {
    state = 0x491cdaa575884077ULL + round;
    assert(g_plast == -1 && g_nspan == 0);
    check(1);
    pidx_sort();
    check(1);
    g_cap = LIMIT;
    g_pools = calloc(g_cap, sizeof *g_pools);
    assert(g_pools);
    uintptr_t base = round % 3 == 0 ? 0 : round % 3 == 1 ? UINTPTR_MAX - 0x100000 : (uintptr_t)next() << 24;
    // Build lazily, removing an entry before the first real sort.
    g_pidx_ok = 0;
    append(base, base + 512, REACH_END);
    append(base, base + 1024, REACH_SPAN);
    append(base + 128, base + 192, REACH_SHORT);
    erase(0);
    check(1);
    pidx_sort();
    check(1);
    unsigned count = 16 + next() % 240;
    for (unsigned i = 0; i < count; ++i) {
        unsigned slot = round % 5 == 0 ? i : round % 5 == 1 ? count - i : next() % 32;
        uintptr_t lo = base + slot * 256;
        uintptr_t hi = lo + (1 + next() % 8) * 64;
        int reach = (int)(next() % 4);
        if (round % 5 == 3) { lo = base; hi = base + 1024; }
        if (round % 5 == 4) reach = REACH_SPAN;
        append(lo, hi, reach);
        check(i % 16 == 0);
    }
    append(base, UINTPTR_MAX, REACH_SPAN);
    check(1);
    // Removing a covering range repairs all smaller prefix maxima.
    erase(g_npool - 1);
    check(1);
    g_pidx_ok = 0;
    pidx_sort();
    pidx_sort();
    check(1);
    // Stale index: both missing removed slot and missing moved slot must
    // fall back to a rebuild. Only replace IDs with valid table entries.
    for (int pass = 0; pass < 2; ++pass) {
        int missing = pass ? g_npool - 1 : 0;
        for (int k = 0; k < g_npool; ++k) {
            if (g_pidx[k] == missing) g_pidx[k] = 1;
        }
        erase(0);
        assert(!g_pidx_ok);
        check(1);
        pidx_sort();
        check(1);
    }
    while (g_npool) {
        int rm = round % 3 == 0 ? g_npool - 1 : round % 3 == 1 ? 0 : (int)(next() % g_npool);
        erase(rm);
        assert(g_pidx_ok);
        check(g_npool % 16 == 0);
    }
    // A strictly ordered run, followed by equal-start spans at both ends.
    g_pidx_ok = 0;
    for (unsigned k = 0; k < 12; ++k) append(k * 64, (k + 1) * 64, REACH_SPAN);
    pidx_sort();
    check(1);
    append(0, UINTPTR_MAX, REACH_SPAN);
    append(11 * 64, UINTPTR_MAX, REACH_SPAN);
    check(1);
    while (g_npool) erase(0);
    check(1);
    reset();
}
static int compare_ns(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}
static double median(uint64_t *ns) {
    qsort(ns, ROUNDS, sizeof *ns, compare_ns);
    return (ns[127] + ns[128]) / 2.;
}
static void bench(const char *side, int ordered) {
    uint64_t insert[ROUNDS], rebuild[ROUNDS], query[ROUNDS], removal[ROUNDS];
    uint64_t hits = 0;
    state = 0x6a8615b23937aa77ULL;
    g_cap = LIMIT;
    g_pools = calloc(g_cap, sizeof *g_pools);
    assert(g_pools);
    pidx_sort();
    for (int r = 0; r < ROUNDS; ++r) {
        uintptr_t address[LIMIT];
        for (int i = 0; i < LIMIT; ++i) address[i] = ordered ? (unsigned)i * 256 : next() % 65536;
        uint64_t t = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        for (int i = 0; i < LIMIT; ++i) append(address[i], address[i] + 256, i % 4);
        insert[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t;
        g_pidx_ok = 0;
        t = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        pidx_sort();
        rebuild[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t;
        t = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        for (int i = 0; i < LIMIT; ++i) hits += pidx_first_base_overlap(address[i] + 64);
        query[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t;
        t = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        while (g_npool) erase(g_npool / 2);
        removal[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t;
    }
    printf("%s %s median ns per pool: insert %.1f rebuild %.1f query %.1f remove %.1f (hits %llu)\n",
           side, ordered ? "ascending" : "random", median(insert) / LIMIT, median(rebuild) / LIMIT,
           median(query) / LIMIT, median(removal) / LIMIT, (unsigned long long)hits);
    reset();
}
int main(int argc, char **argv) {
    if (argc > 1) { bench(argv[1], 0); bench(argv[1], 1); }
    else for (unsigned r = 0; r < ROUNDS; ++r) lifecycle(r);
    return 0;
}
