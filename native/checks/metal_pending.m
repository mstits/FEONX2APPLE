// SPDX-License-Identifier: MIT
// Run the same synthetic submissions through the pinned and installed tables.
#include <assert.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <time.h>

@protocol MTLBuffer
@property(readonly) void *contents;
@end

static int fail_at;
static void *test_resize(void *p, size_t len) {
    return fail_at && !--fail_at ? NULL : realloc(p, len);
}
static uint64_t probes;
#define realloc test_resize
#ifndef FEO_TIMING
#define GWI_T_READ() (++probes)
#endif
#include "pending.h"
#undef realloc

static void gml_sub_reset(void) {}
static uint64_t state, result;
static uint32_t next(void) {
    state ^= state >> 12;
    state ^= state << 25;
    state ^= state >> 27;
    return (uint32_t)((state * 0x2545f4914f6cdd1dull) >> 32);
}
static void mix(uint64_t x) {
    result = (result ^ x) * 0x100000001b3ull;
}
static void ranges(const gwi_set *w) {
    mix(w->n); mix(w->cap); mix(w->max_fence);
    for (int i = 0; i < w->n; i++) {
        gwi_ent r = w->v[i];
        assert(r.lo < r.hi && r.fence <= w->max_fence);
        assert(!i || w->v[i-1].hi < r.lo ||
               (w->v[i-1].hi == r.lo && w->v[i-1].fence != r.fence));
        mix(r.lo); mix(r.hi); mix(r.fence);
    }
}

static void release_tables(void) {
    free(g_gwi_tmp); g_gwi_tmp = NULL; g_gwi_tcap = 0;
    free(g_sbw_w.v); g_sbw_w = (gwi_set){0};
    free(g_sbwp); g_sbwp = NULL;
    free(g_sbw_list); g_sbw_list = NULL;
    g_sbw_cap = g_sbw_shift = 0;
    free(g_pend_lo); g_pend_lo = NULL;
    free(g_pend_hi); g_pend_hi = NULL;
    free(g_pend_kind); g_pend_kind = NULL;
    free(g_pend_upd); g_pend_upd = NULL;
    free(g_upd); g_upd = NULL;
    free(g_pend_node); g_pend_node = NULL;
    free(g_ubp_idx); g_ubp_idx = NULL;
    g_pend_cap = g_pnode_cap = 0;
    pend_reset();
}

static void failures(void) {
    assert(pend_put(0, 1ull << 61, 1) == -1 && g_pend_over);
    pend_reset();
    for (int k = 1; k <= 7; k++) {
        fail_at = k;
        assert(pend_put(8, 16, 1) == -1 && !fail_at && g_pend_over);
        assert(pend_last(8, 16) == -2 && pend_hits(0, 1));
        pend_reset();
        assert(pend_put(8, 16, 1) == 0 && pend_last(8, 16) == 0);
        release_tables();
    }
    for (int k = 1; k <= 2; k++) {
        fail_at = k;
        assert(sbw_record_range(0, 1 << 20, SBW_GPU) == 1 && !fail_at && g_sbw_over);
        assert(!g_sbw_w.n && !g_sbw_w.max_fence);
        pend_reset();
        assert(sbw_record_range(0, 1 << 20, SBW_GPU) == 1 && !g_sbw_over);
        int cap = g_sbw_w.cap;
        g_sbw_w.cap = 1;
        fail_at = 1;
        assert(sbw_record_range(1 << 22, 1 << 20, SBW_GPU) == 1 && g_sbw_over);
        assert(g_sbw_w.n == 1 && g_sbw_w.v[0].lo == 0 && g_sbw_w.v[0].hi == (1 << 20));
        g_sbw_w.cap = cap;
        release_tables();
    }
}

static void intervals(gwi_set *w, uint64_t base) {
    gwi_clear(w);
    assert(gwi_put(w, NULL, NULL, 1, 0, 42) == 1);
    for (unsigned i = 0; i < 96; i++) {
        uint64_t a[3*12], b[12], cursor = base + (next() & 8191);
        unsigned step = 1 + next() % 3, n = 1 + next() % 12;
        uint64_t *hi = step == 1 ? b : a + 1;
        for (unsigned j = 0; j < n; j++) {
            a[j*step] = cursor;
            hi[j*step] = cursor += 1 + next() % 80;
            cursor += next() % 64;
        }
        assert(gwi_put(w, a, hi, step, n, 1 + next() % 32));
        uint64_t lo = a[0] - 1, end = hi[(n-1)*step], since = next() % 34;
        mix(gwi_first(w, lo)); mix(gwi_live(w, lo, end, since));
        mix(gwi_fence(w, lo, end, since)); mix(gwi_fence(w, end, end+1, 0));
        mix(gwi_live(w, base, base + 20000, w->max_fence));
        ranges(w);
    }
    uint64_t lo = UINT64_MAX - 32, hi = UINT64_MAX;
    assert(gwi_put(w, &lo, &hi, 1, 1, UINT64_MAX));
    assert(gwi_fence(w, lo, hi, 0) == hi);
    ranges(w);
}

static void storage(uint64_t base, unsigned round) {
    assert(sbw_slot(base >> 12, 0) == -1);
    assert(sbw_record_range(base + 4090, 16, SBW_REPORT));
    assert(!sbw_hits(base, base + 8192));
    uint64_t span = (16ull + round) << 12;
    assert(!sbw_hits(base, base + span));
    assert(!sbw_hits_exact(base, base + span));
    assert(sbw_record_range(base + 24, 8, SBW_GPU));
    assert(sbw_hits(base, base + 1) && !sbw_hits_exact(base, base + 16));
    assert(sbw_hits_exact(base + 16, base + 17));
    assert(sbw_hits(base, 0));
    assert(!sbw_hits_exact(base, 0));
    assert(sbw_hits_exact(base - span, base + 17));
    assert(!sbw_hits_exact(base - span, base + 16));
    assert(!sbw_hits_exact(base + 32, base + span));
    for (unsigned i = 0; i < (round == 1 ? 19000u : 320u); i++) {
        uint64_t lo = base + (next() & (round == 1 ? 0xfffffff : 0x1fffff));
        int source = next() % 4 ? SBW_GPU : SBW_REPORT;
        uint64_t n = (source == SBW_REPORT || round == 1) ? 16 :
            (i % 8 ? 1 + next() % 16000 : (64u << 12) + next() % 3 - 1);
        mix(sbw_record_range(lo, n, source));
        mix(sbw_record_range(lo, n, source));
        mix(sbw_slot(lo >> 12, 0));
        uint64_t a = lo + (next() % 8192) - 4096;
        mix(sbw_hits(a, a + 32)); mix(sbw_hits_exact(a, a + 32));
        mix(sbw_hits_exact(a, a));
    }
    mix(g_sbw_cap); mix(g_nsbw); mix(g_sbw_shift);
    for (unsigned i = 0; i < g_nsbw; i++) {
        unsigned k = g_sbw_list[i];
        sbw_ent p = g_sbwp[k];
        assert(sbw_slot(p.page, 0) == (int)k && p.gen == g_pend_gen);
        mix(k); mix(p.page); mix(p.src); mix(p.lo); mix(p.hi);
    }
    ranges(&g_sbw_w);
    assert(!sbw_record_range(UINT64_MAX, 16, SBW_REPORT));
    assert(sbw_record_range(UINT64_MAX, round & 1, SBW_GPU));
    assert(!sbw_record_range(0, 16, SBW_GPU) && g_sbw_over);
}

static void pending(uint64_t base, unsigned round) {
    static uint8_t data[32] = {1, 2, 3, 4, 5, 6, 7, 8};
    uint64_t out = 0;
    int kind;
    assert(pend_put(base, 32, 1) == 0);
    g_upd[g_nupd] = (upd_ent){base, 0, NULL, data};
    g_pend_upd[0] = ++g_nupd;
    assert(pend_read(base, 8, &out, &kind) && kind == 1);
    mix(out);
    assert(!pend_read(base + 28, 8, &out, &kind) && kind == 1);
    assert(pend_put(base + 6, 1, 2) == 1);
    assert(!pend_read(base, 8, &out, &kind) && kind == 2);
    for (unsigned i = 0; i < (round == 1 ? 9300u : 256u); i++) {
        uint64_t lo = base + (next() & 0x7fffff);
        uint64_t n = i < 16 ? 1ull << (12 + i * 3) : next() % 70000;
        if (i % 41 == 20) n = 0;
        assert(pend_put(lo, n, 1 + next() % 3) == (int)i + 2);
        mix(pend_last(lo, n)); mix(pend_last(lo + n, 1));
        mix(pend_last(lo + n/2, 0));
        mix(pend_last(lo - 32, 64));
        mix(pend_last(lo, (8u + 56 * (i & 1)) << 12));
        mix(pend_last(lo, UINT64_MAX - lo + base + 1));
        mix(pend_chains(lo, lo + n));
    }
    mix(g_npend); mix(g_pend_cap); mix(g_pend_lv); mix(g_npnode); mix(g_pnode_cap);
    mix(g_pend_min_lo); mix(g_pend_max_hi);
    for (int i = 0; i < g_npend; i++) {
        mix(g_pend_lo[i]); mix(g_pend_hi[i]); mix(g_pend_kind[i]); mix(g_pend_upd[i]);
    }
    for (int i = 0; i < g_npnode; i++) {
        mix(g_pend_node[i].e); mix(g_pend_node[i].next);
    }
    for (int i = 0; i < PEND_HB; i++) {
        if (g_pend_hgen[i] == g_pend_gen) { mix(i); mix(g_pend_head[i]); }
    }
    assert(pend_put(UINT64_MAX, 0, 3) >= 0);
    assert(pend_put(UINT64_MAX, 1, 3) == -1 && pend_last(base, 1) == -2);
}

static void benchmark(const char *name) {
    uint64_t base = 0x100000000ull;
    state = 17;
    pend_reset();
    for (int i = 0; i < 8192; i++) {
        uint64_t a = base + i * 65536ull;
        assert(pend_put(a, 16384, 2) == i);
        assert(sbw_record_range(a, 8, SBW_GPU));
    }
    for (int i = 0; i < 1024; i++) {
        assert(sbw_record_range(base + (1ull << 32) + i * 524288ull, 524287, SBW_GPU));
    }
    for (int pass = 0; pass < 7; pass++) {
        uint64_t start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
        for (unsigned i = 0; i < 500000; i++) {
            uint64_t a = base + (next() & 8191) * 65536ull + (next() & 31);
            mix(pend_last(a, 8)); mix(sbw_hits_exact(a, a + 8));
            mix(gwi_live(&g_sbw_w, a + (1ull << 32), a + (1ull << 32) + 8, 0));
        }
        uint64_t elapsed = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start;
        printf("%s mixed lookup triplet %.2f ns (%llx)\n", name, elapsed / 500000., result);
    }
}

int main(int argc, char **argv) {
    if (argc > 1) { benchmark(argv[1]); release_tables(); return 0; }
    failures();
    gwi_set w = {0};
    for (unsigned round = 1; round <= 256; round++) {
        state = round * 0x9e3779b97f4a7c15ull;
        result = probes = 0;
        if (!(round % 16)) g_pend_gen = UINT32_MAX;
        pend_reset();
        uint64_t base = 0x100000000ull + ((uint64_t)next() << 12);
        intervals(&w, base);
        storage(base, round);
        pending(base, round);
        mix(g_hu_gen); mix(g_ubo_rc_gen); mix(g_pend_gen); mix(g_gwi_tcap);
        printf("%u %016llx %llu\n", round, result, probes);
    }
    free(w.v);
    release_tables();
    return 0;
}
