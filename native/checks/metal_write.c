// SPDX-License-Identifier: MIT
// Synthetic replay thread. Both sides run the renderer's range and lock code.
#include <assert.h>
#include <limits.h>
#include <os/lock.h>
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <time.h>

static uint64_t g_done, watermark, calls;
static unsigned mode = 1, failures;
static uint64_t ubwp_watermark(void) { ++calls; return watermark; }
static int mtl_ub_snap_mode(void) { return mode & 1 ? 2 : 1; }
static int mtl_b2t_snap_on(void) { return mode & 2; }
static int mtl_sb_snap_on(void) { return mode & 4; }
void *test_calloc(size_t n, size_t size) {
    if (failures) {
        --failures;
        return NULL;
    }
    return calloc(n, size);
}

static int fail_realloc;
void *test_realloc(void *p, size_t size) {
    if (fail_realloc) return NULL;
    return realloc(p, size);
}
#define realloc test_realloc
#define calloc test_calloc
#include "writes.h"
#undef calloc
#undef realloc

static gw_set reports[GWR_SETS];

static void emit(uint64_t value) {
    assert(fwrite(&value, sizeof value, 1, stdout) == 1);
}

static void query(uint64_t lo, uint64_t hi, uint64_t done) {
    emit(ubwp_since(lo, hi, done) |
         ubwp_since_exact(lo, hi, done) << 1 |
         gw_set_live(g_gwx, GW_BITS, lo, hi, done) << 2 |
         gw_set_live(reports, GWR_BITS, lo, hi, done) << 3 |
         gw_live_in(g_gwx, GW_BITS, lo, hi) << 4);
    emit(gw_set_fence(g_gwx, GW_BITS, lo, hi, done));
    emit(gw_set_fence(reports, GWR_BITS, lo, hi, done));
    emit(gwi_fence(&g_gww, lo, hi, done));
}

static void snapshot(int full) {
    emit(g_ubwp_cap); emit(g_ubwp_n); emit(g_ubwp_all); emit(calls);
    emit(g_gw_evict_fence); emit(g_gw_all);
    emit(g_ubwp_wide.n); emit(g_ubwp_wide.max_fence);
    for (int i = 0; i < g_ubwp_wide.n; i++) {
        emit(g_ubwp_wide.v[i].lo); emit(g_ubwp_wide.v[i].hi);
        emit(g_ubwp_wide.v[i].fence);
    }
    if (!full) return;
    // No padding, unused slots or pointers in the transcript.
    for (uint64_t i = 0; i < g_ubwp_cap; ++i) if (g_ubwp[i].fence) {
        emit(i); emit(g_ubwp[i].page); emit(g_ubwp[i].fence);
        emit(g_ubwp[i].mask); emit(g_ubwp[i].lo); emit(g_ubwp[i].hi);
    }
    for (unsigned j = 0; j < 2; ++j) {
        const gw_set *table = j ? reports : g_gwx;
        unsigned n = j ? GWR_SETS : GW_SETS;
        for (unsigned i = 0; i < n; ++i) {
            const gw_set *s = &table[i];
            if (!s->fence[0] && !s->over_fence) continue;
            emit(i); emit(s->over_fence);
            for (int k = 0; k < GW_WAYS; ++k) {
                emit(s->page[k]); emit(s->fence[k]);
            }
        }
        emit(UINT64_MAX);
    }
}

static void reset(void) {
    free(g_ubwp); g_ubwp = NULL;
    g_ubwp_cap = g_ubwp_n = g_ubwp_all = 0;
    gwi_clear(&g_ubwp_wide); gwi_clear(&g_gww);
    memset(g_gwx, 0, sizeof g_gwx);
    memset(reports, 0, sizeof reports);
    g_gw_all = g_gw_evict_fence = 0;
    g_done = watermark = calls = failures = 0;
    mode = 1;
}

static void edges(void) {
    failures = 1;
    ubwp_mark(4095, 4097, 8);
    assert(!failures && g_ubwp_n == 1 && g_ubwp_all == 8);
    assert(ubwp_since(20, 21, 7) && !ubwp_since(20, 21, 8));
    query(4096, 4096, 0);
    snapshot(1);
    reset();
    gw_put(0, 5, 13, 0);
    gw_put(4000, 4096, 11, 0);
    assert(ubwp_since(128, 192, 12) && !ubwp_since_exact(128, 192, 12));
    assert(ubwp_since_exact(4000, 4001, 12));
    gw_put(UINT64_MAX - 4097, UINT64_MAX, UINT64_MAX, 0);
    query(UINT64_MAX - 1, UINT64_MAX, UINT64_MAX - 1);
    query(UINT64_MAX - 5000, UINT64_MAX, UINT64_MAX);
    for (unsigned i = 0; i < 4096; ++i) query(i, i + 1, 12);
    for (unsigned i = 0; i < 64; ++i) {
        uint64_t a = 4096 + i * 64;
        gw_put(a + 16, a + 32, 20 + i, 0);
        query(a, a + 16, i);
        query(a + 16, a + 32, i);
        query(a + 32, a + 33, i);
    }
    gw_put(0, 64 * 4096, 90, 0);
    assert(g_ubwp_wide.n == 0);
    gw_put(1, 64 * 4096 + 1, 91, 0);
    assert(g_ubwp_wide.n == 1);
    query(64 * 4096, 64 * 4096 + 1, 90);
    query(64 * 4096 + 1, 64 * 4096 + 2, 90);
    snapshot(1);
    reset();
}

static void growth(void) {
    for (unsigned i = 0; i < 8192; ++i) ubwp_page(i, i + 1);
    assert(g_ubwp_cap == 16384 && !calls);
    failures = 1;
    ubwp_page(8192, 8193);
    assert(g_ubwp_all == 8193 && g_ubwp_n == 8192 && calls == 1);
    ubwp_page(8193, 8194);
    assert(g_ubwp_cap == 32768 && g_ubwp_n == 8193);
    snapshot(1);
    for (unsigned i = 8194; i <= 16384; ++i) ubwp_page(i, i + 1);
    watermark = 12000;
    ubwp_page(16385, 16386);
    assert(g_ubwp_cap == 32768 && g_ubwp_n == 4386);
    snapshot(1);
    reset();
}

static void collisions(void) {
    // All nine pages compete for a single seven-way set. The eighth
    // poisons that set only until its fence retires.
    uint64_t pg[9];
    for (uint64_t p = 1, n = 0; n < 9; ++p) {
        if (gw_slot(p) == gw_slot(1)) pg[n++] = p << 12;
    }
    for (unsigned i = 0; i < 8; ++i) gw_put(pg[i], pg[i] + 1, i + 1, 0);
    query(pg[8], pg[8] + 1, 7);
    query(pg[8], pg[8] + 1, 8);
    gw_put(pg[6], pg[6] + 1, 9, 6);
    gw_put(pg[8], pg[8] + 1, 10, 8);
    assert(g_gw_evict_fence == 1);
    snapshot(1);
    reset();
}

static uint64_t state;
static uint32_t next(void) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return state >> 11;
}

static void spans(unsigned seed) {
    int n = 0, sorted = 1;
    state = seed;
    for (unsigned i = 0; i < 1024; ++i) {
        uint64_t lo = 16 + next() % 65536, len = next() % 129;
        switch (seed % 6) {
        case 0: lo = 128 * (i + 1); break;
        case 1: lo = 128 * (1025 - i); break;
        case 2: lo = UINT64_MAX - 65536 - lo; break;
        case 3: lo = 16 * (next() % 50); break;
        case 4: lo = (next() % 256) * 16; len = 16; break;
        }
        int nn = gw_span_push(n, &sorted, lo, i % 113 ? lo + len : lo - 1);
        assert(nn >= 0);
        n = nn;
        if (i % 64 == 63) { emit(n); emit(sorted); emit(g_gw_span_cap); }
    }
    n = merge(n, sorted);
    emit(n);
    for (int i = 0; i < n; ++i) {
        assert(!i || g_gw_span[i - 1].hi < g_gw_span[i].lo);
        emit(g_gw_span[i].lo); emit(g_gw_span[i].hi);
    }
}

static void span_failures(void) {
    int sorted = 1;
    fail_realloc = 1;
    assert(gw_span_push(0, &sorted, 5, 6) == -1);
    assert(!g_gw_span && !g_gw_span_cap);
    fail_realloc = 0;
    for (int i = 0; i < 512; ++i)
        assert(gw_span_push(i, &sorted, 4 * i + 4, 4 * i + 6) == i + 1);
    fail_realloc = 1;
    assert(gw_span_push(512, &sorted, 0, 1) == -1);
    assert(sorted && g_gw_span_cap == 512 && g_gw_span[511].lo == 2048);
    assert(gw_span_push(512, &sorted, 1, 2048) == 512);
    assert(!sorted && merge(512, sorted) == 1);
    assert(g_gw_span[0].lo == 1 && g_gw_span[0].hi == 2050);
    fail_realloc = 0;
}

static void session(unsigned seed) {
    state = seed;
    mode = seed % 8;
    uint64_t origin = (uint64_t)seed << 28;
    for (unsigned i = 0; i < 128; ++i) {
        uint64_t f = i + 20;
        uint64_t lo = origin + (next() % 384) * 4096 + next() % 4096;
        uint64_t hi = lo + next() % 8193;
        switch (next() % 13) {
        case 0: hi = lo; break;
        case 1: hi = lo - 1; break;
        case 2: hi = lo + 64 * 4096; break;
        case 3: hi = lo + 65 * 4096; break;
        case 4: hi = lo + 1; break;
        case 5: hi = lo + 16; break;
        }
        if (i % 11 == 0) {
            g_done = i;
            watermark = i / 2;
            gww_prune(g_done);
            ubwp_wide_prune();
        }
        if (i % 19 == 0) {
            gwi_ent whole[] = {{lo, lo + 9, 0}, {lo + 100, lo + 130, 0}};
            gw_put_whole(whole, sizeof *whole, 2, f);
        }
        if (next() & 1) gw_put(lo, hi, f, g_done);
        else gw_put_in(reports, GWR_BITS, lo, hi, f, g_done);
        query(lo, hi, f - 1);
        query(lo - 1, lo, g_done);
        query(hi, hi + 1, next() % (f + 1));
        query(lo, hi, f);
        if (i % 32 == 0) snapshot(0);
    }
    snapshot(seed % 16 == 0);
    reset();
}

static void benchmark(const char *side) {
    state = 1234567;
    uint64_t sum = 0;
    uint64_t start = clock_gettime_nsec_np(CLOCK_PROCESS_CPUTIME_ID);
    for (unsigned i = 1; i <= 1000000; ++i) {
        uint64_t a = next() % (4096 * 5000);
        uint64_t b = a + (next() % 8192) + 1;
        uint64_t done = i > 512 ? i - 512 : 0;
        gw_put(a, b, i, done);
        sum += ubwp_since_exact(b, b + 4, done);
        sum += ubwp_since(a, b, done);
        sum += gw_set_live(g_gwx, GW_BITS, a, b, done);
        sum += gw_set_fence(g_gwx, GW_BITS, a, b, done);
    }
    uint64_t duration = clock_gettime_nsec_np(CLOCK_PROCESS_CPUTIME_ID) - start;
    printf("%s %.2f ns/write + 4 probes, sum %llu\n", side, duration / 1e6, sum);
    reset();
}

int main(int argc, char **argv) {
    if (argc > 1) benchmark(argv[1]);
    else {
        edges(); growth(); collisions(); span_failures();
        for (unsigned i = 1; i <= 256; ++i) { session(i); spans(i); }
    }
    free(g_gwi_tmp); free(g_gww.v); free(g_ubwp_wide.v);
    free(g_gw_span);
}
