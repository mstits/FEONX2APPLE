// SPDX-License-Identifier: MIT
// CPU-only mock of the log bitmap and its retained pool table.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <limits.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include "dmsh_abi.h"

@protocol MTLBuffer <NSObject>
@property(nonatomic, readonly) void *contents;
@end
@interface TestBuffer : NSObject <MTLBuffer>
@property(nonatomic) void *contents;
@end
@implementation TestBuffer @end

static int timing;
static void emit(uint64_t x) {
    assert(fwrite(&x, sizeof x, 1, stdout) == 1);
}
static int observed_added, observed_shadowed, observed_refs, observed_unchecked;
static void observe(int added, int shadowed, int references, int unchecked) {
    if (timing) return;
    observed_added = added; observed_shadowed = shadowed;
    observed_refs = references; observed_unchecked = unchecked;
    emit(added); emit(shadowed); emit(references); emit(unchecked);
}
static uint64_t g_sub_serial;
static _Atomic uint64_t g_sub_serial_pub;
static os_unfair_lock g_mu = OS_UNFAIR_LOCK_INIT;
static struct { uint64_t born; } g_pools[] = { {100000}, {7000000} };
static int pool_peek(uint64_t addr) {
    os_unfair_lock_assert_owner(&g_mu);
    if (!timing) emit(addr);
    return (int)((addr >> 12) % 3) - 1;
}
static void nvn_shadow_writeback(uint64_t lo, uint64_t bytes) {
    assert(bytes);
    emit(lo); emit(bytes);
}
#define clock_gettime_nsec_np(clock) 123000000ULL
#define MLOG(...) do { if (!timing) printf(__VA_ARGS__); } while (0)
#define RED_ONCE(tag, ...) do { emit(tag); MLOG(__VA_ARGS__); } while (0)
#include "learn.h"
#undef clock_gettime_nsec_np

static uint64_t state;
static uint32_t next(void) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return state >> 9;
}

static uint32_t words[GML_WORDS];
static uint8_t entries[DMSH_GMEM_MAP_ENTRY * DMSH_GMEM_MAP_ENTRIES + 8];
static TestBuffer *bitmap, *table;
static void entry(unsigned index, uint64_t lo, uint64_t hi) {
    assert(index < DMSH_GMEM_MAP_ENTRIES);
    uint64_t pair[2] = {lo, hi};
    memcpy((uint8_t *)table.contents + index * DMSH_GMEM_MAP_ENTRY, pair, sizeof pair);
    words[index / 32] |= 1u << (index % 32);
}
static void reset(void) {
    retire();
    g_gml_free = nil;
    g_gml_logs = g_gml_miss = g_gsr_n = 0;
    g_gml_n = g_gml_stable = g_gml_over = g_gml_on = 0;
    g_gml_gen = 1;
    g_sub_serial_pub = g_sub_serial = 1;
    memset(words, 0, sizeof words);
}

static void capture(void) {
    int n = snapshot();
    emit(n);
    emit(g_gml_snap_key); emit(g_gml_snap_gen); emit(g_gml_snap_sub);
    emit(g_gml_snap_n); emit(g_gml_snap_raw_n);
    for (int i = 0; i < g_gml_snap_n; ++i) {
        emit(g_gml_snap_lo[i]); emit(g_gml_snap_hi[i]); emit(g_gml_snap_hot[i]);
    }
    assert(snapshot() == n);
    emit(g_gml_snap_key);
}
static void dump(void) {
    emit(g_gml_gen); emit(g_gml_logs); emit(g_gml_miss);
    emit(g_gml_n); emit(g_gml_stable); emit(g_gml_over);
    emit(g_gml_free.count);
    for (int i = 0; i < g_gml_n; ++i) {
        emit(g_gml_lo[i]); emit(g_gml_hi[i]); emit(g_gml_last_sub[i]);
    }
    capture();
}

static void insertions(unsigned seed) {
    reset();
    g_gml_stable = GML_STABLE;
    uint64_t base = (uint64_t)seed << 43;
    for (unsigned i = 0; i < 160; ++i) {
        uint64_t lo = base + 64 * (next() % 384), hi = lo + 1 + next() % 192;
        if (i % 8 == 0) hi = lo + 64;
        if (i % 11 == 0) lo = hi - 1;
        if (i % 23 == 0) gml_sub_reset();
        uint64_t age[] = {0, 1, 255, 256, 257, UINT64_MAX};
        uint64_t serial = age[next() % 6];
        pthread_mutex_lock(&g_gml_mu);
        int rc = gml_insert_locked(lo, hi, serial);
        pthread_mutex_unlock(&g_gml_mu);
        emit(rc); emit(g_gml_n); emit(g_gml_gen);
        if (i % 40 == 39) { g_sub_serial = serial; dump(); }
    }
    // Supply a noncanonical replay snapshot, including empty ranges and
    // duplicates, then vary submission, generation and raw length separately.
    g_gml_n = 2 + (int)(next() % 255);
    for (int i = 0; i < g_gml_n; ++i) {
        uint64_t a = seed % 2 ? next() % 200 : (uint64_t)(g_gml_n - i);
        g_gml_lo[i] = base + a * 16;
        g_gml_hi[i] = g_gml_lo[i] + next() % 49;
        g_gml_last_sub[i] = next() % 512;
    }
    g_sub_serial = 400;
    g_gml_gen++;
    capture();
    g_gml_n--;
    capture();
    g_sub_serial += 256;
    capture();
    retire();
    assert(!g_gml_snap_key && !g_gml_snap_n && !g_gml_last_sub[0]);
    capture();
}

static void completions(unsigned seed) {
    reset();
    table.contents = entries + seed % 8; // unaligned header reads
    uint64_t base = (uint64_t)seed << 32;
    g_gsr_n = seed % 16 ? next() % 200 : GSR_N + seed;
    for (uint64_t i = 0; i < g_gsr_n; ++i) {
        unsigned j = i % GSR_N;
        uint64_t a = base + (next() % 1000) * 256;
        g_gsr[j].lo = a; g_gsr[j].hi = a + 128;
        g_gsr[j].fence = next() % 80;
    }
    if (g_gsr_n > GSR_N) g_gsr[g_gsr_n % GSR_N].fence = seed & 16 ? 90 : 0;
    for (unsigned round = 0; round < 8; ++round) {
        if (round % 3 == 0) {
            memset(words, 0, sizeof words);
            entry(DMSH_GMEM_MAP_ENTRIES - 1, UINT64_MAX - 1, UINT64_MAX);
            entry(31, 0, 1); entry(32, 20, 18); entry(33, 20, 20);
            unsigned count = next() % 96;
            for (unsigned i = 0; i < count; ++i) {
                uint64_t lo = base + 128 * (next() % 2000);
                entry(next() % DMSH_GMEM_MAP_ENTRIES, lo, lo + next() % 513);
            }
        }
        int predicted = snapshot() >= 0;
        g_sub_serial_pub = g_sub_serial += round % 2 ? 256 : 1;
        NSMutableData *writes = (round + seed) % 3 ? [NSMutableData data] : nil;
        gml_read(bitmap, table, predicted, 40 + round, writes);
        emit(writes.length);
        const post_op *output = writes.bytes;
        for (unsigned i = 0; i < writes.length / sizeof *output; ++i) {
            emit(output[i].addr); emit(output[i].copy_end);
        }
        dump();
    }
    NvGmlLog *log = [NvGmlLog new];
    log->b = bitmap; log->map = table; log->predicted = 1;
    gml_writeback(@[log, log], 60);
    dump();
}

static void wrap(unsigned seed) {
    reset();
    g_gml_stable = GML_STABLE;
    g_gml_snap_key = UINT64_MAX;
    assert(snapshot() == 0 && g_gml_snap_key == 0);
    g_gsr_n = seed % 2 ? UINT64_MAX - seed : GSR_N + seed;
    uint64_t first = g_gsr_n - GSR_N;
    unsigned match = next() % (GSR_N - 1) + 1;
    int expected = 0;
    for (unsigned i = 0; i < GSR_N; ++i) {
        unsigned j = (first + i) % GSR_N;
        g_gsr[j].fence = i ? next() % 10 : (seed & 2 ? 5 : 4);
        if (i == match) g_gsr[j].fence = 5;
        expected += g_gsr[j].fence >= 5;
        g_gsr[j].lo = 32 * i;
        g_gsr[j].hi = 32 * i + 16;
    }
    uint64_t lo = 32 * match + (seed % 2 ? 16 : 15);
    entry(seed, lo, lo + 1);
    gml_read(bitmap, table, 1, 5, nil);
    assert(observed_added == 1 && observed_refs == expected);
    assert(observed_unchecked == !!(seed & 2) && observed_shadowed == !(seed % 2));
}

static void boundaries(void) {
    reset();
    assert(snapshot() == -1);
    g_gml_stable = GML_STABLE;
    assert(snapshot() == 0);
    g_sub_serial = 257;
    pthread_mutex_lock(&g_gml_mu);
    assert(gml_insert_locked(512, 768, 1) == 1);
    assert(gml_insert_locked(0, 256, 1) == 1);
    pthread_mutex_unlock(&g_gml_mu);
    assert(snapshot() == 2 && g_gml_snap_hot[0] == 0);
    uint64_t key = g_gml_snap_key;
    pthread_mutex_lock(&g_gml_mu);
    assert(gml_insert_locked(12, 42, 257) == 0);
    pthread_mutex_unlock(&g_gml_mu);
    assert(snapshot() == 2 && g_gml_snap_hot[0] && g_gml_snap_key == key + 1);
    pthread_mutex_lock(&g_gml_mu);
    assert(gml_insert_locked(256, 512, 257) == 1);
    pthread_mutex_unlock(&g_gml_mu);
    assert(snapshot() == 1 && g_gml_snap_hi[0] == 768);
    dump();

    reset();
    g_gml_stable = INT_MAX;
    g_gml_gen = g_gml_logs = g_gml_miss = g_gml_snap_key = UINT64_MAX;
    for (unsigned i = 0; i < DMSH_GMEM_MAP_ENTRIES; ++i) entry(i, 4 * i, 4 * i + 1);
    NSMutableData *writes = [NSMutableData data];
    gml_read(bitmap, table, 1, 0, writes);
    assert(g_gml_over && g_gml_n == GML_MAX && g_gml_stable == INT_MAX);
    assert(writes.length == DMSH_GMEM_MAP_ENTRIES * sizeof(post_op));
    assert(snapshot() == -1);
    gml_read(bitmap, table, 0, 0, nil);
    dump();
    gml_read(bitmap, table, 1, 0, writes);
    assert(writes.length == 2 * DMSH_GMEM_MAP_ENTRIES * sizeof(post_op));
    dump();
}

static uint64_t now(void) { return clock_gettime_nsec_np(CLOCK_PROCESS_CPUTIME_ID); }
static void benchmark(const char *side) {
    reset();
    timing = 1;
    enum { N = 2000, REBUILD = 4096, REPEAT = 200000, LOGS = 20000 };
    g_gml_stable = GML_STABLE;
    pthread_mutex_lock(&g_gml_mu);
    for (unsigned i = 0; i < N; ++i)
        assert(gml_insert_locked(4096 * i, 4096 * i + 128, 1) == 1);
    pthread_mutex_unlock(&g_gml_mu);
    uint64_t sum = 0, start = now();
    for (unsigned i = 0; i < REBUILD; ++i) {
        g_sub_serial++;
        sum += snapshot() + g_gml_snap_hot[i % N];
    }
    uint64_t rebuild = now() - start;
    start = now();
    for (unsigned i = 0; i < REPEAT; ++i) sum += snapshot();
    uint64_t repeat = now() - start;
    for (unsigned i = 0; i < 8; ++i) {
        unsigned page = i * 241;
        entry(i * 2301, 4096 * page, 4096 * page + 32);
    }
    g_gml_free = nil;
    start = now();
    for (unsigned i = 0; i < LOGS; ++i) gml_read(bitmap, table, 0, 0, nil);
    uint64_t logs = now() - start;
    // The oldest entry can still be live after the shadow ring wraps.
    // Alternate fences to exercise the partial-copy path on each pass.
    g_gsr_n = GSR_N + 123;
    for (unsigned i = 0; i < GSR_N; ++i) {
        g_gsr[i].fence = 7 + (i & 1);
        g_gsr[i].lo = i * 256;
        g_gsr[i].hi = g_gsr[i].lo + 64;
    }
    enum { PREDICTED = 512 };
    start = now();
    for (unsigned i = 0; i < PREDICTED; ++i) gml_read(bitmap, table, 1, 8, nil);
    uint64_t predicted = now() - start;
    printf("%s ns per 2k rebuild %.1f, reuse %.1f, sparse log %.1f, wrapped ring %.1f, sum %llu\n",
           side, (double)rebuild / REBUILD, (double)repeat / REPEAT, (double)logs / LOGS,
           (double)predicted / PREDICTED, sum + g_gml_logs + g_gml_snap_key);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        bitmap = [TestBuffer new]; bitmap.contents = words;
        table = [TestBuffer new]; table.contents = entries;
        if (argc > 1) benchmark(argv[1]);
        else {
            boundaries();
            for (unsigned i = 1; i <= 256; ++i) @autoreleasepool {
                state = i;
                insertions(i);
                completions(i);
                wrap(i);
            }
        }
        reset();
        bitmap = table = nil;
    }
    return 0;
}
