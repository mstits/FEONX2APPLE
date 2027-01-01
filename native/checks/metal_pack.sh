#!/bin/sh
# Submit synthetic snapshots to both staged and pinned queues. A CPU-backed
# Foundation object implements just the buffer protocol needed by the slab pool.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_pack.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

cat >"$work/bridge.m" <<'OBJC'
#import <Foundation/Foundation.h>
#include <assert.h>
#include <pthread.h>
#include <os/lock.h>
#include <stdatomic.h>
#include "nvn_obj.h"

@protocol MTLBuffer
@property void *contents;
@property uint64_t gpuAddress;
@property size_t length;
@end
@interface TestBuffer : NSObject <MTLBuffer>
@end
@implementation TestBuffer
@synthesize contents, gpuAddress, length;
- (void)dealloc { free(contents); }
@end
static uint64_t made, removed, waits, spans, aliases, epoch, base, failures;
static unsigned mode;
enum { MTLResourceStorageModeShared = 0 };
@interface TestDevice : NSObject
@property uint64_t recommendedMaxWorkingSetSize;
@end
@implementation TestDevice
- (id<MTLBuffer>)newBufferWithLength:(size_t)size options:(int)options {
    assert(options == MTLResourceStorageModeShared);
    if (failures) { failures--; return nil; }
    TestBuffer *b = [TestBuffer new];
    b.length = size;
    b.contents = calloc(1, size);
    b.gpuAddress = ++made << 32;
    return b;
}
@end
static TestDevice *g_dev;
static void mtl_init(void) { g_dev = [TestDevice new]; }
static void res_add(id b) { assert(b); }
static void res_remove(id b) { assert(b); removed++; }
static int small_working_set(uint64_t ws) { return ws && ws < (6ull << 30); }
static _Atomic uint64_t g_done, g_fence;
static uint64_t g_ubo_rc_gen, g_hu_gen;
static uint64_t pool_gen_cur(void) { return epoch >> 1; }
static uint64_t nvn_sparse_gen_fast(void) { return epoch; }
static int mtl_wait(uint64_t fence, uint64_t ns) {
    assert(ns == 5000000000ull);
    waits++;
    if (mode & 2) return 0;
    g_done = fence;
    return 1;
}

const nvn_fmt_info g_nvn_fmt_lut[256] = {{0,1,1}, {4,1,1}, {16,4,4}, {8,5,3}};
static int mtl_pool_span_flags(uint64_t a, uint64_t *lo, uint64_t *hi, uint32_t *flags) {
    spans++;
    uint64_t i = (a - base) >> 20;
    if (i >= 20 || i == 5) return 0;
    *lo = base + ((i < 12 ? i : 12) << 20);
    *hi = base + ((i < 12 ? i + 1 : 20) << 20) - 13;
    if (flags) *flags = i == 3 ? NVN_MEMORY_POOL_FLAGS_CPU_NO_ACCESS : 0;
    return a < *hi;
}
static int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) {
    return mtl_pool_span_flags(a, lo, hi, NULL);
}
int nvn_sparse_read_alias(uint64_t lo, uint64_t hi) {
    assert(hi > lo);
    aliases++;
    return lo == base + (2u << 20) && (epoch & 1);
}
static int nvn_sparse_alias(uint64_t lo, uint64_t hi) {
    assert(hi > lo);
    aliases++;
    return lo == base + (4u << 20);
}
typedef struct mtl_ubq mtl_ubq;
typedef struct mtl_sbq mtl_sbq;
typedef struct mtl_b2tq mtl_b2tq;
#include "queues.h"

void teach(uint64_t serial, uint32_t r, uint32_t w, unsigned implicit) {
    if (implicit) mtl_cs_ro_learn(serial, r);
    else mtl_cs_sb_learn(serial, r, w);
}
uint64_t count_masks(void) {
    return ((uint64_t)g_cs_ro_cap << 32) | g_cs_ro_n;
}

void configure(uint64_t at, uint64_t done, uint64_t fence, unsigned flags, unsigned fail) {
    if (!g_dev) mtl_init();
    base = at;
    mode = flags;
    failures = fail;
    g_dev.recommendedMaxWorkingSetSize = flags & 1 ? 1ull << 30 : 8ull << 30;
    g_done = done;
    g_fence = fence;
    epoch++;
}
void bump(void) { epoch++; }
void stats(uint64_t *out) {
    uint64_t values[] = {made, removed, waits, spans, aliases, ubwp_watermark(), g_ubo_rc_gen, g_hu_gen};
    memcpy(out, values, sizeof values);
}
void image(mtl_b2tq *t, uint64_t a, unsigned rec, int fmt, int w, int h, int z, int64_t row, int64_t stride) {
    _Alignas(8) uint8_t bytes[COPY_STRIDES_OFF + sizeof(p_copy_strides)] = {};
    tex_t tex = {.d.format = fmt};
    p_copy_b2t c = {.src = a, .tex = &tex, .r = {.width=w, .height=h, .depth=z}};
    p_copy_strides cs = {row, stride};
    memcpy(bytes, &c, sizeof c);
    memcpy(bytes + COPY_STRIDES_OFF, &cs, sizeof cs);
    mtl_b2tq_take(t, bytes, rec & 1 ? 8 + sizeof bytes : 8 + sizeof c, rec);
}
uint64_t trim(int kind, uint64_t idle, unsigned *n) {
    if (!kind) return ubq_trim(idle, n);
    return kind == 1 ? b2tq_trim(idle, n) : sbq_trim(idle, n);
}
void info(void *t, int kind, uint64_t *out) {
    mtl_ubq *u = t;
    mtl_sbq *s = t;
    mtl_b2tq *b = t;
    if (!kind) {
        mtl_ubq_set(u);
        assert(g_ubq_cur_tab == u);
        out[0] = u->n; out[1] = u->cap; out[2] = u->gen; out[3] = u->done;
    } else if (kind == 1) {
        mtl_b2tq_set(b, (const uint8_t *)base);
        assert(g_b2tq_cur_tab == b && g_b2tq_cur_base == (const uint8_t *)base);
        out[0] = b->n; out[1] = b->cap; out[2] = b->cur; out[3] = b->done;
    } else {
        mtl_sbq_set(s);
        assert(g_sbq_cur_tab == s);
        out[0] = s->n; out[1] = s->cap; out[2] = s->gen; out[3] = s->done;
    }
}
// Normalize addresses because independently linked binaries use different ASLR slides.
int record(void *t, int kind, unsigned index, uint64_t *out) {
    id<MTLBuffer> buf;
    uint8_t *cpu;
    uint64_t addr, gpu, len, copied, rec = 0;
    if (kind == 1) {
        mtl_b2tq *q = t;
        if (index >= q->n) return 0;
        b2tq_ent *e = &q->ent[index];
        buf = (__bridge id<MTLBuffer>)e->buf;
        cpu = (uint8_t *)buf.contents + e->off;
        gpu = buf.gpuAddress + e->off;
        addr = e->addr; len = copied = e->len; rec = e->rec_off;
    } else if (kind == 0) {
        mtl_ubq *q = t;
        ubq_slot *e = &q->slot[index];
        if (e->gen != q->gen) return 0;
        assert(!e->state);
        buf = (__bridge id<MTLBuffer>)e->buf;
        cpu = e->cpu; gpu = e->gpu; addr = e->addr; len = e->len; copied = e->copy_len;
    } else {
        mtl_sbq *q = t;
        sbq_slot *e = &q->slot[index];
        if (e->gen != q->gen) return 0;
        buf = (__bridge id<MTLBuffer>)e->buf;
        cpu = e->cpu; gpu = e->gpu; addr = e->addr; len = e->len; copied = e->copy_len;
    }
    assert(gpu >= buf.gpuAddress && gpu - buf.gpuAddress + len <= buf.length);
    assert(cpu == (uint8_t *)buf.contents + (gpu - buf.gpuAddress));
    assert(!(gpu & 255) && copied <= len && !memcmp(cpu, (const void *)addr, copied));
    for (size_t i = copied; i < len; ++i) assert(!cpu[i]);
    out[0] = addr - base; out[1] = len; out[2] = copied; out[3] = gpu; out[4] = rec;
    return 1;
}
// Queue flattening and mtl_ubq_take live in one translation unit.
void flatten(mtl_ubq *u, uint64_t guest, uint64_t mask) {
    for (uint64_t i = 0; i < 16384; ++i) mtl_ubq_take(u, guest + ((i & mask) << 8), 241);
}
void force_rollover(mtl_ubq *u, mtl_sbq *s) { u->gen = s->gen = UINT32_MAX; }
OBJC

extract() {
    awk '
        /^enum \{ (UBQ_SLAB_BYTES|B2TQ_SLAB_BYTES|SBQ_SLAB_BYTES|SNAP_UB),? / { emit=1 }
        /^\/\/ ---------- Submit-time/ { emit=0 }
        /^typedef struct \{ uint64_t serial; uint32_t mask, wr; } cs_ro_ent;/ { emit=1 }
        /^typedef struct feo_snap_cache \{/ { emit=1 }
        /^typedef struct sbq_slab \{/ { emit=1 }
        /^\/\/ For submit-time uniform copies/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/queues.h"
}
compile() {
    "${CC:-clang}" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$nvn" -I"$nvn/include" -c "$work/bridge.m" "$@" -o "$work/bridge.o"
}
run() {
    side=$1
    shift
    rustc "$@" --edition 2024 -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -O \
        -Clink-arg="$work/bridge.o" -lobjc -lframework=Foundation native/checks/metal_pack.rs -o "$work/$side"
    "$work/$side" >"$work/$side.out"
}
extract "$nvn"
compile
run reference
extract "$stage"
compile
nm -uj "$work/bridge.o" > "$work/imports"
for name in watermark begin seal release destroy trim choose publish attach uniform storage texture; do
    grep -qx "_feo_snap_$name" "$work/imports"
done
grep -qx "_mtl_cs_sb_learn" "$work/imports"
case ${FEO_SANITIZER:-} in
    "") run port --cfg port ;;
    address) run port +nightly --cfg port -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cmp "$work/reference.out" "$work/port.out"
echo 'Metal uniform, storage and texture snapshots matched 256 synthetic lifetimes, live slabs, span invalidation, generation wrap, compute masks and fence pressure'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do "$work/$side" bench; done
fi
