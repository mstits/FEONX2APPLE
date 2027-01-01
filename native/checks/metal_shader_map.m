// SPDX-License-Identifier: MIT
// Synthetic shader labels only. Use the original Foundation dictionaries and
// lookups on both sides. No file, shader library or Metal object is opened.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "dmsh_abi.h"

// CPU-only objects implementing the two properties consumed by c1_store.
#include <os/lock.h>
@protocol MTLBuffer
@property(readonly) void *contents;
@property(readonly) uint64_t gpuAddress;
@end
@interface TestBank : NSObject<MTLBuffer> {
@public
    NSMutableData *data;
    uint64_t serial;
}
@end
@implementation TestBank
- (void *)contents { return data.mutableBytes; }
- (uint64_t)gpuAddress { return serial << 24; }
@end
@interface BankFactory : NSObject { uint64_t next; }
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(unsigned)options;
@end
@implementation BankFactory
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(unsigned)options {
    assert(options == 0);
    TestBank *b = [TestBank new];
    b->data = [NSMutableData dataWithLength:n];
    b->serial = ++next;
    return b;
}
@end
static BankFactory *g_dev;
enum { MTLResourceStorageModeShared = 0 };
static void res_add(id<MTLBuffer> b) { assert(b.contents); }
#define MDIE(...) abort()

@interface MslSibLib : NSObject {
@public
    int c1_full_valid;
    NSMutableSet<NSString *> *c1_full;
}
@end
@implementation MslSibLib @end
@interface NvShader : NSObject {
@public
    struct { uint8_t *c1; size_t c1_len; int has_c1; } rf;
    id<MTLBuffer> c1buf;
    int c1_zero, geo_vertices; uint8_t msl_lib;
    const char *key;
    uint64_t c1_gpu;
    size_t c1off;
}
@end
@implementation NvShader @end
static NSArray<MslSibLib *> *g_sib_libs;
#include "entries.h"

static uint64_t seed;
static uint32_t next(void) {
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    return (uint32_t)(seed >> 8);
}
static void begin(void) {
    g_sib_libs = @[[MslSibLib new], [MslSibLib new]];
    g_shmap_tbl_owner = [NSMutableDictionary dictionary];
    g_shmap = g_shmap_tbl_owner;
}
static void reset(void) {
    g_sib_libs = nil; g_shmap = nil; g_shmap_tbl_owner = nil;
    g_shmap_path = nil; g_msl_dir = nil; g_shlib = nil; g_up_keys = nil;
    free(g_shmap_tbl); g_shmap_tbl = NULL; g_shmap_tbl_cap = g_shmap_tbl_n = 0;
    free(g_shmap_arena); g_shmap_arena = NULL; g_shmap_arena_len = g_shmap_arena_cap = 0;
}
static void emit(uint64_t v) { assert(fwrite(&v, sizeof v, 1, stdout) == 1); }
static void emit_text(NSString *text) {
    if (!text) { emit(UINT64_MAX); return; }
    NSData *data = [text dataUsingEncoding:NSUTF8StringEncoding];
    emit(data.length);
    if (data.length) assert(fwrite(data.bytes, 1, data.length, stdout) == data.length);
}
static void snapshot(void) {
    emit(g_shmap_tbl_n); emit(g_shmap_tbl_cap);
    emit(g_shmap_arena_len); emit(g_shmap_arena_cap);
    if (g_shmap_arena_len)
        assert(fwrite(g_shmap_arena, 1, g_shmap_arena_len, stdout) == g_shmap_arena_len);
    for (size_t i = 0; i < g_shmap_tbl_cap; i++) {
        const shmap_tbl_ent *entry = &g_shmap_tbl[i];
        if (!entry->key_off) continue;
        emit(i); emit(entry->hash); emit(entry->key_off);
        emit(entry->stage_id); emit(entry->lib_idx);
    }
    emit(g_shmap.count); emit(g_shlib.count); emit(g_up_keys.count);
    for (NSString *s in [g_shmap.allKeys sortedArrayUsingSelector:@selector(compare:)]) {
        emit_text(s); emit_text(g_shmap[s]); emit(g_shlib[s].unsignedIntegerValue);
    }
    for (NSString *s in [g_up_keys.allObjects sortedArrayUsingSelector:@selector(compare:)]) emit_text(s);
}
static void probe(NSString *s) {
    emit_text(shmap_stage_only(s));
    emit(msl_lib_index(s));
    emit(msl_lib_index([s stringByAppendingString:@"_alt"]));
}
// Through the real bank allocator, draw-time hit path, and teardown. Change
// the source after each call to catch references kept to a freed input.
static void constants(unsigned round, const char *label) {
    static const size_t sizes[] = {0, 1, 7, 8, 16, 63, 127, 128, 129, 255, 256, 257, 4096, 65535, 65536};
    g_dev = [BankFactory new];
    g_c1_full_valid = round % 3 != 0;
    g_c1_full = [NSMutableSet setWithObject:@"guard"];
    MslSibLib *sib = g_sib_libs[0];
    sib->c1_full_valid = !g_c1_full_valid;
    sib->c1_full = [NSMutableSet setWithObject:@"other"];
    unsigned count = label ? 8192 : round ? 32u : 1100u;
    uint64_t start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
    for (unsigned i = 0; i < count; i++) {
        unsigned value = round ? next() % 10 : i+1;
        size_t len = label ? 2048 : round ? sizes[(i/2 + round) % 15] : 128;
        for (int repeat = 0; repeat < 2; ++repeat) {
            NvShader *o = [NvShader new];
            o->key = (i&1) ? "guard_b" : "other";
            o->msl_lib = round ? i%3 : 0;
            o->geo_vertices = i%13 == 0;
            o->rf.has_c1 = 1;
            o->rf.c1_len = len;
            if (len) {
                o->rf.c1 = calloc(1, len);
                assert(o->rf.c1);
                if (value) memcpy(o->rf.c1+len-MIN(len,sizeof value), &value, MIN(len,sizeof value));
            }
            c1_ensure(o);
            assert(!o->rf.c1 && (o->c1_zero || o->c1buf));
            c1_ensure(o);
            if (label) continue;
            emit(o->c1_zero); emit(o->c1_gpu); emit(o->c1off);
            emit(g_c1_data_bytes); emit(g_c1_alloc_bytes);
            emit(g_c1_count); emit(g_c1_bank_off);
        }
    }
    uint64_t end = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
    if (label) {
        printf("%s %.2f ns/constant, %zu stored\n", label, (end-start)/(count*2.), g_c1_dedup_n);
    } else {
        emit(g_c1_dedup_n); emit(g_c1_dedup_cap);
    }
    for (size_t i=0; !label && i<g_c1_dedup_cap; i++) {
        const c1_dedup_ent *e=&g_c1_dedup[i];
        if (!e->hash) continue;
        emit(i); emit(e->hash); emit(e->gpu); emit(e->off); emit(e->len); emit(e->dedicated);
    }
    free(g_c1_dedup);
    g_c1_dedup = NULL; g_c1_dedup_cap = g_c1_dedup_n = 0;
    g_c1_banks = nil; g_c1_full = nil; g_dev = nil;
    g_c1_count = g_c1_data_bytes = g_c1_alloc_bytes = g_c1_bank_off = 0;
}

static void run(unsigned round) {
    static const char *stages[] = {
        "vertex", "pixel", "compute", "geometry", "tess_control", "tess_evaluation",
        "task", "mesh", "unlisted", "computeX", "", "\xff"
    };
    static const char *notes[] = {
        "", "\t", "\t#NDSR@0x", "\t#NDSR@0", "\tnote #NDSR@0x42\tmore", "\tX\t#NDSR@0x"
    };
    begin();
    seed = (round + 1) * UINT64_C(0x9e3779b97f4a7c15);
    assert(!shmap_tbl_find_bytes(NULL, 1) && !shmap_parse_lines(nil, 0));
    const char edge[] =
        "# generated\r\npackage\tq\tpixel\tignored\n\nmissing\ttabs\n"
        "0\t1\tcompute\t\t#NDSR@0x\n0\t1\tmesh\tx\0y\n0\t1\ttask\tx\0y\n"
        "a\tb\tvertex\t\xFF\n1\t2\tpixel\tlabel-3\r\n";
    emit(shmap_parse_bytes(edge, sizeof edge - 1, 0));
    for (unsigned pass = 0; pass < 4; ++pass) {
        unsigned limit = (round % 4 == 0 && pass < 2) ? 8 : 12;
        char block[16384];
        size_t n = 0;
        for (unsigned i = 0; i < 70; i++) {
            const char *stage = stages[next() % limit];
            const char *note = notes[next() % 6];
            unsigned name = next() % (30 + pass * 20);
            int written = snprintf(block + n, sizeof block - n, "%u\t%u\t%s\tlabel-%u%s%s",
                i, pass, stage, name, note, (next() & 1) ? "\r\n" : "\n");
            assert(written >= 0 && (size_t)written < sizeof block - n);
            n += (size_t)written;
        }
        if (round & 1) n -= next() % 16;
        emit(shmap_parse_bytes(block, n, (uint8_t)(pass % 3)));
        for (unsigned i = 0; i < 100; ++i) probe([NSString stringWithFormat:@"label-%u", i]);
    }
    emit(shmap_parse_lines(@"z\ty\tcompute\tmarker\t#NDSR@0x0", 1));
    probe(@"marker"); snapshot();
    g_shmap = [NSMutableDictionary dictionary];
    probe(@"marker");
    constants(round, NULL);
    reset();
}
enum { ROWS = 40000 };
static char table[ROWS * 80];
static const char *names[ROWS];
static size_t generate(void) {
    size_t len = 0;
    for (unsigned i = 0; i < ROWS; i++) {
        int n = snprintf(table + len, sizeof table - len,
            "set\tgroup\tvertex\tbatch-%08u-abcdefghijklmnopqr\n",i);
        assert(n > 0 && (size_t)n < sizeof table - len);
        names[i] = table + len + sizeof("set\tgroup\tvertex\t") - 1;
        len += (size_t)n;
    }
    return len;
}
static void dense(const char *label) {
    size_t len = generate();
    const size_t width = sizeof("batch-00000000-abcdefghijklmnopqr") - 1;
    begin();
    uint64_t start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
    assert(shmap_parse_bytes(table, len, 0) == ROWS);
    uint64_t built = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
    assert(g_shmap_tbl_cap == 131072 && g_shmap_arena_cap == 2097152);
    uint64_t sum = 0;
    unsigned iterations = label ? 1000000 : ROWS;
    for (unsigned i = 0; i < iterations; ++i) {
        const shmap_tbl_ent *e = shmap_tbl_find_bytes(names[((uint64_t)i * 193) % ROWS], width);
        assert(e && e->stage_id == 1);
        sum += e->key_off;
    }
    uint64_t end = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
    if (label) {
        seed = 1;
        constants(1, label);
        printf("%s %.2f ns/row, %.2f ns/lookup, checksum %llu\n",
        label, (built-start)/(double)ROWS,(end-built)/(double)iterations,(unsigned long long)sum);
    } else { emit(sum); snapshot(); }
    reset();
}
int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc == 2) {
            for (int i=0; i<4; i++) dense(argv[1]);
        } else {
            for (unsigned i=0; i<256; i++) @autoreleasepool { run(i); }
            dense(NULL);
        }
    }
    return 0;
}
