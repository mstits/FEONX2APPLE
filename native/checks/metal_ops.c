// SPDX-License-Identifier: MIT
// Synthetic pool lifetimes for the pinned renderer and the installed adapter.
#include <assert.h>
#include <os/lock.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <time.h>
#include "nvn_hmap.h"

static os_unfair_lock g_mu = OS_UNFAIR_LOCK_INIT;
static _Atomic uint64_t g_pool_gen;
void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vfprintf(stderr, format, args);
    va_end(args);
}
#ifndef FEO_HOST
#define MDIE(...) do { dm_log(__VA_ARGS__); abort(); } while (0)
static void *realloc_or_die(void *p, size_t bytes, const char *what) {
    void *out = realloc(p, bytes);
    if (!out) MDIE("allocation failed for %s", what);
    return out;
}
#endif
#include "ranges.h"

#define CELL ((uintptr_t)1 << VRANGE_SHIFT)
static uint64_t state;
static uint32_t next(void) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return (uint32_t)(state >> 8);
}
static void order(unsigned *out, unsigned n, unsigned kind) {
    for (unsigned i = 0; i < n; ++i) out[i] = kind == 1 ? n - 1 - i : i;
    if (kind == 2) {
        for (unsigned i = n; i > 1; --i) {
            unsigned j = next() % i, tmp = out[i - 1];
            out[i - 1] = out[j];
            out[j] = tmp;
        }
    }
}

// Write raw scalar results and initialized entries, never allocator addresses.
static void emit(uint64_t word) {
    assert(fwrite(&word, sizeof word, 1, stdout) == 1);
}
static void unions(void) {
    emit(g_pool_gen);
    emit(g_addr_cap);
    emit(g_naddr);
    for (size_t i = 0; i < g_naddr; ++i) {
        emit(g_addr[i].lo); emit(g_addr[i].hi);
    }
    emit(g_vtouch_cap);
    emit(g_nvtouch);
    for (size_t i = 0; i < g_nvtouch; ++i) {
        emit(g_vtouch[i].lo); emit(g_vtouch[i].hi);
    }
}
static void update(uintptr_t lo, uintptr_t hi, int add) {
    if (add) {
        mtl_pool_addressed((void *)lo, hi - lo);
        emit(vtouch_add_locked(lo, hi));
    } else {
        mtl_pool_unaddress((void *)lo, hi - lo);
        vtouch_drop_range_locked(lo, hi);
    }
    emit(g_pool_gen);
    emit(addr_meets(lo, hi));
    emit(vtouch_overlaps(lo, hi));
}
static void addresses(uintptr_t base) {
    // Capacity growth on a split, exact repeats, touching both sides,
    // partial and complete deletion with a surviving tail.
    for (size_t i = 0; i < 256; ++i) {
        uintptr_t a = base + 128 * i;
        update(a, a + 64, 1);
        if (i == 63) {
            update(a + 4, a + 12, 0);
            update(a + 4, a + 12, 1);
        }
    }
    update(base + 16, base + 32, 0);
    unions();
    update(base + 16, base + 32, 1);
    update(base, base + 64, 1);
    update(base + 64, base + 128, 1);
    update(base + 12, base + 182 * 128 + 19, 0);
    update(base, base, 0);
    update(0, 0, 0);
    update(UINTPTR_MAX - 1, 1, 0);
    unions();
    for (unsigned i = 0; i < 192; ++i) {
        uintptr_t a = base + next() % 32768;
        uintptr_t b = a + 1 + next() % 2048;
        update(a, b, next() & 1);
        emit(addr_meets(a - 100, a));
        emit(vtouch_overlaps(b, b + 11));
        if (i % 32 == 31) unions();
    }
    free(g_addr); g_addr = NULL; g_naddr = g_addr_cap = 0;
    free(g_vtouch); g_vtouch = NULL; g_nvtouch = g_vtouch_cap = 0;
}
static void snapshot(const vrange_tab *t) {
    emit(t->n); emit(t->cap); emit(t->map.n); emit(t->cells.n);
    emit(t->large_n); emit(t->large_cap);
    for (size_t i = 0; i < t->n; ++i) {
        const vrange_ent *e = &t->ent[i];
        assert((uintptr_t)nvn_hm_get(&t->map, &e->key) == i + 1);
        emit(e->key); emit((uintptr_t)e->pool); emit(e->lo); emit(e->hi);
    }
    for (size_t i = 0; i < t->large_n; ++i) emit(t->large[i].key);
    for (size_t i = 0; i < t->cells.cap; ++i) {
        vrange_cell *c = t->cells.vals[i];
        if (!c) continue;
        emit(i); emit(c->n); emit(c->cap);
        for (size_t j = 0; j < c->n; ++j) emit(c->e[j].key);
    }
}
static void query(vrange_tab *t, uintptr_t a, uintptr_t b, unsigned mask) {
    uintptr_t lo = 11, hi = 22, min = 33;
    emit(vrange_find_max_ex(t, a, mask & 1 ? &lo : NULL, mask & 2 ? &hi : NULL,
                            mask & 4 ? &min : NULL));
    emit(lo); emit(hi); emit(min);
    emit(vrange_find_max(t, b, &lo, &hi));
    emit(lo); emit(hi);
    emit(vrange_overlaps(t, a, b));
    emit(vrange_covers(t, a, b));
}
static void free_cell(void *value) {
    vrange_cell *c = value;
    free(c->e); free(c);
}
static void clear(vrange_tab *t) {
    nvn_hm_clear(&t->cells, free_cell);
    nvn_hm_clear(&t->map, NULL);
    free(t->ent); t->ent = NULL; t->n = t->cap = 0;
    free(t->large); t->large = NULL; t->large_n = t->large_cap = 0;
}
static void indexed(vrange_tab *t, uintptr_t base, unsigned round) {
    const void *p = (void *)1, *q = (void *)2;
    query(t, base, base + 1, 7);
    // Same key, same upper bound, distinct start minima, and address edges.
    emit(vrange_put(t, 0, p, base, base + 10));
    emit(vrange_put(t, 0, p, base, base + 10));
    emit(vrange_put(t, 1, q, base + 2, base + 50));
    emit(vrange_put(t, 2, p, base + 1, base + 50));
    emit(vrange_put(t, UINT64_MAX, NULL, UINTPTR_MAX - CELL, UINTPTR_MAX));
    query(t, base + 4, base + 50, 7);
    query(t, UINTPTR_MAX - 1, UINTPTR_MAX, 7);
    emit(vrange_put(t, 1, q, base, base + 64 * CELL));
    emit(vrange_put(t, 2, q, base, base + 64 * CELL + 1));
    emit(vrange_put(t, 2, q, base + 1, base + 10));
    emit(vrange_put(t, 2, p, base + 1, base + 10));
    emit(vrange_put(t, 3, p, base, base));
    emit(vrange_put(t, 3, p, base + 1, base));
    snapshot(t);
    emit(vrange_drop_range(t, 0, UINTPTR_MAX));
    // Vary registration order across cell boundaries, then open a hole.
    uintptr_t start = base + CELL - 64 * 128;
    unsigned indices[129];
    order(indices, 129, round % 3);
    for (unsigned i = 0; i < 129; ++i) {
        unsigned k = indices[i];
        emit(vrange_put(t, k, k & 1 ? p : q, start + k * 128, start + (k + 1) * 128));
    }
    query(t, start, start + 129 * 128, 7);
    emit(vrange_del(t, round % 129, NULL, NULL));
    query(t, start, start + 129 * 128, 7);
    for (unsigned i = 0; i < 20; ++i) {
        emit(vrange_put(t, 512 + i, q, base + i, base + (65 + i) * CELL));
    }
    snapshot(t);
    emit(vrange_drop_pool(t, q));
    for (unsigned i = 0; i < 256; ++i) {
        uintptr_t a = base + (next() % 96) * CELL + next() % 4096;
        uintptr_t b = a + (next() % 8) * CELL + next() % 8192;
        uint64_t key = next() % 160;
        const void *pool = (void *)(uintptr_t)(next() % 8);
        uintptr_t lo = 11, hi = 22;
        switch (next() % 16) {
            case 0: emit(vrange_drop_pool(t, pool)); break;
            case 1: emit(vrange_drop_range(t, a, b)); break;
            case 2: emit(vrange_drop_range(t, b, a)); break;
            case 3: case 4:
                emit(vrange_del(t, key, i & 1 ? &lo : NULL, i & 2 ? &hi : NULL));
                emit(lo); emit(hi);
                break;
            case 5: emit(vrange_put(t, key, pool, a, b + 65 * CELL)); break;
            default: emit(vrange_put(t, key, pool, a, b)); break;
        }
        query(t, a, i % 7 ? b : b + 70 * CELL, i);
        if (i % 32 == 31) {
            query(t, b, a, i);
            query(t, b, b, i);
            snapshot(t);
        }
    }
    emit(vrange_drop_range(t, base + 38 * CELL, base + 110 * CELL));
    snapshot(t);
    clear(t);
    snapshot(t);
}

static int compare_ns(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}
static double median(uint64_t samples[256]) {
    qsort(samples, 256, sizeof *samples, compare_ns);
    return (samples[127] + samples[128]) / 2.;
}
static void bench(vrange_tab *t, const char *side, unsigned kind) {
    const char *names[] = {"ascending", "descending", "shuffled"};
    uint64_t unmap[256], cover[256];
    unsigned hits = 0;
    state = 0x76a77a818f17131dULL;
    for (unsigned r = 0; r < 256; ++r) {
        uintptr_t base = (1 + r) * CELL;
        unsigned n = 192 + r, indices[448];
        order(indices, n, kind);
        for (unsigned i = 0; i < n; ++i) {
            uintptr_t a = base + indices[i] * 128;
            vrange_put(t, i, NULL, a, a + 128);
            vtouch_add_locked(a, a + 64);
        }
        uint64_t before = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        vtouch_drop_range_locked(base + 1, base + (n - 8) * 128);
        unmap[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - before;
        assert(g_nvtouch == 9);
        before = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        for (unsigned i = 0; i < 16; ++i) {
            hits += vrange_covers(t, base + i, base + n * 128);
        }
        cover[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - before;
        clear(t);
        g_nvtouch = 0;
    }
    assert(hits == 256 * 16);
    printf("%s %s median ns per call: unmap %.1f, coverage %.1f\n",
           side, names[kind], median(unmap), median(cover) / 16.);
}
int main(int argc, char **argv) {
    vrange_tab t = {.map = {.klen = 8}, .cells = {.klen = 8}};
    if (argc > 1) {
        for (unsigned kind = 0; kind < 3; ++kind) bench(&t, argv[1], kind);
        free(g_vtouch);
    } else {
        for (unsigned round = 0; round < 256; ++round) {
            state = 0xa53310998f12943dULL + round;
            uintptr_t base = (1 + (next() % 65536)) * CELL;
            emit(round);
            addresses(base);
            indexed(&t, base, round);
        }
    }
    free(t.cells.keys); free(t.cells.vals);
    free(t.map.keys); free(t.map.vals);
    return 0;
}
