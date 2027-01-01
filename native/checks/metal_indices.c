// SPDX-License-Identifier: MIT
// Synthetic replay. Use the pinned draw types, cache logic and teardown.
// Page tracking is deterministic and never changes actual page protections.
#include <arm_neon.h>
#include <assert.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "nvn_hmap.h"
#include "nvn_dirty.h"
#include "draws.h"

enum { MIB = 1 << 20, SIZE = 4 * MIB, PAGE = 4096 };
static uint8_t *pool;
static uint64_t base, tick, pages[SIZE / PAGE];
static uint64_t protects, spans, polls, clocks, logged, writes, pending_queries;
static int pending, tracked = 1, sparse, mutate_on_protect;
static uint64_t nvn_sparse_gen(void) { return sparse; }
static int pend_hits(uint64_t dst, uint64_t size) {
    assert(dst && size && size <= UINT64_MAX - dst);
    pending_queries++;
    return pending;
}
static void vk_gpu_write(uint64_t dst, uint64_t size) {
    (void)dst;
    assert(size);
    writes += size;
}
uint64_t nvn_dirty_now(void) {
    clocks++;
    return tick;
}
const void *nvn_dirty_span(const void *ptr, size_t size) {
    uint64_t off = (uintptr_t)ptr - base;
    assert(off < SIZE && size <= SIZE - off);
    spans++;
    return tracked ? pages : NULL;
}
void nvn_dirty_protect(const void *ptr, size_t size) {
    assert((uintptr_t)ptr >= base && (uintptr_t)ptr + size <= base + SIZE);
    protects++;
    if (mutate_on_protect) {
        // The scan must observe a write between the stamp and the first read.
        size_t off = (uintptr_t)ptr - base;
        pool[off] = UINT8_MAX;
        pages[off / PAGE] = ++tick;
        mutate_on_protect = 0;
    }
}
int nvn_dirty_since_span(const void *span, const void *ptr, size_t size, uint64_t stamp) {
    assert(span == pages);
    polls++;
    if (!tracked) return 1;
    size_t off = (uintptr_t)ptr - base;
    for (size_t i = off / PAGE; i <= (off + size - 1) / PAGE; i++)
        if (pages[i] > stamp) return 1;
    return 0;
}
void dm_log(const char *format, ...) {
    assert(strstr(format, "[RED] vertex conversion: the kept index range of"));
    va_list args;
    va_start(args, format);
    assert(va_arg(args, unsigned long long) == base + PAGE - 16);
    assert(va_arg(args, int) == 16);
    assert(va_arg(args, unsigned) == 0);
    assert(va_arg(args, unsigned) == 111);
    assert(va_arg(args, unsigned) == 0);
    assert(va_arg(args, unsigned) == 222);
    va_end(args);
    logged++;
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define MDIE(...) do { MLOG("FATAL " __VA_ARGS__); abort(); } while (0)
#include "cache.h"

static void release(void) {
#include "release.h"
}
static uint64_t seed;
static uint32_t next(void) {
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    return (uint32_t)(seed >> 11);
}
static void emit(uint64_t x) {
    assert(fwrite(&x, sizeof x, 1, stdout) == 1);
}

static void counters(void) {
    emit(g_ir.n); emit(g_ir_live); emit(g_ir_cand);
    emit(g_ir_node_n); emit(g_ir_node_cap);
    emit(g_vc_checks); emit(g_vc_bad); emit(logged);
    emit(protects); emit(spans); emit(polls); emit(clocks);
    emit(writes); emit(pending_queries);
}
// Compare links, live flags and region order independently of allocator
// addresses. Both pools are aligned to a whole level-1 region.
static void snapshot(void) {
    counters();
    for (int l = 0; l < 2; ++l) {
        ir_level *lv = &g_ir_lv[l];
        emit(lv->map.n); emit(lv->order_n); emit(lv->order_cap);
        for (uint32_t i = 0; i < lv->order_n; ++i) {
            emit(lv->order[i] - (base >> (l ? 20 : 12)));
            emit((uintptr_t)nvn_hm_get(&lv->map, &lv->order[i]));
        }
    }
    for (uint32_t i = 0; i < g_ir_node_n; ++i) {
        ir_node node = g_ir_nodes[i];
        emit(node.next); emit(node.e->lo - base); emit(node.e->n);
        emit(node.e->gpuw); emit(node.e->stamp); emit(node.e->seen);
        emit(node.e->mn); emit(node.e->mx);
    }
}
static void query(p_draw_idx d) {
    int64_t lo = 11, hi = 22;
    emit(vc_draw_range(NULL, &d, &lo, &hi));
    emit(lo); emit(hi);
}
static void write_gpu(uint64_t dst, uint64_t bytes) {
    vc_gpu_write(dst, bytes);
    emit(g_ir_live); emit(g_ir_cand);
}

static void scans(unsigned round) {
    for (int width = 1; width <= 4; width *= 2) {
        for (int i = 0; i < 48; ++i) {
            uint8_t *src = pool + (next() & 0xfffc);
            int count = i < 36 ? i : (int)(next() % 16384);
            uint32_t mn, mx, marker = next();
            ix_minmax(src, width, count, &mn, &mx);
            emit(mn); emit(mx);
            if (count) {
                unsigned at = round % 2 ? next() % count : (unsigned)count - 1;
                memcpy(&marker, src + at * width, width);
            }
            emit(ix_has_index(src, width, count, marker));
            emit(ix_has_index(src, width, count, UINT32_MAX));
        }
    }
    p_draw draw = {.first = INT32_MAX, .count = (int32_t)round, .ind = round % 3 == 1,
                   .mdi_cnt = round % 3 == 2};
    int64_t lo = 33, hi = 44;
    emit(vc_draw_range(&draw, NULL, &lo, &hi)); emit(lo); emit(hi);
}

static void session(unsigned round) {
    seed = 0xee712098cd91118dULL + round;
    ir_clear();
    p_draw_idx d = {.count = 16, .itype = 1, .ibuf = base + PAGE - 16,
                    .base_vertex = round & 1 ? INT32_MIN : INT32_MAX};
    query((p_draw_idx){.ibuf = UINT64_MAX - 1, .count = 2, .itype = 2});
    query((p_draw_idx){.ibuf = 0, .count = 1});
    query((p_draw_idx){.ibuf = base, .count = -1});
    query((p_draw_idx){.ibuf = base, .count = 0});
    query((p_draw_idx){.ibuf = base, .count = 1, .mdi_cnt = 1});
    query((p_draw_idx){.ibuf = base, .count = 1, .ind = 1});
    pending = 1; query(d); pending = 0;
    tracked = 0; query(d); tracked = 1;
    memset(pool + PAGE - 16, 0, 32);
    query(d); query(d);
    // A disjoint page changes the generation, then a real write refreshes
    // the contents without appending a second pair of reverse links.
    pages[5] = ++tick; query(d); query(d);
    pool[PAGE] = 111;
    pages[1] = ++tick; query(d);
    // Deliberately omit a synthetic dirty notification to exercise vc_check.
    pool[PAGE] = 222; query(d);
    pages[1] = ++tick; query(d);
    tracked = 0; ++tick; query(d); tracked = 1;
    write_gpu(d.ibuf - 4, 4);
    write_gpu(d.ibuf + 32, 32);
    write_gpu(d.ibuf, 0);
    write_gpu(UINT64_MAX - 3, 99);
    query(d);
    write_gpu(d.ibuf + 31, 1); query(d);
    write_gpu(d.ibuf + 31, 1); snapshot();
    d.ibuf = base + 16; query(d);
    write_gpu(base + PAGE - 1, 1); query(d);
    d.ibuf = base + MIB - 16384;
    d.count = 24576; query(d);
    write_gpu(d.ibuf + 49152, 8); query(d);
    write_gpu(d.ibuf + 49151, 1); query(d);
    snapshot();

    ir_clear();
    d = (p_draw_idx){.ibuf = base + 16, .count = 1, .itype = 2, .base_vertex = INT32_MAX};
    memset(pool + 16, 255, 4);
    pool[16] = 0;
    mutate_on_protect = 1;
    query(d);
    query(d);
    assert(!mutate_on_protect);
    snapshot();

    ir_clear();
    p_draw_idx draws[192];
    for (unsigned i = 0; i < 192; ++i) {
        unsigned off = next() % (SIZE - 131072) & ~3u;
        int itype = next() % 3;
        int count = 1 + next() % 256;
        if (i % 13 == 0) count = (int)((8 * PAGE + (i % 2)) >> itype) + 1;
        if (i % 17 == 0) { off &= ~(PAGE - 1u); count = (8 * PAGE) >> itype; }
        if (i % 5 == 0) off = (i % 32) * 64;
        draws[i] = (p_draw_idx){.ibuf = base + off, .count = count, .itype = itype,
                                .base_vertex = (int32_t)next()};
        query(draws[i]);
    }
    snapshot();
    for (unsigned i = 0; i < 192; ++i) {
        p_draw_idx q = draws[next() % 192];
        uint64_t n = (uint64_t)q.count << q.itype;
        uint64_t start = q.ibuf + next() % n;
        uint64_t bytes = i % 11 == 0 ? 256 * PAGE : 1 + next() % 128;
        write_gpu(start, bytes);
        query(q);
        sparse = i & 1;
        emit(tri_restart_present(&q, (const uint8_t *)q.ibuf, 1 << q.itype, 0x7f));
    }
    if (round & 1) write_gpu(base + MIB, UINT64_MAX);
    write_gpu(base, 16 * MIB);
    assert(!g_ir_live);
    snapshot();
    scans(round);
    if (round % 32 == 31) release();
}

static void rollover(void) {
    ir_clear();
    p_draw_idx d = {.itype = 2, .count = 1};
    uint32_t mn, mx;
    for (int i = 0; i < IR_MAX; ++i) {
        d.ibuf = base + 4 * i;
        assert(ix_range(&d, &mn, &mx));
    }
    assert(g_ir.n == IR_MAX && g_ir_live == IR_MAX);
    write_gpu(base + PAGE, 4);
    counters();
    d.ibuf = base + MIB;
    query(d);
    assert(g_ir.n == 1 && g_ir_node_n == 1);
    snapshot();
}

static void bench(const char *side) {
    uint32_t mn, mx;
    uint64_t sum = 0;
    clock_t t0 = clock();
    for (int i = 0; i < 384; ++i) {
        int width = 1 << (i % 3);
        uint8_t *src = pool + (next() % (SIZE - 65536) & ~3u);
        int count = 8192 + (next() & 8191);
        ix_minmax(src, width, count, &mn, &mx);
        sum += mn + mx + ix_has_index(src, width, count, UINT32_MAX);
    }
    clock_t t1 = clock();
    p_draw_idx draws[2048];
    for (int i = 0; i < 2048; ++i) {
        draws[i] = (p_draw_idx){.ibuf = base + (next() % (SIZE - PAGE) & ~3u),
                                .count = 128 + (int)(next() & 255), .itype = i % 3};
        assert(ix_range(&draws[i], &mn, &mx));
        sum += mn + mx;
    }
    for (int i = 0; i < 8192; ++i) {
        p_draw_idx *d = &draws[next() % 2048];
        if (i % 4 == 0) vc_gpu_write(d->ibuf, 4);
        if (ix_range(d, &mn, &mx)) sum += mn + mx;
    }
    clock_t t2 = clock();
    printf("%s %.6f %.6f %llu\n", side, (t1 - t0) * 1000. / CLOCKS_PER_SEC,
           (t2 - t1) * 1000. / CLOCKS_PER_SEC, (unsigned long long)(sum + g_ir_cand));
}
int main(int argc, char **argv) {
    assert(!posix_memalign((void **)&pool, MIB, SIZE));
    base = (uintptr_t)pool;
    seed = 0x719f3131d1f299abULL;
    for (size_t i = 0; i < SIZE / 4; ++i)
        ((uint32_t *)pool)[i] = next() & (argc == 3 ? 0x7f7f7f7f : UINT32_MAX);
    assert(vc_on());
    if (argc == 3) {
        seed += (unsigned)atoi(argv[2]);
        bench(argv[1]);
    } else {
        for (unsigned i = 0; i < 256; ++i) session(i);
        rollover();
        assert(logged == 8 * 20);
    }
    release();
    free(g_ir.keys); free(g_ir.vals);
    for (int i = 0; i < 2; ++i) {
        free(g_ir_lv[i].map.keys);
        free(g_ir_lv[i].map.vals);
    }
    free(pool);
    return 0;
}
