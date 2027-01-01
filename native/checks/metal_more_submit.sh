#!/bin/sh
# Record deferred writes, fence selection and delayed profiler callbacks using
# the preceding and current renderer. No device or display is required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_more_submit.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
# Expose the private growth operation only in the comparison binary.
cp native/metal_m1_encode.rs "$work/encode.rs"
cat >> "$work/encode.rs" <<'RS'
#[unsafe(no_mangle)]
unsafe extern "C" fn reserve_labels() -> i32 {
    i32::from(unsafe { grow_labels(&feo_m1_profile) })
}
RS
rustc --edition=2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" --crate-type=staticlib \
    - -o "$work/libsubmit.a" <<RS
#[path="$work/encode.rs"] mod encode;
#[path="$PWD/native/metal_m1_submit.rs"] mod submit;
#[path="$PWD/native/metal_more_submit.rs"] mod owner;
RS
rustc --edition=2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" --crate-type=staticlib \
    native/metal_m1_submit.rs -o "$work/libpost.a"
cat > "$work/test.m" <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <execinfo.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <time.h>
#include <string.h>
enum { VIS_RING=512, VIS_SLOTS=8192, SBW_REPORT=2,
       NVN_COUNTER_TYPE_TIMESTAMP=0, NVN_COUNTER_TYPE_TIMESTAMP_TOP=16 };
#include "types.h"
static vis_buf g_vis_ring[VIS_RING];
static int g_vis_ring_n, g_vis_ring_i, g_seg_work, claims;
static uint32_t g_vis_n;
static id<MTLBuffer> g_vis;
static _Atomic uint64_t g_done;
static uint64_t g_fence, g_cnt_report[32], g_cnt_reset[32], digest;
static id<MTLDevice> g_dev;
static id<MTLSharedEvent> g_ev;
static post_op *g_post;
static size_t g_npost, g_postcap;
static void mix(uint64_t n) { digest = (digest ^ n) * 0x100000001b3ULL; }
static void res_add(id obj) { mix(1000 + (obj != nil)); }
static uint64_t commit_now(void) { return 0; }
static void ts_clk(void) { mix(g_npost); }
static void sbw_note(uint64_t a, uint64_t n, int kind) { mix(a); mix(n); mix(kind); }
void hw_note(uint64_t a) { mix(~a); }
int nvn_shadow_arm(uint64_t a, uint64_t n) { mix(a); mix(n); return 1; }
void dm_log(const char *fmt, ...) { (void)fmt; abort(); }
#define MLOG dm_log
void nvn_dirty_own_thread(void) { ++claims; }
#define gp_report receive_report
#include "profile.h"
#ifdef LEGACY
int gp_active(void) { return g_cur_frame >= (uint64_t)g_gp_f0 && g_cur_frame <= (uint64_t)g_gp_f1; }
#endif
extern void mtl_sub_event(volatile uint32_t *, uint32_t, uint32_t);
extern void mtl_sub_report_value(uint64_t, uint32_t);
extern void mtl_sub_counter(uint64_t, uint32_t);
extern void mtl_counter_stats(uint64_t *, uint64_t *);
#include "record.h"
#include "owner.h"

static void (^pending)(void);
@interface Recorder : NSObject
@end
@implementation Recorder
- (void)notifyListener:(MTLSharedEventListener *)l atValue:(uint64_t)v
                 block:(void (^)(id<MTLSharedEvent>,uint64_t))b {
    assert(l && !pending); mix(v);
    pending = ^{ b(nil,v); };
}
- (void)addFeedbackHandler:(void (^)(id<MTL4CommitFeedback>))b {
    assert(!pending); mix(42);
    pending = ^{ b(nil); };
}
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)len options:(MTLResourceOptions)opts {
    mix(len); mix(opts); return (id)[NSObject new];
}
@end
static void finish(Recorder *o) {
#include "finish.h"
}
static gp_lab *original;
void receive_report(int slot,int heaps,int n,int dropped,gp_lab *labels,uint64_t frame) {
    assert(atomic_load(&g_gp_slots[slot].busy));
#ifndef LEGACY
    assert(labels == original);
#endif
    mix(slot); mix(heaps); mix(n); mix(dropped); mix(frame);
    for (int j=0; j<n; ++j) { mix(labels[j].draws); mix(labels[j].pass); }
    free(labels);
    atomic_store(&g_gp_slots[slot].busy,0);
}

static void enter(void) {
#include "enter.h"
    assert(on_sub_thread() && atomic_load(&g_sub_thread_set));
    up_owner_check("current");
}
static void *handoff(void *arg) {
    assert(!on_sub_thread()); enter(); enter();
    return arg;
}

// Use the previous gp_begin allocation policy on the reference side.
// Production Rust grows its own storage on the current side. Each timed
// frame includes allocation, synthetic recording and immediate consumption.
extern int reserve_labels(void);
static void sample(Recorder *o, int count, uint64_t frame) {
    g_gp_slot = frame % GP_SLOTS;
    g_gp_state = 1; g_gp_every = 0; g_gp_dropped = 0;
    g_gp_frame = frame; g_cur_frame = frame + 1; g_gp_f0 = 1; g_gp_f1 = frame;
    for (int i=0; i<count; ++i) {
        if (i == g_gp_lab_cap) {
#ifdef LEGACY
            g_gp_lab_cap = i ? 2*i : GP_ENC_CHUNK;
            g_gp_lab = realloc(g_gp_lab, (size_t)g_gp_lab_cap * sizeof(gp_lab));
            assert(g_gp_lab);
#else
            assert(reserve_labels() && g_gp_lab && g_gp_lab_cap > i);
#endif
        }
        g_gp_lab[i] = (gp_lab){ .kind='R', .draws=(uint32_t)i, .pass=frame+i };
    }
    original = g_gp_lab;
    g_gp_n = count;
    finish(o);
    assert(pending);
    pending(); pending=nil;
}
static void benchmark(Recorder *o) {
    const int counts[] = {32, 65, 129, 257, 513, 1025, 2048, 4097, 8192, GP_ENC_MAX};
    for (unsigned k=0; k<sizeof counts/sizeof *counts; ++k) {
        int count = counts[k], reps = 65536/count;
        for (int i=0; i<8; ++i) sample(o, count, i+1);
        for (int i=0; i<10; ++i) {
            uint64_t start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID);
            for (int j=0; j<reps; ++j) sample(o, count, 101+i*reps+j);
            uint64_t elapsed = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start;
            printf("%d %016llx %.2f\n", count, digest, (double)elapsed/reps);
        }
        free(g_gp_lab); g_gp_lab = NULL; g_gp_lab_cap=0;
    }
}

int main(int argc, char **argv) {
    @autoreleasepool {
        assert(!on_sub_thread()); up_owner_check("initial");
        enter();
        Recorder *o = [Recorder new];
        g_ev = (id)o; g_dev = (id)o;
        if (argc == 2 && !strcmp(argv[1], "bench")) { benchmark(o); return 0; }
        for (unsigned i=0; i<512; i++) {
            pthread_t thread;
            assert(!pthread_create(&thread,NULL,handoff,NULL));
            assert(!pthread_join(thread,NULL) && !on_sub_thread());
            enter(); enter(); assert(claims == 3 + (int)i*2);

            g_vis_ring_i = (i%17 == 0) ? 0 : -1;
            g_vis_ring_n = i%7 == 0 ? VIS_RING : (int)(i%64);
            g_vis_n = 32; g_done = i;
            for (int j=0; j<g_vis_ring_n; ++j) g_vis_ring[j].fence = i + 1;
            if (i%3 && g_vis_ring_n) g_vis_ring[i%g_vis_ring_n].fence = i;
            vis_take(); vis_take();
            mix(g_vis_ring_i); mix(g_vis_ring_n); mix(g_vis_n);
            if (g_vis_ring_i >= 0) mix(g_vis_ring[g_vis_ring_i].fence);

            g_seg_work = i&1; g_seg = i*13; g_npost=0;
            g_cnt_report[i%32] = i; g_cnt_reset[i%32] = ~i;
            uint64_t rep[32], rst[32]; mtl_counter_stats(rep,rst);
            for (int j=0; j<32; j++) { mix(rep[j]); mix(rst[j]); }
            for (unsigned j=0; j<=i%65; j++) {
                uint64_t a=0x10000ULL+i*32+j;
                mtl_sub_event((volatile uint32_t *)(uintptr_t)a,j%2,i+j);
                mtl_sub_counter(a+8,j%32); mtl_sub_report_value(a+16,j+i);
            }
            for (size_t j=0; j<g_npost; ++j) {
                post_op p=g_post[j];
                mix(p.kind); mix((uintptr_t)p.val); mix(p.mode); mix(p.v);
                mix(p.addr); mix(p.type); mix(p.seg); mix((uintptr_t)p.vis); mix(p.copy_end);
            }

            g_fence = 3*i+1; g_gp_slot = i%GP_SLOTS;
            g_gp_slots[g_gp_slot].heaps_used = i%GP_HEAPS;
            g_gp_state = 1; g_gp_every = i%2; g_gp_dropped = i%8;
            g_gp_frame = i+2; g_cur_frame = i+2; g_gp_f0=1; g_gp_f1=i+2;
            g_gp_cur = 1; g_gp_e = &claims;
            g_gp_lab_cap = 0; g_gp_n = i*53%4097;
#ifdef LEGACY
            g_gp_lab = calloc((size_t)g_gp_n+1,sizeof(gp_lab));
            g_gp_lab_cap = g_gp_n;
#endif
            for (int j=0; j<g_gp_n; ++j) {
#ifndef LEGACY
                if (j==g_gp_lab_cap) assert(reserve_labels() && g_gp_lab && g_gp_lab_cap > j);
#endif
                g_gp_lab[j].draws = i+j; g_gp_lab[j].pass = ((uint64_t)i<<32)+j;
            }
            original = g_gp_lab;
            finish(o); assert(!pending);
            g_cur_frame++;
            finish(o); assert(pending);
            mix(g_gp_slot); mix(g_gp_n); mix(g_gp_state); mix(g_gp_dropped);
            mix(g_gp_cur); mix(g_gp_e == NULL);
#ifndef LEGACY
            assert(!g_gp_lab && !g_gp_lab_cap);
#endif
            finish(o);
            // The submitter can immediately overwrite its own storage.
            free(g_gp_lab); g_gp_lab = calloc(1,sizeof(gp_lab)); g_gp_lab_cap=1;
            g_gp_lab->pass=UINT64_MAX;
            pending(); pending=nil;
            free(g_gp_lab); g_gp_lab=NULL;
            printf("%u %016llx\n", i, digest);
        }
        free(g_post);
    }
}
OBJC
for mode in metal_driver_pr26 metal_driver; do
    dir="$work/$mode"
    stage="$dir/dm/gfx/nvn"
    mkdir -p "$stage"
    cp engine/dm/gfx/nvn/nvn_mtl.m "$stage/"
    for part in formats metal_ops "$mode"; do "$install" adapt "$part" "$dir"; done
    src="$stage/nvn_mtl.m"
    awk '/^typedef struct .*} (post_op|vis_buf);/ {print}' "$src" >"$dir/types.h"
    awk '/^enum \{ GP_MAX =/ {a=1} a {print} /^} feo_m1_profile =/ {b=1} b && /^};/ {exit}' "$src" >"$dir/profile.h"
    awk '/^extern void vis_take\(void\);/ {print}
         /^extern void feo_m1_post\(/ {a=1}
         /^\/\/ Counter timestamps \(NVN/ {exit} a {print}' "$src" >"$dir/record.h"
    awk '/^extern int on_sub_thread/ {print}
         /^static (pthread_t g_sub_thread;|_Atomic int g_sub_thread_set;)/ {a=1}
         a && /^\/\/ Every command buffer/ {exit} a {print}' "$src" >"$dir/owner.h"
    awk '/^static void feo_m1_begin_command\(void\) \{/ {a=1;next}
         a && /up_idle_release\(/ {exit}
         a && !/MDIE/ {print}' "$src" >"$dir/enter.h"
    awk '/^    (if \(g_gp_every\) )?gp_periodic_finish\(\);/ {a=1}
         a && /cb_commit\(o, REC_CMT_END\)/ {exit} a {print}' "$src" >"$dir/finish.h"
    if [ "$mode" = metal_driver_pr26 ]; then set -- -DLEGACY "$work/libpost.a"; else set -- "$work/libsubmit.a"; fi
    clang -O2 -mcpu="$cpu" -fobjc-arc -Werror -Wall -Wno-unused-function -I"$dir" "$work/test.m" "$@" \
        -framework Foundation -framework Metal -Wl,-dead_strip -o "$dir/test"
    "$dir/test" >"$dir/out"
done
cmp "$work/metal_driver_pr26/out" "$work/metal_driver/out"
echo 'Metal matched 512 submitter changes, visibility and counter batches and delayed profiler completions'
if [ "${FEO_BENCH:-0}" = 1 ]; then
    old="$work/metal_driver_pr26"
    new="$work/metal_driver"
    for i in $(seq 1 20); do
        set -- "$old" "$new"
        if [ $((i % 2)) = 0 ]; then set -- "$new" "$old"; fi
        for side in "$@"; do "$side/test" bench >> "$side/times"; done
    done
    for side in "$old" "$new"; do
        cut -d' ' -f1-2 "$side/times" > "$side/digests"
        for n in 32 65 129 257 513 1025 2048 4097 8192 16384; do
            awk -v n="$n" '$1==n { print $3 }' "$side/times" | sort -n |
                awk -v n="$n" 'NR==100 {a=$1} NR==101 {b=$1}
                    END {if(NR!=200) exit 1; printf "%d labels %.2f ns/frame\n",n,(a+b)/2}'
        done > "$side/medians"
    done
    cmp "$old/digests" "$new/digests"
    echo 'Profile labels, median thread CPU time for 200 measurements (PR26 then current)'
    paste "$old/medians" "$new/medians"
fi
