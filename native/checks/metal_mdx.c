// SPDX-License-Identifier: MIT
// Differential fixture for CPU-side indirect draw masking in nvn_mtl.m.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

static uint64_t g_mdx_epoch, g_sub_serial;
static uint64_t sparse_gen;
static uint64_t nvn_sparse_gen(void) { return sparse_gen; }
static uint64_t nvn_sparse_backing_span(uint64_t addr, uint64_t bytes) {
    assert(bytes);
    return addr;
}
static void *realloc_or_die(void *p, size_t bytes, const char *what) {
    assert(what && bytes);
    p = realloc(p, bytes);
    assert(p);
    return p;
}

#include "mdx.h"

static uint64_t seed;
static uint64_t next(void) {
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    return seed;
}
static void emit(uint64_t n) {
    assert(fwrite(&n, sizeof n, 1, stdout) == 1);
}

static void span(uint64_t ind, int64_t stride, uint32_t n, uint64_t width) {
    uint64_t lo = 111, bytes = 222;
    emit(mdx_multi_span(ind, stride, n, width, &lo, &bytes));
    emit(lo);
    emit(bytes);
}
static void spans(unsigned round) {
    static const int64_t steps[] = {0, 1, -1, 16, -20, INT64_MAX, INT64_MIN, INT32_MIN};
    static const uint32_t counts[] = {0, 1, 2, 3, 65536, UINT32_MAX};
    for (unsigned s = 0; s < sizeof steps / sizeof *steps; ++s) {
        for (unsigned i = 0; i < sizeof counts / sizeof *counts; ++i) {
            span(round, steps[s], counts[i], round % 2 ? 16 : 20);
            span(UINT64_MAX - round, steps[s], counts[i], round);
            span(next(), steps[s], counts[i], UINT64_MAX - round);
        }
    }
    for (int i = 0; i < 64; ++i) {
        uint64_t ind = next(), width = next();
        int64_t stride = next();
        uint32_t count = next();
        span(ind, stride, count, width);
        span(ind, stride % 65536, count, width & 63);
    }
}

static void update(const uint8_t *p, uint64_t dst, uint64_t n) {
    g_mdx_epoch = g_mdx_ep;
    g_mdx_stop = (const uint8_t *)1;
    mdx_note_update(p, dst, n);
    emit(g_mdx_epoch);
    emit(g_mdx_stop == NULL);
}
static void ranges(unsigned round) {
    mdx_rng_reset();
    mdx_rng_finish();
    emit(mdx_rng_hits(1, UINT64_MAX));
    uint64_t base = 1024 + (next() & 4095);
    mdx_rng_add(0, 0, 8);
    mdx_rng_add(8, 0, 0);
    // Disjoint, reverse, adjacent, overlapping, equal starts and mixed.
    for (unsigned i = 0; i < 320; ++i) {
        uint64_t start = base + i * 64;
        uint64_t bytes = 16;
        switch (round % 6) {
        case 1: start = base + (320 - i) * 64; break;
        case 2: bytes = 64; break;
        case 3: start = base + next() % 20480; bytes = 1 + next() % 128; break;
        case 4: start = base + next() % 32 * 64; bytes = 1 + next() % 48; break;
        case 5: start = base + next() % 20480; bytes = 4; break;
        }
        mdx_rng_add(1, start, bytes);
        if (i == round) mdx_rng_finish();
    }
    mdx_rng_add(1, UINT64_MAX - 64, 64);
    mdx_rng_finish();
    emit(g_mdx_rng_n); emit(g_mdx_rng_cap);
    emit(g_mdx_unknown); emit(g_mdx_lo); emit(g_mdx_hi);
    for (int i = 0; i < g_mdx_rng_n; ++i) {
        mdx_rng r = g_mdx_rng[i];
        emit(r.lo); emit(r.hi);
        emit(mdx_rng_hits(r.lo - 1, r.lo));
        emit(mdx_rng_hits(r.hi - 1, r.hi));
        emit(mdx_rng_hits(r.hi, UINT64_MAX));
    }
    for (int i = 0; i < 128; ++i)
        update(NULL, base + next() % 20480, 4);
    update(NULL, 0, 1);
    update(NULL, UINT64_MAX, 1);
    update((const uint8_t *)1, 1, 0);
    sparse_gen++;
    update(NULL, g_mdx_lo, 1);
    sparse_gen--;
    mdx_rng_add(1, round % 2 ? 0 : UINT64_MAX, 1);
    mdx_rng_add(1, 1, 1);
    mdx_rng_finish();
    emit(g_mdx_unknown); emit(g_mdx_rng_n);
    emit(mdx_rng_hits(1, 2));
    update(NULL, 1, 1);
    g_mdx_epoch = g_mdx_ep;
}

static void probe(mdxr_ent q) {
    uint64_t out = 1, gpu = 2, len = 3, rg = 4;
    void *icb = NULL;
    emit(mdxr_find_icb(q.ind, q.cnt, q.stride, q.max_n, q.words, q.ibuf, q.itype,
        q.prim, q.use_icb, &out, &gpu, &len, &icb, &rg));
    emit(out); emit(gpu); emit(len); emit((uintptr_t)icb); emit(rg);
    emit(mdxr_find(q.ind, q.cnt, q.stride, q.max_n, q.words, NULL));
}
static void range_cache(unsigned round) {
    g_mdxr_n = 0;
    probe((mdxr_ent){0});
    g_mdxr_n = 1 + round % MDXR_SLOTS;
    for (int i = 0; i < g_mdxr_n; ++i) {
        mdxr_ent *e = &g_mdxr[i];
        e->ind = next(); e->cnt = next(); e->tag = g_mdx_tag;
        e->stride = next(); e->max_n = next(); e->words = next();
        e->ibuf = i ? next() : 0; e->itype = i ? i % 3 : 0;
        e->prim = i % 5; e->use_icb = i % 2;
        e->out = next(); e->ib_gpu = next(); e->ib_len = next();
        e->icb = (void *)(uintptr_t)(i + 1); e->icb_range_gpu = next();
        probe(*e);
    }
    mdxr_ent *last = &g_mdxr[g_mdxr_n - 1];
    // Every field participates in the key. Stale or different tags miss.
    mdxr_ent key = *last;
#define MUTATE(field) do { key.field ^= 1; probe(key); key.field ^= 1; } while (0)
    MUTATE(ind); MUTATE(cnt); MUTATE(stride); MUTATE(max_n); MUTATE(words);
    MUTATE(ibuf); MUTATE(itype); MUTATE(prim); MUTATE(use_icb);
#undef MUTATE
    last->tag--;
    probe(key);
    last->tag++;
    g_sub_serial++;
    probe(key);
    g_sub_serial--;
    // Duplicate keys must pick the earliest result.
    if (g_mdxr_n > 1) {
        *last = g_mdxr[0];
        last->out ^= 1;
        probe(*last);
    }
}

static void draw_cache(unsigned round) {
    // With the remaining key words zero, 46368 lands in the final bucket.
    // Occupy it and a varying run at the front to force a wrap in both tables.
    for (unsigned i = 0; i <= round; ++i) {
        unsigned j = i ? i - 1 : MDX_SLOTS - 1;
        g_mdx[j] = (mdx_ent){.tag = g_mdx_tag};
        g_mdx_c0[j] = (mdx_c0_ent){.tag = g_mdx_tag};
    }
    assert(mdx_slot(46368, 0, 0, 0) == g_mdx + round);
    assert(mdx_c0_slot(46368, 0) == g_mdx_c0 + round);
    const uint8_t *ret[32];
    for (unsigned i = 0; i < 32; ++i) ret[i] = (const uint8_t *)(next() >> 20);
    emit(mdx_site(NULL, NULL, 0));
    uint64_t site = mdx_site((const uint8_t *)(next() >> 20), ret, round % 33);
    emit(site);
    for (unsigned k = 0; k < 256; ++k) {
        uint64_t ind = next(), cnt = next(), ibuf = k % 3 ? next() : 0;
        uint8_t itype = k % 3;
        uint32_t words = (uint32_t)next(), idx = mdx_idx(words, k);
        mdx_ent *entry = mdx_slot_ib(ind, cnt, words, idx, ibuf, itype);
        emit(entry - g_mdx);
        *entry = (mdx_ent){ind, cnt, k, g_mdx_tag, ibuf, k + 1, k + 2, words, idx, itype};
        uint64_t out = 0, gpu = 0, len = 0;
        emit(mdx_find_sib(ind, cnt, words, k, ibuf, itype, &out, &gpu, &len));
        emit(out); emit(gpu); emit(len);
        emit(mdx_find_ex(ind, cnt, words, k + 1, &out));
        emit(mdx_slot(ind, cnt, words, idx) - g_mdx);
        mdx_c0_ent *c = mdx_c0_slot(ind, site);
        emit(c - g_mdx_c0);
        *c = (mdx_c0_ent){.ind = ind, .site = site, .tag = g_mdx_tag};
        emit(mdx_c0_slot(ind, site) - g_mdx_c0);
    }
}

static void bench(const char *side) {
    seed = 12345;
    uint64_t sum = 0;
    clock_t start = clock();
    for (int i = 0; i < 1024; ++i) {
        mdx_rng_reset();
        for (int j = 0; j < 512; ++j)
            mdx_rng_add(1, 1 + (next() & 65535), 16);
        mdx_rng_finish();
        for (int j = 0; j < 512; ++j) {
            uint64_t x = next() & 65535;
            sum += mdx_rng_hits(x, x + 4);
        }
    }
    printf("%s 1024 shuffled 512-range builds and 512 probes each %.3f ms (%llu hits)\n",
        side, (clock() - start) * 1000.0 / CLOCKS_PER_SEC, (unsigned long long)sum);
}
int main(int argc, char **argv) {
    if (argc == 2) bench(argv[1]);
    else for (unsigned round = 0; round < 256; ++round) {
        seed = 0x84222325cbf29ce4ULL + round;
        ++g_mdx_tag;
        g_mdx_ep = g_mdx_epoch;
        g_mdx_n = 1;
        spans(round); ranges(round); range_cache(round); draw_cache(round);
    }
    free(g_mdx_rng);
    return 0;
}
