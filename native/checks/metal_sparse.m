// SPDX-License-Identifier: MIT
// Exercise the renderer's sparse reverse map without a Metal device.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

@protocol MTLTexture;
static pthread_mutex_t g_sp_mu = PTHREAD_MUTEX_INITIALIZER;
static void sp16_slot_free(uint32_t slot) { (void)slot; abort(); }
static void sp_release(uint32_t slot) { (void)slot; abort(); }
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

enum { ROUNDS = 256, BLOCKS = 128, MAX_PAGES = 512 };
typedef struct { uint64_t base; unsigned mode; } PageMap;
static uint64_t calls, last_address, last_size;
int nvn_sparse_pages(const void *pool, uint64_t a, uint64_t n, const uint8_t **out) {
    assert(!(a & 4095) && !(n & 4095));
    ++calls;
    last_address = a;
    last_size = n;
    if (!pool) return 0; // Failure leaves the output uninitialized.
    const PageMap *map = pool;
    for (uint64_t k = 0; k < (n >> 12); ++k) {
        uint64_t i = (a >> 12) + k;
        uint64_t b = map->mode == 1 ? i >> 4 : map->mode == 2 ? i % 5 : i * 37;
        uintptr_t page = ((map->base + (b % BLOCKS)) << 16) + ((i % 16) << 12);
        out[k] = (map->mode == 0 || (map->mode == 3 && i % 3 == 1)) ? NULL : (const uint8_t *)page;
    }
    return 1;
}
#include "sparse.h"

static uint64_t state;
static uint32_t next(void) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return (uint32_t)(state >> 8);
}
static void emit(uint64_t x) {
    assert(fwrite(&x, sizeof x, 1, stdout) == 1);
}
static void query(NvSparse *s, const uint64_t *blocks, int n, size_t cap) {
    uint32_t stack[MAX_PAGES + 1], *hits = NULL;
    assert(cap > 0 && cap <= MAX_PAGES);
    stack[cap] = UINT32_MAX;
    int any = sp_pidx_has_any(s, blocks, n);
    size_t count = sp_pidx_collect(s, blocks, n, stack, cap, &hits);
    assert(hits && stack[cap] == UINT32_MAX);
    assert((int)(count != 0) == any);
    assert(!count || count <= (size_t)s->layers * s->per_layer);
    emit(s ? s->pnode_n : 0); emit(any); emit(count); emit(hits != stack);
    for (size_t i = 0; i < count; ++i) {
        assert(hits[i] < s->layers * s->per_layer);
        assert(!i || hits[i - 1] < hits[i]);
    }
    assert(fwrite(hits, sizeof *hits, count, stdout) == count);
    if (hits != stack) free(hits);
}
static void check_all(NvSparse *s, uint64_t base) {
    uint64_t blocks[BLOCKS];
    for (unsigned i = 0; i < BLOCKS; ++i) {
        blocks[i] = base + i;
        query(s, &blocks[i], 1, 8);
    }
    query(s, blocks, BLOCKS, 256);
}
static void dirty(NvSparse *s, uint64_t base, int count) {
    uintptr_t pages[MAX_PAGES];
    uint64_t blocks[MAX_PAGES];
    for (int i = 0; i < count; ++i) {
        uint64_t b = base + (next() % BLOCKS);
        if (i && i % 3) b = pages[i - 1] >> 16;
        pages[i] = (b << 16) | (next() & 0xffff);
    }
    if (count > 4) { pages[0] = UINTPTR_MAX; pages[3] = 0; pages[4] = pages[0]; }
    int n = sp_dedup_blks(pages, count, blocks);
    assert(n >= 0 && n <= count);
    for (int i = 1; i < n; ++i) assert(blocks[i - 1] < blocks[i]);
    emit(n);
    assert(fwrite(blocks, sizeof *blocks, n, stdout) == (size_t)n);
    query(s, blocks, n, 1 + next() % 256);
}
static void virtual_range(NvSparse *s, unsigned tile, const PageMap *pool, uint64_t a, uint64_t n) {
    uint64_t before = calls;
    sp_pidx_set_vrange(s, tile, pool, a, n);
    emit(s->pnode_n);
    assert(calls == before + (n && !s->gpu));
    if (calls != before) {
        assert(last_address == (a & ~4095ull));
        assert(last_size == ((a + n + 4095) & ~4095ull) - last_address);
    }
}
static void lifecycle(NvSparse *s, unsigned round) {
    state = 0x2e4a39b07c976831ULL + round;
    uint64_t base = 1 + ((uint64_t)next() << 6);
    uint64_t shared[] = {base, base, base, base};
    PageMap map = {base, 1};
    s->is3d = round & 1;
    s->layers = s->is3d ? 1 : 2;
    s->per_layer = (150 + next() % 80) * (s->is3d ? 2 : 1);
    unsigned tiles = s->layers * s->per_layer;
    init_index(s, 0);
    query(nil, shared, 1, 256);
    query(s, NULL, 0, 256);
    query(s, NULL, -1, 1);
    assert(!sp_dedup_blks(NULL, -1, NULL));
    dirty(s, base, 0);
    dirty(s, base, 1);
    // Force bucket growth and scratch spills, including duplicates whose
    // unique result would have fit in caller scratch.
    for (unsigned i = 0; i < tiles; ++i) sp_pidx_set_contig(s, i, base << 16);
    assert(s->pnode_n == tiles);
    query(s, shared, 1, tiles);
    query(s, shared, 4, tiles);
    query(s, shared, 4, 1);
    sp_pidx_clear(s, tiles / 2);
    sp_pidx_clear(s, tiles / 2);
    sp_pidx_clear(s, 0);
    sp_pidx_clear(s, tiles - 1);
    query(s, shared, 1, 256);
    // A nonaligned physical tile straddles two blocks, including at wrap.
    for (unsigned i = 0; i < tiles; ++i) {
        uintptr_t p = ((base + next() % BLOCKS) << 16);
        if (i % 3) p += 1 + next() % 65535;
        sp_pidx_set_contig(s, i, p);
    }
    sp_pidx_set_contig(s, 0, UINTPTR_MAX);
    uint64_t edge[] = {UINTPTR_MAX >> 16, 0, UINT64_MAX};
    query(s, edge, 3, 1);
    check_all(s, base);
    static const uint64_t lengths[] = {0, 1, 4095, 4096, SP_TILE, 64 * 4096, 65 * 4096, 133 * 4096};
    for (unsigned i = 0; i < 128; ++i) {
        unsigned tile = next() % tiles;
        uint64_t a = (uint64_t)next() << 12;
        if (i & 8) a += next() % 4096;
        map.mode = (i / 16 + round) % 5;
        virtual_range(s, tile, i % 11 ? &map : NULL, a, lengths[i % 8]);
        if (i % 16 == 15) dirty(s, base, next() % MAX_PAGES);
        if (i % 7 == 0) sp_pidx_clear(s, next() % tiles);
    }
    check_all(s, base);
    dirty(s, base, MAX_PAGES);
    for (unsigned i = 0; i < tiles; ++i) sp_pidx_clear(s, i);
    assert(!s->pnode_n);
    check_all(s, base);
    virtual_range(s, tiles - 1, &map, UINT64_MAX - 4095, 8192);
    check_all(s, base);
    // A GPU-written texture never creates an index. Failed construction
    // can also release an object before the initialization call.
    NvSparse *gpu = [NvSparse new];
    gpu->gpu = 1; gpu->layers = gpu->per_layer = 1;
    init_index(gpu, 1);
    virtual_range(gpu, 0, &map, 0, 4096);
    sp_pidx_set_contig(gpu, 0, base << 16);
    sp_pidx_clear(gpu, 0);
    query(gpu, shared, 1, 256);
    NvSparse *partial = [NvSparse new];
    query(partial, shared, 1, 1);
}
static double median(uint64_t *ns) {
    qsort(ns, ROUNDS, sizeof *ns, sp_cmp);
    return (ns[127] + ns[128]) / 2.;
}
static void benchmark(const char *side) {
    uint64_t dedup[ROUNDS], collect[ROUNDS], remap[ROUNDS], total = 0;
    state = 0x5cdff62bb01e9c37ULL;
    NvSparse *s = [NvSparse new];
    s->layers = 1; s->per_layer = 1024;
    init_index(s, 0);
    PageMap map = {0x120000, 1};
    for (int r = 0; r < ROUNDS; ++r) {
        uintptr_t pages[MAX_PAGES];
        uint64_t blocks[MAX_PAGES];
        for (int i = 0; i < MAX_PAGES; ++i) pages[i] = (map.base << 16) + next() % (BLOCKS * SP_TILE);
        uint64_t start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        for (unsigned i = 0; i < s->per_layer; ++i)
            sp_pidx_set_vrange(s, i, &map, (i + r) * SP_TILE, SP_TILE);
        remap[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start;
        assert(s->pnode_n == s->per_layer);
        start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        int n = sp_dedup_blks(pages, MAX_PAGES, blocks);
        dedup[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start;
        uint32_t stack[256], *hits;
        start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        size_t count = sp_pidx_collect(s, blocks, n, stack, 256, &hits);
        collect[r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start;
        for (size_t i = 0; i < count; ++i) total += hits[i];
        if (hits != stack) free(hits);
    }
    printf("%s median ns per tile remap %.1f, per 512-page dedup %.1f, per collection %.1f (sum %llu)\n",
           side, median(remap) / 1024., median(dedup), median(collect), (unsigned long long)total);
}
int main(int argc, char **argv) {
    if (argc > 1) {
        @autoreleasepool { benchmark(argv[1]); }
    } else {
        for (unsigned r = 0; r < ROUNDS; ++r) {
            __weak NvSparse *released;
            @autoreleasepool {
                NvSparse *s = [NvSparse new];
                released = s;
                lifecycle(s, r);
            }
            assert(!released);
        }
    }
    return 0;
}
