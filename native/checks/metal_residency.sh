#!/bin/sh
# CPU-only heap, serial, and compressed texture family lifetimes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_residency.XXXXXXXX")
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
cat >"$work/fixture.m" <<'M'
#import <Foundation/Foundation.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <time.h>

uint64_t thread_ns(void) { return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID); }

typedef NSUInteger MTLStorageMode, MTLCPUCacheMode, MTLHazardTrackingMode;
enum { MTLHeapTypePlacement = 1 };
#define MTLHeapDescriptor TestHeapDescriptor
#define MTLHeap TestHeapProtocol
@protocol MTLHeap
@property NSUInteger size, storageMode, cpuCacheMode;
@end
@interface TestHeap : NSObject<MTLHeap>
@property uint64_t token;
@end
@implementation TestHeap
@synthesize size, storageMode, cpuCacheMode;
@end
@interface MTLHeapDescriptor : NSObject
@property NSUInteger size, storageMode, cpuCacheMode, type, hazardTrackingMode;
@end
@implementation MTLHeapDescriptor
@end
@interface TestDevice : NSObject
@property uint64_t recommendedMaxWorkingSetSize;
@end
static uint64_t next_heap;
@implementation TestDevice
- (id<MTLHeap>)newHeapWithDescriptor:(MTLHeapDescriptor *)hd {
    TestHeap *h = [TestHeap new];
    h.size = hd.size;
    h.storageMode = hd.storageMode;
    h.cpuCacheMode = hd.cpuCacheMode;
    h.token = ++next_heap;
    return h;
}
@end
static uint64_t fixture_time, epoch;
#define clock_gettime_nsec_np(kind) fixture_time
static TestDevice *g_dev;
static _Atomic int g_gfx_teardown, g_image_heap_n, g_image_heap_comp_n;
static int enabled;
static inline int sw_on(int m) { return m && enabled; }
static int sw_mode(const char *name, int dflt) { (void)name; return dflt; }
static void *realloc_or_die(void *p, size_t n, const char *why) {
    (void)why;
    p = realloc(p,n);
    if (!p) abort();
    return p;
}
static int treg_serial_held(uint64_t serial) { return epoch == 0 || ((epoch ^ serial) % 9) != 0; }
static uint64_t events[2048], n;
static void record(uint64_t v) { if (n >= 2048) abort(); events[n++] = v; }
void own_note(uint64_t serial) { record(serial); }
static void args_dirty_all(void) { record(UINT64_MAX); }
static void res_remove(id<MTLHeap> heap) { record(((TestHeap *)heap).token); }
#include "residency.h"

static NvImageHeap *family;
uint64_t const *read_events(uint64_t *count) {
    *count = n;
    n = 0;
    return events;
}
void seed(uint64_t ws, unsigned count, int on) {
    if (!g_dev) g_dev = [TestDevice new];
    g_dev.recommendedMaxWorkingSetSize = ws;
    enabled = on;
    for (unsigned i = 0; i < count; ++i) {
        TestHeap *h = [TestHeap new];
        h.token = ++next_heap;
        h.storageMode = i % 3;
        h.cpuCacheMode = i % 2;
        h.size = (128 + i % 53) * 8192;
        fixture_time = 100000 + ((i * 71) % 17) * 100;
        rh_wait(h);
    }
}
uint64_t request(uint64_t size, unsigned mode, int report) {
    @autoreleasepool {
        int reused;
        TestHeap *h = (TestHeap *)rh_heap(size, mode % 3, mode % 2, 0, &reused);
        if (report) {
            record(h.token);
            record(h.size);
            record(reused);
            record(g_rh_bytes);
            record(g_rh_n);
            record(res_budget_pressure(size, g_dev.recommendedMaxWorkingSetSize));
        }
        rh_wait(h);
        return h.token;
    }
}
void trim(uint64_t time, int all) {
    fixture_time = time;
    unsigned count;
    record(rh_trim_n(all, &count));
    record(count);
    record(g_rh_bytes);
    record(g_rh_n);
    record(g_rh_made);
    record(g_rh_reused);
    record(g_rh_trimmed);
    for (unsigned i = 0; i < g_rh_n; ++i) record(((__bridge TestHeap *)g_rh[i].heap).token);
}
void change(uint64_t step, uint64_t dimension) {
    if (!family) {
        family = [NvImageHeap new];
        family->compressed = 1;
        ++g_image_heap_n;
        ++g_image_heap_comp_n;
    }
    epoch = step;
    for (uint64_t i = 0; i <= 128; ++i)
        fam_track_pool_serial(family, (i * 7 + step) % 140, step == 0 ? 0 : (i + step) % 5);
    fam_set_valid(family, dimension);
    record(family->valid_wh);
    comp_fam_add((void *)(step + 1), (void *)(step >> 2), -(int64_t)step, step % 127);
    if (step % 5) comp_fam_del((void *)(step * 3 / 4 + 1));
    record(g_comp_fams_n);
    for (unsigned i = 0; i < g_comp_fams_n; i++) {
        comp_fam_ent e = g_comp_fams[i];
        record((uintptr_t)e.owner_id);
        record((uintptr_t)e.pool);
        record(e.off);
        record(e.format);
    }
}
void cleanup(void) {
    family = nil;
    g_dev = nil;
    if (g_image_heap_n || g_image_heap_comp_n || g_rh_n) abort();
    free(g_comp_fams);
    free(g_rh);
}
M
build() {
    side=$1
    shift
    if [ "$side" = reference ]; then src=$nvn; else src=$stage; fi
    awk '
        /^static int small_working_set\(/ {emit=1}
        /^static char g_image_heap_owner_key/ {emit=0}
        /^static os_unfair_lock g_treg_ser_lk =/ {emit=1}
        /^static inline void fam_mark_valid\(/ {emit=0}
        /^enum { RH_SLACK =/ || /^static id<MTLHeap> rh_heap\(/ {emit=1}
        /^static id<MTLTexture> rh_place\(/ {emit=0}
        /^static uint64_t rh_trim_n\(int all, unsigned \*n_out\) \{/ {emit=1}
        /^static void rh_trim\(void\) \{/ {emit=0}
        emit
    ' "$src/nvn_mtl.m" >"$work/residency.h"
    "${CC:-clang}" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -Wno-unused-variable -c "$work/fixture.m" -o "$work/fixture.o"
    if [ "$side" = port ]; then
        nm -uj "$work/fixture.o" >"$work/imports"
        for kernel in feo_heap_acquire feo_heap_wait feo_heap_trim feo_family_insert feo_family_remove \
            feo_family_track feo_family_changed res_budget_pressure rh_new_heap_size; do
            grep -qx "_$kernel" "$work/imports"
        done
    fi
    rustc "$@" --edition 2024 -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -O \
        -Clink-arg="$work/fixture.o" -lobjc -lframework=Foundation native/checks/metal_residency.rs -o "$work/$side"
    "$work/$side" >"$work/$side.out"
}
build reference
case ${FEO_SANITIZER:-} in
    "") build port --cfg port ;;
    address) build port +nightly --cfg port -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cmp "$work/reference.out" "$work/port.out"
echo "Metal residency matched 512 heap sequences and 512 compressed family transitions"
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do "$work/$side" bench; done
fi
