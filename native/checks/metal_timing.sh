#!/bin/sh
# Replay Metal feedback on the CPU with a deterministic host clock, timestamp
# heap and guest epoch. No command buffer or graphics device is created.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_timing.XXXXXXXX")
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
#include <stdatomic.h>
#include <time.h>
#include "nvn_timestamp.h"
typedef struct seg_clk seg_clk;
typedef struct { uint32_t seg, type; } post_op;
typedef struct { _Atomic uint64_t fence; seg_clk *sc; uint64_t t_ready; } post_rec;
typedef struct { uint64_t gpu_tag; } DmCommitFB;
typedef uint64_t MTLTimestamp;
typedef struct { uint64_t timestamp; } MTL4TimestampHeapEntry;
static int mode;
static uint64_t heap_ticks;
double CACurrentMediaTime(void) { return 2000.0; }
static uint64_t now_ns(void) { return 2000000000000ull; }
uint64_t guest_ns_at_host_time(uint64_t t) { return t > 7000000 ? t - 7000000 : 0; }
uint64_t guest_ns(void) { return guest_ns_at_host_time(now_ns()); }
static uint64_t gpu_ticks(void) { return nvn_timestamp_from_ns(guest_ns()); }
static int ts_mode(void) { return mode; }
@interface ClockSource : NSObject
@end
@implementation ClockSource
- (NSData *)resolveCounterRange:(NSRange)range {
    if (range.location == 0) return [NSData data];
    return [NSData dataWithBytes:&heap_ticks length:sizeof(heap_ticks)];
}
- (void)sampleTimestamps:(uint64_t *)cpu gpuTimestamp:(uint64_t *)gpu { *cpu = 1000000000; *gpu = 900000000; }
- (uint64_t)queryTimestampFrequency { return 24000000; }
@end
static ClockSource *g_dev, *g_ts_heap;
#include "timing.h"
static seg_clk current;

void start(uint64_t frame, uint64_t commit) {
    gpu_tag_begin(frame);
    DmCommitFB fb = {frame + 1};
    gpu_tag_commit(&fb, commit);
}
void finish(uint64_t frame, double start, double end) { gpu_tag_done(frame, start, end); }
uint64_t stamp(double time, uint64_t now) { return gpu_s_guest_ns_at(time, now); }
void configure(int m, uint64_t begin, int ns, unsigned n) {
    mode = m;
    nvn_timestamp_ns = ns;
    if (!g_dev) g_dev = [ClockSource new];
    current.begin = begin;
    current.ncm = n;
    current.nb = n;
    for (unsigned i = 0; i < n; ++i) {
        current.cm[i] = i;
        current.b[i] = i;
        atomic_store(&current.t[i][0], 800000000 + i * 100000);
        atomic_store(&current.t[i][1], (i % 7) ? 800050000 + i * 100000 : 0);
    }
    g_line_fence = g_line_end = 0;
}
void measure(uint64_t *out, int clock, uint32_t seg, int top, uint64_t ticks, uint64_t fence,
             uint64_t ready, uint64_t c0, uint64_t c1) {
    @autoreleasepool {
        g_ts_heap = ticks ? g_dev : nil;
        heap_ticks = ticks;
        post_rec r = {.fence = fence, .sc = clock ? &current : NULL, .t_ready = ready};
        post_op op = {.type = top ? 0x10 : 0, .seg = seg};
        uint64_t off = sub_place(&r, c0, c1);
        out[0] = rep_ticks(&op, r.sc, current.ncm, c0, c1, off);
        out[1] = off;
        out[2] = g_line_fence;
        out[3] = g_line_end;
    }
}
uint64_t thread_ns(void) { return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID); }
M

build() {
    side=$1
    shift
    if [ "$side" = reference ]; then src=$nvn; else src=$stage; fi
    awk '
        /^#define SEG_CLK_N / || /^struct seg_clk \{/ { print }
        /^(static uint64_t gpu_s_guest_ns_at\(|_Static_assert\(SEG_CLK_N ==|#define GRING |static void gpu_tag_begin\(|extern void gpu_tag_begin\(|double mtl_gpu_ms\(|extern double mtl_gpu_ms\(|static uint64_t g_line_fence,|typedef struct .*} feo_gpu_line;)/ { emit=1 }
        /^(static uint64_t bp_now\(|static _Atomic uint64_t g_cur_frame;|static void gpu_tag_f\(|static void rp_flush_at\(|\/\/ Publish a 16-byte NVNcounterData)/ { emit=0 }
        emit { print }
    ' "$src/nvn_mtl.m" >"$work/timing.h"
    "${CC:-clang}" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$nvn" -c "$work/fixture.m" -o "$work/fixture.o"
    if [ "$side" = port ]; then
        nm -uj "$work/fixture.o" >"$work/imports"
        for kernel in gpu_tag_begin gpu_tag_done gpu_s_guest_ns_at feo_gpu_commit feo_gpu_report feo_gpu_place; do
            grep -qx "_$kernel" "$work/imports"
        done
    fi
    rustc "$@" --edition 2024 -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -O \
        -Clink-arg="$work/fixture.o" -lobjc -lframework=Foundation native/checks/metal_timing.rs -o "$work/$side"
    "$work/$side" >"$work/$side.out"
}
build reference
case ${FEO_SANITIZER:-} in
    "") build port --cfg port ;;
    address) build port +nightly --cfg port -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cmp "$work/reference.out" "$work/port.out"
echo 'Metal GPU feedback matched 512 synthetic frames and 512 report timelines, concurrent queues, late feedback and ring reuse'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do "$work/$side" bench; done
fi
