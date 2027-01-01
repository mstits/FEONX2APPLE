// SPDX-License-Identifier: MIT
// The driver's original ARC message sends need Objective-C receivers.
// These buffers contain only synthetic CPU data. No Metal device is opened.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_primitive.h"

#define MLOG(...) do { if (0) fprintf(stderr, __VA_ARGS__); } while (0)
#define PD(...) ((void)0)
#define MDIE(...) abort()
#define MTL_LEN_UNKNOWN UINT64_MAX
#define SUB_HAZ_BUF_READ 0
#define sub_haz_span(...) ((void)0)
#define big_prepare_addr(...) ((void)0)
#define res_add(...) ((void)0)
#define res_commit() ((void)0)
#define defer_obj_release(...) ((void)0)
#define quad_ib_make() ((void)0)
#define fan_ib_make() ((void)0)
#define args_dirty_all() ((void)0)
#define enc_close_blit() ((void)0)
#define enc_c_end(...) ((void)0)
#define enc_c_begin() nil
#define dispatch_enc() nil
#define g_ct nil

static uint64_t g_wr_epoch, g_sub_serial, g_vbuf_write_epoch, g_stat_pass;
static uint64_t g_mdi_epoch, g_mdi_sub, g_mdi_wr, pool, sparse;
static _Atomic uint64_t g_cur_frame;
static _Atomic int g_big_chunked_n;
static int g_nubd, g_blit_ct, g_enc, g_vis_need;
static struct { p_prim_restart restart; } S;
static NSMutableArray *g_commit_blocks;
static uint32_t seed;
static size_t offset;
static uint64_t gpu_slot;
static size_t job_size;
static const uint64_t arena_gpu = 0x810000000ull, g_quad_gpu = 0x900000000ull, g_fan_gpu = 0xb00000000ull;
static _Alignas(64) uint8_t arena[32 << 20];

static void trace(uint64_t x) { assert(fwrite(&x, sizeof x, 1, stdout) == 1); }
static void rp_end(void) { g_enc = 0; }
static void ubd_land(void) {
    if (g_nubd) {
        g_wr_epoch++;
        // A submission change must invalidate the batch even after a refresh.
        if (seed & 512) g_sub_serial++;
    }
    g_nubd = 0;
}
static void mdi_wait(void) {}
static int mdi_live(uint64_t cnt, int i) { return (uint64_t)i < cnt; }
static int drw_valid(void) { return seed & 1; }
static int drw_hits_backing(uint64_t a, uint64_t n) { return (a && n && (seed & 4)); }
static int nvn_sparse_alias(uint64_t a, uint64_t b) { return a == b; }
static int nvn_host_readable(uint64_t a, uint64_t n) { return a && n && (seed % 37); }
static int big_ind_should_resolve(uint64_t a) { return (a & 63) == 11; }
static int pend_hits(uint64_t a, uint64_t n) { return ((a + n) & 3) != 1; }
static uint64_t nvn_sparse_gen(void) { return sparse; }
static uint64_t pool_gen_cur(void) { return pool; }
static const uint8_t *index_cpu_view_(const p_draw_idx *d, int pending) {
    return pending && (d->ibuf & 7) == 4 ? arena : NULL;
}
uint64_t nvn_sparse_backing_span(uint64_t a, uint64_t n) {
    return !a || !n || (a & 31) == 14 ? 0 : 0x100000 + (a & 0xfffff);
}
uint64_t nvn_vpool_mapped_span(uint64_t a) {
    return ((a >> 12) % 43) * 4096;
}
int mtl_addr_known(uint64_t a, uint64_t n) { return a && n && (n == 20 || (a & 31) != 20); }
static int ib_gpu_addr_why(uint64_t a, uint64_t n, uint64_t *gpu, uint64_t *len, const char *why) {
    (void)why;
    if (!a || (a & 31) == 9 || !n) return 0;
    *gpu = a + 0x107000000;
    if (len) *len = 4096 * ((a >> 12) % 27);
    return 1;
}
static int ib_gpu_addr(uint64_t a, uint64_t n, uint64_t *gpu, uint64_t *len) {
    return ib_gpu_addr_why(a, n, gpu, len, NULL);
}

@interface TraceBuffer : NSObject
@property NSUInteger length;
@property uint64_t gpuAddress;
@property (strong) NSMutableData *data;
- (void *)contents;
@end
@implementation TraceBuffer
- (void *)contents { return self.data ? self.data.mutableBytes : arena; }
@end
static TraceBuffer *storage, *g_quad_ib, *g_fan_ib;

@interface TraceDevice : NSObject
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)length options:(MTLResourceOptions)options;
@end
@implementation TraceDevice
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)length options:(MTLResourceOptions)options {
    (void)options;
    TraceBuffer *b = [TraceBuffer new];
    b.data = [NSMutableData dataWithLength:length];
    b.length = length;
    b.gpuAddress = 0x700000000ull + length;
    return (id<MTLBuffer>)b;
}
@end
static TraceDevice *g_dev;

int mtl_gpu_addr(uint64_t a, uint64_t n, void **buffer, uint64_t *off, uint64_t *gpu) {
    trace(a); trace(n);
    if (!a || (a & 63) == 7 || n > 3 * 4096 || ((a >> 12) % 17) == 5) return 0;
    *buffer = (__bridge void *)storage;
    *off = a & 0xfff;
    *gpu = a + 0x200000000;
    return 1;
}
static int mtl_gpu_addr_why(uint64_t a, uint64_t n, void **buffer, uint64_t *off, uint64_t *gpu, const char *why) {
    (void)why;
    return mtl_gpu_addr(a, n == MTL_LEN_UNKNOWN ? 1 : n, buffer, off, gpu);
}
static const uint8_t **nvn_sparse_buffer_pages(uint64_t a, uint64_t *n, int mode) {
    (void)mode;
    size_t count = ((*n + (a & 4095) + 4095) >> 12);
    const uint8_t **p = calloc(count, sizeof *p);
    for (size_t i = 0; i < count; i++) if ((i + seed) % 11)
        p[i] = (const uint8_t *)(uintptr_t)(0x7000000 + 4096 * (i + i / 9 + seed % 43));
    return p;
}
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
static size_t reserve(size_t n) {
    size_t at = offset;
    offset += (n + 255) & ~(size_t)255;
    assert(offset <= sizeof arena);
    trace(at); trace(n);
    return at;
}
static size_t arena_alloc(size_t n, __strong id<MTLBuffer> *buf) {
    *buf = (id<MTLBuffer>)storage;
    return reserve(n);
}
static arena_at arena_take_u(size_t n, __unsafe_unretained id<MTLBuffer> *buf) {
    size_t at = reserve(n);
    *buf = (id<MTLBuffer>)storage;
    return (arena_at){at, arena + at, arena_gpu + at};
}
static arena_at arena_take(size_t n, __strong id<MTLBuffer> *buf) {
    size_t at = arena_alloc(n, buf);
    return (arena_at){at, arena + at, arena_gpu + at};
}
static void at_addr(id table, uint64_t addr, int slot, const char *label, int flags) {
    (void)table; (void)slot; (void)flags;
    gpu_slot = addr; job_size = label[0] == 'w' ? 24 : label[0] == 't' ? 56 : 0;
}
static void enc_c_dispatch(id encoder, MTLSize groups, MTLSize width) {
    (void)encoder;
    size_t n = job_size ? job_size : width.width == 1 ? 24 : 48;
    size_t jobs = width.width == 64 ? 1 : groups.width;
    trace(gpu_slot); trace(groups.width); trace(width.width);
    assert(gpu_slot >= arena_gpu && gpu_slot - arena_gpu + jobs * n <= offset);
    assert(fwrite(arena + (gpu_slot - arena_gpu), n, jobs, stdout) == jobs);
}
#include "indices.inc"

static void trace_restart(const p_draw_idx *d, const trst_ent *hit) {
    trace(hit ? hit - g_trst + 1 : 0);
    trace(trst_prepared(hit));
    trace(trst_find(d, trst_restart(S.restart)) != NULL);
    trace(g_trst_n); trace(g_trst_wr); trace(g_trst_draws); trace(g_trst_splits);
    for (int i = 0; i < g_trst_n; i++) {
        const trst_ent *e = &g_trst[i];
        trace(e->ibuf); trace(e->backing); trace(e->count); trace(e->itype); trace(e->prim);
        trace(e->restart); trace(e->inst); trace(e->base); trace(e->binst); trace(e->gpu); trace(e->args);
    }
}
static void conversions(uint64_t addr, int count) {
    p_draw dw = {.prim = 6 + (seed & 1), .ind = addr};
    p_draw_idx di = {.prim = 3, .count = count, .ibuf = addr};
    trace(ixc_wanted(&dw, NULL));
    ixc_run(&dw, NULL);
    trace(ixc_find(&dw, NULL) != NULL);
    trace(g_ixc_n); trace(g_ixc_splits); trace(g_ixc_runs);
    for (int i = 0; i < g_ixc_n; i++) {
        const ixc_ent *e = &g_ixc[i];
        trace(e->ind); trace(e->ibuf); trace(e->prim); trace(e->itype);
        trace(e->args); trace(e->ixb); trace(e->ixlen);
    }
    trace(wide_wanted(&di));
    wide_run(&di);
    trace(wide_find(&di) != NULL);
    trace(g_wide_n); trace(g_wide_splits); trace(g_wide_draws);
    for (int i = 0; i < g_wide_n; i++) {
        trace(g_wide[i].ibuf); trace(g_wide[i].count); trace(g_wide[i].gpu);
    }
    // Exercise duplicate lookups and epoch invalidation.
    ixc_run(&dw, NULL);
    wide_run(&di);
    g_wr_epoch++;
    trace(ixc_find(&dw, NULL) != NULL); trace(wide_find(&di) != NULL);
}
static void restart_cases(uint64_t addr, int count) {
    p_draw_idx d = {.prim = (seed & 4) ? 4 : 8, .count = count + 4, .itype = seed % 3,
        .base_vertex = -(int32_t)(seed >> 13), .ibuf = addr, .instances = seed % 7,
        .base_instance = (int32_t)seed};
    trace(trst_capacity(d.prim, seed)); trace(trst_active_for(NULL, S.restart));
    for (int i = -1; i <= 3; i++) {
        p_draw_idx probe = d;
        probe.itype = i;
        trace(trst_active_for(&probe, S.restart)); trace(wide_wanted(&probe));
        probe.count = seed;
        trace(trst_active_for(&probe, S.restart));
        probe.ind = addr; trace(ixc_wanted(NULL, &probe));
    }
    g_nubd = (seed >> 6) & 1;
    g_enc = seed & 1;
    if (seed & 2) trace_restart(&d, trst_run(NULL));
    const trst_ent *hit = trst_run(&d);
    trace_restart(&d, hit);
    trace_restart(&d, trst_run(&d));
    if (seed & 8) pool++;
    trace(trst_prepared(hit)); trace(trst_find(&d, trst_restart(S.restart)) != NULL);
    if (seed & 32) sparse++;
    if (seed & 64) g_vbuf_write_epoch++;
    int advance = !!(seed & 128);
    trst_note_write(seed & 16 ? addr + seed % 9 : addr + 0x3000, seed % 171, advance);
    g_wr_epoch += advance;
    trace_restart(&d, hit);
    trst_note_write(0, 18, 0);
    trace_restart(&d, hit);
}
static void sparse_cases(uint64_t addr) {
    for (unsigned i = 0; i < 14; i++) {
        uint64_t a = i ? addr + ((i % 10) << 12) : 0;
        trace(ib_is_sparse(a)); trace(ib_is_sparse(a));
        if (i == 7) sparse++;
        if (i == 11) pool++;
        uint64_t gpu = 0;
        uint32_t off = 0, count = 0;
        trace(sib_pages_for(a, &gpu, &off, &count));
        trace(gpu); trace(off); trace(count);
        if (count) {
            for (int j = 0; j < SIB_MAPS; j++) {
                if (g_sib_maps[j].addr != a) continue;
                assert(fwrite(g_sib_maps[j].pages.contents, sizeof(uint64_t), count, stdout) == count);
            }
        }
    }
}
static void indirect_cases(uint64_t addr, int count) {
    for (int k = 0; k < 10; k++) {
        uint32_t a[5] = {k == 1 ? 0 : k == 3 ? UINT32_MAX : (uint32_t)count,
            k == 2 ? 0 : k == 4 ? seed : 3, k == 5 ? UINT32_MAX : seed % 101,
            0u - (seed % 101), seed};
        uint8_t bytes[21];
        memcpy(bytes + 1, a, 20);
        p_draw_idx d = {.itype = k == 6 ? -1 : k == 7 ? 3 : (int32_t)(seed % 3),
            .ibuf = k == 8 ? UINT64_MAX - 8 : addr, .ind = (uintptr_t)(bytes + 1),
            .mdi_cnt = k == 9 ? 7 : 0, .mdi_i = seed % 15};
        p_draw_idx out = {0};
        trace(big_ind_resolve(&d, &out));
        trace(out.count); trace(out.instances); trace(out.ibuf); trace(out.base_vertex);
        trace(out.base_instance); trace(out.ind); trace(out.mdi_cnt); trace(out.mdi_i);
    }
}

void exercise(uint32_t value, unsigned round, const uint8_t *stream, const uint8_t *tail) {
    @autoreleasepool {
        if (!storage) {
            storage = [TraceBuffer new]; storage.gpuAddress = arena_gpu;
            g_quad_ib = [TraceBuffer new]; g_fan_ib = [TraceBuffer new];
            g_dev = [TraceDevice new];
        }
        seed = value; offset = 0;
        trace(round);
        storage.length = (seed & 8) ? (1ull << 33) : sizeof arena;
        g_quad_ib.length = 32768 + seed % 4096; g_fan_ib.length = 24576 + seed % 1024;
        g_sub_serial++; g_wr_epoch++; g_vbuf_write_epoch++; g_enc = seed & 2;
        pool++; sparse = (seed % 5) ? round + 1 : 0;
        S.restart = (p_prim_restart){(seed >> 10) & 1, (uint32_t[]){1,255,256,65535,65536,UINT32_MAX}[round % 6]};
        g_exec_next = stream;
        g_ret_n = round % 23 == 0 ? 9 : round % 2;
        g_ret[0] = tail;
        uint64_t rest = (uintptr_t)tail;
        mtl_exec_rest(&rest, g_ret_n == 0);
        uint64_t addr = 0x120000 + (seed & 0xffff);
        int count = 1 + seed % 512;
        conversions(addr, count);
        restart_cases(addr, count);
        sparse_cases(addr);
        indirect_cases(addr, count);
        trace(offset);
        mtl_exec_rest(NULL, 0);
        g_exec_next = g_ret[0] = NULL;
    }
}
