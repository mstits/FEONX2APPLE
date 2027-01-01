#!/bin/sh
# Synthetic pool resolution using the renderer's actual chunk and span
# publication paths. Stand-ins for Metal objects only expose size and GPU VA.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_spans.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
extract() {
    awk '
        /^enum \{ REACH_WHOLE,/ { emit = 1 }
        /^static NSMutableArray \*g_keep/ { print; emit = 0 }
        /^typedef struct .* feo_pool_span;/ { emit = 1 }
        /^static feo_pool_span \*g_addr;/ { emit = 0 }
        /^enum \{ VRANGE_SHIFT =/ { emit = 1 }
        /^static int vtouch_add_locked\(/ { emit = 1 }
        /^(static|extern) void vtex_del\(/ { emit = 1 }
        /^static os_unfair_lock g_big_retire_lk/ { emit = 0 }
        /^static int big_of\(.*\) \{/ { print }
        /^(static|extern) void big_moved\(/ { emit = 1 }
        /^\/\/ Once out of the table and with g_pool_gen bumped/ { exit }
        /^static (int|void) (prun_notes_take|bbuf_drop_range|big_bbuf_bound|vtex_del)\(/ { sub(/^static /,"") }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/index.h"
    awk '
        /^static int big_new\(/ { emit = 1 }
        /^static int mtl_lookup_why_ex\(/ { exit }
        /^static (int|uint64_t) (pool_held|pool_held_base|pool_find_ex_pc|pool_find|pool_peek|pool_wired_bytes_locked|mtl_pool_span_flags)\(/ { sub(/^static /,"") }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/look.h"
}
cat > "$work/objects.m" <<'M'
#import <Foundation/Foundation.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/param.h>
#include <unistd.h>
#include "nvn_hmap.h"
#define MTL_LEN_UNKNOWN UINT64_MAX
#define NVN_MEMORY_POOL_FLAGS_VIRTUAL 0x200
#define MTL_BIG_POOL_MIN (256u << 20)
#define MDIE(...) abort()
#define MLOG dm_log
void dm_log(const char *format, ...) { (void)format; }
static void *realloc_or_die(void *p, size_t n, const char *name) {
    (void)name;
    void *q = realloc(p,n); if (!q) abort(); return q;
}
@protocol MTLBuffer
@property uint64_t gpuAddress, length;
@end
@interface MockBuffer : NSObject <MTLBuffer>
@end
@implementation MockBuffer
@synthesize gpuAddress, length;
@end
static _Atomic uint64_t g_pool_gen, g_vbuf_gen;
static os_unfair_lock g_mu = OS_UNFAIR_LOCK_INIT;
static int g_pool_res_n;
static _Atomic unsigned g_big_n;
static uint64_t dropped;
static void as_drop_pool(const void *key) { (void)key; }
static void gsb_tmp_drop_range(uintptr_t lo, uintptr_t hi) { dropped = dropped * 33 + hi - lo; }
static NSHashTable *g_dead_pools;
#include "index.h"
static int drain, refuse;
static uint64_t retired, released;
static int big_can_drain_now(void) { return drain; }
static void big_retire_chunks_note(NSArray<id<MTLBuffer>> *a) { retired += a.count; }
static void pool_gone_release(NSMutableArray<id<MTLBuffer>> *a) { released += a.count; }
static id<MTLBuffer> pool_buf_made(const void *mem, uint64_t n, uintptr_t a, uintptr_t b) {
    (void)mem; (void)n;
    MockBuffer *buf = [MockBuffer new]; buf.length = b-a; buf.gpuAddress = a; return buf;
}
static id<MTLBuffer> pool_buf(uintptr_t a, uintptr_t b) {
    return refuse ? nil : pool_buf_made(NULL, b-a, a, b);
}
#include "look.h"

void fixture_reset(void) {
    for (int i = 0; i < g_nbig; ++i) free(g_big[i].chunk);
    g_nbig = g_nspan = g_npool = g_pool_res_n = g_pidx_ok = 0;
    dropped = g_big_n = 0;
    g_plast = -1;
    g_dead_pools = nil;
    g_keep = [NSMutableArray new];
    g_nvtouch = g_prun_gen = retired = released = g_big_chunked_n = 0;
    g_vbuf_gen = g_pool_gen = 1;
    vrange_drop_range(&g_vbuf, 0, UINTPTR_MAX);
    vrange_drop_range(&g_bbuf, 0, UINTPTR_MAX);
    vrange_drop_range(&g_vtex, 0, UINTPTR_MAX);
    g_vbuf_n = g_bbuf_n = g_vtex_n = 0;
    drain = refuse = 0;
}
void fixture_base(uint64_t a, uint64_t hi, int reach, unsigned flags, int resident) {
    if (g_npool == g_cap) {
        g_cap = g_cap ? 2 * g_cap : 16;
        g_pools = realloc_or_die(g_pools, g_cap * sizeof *g_pools, "pools");
    }
    MockBuffer *buf = resident ? [MockBuffer new] : nil;
    if (buf) { [g_keep addObject:buf]; ++g_pool_res_n; }
    g_pools[g_npool++] = (pool_ent){.lo=a,.hi=hi,.base=a,.end=hi,.flags=flags,.reach=reach,.res=resident,
        .buf=buf,.key=reach==REACH_SPAN ? NULL : (void *)a,.gmem_skip=1};
    g_pidx_ok = 0;
    if (reach == REACH_SPAN) ++g_nspan;
}
void fixture_large(uint64_t a, uint64_t size) {
    ++g_big_n;
    int *slots = calloc(size / BIG_S + 1, sizeof *slots);
    g_big[g_nbig++] = (big_pool){a + 8, a + size - 8, a, a + size, (void *)(a+8), slots, 0, 0, 11};
}
void fixture_mode(int can_drain, int fail) { drain = can_drain; refuse = fail; }
void fixture_texture(uint64_t id, uint64_t lo, uint64_t hi) {
    vtex_add(id, (void *)1, lo, hi);
}
void fixture_remove(uint64_t key, int record) {
    NSMutableArray *gone = [NSMutableArray array];
    pool_take_out((void *)key, gone, record);
    pool_gone_release(gone);
}
void fixture_cover(uint64_t lo, uint64_t hi) {
    vspan_reclaim_covered_locked(lo,hi);
}
void fixture_note(uint64_t lo, uint64_t hi, int buffer) {
#ifdef FEO_PORT
    feo_prun_note(lo, hi, buffer ? (__bridge const void *)g_keep : NULL);
#else
    prun_note_locked(lo, hi, buffer ? (id<MTLBuffer>)g_keep : nil);
#endif
}
void fixture_state(uint64_t *out, int id) {
    uint64_t skip = 0;
    for (int i = 0; i < g_npool; ++i) skip = skip * 33 + g_pools[i].gmem_skip;
    uint64_t words[] = {g_npool, g_nspan, g_plast, g_pidx_ok, g_vbuf_n, g_bbuf_n, g_vtex_n, g_nvtouch,
        g_pool_gen, g_vbuf_gen, g_prun_gen, g_big_chunked_n, retired, released, g_keep.count, skip};
    memcpy(out, words, sizeof words);
    out[20] = g_pool_res_n; out[21] = g_big_n; out[22] = dropped;
    if (id >= 0) {
        const pool_ent *p = &g_pools[id];
        out[16] = p->lo; out[17] = p->hi; out[18] = p->end; out[19] = p->reach;
    }
}
M
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -I"$nvn" -c "$work/objects.m" -o "$work/objects.o" $san "$@"
}
build() {
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/objects.o" -lframework=Foundation -lobjc native/checks/metal_spans.rs
}
extract "$nvn"
compile
# Clang and nightly Rust use different versions of the sanitizer runtime.
if [ -n "$san" ]; then
    runtime=$("$cc" -print-resource-dir)/lib/darwin
    build -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime" -o "$work/reference"
else
    build -o "$work/reference"
fi
san=
extract "$stage"
compile -DFEO_PORT
nm -uj "$work/objects.o" > "$work/imports"
for fn in feo_span_resolve feo_span_cache feo_prun_note feo_pool_detach_next; do
    grep -qx "_$fn" "$work/imports"
done
build "$@" --cfg feo_port -o "$work/port"
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Pool ranges, chunk promotion, sparse spans and cache bounds matched 256 synthetic lifecycles'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$side"
    done
fi
