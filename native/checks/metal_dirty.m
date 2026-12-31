// SPDX-License-Identifier: MIT
// Device-free differential fixture for deferred uniform updates.
#include <assert.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

@protocol MTLBuffer;
_Atomic uint64_t g_nvn_vp_gen;

// Repeat one backing region at multiple virtual offsets. Select a
// contiguous, segmented or unresolvable sparse mapping per session.
static unsigned mapping;
static int nvn_sparse_read_alias(uint64_t lo, uint64_t hi) {
    return mapping && lo < hi && !(lo & 0x40000000);
}
static uint64_t backing(uint64_t addr) {
    return 0x100000 + (addr & 0xffffff);
}
static uint64_t nvn_sparse_backing_span(uint64_t addr, uint64_t size) {
    return mapping == 1 && size ? backing(addr) : 0;
}
static int nvn_sparse_backing_address_hits(uint64_t a, uint64_t n, int (*test)(uint64_t, uint64_t)) {
    if (mapping == 3) return 1;
    if (mapping == 4) return test(UINT64_MAX - 3, 8);
    return test(backing(a), n / 2) || test(backing(a) + 0x2000000, n - n / 2);
}

#include "dirty.h"

#ifdef FEO_HOST
#define g_ubd_wide g_ubd_index.wide
#define g_ubd_pf g_ubd_store.pages
#define g_ubd_bm g_ubd_store.bitmap
#define g_ubd_memo g_ubd_store.memo
#endif

static uint64_t rng;
static unsigned next(void) {
    rng ^= rng << 13;
    rng ^= rng >> 7;
    rng ^= rng << 17;
    return (unsigned)(rng >> 11);
}

static void emit(uint64_t v) {
    assert(fwrite(&v, sizeof v, 1, stdout) == 1);
}

static void snapshot(void) {
    emit(g_ubd_ver); emit(g_ubd_hitn);
    emit(g_ubd_env_lo); emit(g_ubd_env_hi); emit(g_ubd_wide);
    emit(g_ubd_bm_base); emit(g_ubd_bm_anchored);
    emit(g_ubd_bm_n); emit(g_ubd_bm_over);
    emit(g_ubd_pf_n); emit(g_ubd_pf_full);
    emit(g_ubd_cov_over); emit(g_nubd_cov);
    emit(g_ubd_has_alias); emit(g_ubd_phys_unknown);
    emit(g_ubd_nprun); emit(g_ubd_sparse_gen);
    for (int i = 0; i < g_nubd_cov; ++i) {
        emit(g_ubd_cov[i].lo); emit(g_ubd_cov[i].hi);
    }
    for (int i = 0; i < g_ubd_bm_n; ++i) emit(g_ubd_bm_dirty[i]);
    // Emit all nonzero slots and their positions, including stale bits.
    for (unsigned i = 0; i < sizeof g_ubd_bm / sizeof *g_ubd_bm; ++i) {
        if (g_ubd_bm[i]) { emit(i); emit(g_ubd_bm[i]); }
    }
    emit(UINT64_MAX);
    for (unsigned i = 0; i < UBD_PF; ++i) {
        if (g_ubd_pf[i]) { emit(i); emit(g_ubd_pf[i]); }
    }
    emit(UINT64_MAX);
    for (unsigned i = 0; i < UBD_MEMO; ++i) {
        const ubd_memo_ent *m = &g_ubd_memo[i];
        if (m->ver != g_ubd_ver) continue;
        emit(i); emit(m->lo); emit(m->hi); emit(m->sgen); emit(m->shadow);
        emit((uint8_t)m->hits | (uint64_t)(uint8_t)m->covers << 8 |
             (uint64_t)(uint8_t)m->phits << 16 | (uint64_t)(uint8_t)m->ahits << 24);
    }
    emit(UINT64_MAX);
}

static void reset(void) {
    ubd_pf_reset();
    g_nubd = 0;
    ++g_ubd_ver;
    assert(!g_ubd_bm_n && !g_ubd_pf_n && !g_nubd_cov && !g_ubd_nprun);
}

static void add(uint64_t lo, uint64_t hi) {
    uint64_t p, q;
    assert(g_nubd < UBD_MAX && lo < hi);
    ubd_note_phys(lo, hi, !g_nubd, &p, &q);
    g_ubd[g_nubd++] = (ubd_ent){.lo = lo, .hi = hi, .plo = p, .phi = q};
    ubd_pf_add(lo, hi);
    ++g_ubd_ver;
}

static void probe(uint64_t lo, uint64_t hi) {
    int scan = ubd_hits_scan(lo, hi);
    int hits = ubd_hits(lo, hi);
    int covers = ubd_covers(lo, hi);
    int physical = ubd_overlaps_phys(lo, hi);
    int alias = ubd_alias_hits(lo, hi);
    assert(scan == hits);
    assert(ubd_hits(lo, hi) == hits && ubd_covers(lo, hi) == covers);
    emit(scan | hits << 1 | covers << 2 | physical << 3 | alias << 4);
    emit(g_ubd_hitn);
}

static void session(unsigned seed) {
    rng = (uint64_t)(seed + 3) * 0x9e3779b97f4a7c15ull;
    mapping = seed % 5;
    g_nvn_vp_gen = seed % 7 ? seed + 1 : 0;
    reset();
    uint64_t base = ((uint64_t)(next() & 0xffff) << 33) + ((uint64_t)(next() & 255) << 18);
    ubd_pf_add(base, base);
    ubd_pf_add(base + 1, base);
    probe(base, base);
    probe(base + 1, base);
    unsigned count = 64 + next() % 320;
    for (unsigned i = 0; i < count; ++i) {
        uint64_t lo = base + (next() % 1024) * 64;
        if (i % 7 == 0) lo += (uint64_t)(next() % 9) << 33;
        uint64_t hi = lo + 1 + next() % 256;
        add(lo, hi);
        if (i % 16 == 0) {
            probe(lo, hi);
            probe(lo - 1, hi);
            probe(lo ^ (1ull << 33), hi ^ (1ull << 33));
            probe(hi, hi + 1);
        }
    }
    for (unsigned i = 0; i < 192; ++i) {
        uint64_t a = base + (next() % 70000);
        uint64_t b = a + next() % 800;
        if (i & 1) emit(ubd_covers(a, b));
        probe(a, b);
    }
    probe(0, UINT64_MAX);
    // A generation change alone invalidates a shadow without any write.
    ubd_memo(base, base + 1)->shadow = seed + 1;
    assert(ubd_memo(base, base + 1)->shadow == seed + 1);
    ++g_nvn_vp_gen;
    assert(!ubd_memo(base, base + 1)->shadow);
    probe(base, base + 1);
    snapshot();
    reset();
    #include "reset.h"
    assert(!g_ubd_has_copy && !g_vbuf_ubd_ver && !g_vbuf_ubd_clean);
    snapshot();
}

static void edges(void) {
    mapping = 0;
    const uint64_t window = 1ull << 33, a = 3 * window;
    reset();
    add(a + 16, a + 32);
    add(a, a + 8);
    add(a + 32, a + 48);
    add(a + 8, a + 16);
    add(a + 1, a + 2);
    assert(g_nubd_cov == 1 && ubd_covers(a, a + 48));
    add(a - 4, a + 1);
    add(a + window - 8, a + window + 8);
    add(a + 64 * 4096, a + 65 * 4096);
    for (unsigned i = 0; i < 68; ++i) {
        uint64_t lo = a + i * 4096;
        for (unsigned j = 1; j <= 18; ++j) probe(lo, lo + j * 4096);
    }
    probe(a - 16, a + 4);
    probe(a + window - 2, a + window + 2);
    add(0, 1);
    add(UINT64_MAX - 10, UINT64_MAX);
    probe(0, 1);
    probe(UINT64_MAX - 11, UINT64_MAX);
    snapshot();
    reset();
    add(a, a + 17 * 4096);
    assert(!g_ubd_wide);
    add(a, a + 17 * 4096 + 1);
    assert(g_ubd_wide);
    snapshot();
    reset();
    // Force the occupancy cap and wraparound probes.
    add(a, a + 1);
    for (unsigned i = 0; i < 128; ++i) {
        uint64_t lo = 2 * window + i * 8 * 4096;
        add(lo, lo + 6 * 4096);
        probe(lo, lo + 1);
        probe(lo - 1, lo);
    }
    assert(g_ubd_pf_full);
    snapshot();
    reset();
    // Simulate superseded writes lingering in the filters. Force both
    // overflow paths, then use only the current entries for exact scans.
    for (unsigned i = 0; i < 2100; ++i) {
        uint64_t lo = a + ((uint64_t)i << 18);
        ubd_pf_add(lo, lo + 64);
    }
    assert(g_ubd_bm_over && g_ubd_cov_over);
    add(a + 32, a + 48);
    add(a + 16, a + 32);
    add(a, a + 16);
    probe(a, a + 48);
    probe(a, a + 49);
    probe(a + 48, a + 64);
    probe(a + (1u << 18), a + (1u << 18) + 64);
    snapshot();
    reset();
    snapshot();
}

static void sparse_edges(void) {
    const uint64_t a = 0x7000000000ull, other = a + (1ull << 33);
    mapping = 1;
    g_nvn_vp_gen = 10;
    reset();
    add(a, a + 32);
    g_ubd_hitn = UINT64_MAX;
    assert(ubd_hits(a, a + 1) && !g_ubd_hitn);
    assert(!ubd_alias_hits(a, a + 1));
    assert(ubd_alias_hits(other, other + 1));
    assert(!ubd_alias_hits(other + 32, other + 33));
    probe(other, other + 32);
    ++g_nvn_vp_gen;
    assert(ubd_alias_hits(other + 32, other + 33));
    snapshot();
    reset();
    mapping = 2;
    for (unsigned i = 0; i < UBD_PRUN_MAX / 2; ++i)
        add(a + i * 64, a + i * 64 + 32);
    assert(!g_ubd_phys_unknown && g_ubd_nprun == UBD_PRUN_MAX);
    assert(ubd_alias_hits(other, other + 32));
    assert(!ubd_alias_hits(other + 32, other + 64));
    add(a, a + 32);
    assert(g_ubd_phys_unknown && ubd_alias_hits(other + 32, other + 64));
    snapshot();
}

static void bench(const char *name) {
    reset();
    uint64_t base = 0x7000000000ull;
    for (unsigned i = 0; i < 160; ++i) add(base + 8192 * i, base + 8192 * i + 64);
    uint64_t sum = 0;
    uint64_t start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    for (unsigned i = 0; i < 3000000; ++i) {
        uint64_t lo = base + (i & 511u) * 4096;
        if (ubd_hits(lo, lo + 64)) sum += ubd_covers(lo, lo + 64);
    }
    uint64_t elapsed = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start;
    printf("Metal deferred %s %.2f ns/query, %llu covered\n", name, elapsed / 3000000.0, sum);
}

int main(int argc, char **argv) {
    if (argc > 1) {
        bench(argv[1]);
        return 0;
    }
    snapshot();
    for (unsigned i = 0; i < 256; ++i) session(i);
    edges();
    sparse_edges();
    return 0;
}
