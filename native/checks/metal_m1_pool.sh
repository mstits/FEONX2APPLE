#!/bin/sh
# Compare the staged pool, shader-key and generation paths with their
# pre-port implementations. Only the backing objects and submission
# notifications are synthetic. The same renderer lock and span code run.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_pool.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

cat >"$work/fixture.m" <<'M'
#import <Foundation/Foundation.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include <unistd.h>
#include <mach/mach.h>
#include <fcntl.h>
#include "nvn_hmap.h"
#define MTL_LEN_UNKNOWN UINT64_MAX
#define MTL_BIG_POOL_MIN (256u << 20)
#define NVN_MEMORY_POOL_FLAGS_VIRTUAL 0x200
#define MDIE(...) abort()
#define MLOG dm_log
void dm_log(const char *fmt, ...) { (void)fmt; }
static void *realloc_or_die(void *p, size_t n, const char *what) {
    (void)what; void *result = realloc(p, n); assert(result); return result;
}
@protocol MTLBuffer
@property uint64_t gpuAddress, length;
@end
@interface PoolBuffer : NSObject <MTLBuffer>
@end
@implementation PoolBuffer
@synthesize gpuAddress, length;
@end
static os_unfair_lock g_mu = OS_UNFAIR_LOCK_INIT;
static _Atomic unsigned g_big_n;
static _Atomic uint64_t g_sub_open, g_fence;
static void (*g_pool_gone_between)(void);
static uint64_t adds, commits, retire, drops, drains, promotions;
static int drain_now;
static void as_drop_pool(const void *key) { drops += (uintptr_t)key; }
static void gsb_tmp_drop_range(uintptr_t lo, uintptr_t hi) { drops = drops * 37 + hi - lo; }
static void gsb_tmp_drain(void) { drains++; }
static void defer_obj_at(id<MTLBuffer> b, int keep, uint64_t f) {
    assert(!keep); retire = retire * 33 + f + b.length;
}
static void res_add(id<MTLBuffer> b) { adds += b.length; }
static void feo_m1_resident(void *obj) { res_add((__bridge id<MTLBuffer>)obj); }
static void res_commit(void) { commits++; }
static int big_can_drain_now(void) { return drain_now; }
static void big_promote(const void *mem, const char *why) {
    (void)why; promotions += (uintptr_t)mem;
}
static id<MTLBuffer> pool_buf(uintptr_t lo, uintptr_t hi) {
    PoolBuffer *b = [PoolBuffer new]; b.length = hi - lo; b.gpuAddress = lo + 0x11100000000ull; return b;
}
void mtl_init(void);
#include "body.inc"
void mtl_init(void) { if (!g_keep) g_keep = [NSMutableArray new]; }
static void between(void) { g_fence++; g_sub_open = 0; }
void begin_round(unsigned i) {
    g_pool_gone_between = (i & 1) ? between : NULL;
    g_sub_open = i & 2 ? 1000 + i : 0; g_fence = i + 1;
    g_gmem_active = !!(i & 4); drain_now = !!(i & 8);
    [g_big_retire removeAllObjects]; g_big_retire_n = 0;
}
void invalidate(void) { atomic_fetch_add(&g_pool_gen, 1); }
void texture(uint64_t serial, uintptr_t lo, uintptr_t hi) {
    os_unfair_lock_lock(&g_mu);
    int i = pool_held(lo, hi - lo);
    assert(i >= 0); pool_res(i);
    os_unfair_lock_unlock(&g_mu);
    vtex_add(serial, (void *)lo, lo, hi);
    vtex_del(serial);
}
void record_key(const char *key) { bf_want_note(key); shader_missing_note(key); }
int registration(int id, int kind, unsigned age, int *record) {
    reg_bump(id, kind); return reg_read(mtl_reg_gen_now() - age, record, record + 1);
}
void lookup(uint64_t addr, uint64_t len, int upload, uint64_t out[8]) {
    int whole = -1; void *buf = NULL;
    t_tex_upload_lookup = upload;
    out[0] = mtl_lookup_why_ex(addr, len, "trace", &buf, out + 1, out + 2, out + 3, &whole);
    out[4] = whole; out[5] = !!buf; out[6] = commits; out[7] = g_pool_gen;
    if (buf) {
        char note[104];
        assert(pool_res_note((__bridge id<MTLBuffer>)buf, note, sizeof note));
        fputs(note, stdout);
    }
    t_tex_upload_lookup = 0;
}
void snapshot(void) {
    uint64_t stats[] = {g_pool_adds, g_npool, g_nspan, g_nbig, g_pool_res_n, g_plast,
        g_pidx_ok, g_naddr, g_nvtouch, g_prun_gen, g_keep.count, g_big_retire.count,
        g_pool_gen, g_vbuf_gen, g_reg_gen, g_big_chunked_n, g_big_n, adds, commits,
        retire, drops, drains, promotions, g_fence, g_sub_open};
    assert(fwrite(stats, sizeof stats, 1, stdout) == 1);
}
M
run() {
    side=$1
    step=$2
    shift 2
    stage="$work/$side/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$step"; do "$install" adapt "$part" "$work/$side"; done
    awk '
        /^typedef struct .*pthread_mutex_t mu, append_mu;/ { emit = 1 }
        /^#define C1_BANK_SIZE / { emit = 0 }
        /^static NSHashTable \*g_dead_pools;/ { emit = 1 }
        emit { print }
        /^extern int mtl_gpu_addr_len_why\(/ { exit }
        /^static int mtl_gpu_addr_len_why\(/ { end = 1 }
        end && /^}/ { exit }
    ' "$stage/nvn_mtl.m" > "$work/body.inc"
    "${CC:-clang}" -fobjc-arc -O2 -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function -Wno-missing-field-initializers \
        -I"$nvn" -c "$work/fixture.m" -o "$work/fixture.o"
    if [ "$side" = port ]; then
        nm -uj "$work/fixture.o" > "$work/imports"
        for name in feo_shader_want mtl_lookup_why_ex reg_bump reg_read vtex_add; do
            grep -qx "_$name" "$work/imports"
        done
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --cfg "$side" --cfg feo_host_msl -Clink-arg="$work/fixture.o" -lframework=Foundation \
        -lobjc native/checks/metal_m1_pool.rs -o "$work/$side/run"
    for kind in keys missing; do
        printf '0000000000000000\n00000000000000FA\r\ncorrupt\n00000' >"$work/$side/$kind"
    done
    DM_NVN_POOL_CHUNKS=1 DM_NVN_BF_WANT="$work/$side/keys" DM_NVN_MISSING_KEYS="$work/$side/missing" \
        "$work/$side/run" >"$work/$side/events"
}
case ${FEO_SANITIZER:-} in
    "") set -- ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
run reference metal_driver_pr23 "$@"
run port metal_driver "$@"
for log in events keys missing; do cmp "$work/reference/$log" "$work/port/$log"; done
echo 'Metal shader requests, pool lifetimes, lookup caches and registration histories matched 320 synthetic rounds'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side/run" "$side"
    done
fi
