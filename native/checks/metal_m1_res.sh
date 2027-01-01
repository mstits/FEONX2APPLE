#!/bin/sh
# Differential test of the real driver entry points, including the weak
# Foundation tables, ownership through commit, fence retirement and counters.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_res.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

extract() {
    awk '
        /^static int c0_ssbo_base\(/ || /^_Static_assert\(DMSH_C0_SSBO_VS ==/ {emit=1}
        /^static uint64_t c2_handle\(/ {emit=0}
        /^static id compile_done\(/ {emit=1}
        /^\/\/ The shaders the host writes itself/ {emit=0}
        /^static id<MTLResidencySet> g_res,/ {emit=1}
        /^static void cb_end\(/ {emit=0}
        /^static _Atomic uint64_t (g_fence;|g_sub_open;|g_done;)/ {print}
        /^typedef struct \{ uint64_t wall, cpu; \} cp_stamp;/ {emit=1}
        /^#define AP_B / {emit=0}
        /^(static|extern) int gpu_err_has\(/ {emit=1}
        /^static void gpu_lost_check\(/ {emit=0}
        /^static os_unfair_lock g_res_mu / {emit=1}
        /^static _Atomic uint64_t g_sub_cmt;/ {emit=0}
        /^static uint64_t g_slow_commit_ns / {emit=1}
        /^static inline uint64_t q4_commit_elapsed/ {emit=0}
        /^(static|extern) void q4_commit_slow\(/ {emit=1}
        /^#include "nvn_rec.h"/ {emit=0}
        /^static NSHashTable \*g_res_objects,/ {emit=1}
        /^typedef struct \{ uint64_t serial, wh; \} fam_pool_ser;/ {emit=0}
        /^static char g_image_heap_owner_key/ {print; emit=0}
        /^\/\/ A waiting heap can cover/ || /^static int feo_recycle_enabled/ {emit=1}
        /^static int rh_fits\(/ {emit=0}
        /^typedef struct \{ own_use stamp;/ {emit=1}
        /^static void rh_trim\(void\)/ {emit=0}
        /^typedef struct \{ uint64_t total, free, wired, compressed/ {emit=1}
        /^static dispatch_source_t g_mp_src;/ {emit=0}
        /^static int g_res_check_on;/ {emit=1}
        /^static int pool_res_note\(/ {emit=0}
        /^(extern )?void mtl_res_stats\(/ {emit=1}
        /^\/\/ A drain off the submit thread/ {emit=0}
        emit
    ' "$1" >"$work/driver.h"
}

# A small Metal protocol stand-in keeps the comparison CPU-only. Each
# operation mutates a real NSMutableSet. No GPU, shader or title is required.
cat >"$work/test.m" <<'M'
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <objc/runtime.h>
#include <os/lock.h>
#include <mach/mach.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <sys/mman.h>
#include <sys/sysctl.h>
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define MDIE(...) abort()
static int logs, kicks, drains, retires;
void dm_log(const char *format, ...) { (void)format; ++logs; }
int dm_guest_file_active(void) { return 0; }
static os_unfair_lock g_smu;
static id<MTLDevice> g_dev;
static _Atomic int g_gfx_teardown;
static int recycle = 1;
#include "dmsh_abi.h"
#define NTEX 256
static int compiling, failures;
static void plain_compile_begin(void) { if (compiling++) abort(); }
static void plain_compile_end(void) { if (!compiling--) abort(); }
static void arch_died(NSError *e) { (void)e; if (!compiling) abort(); ++failures; }
static int sw_mode(const char *name, int dflt) { (void)name; return dflt; }
static inline int sw_on(int mode) { return mode && recycle; }
static void *realloc_or_die(void *p, size_t n, const char *why) { (void)why; p = realloc(p,n); if (!p) abort(); return p; }
static int own_retire_locked(id obj) { (void)obj; return ++retires % 5 != 0; }
#include "nvn_hmap.h"
typedef NSObject NvImageHeap;
typedef struct { uint32_t use, wr; const void *shared_storage; uint8_t unheld_only; } own_use;
static NvImageHeap *fam_owner(id<MTLTexture> t, uint64_t *wh) { (void)wh; return (id)t; }
static void col_cc_inv_all(void) {}
#include "driver.h"
static int on_sub_thread(void) { return 1; }
static void defer_kick(void) { ++kicks; }
static void gsb_tmp_drain(void) { ++drains; }
@interface Allocation : NSObject
@property NSUInteger allocatedSize, storageMode, length;
@property id heap, buffer, parentTexture;
@property BOOL texture;
@end
@implementation Allocation
- (BOOL)conformsToProtocol:(Protocol *)p {
    return p == @protocol(MTLResource) || p == (self.texture ? @protocol(MTLTexture) : @protocol(MTLBuffer));
}
@end

@interface Table : NSObject
@property NSMutableSet *items;
@property NSUInteger commits;
@end
@implementation Table
- (instancetype)init { if ((self = [super init])) _items = [NSMutableSet set]; return self; }
- (void)addAllocation:(id)o { [_items addObject:o]; }
- (void)removeAllocation:(id)o { [_items removeObject:o]; }
- (void)commit { ++_commits; }
- (NSUInteger)allocationCount { return _items.count; }
- (NSUInteger)allocatedSize { return _items.count * 4096; }
@end



@interface FakeHeap : NSObject
@property NSUInteger size, storageMode, cpuCacheMode;
@end
@implementation FakeHeap
- (id)newTextureWithDescriptor:(MTLTextureDescriptor *)desc offset:(NSUInteger)offset {
    if (offset || desc.width % 13 == 0) return nil;
    Allocation *a = [Allocation new]; a.texture = YES; a.heap = self;
    return a;
}
@end
@interface FakeDevice : NSObject
@property NSUInteger recommendedMaxWorkingSetSize;
@end
@implementation FakeDevice
- (id)newHeapWithDescriptor:(MTLHeapDescriptor *)desc {
    FakeHeap *h = [FakeHeap new];
    h.size = desc.size; h.storageMode = desc.storageMode; h.cpuCacheMode = desc.cpuCacheMode;
    return h;
}
- (MTLSizeAndAlign)heapTextureSizeAndAlignWithDescriptor:(MTLTextureDescriptor *)desc {
    return (MTLSizeAndAlign){desc.width * 16384, 16384};
}
@end
static void heaps(unsigned i) { @autoreleasepool {
    FakeDevice *dev = [FakeDevice new];
    dev.recommendedMaxWorkingSetSize = (4ull + i%9) << 30; g_dev = (id)dev;
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:1+i%61 height:64 mipmapped:NO];
    d.storageMode = MTLStorageModePrivate; recycle = i % 11 != 0;
    for (int k = 0; k < 4; ++k) { @autoreleasepool {
        id<MTLTexture> t = rh_place(d);
        printf("%lu ",(unsigned long)t.heap.size);
    }}
    unsigned n = 0;
    uint64_t bytes = rh_trim_n(1,&n);
    printf("%u %llu %llu %llu %llu ",n,(unsigned long long)bytes,(unsigned long long)g_rh_made,
        (unsigned long long)g_rh_reused,(unsigned long long)g_rh_trimmed);
} }
static void compare(unsigned round) { @autoreleasepool {
    Table *a = [Table new], *b = [Table new], *snap = [Table new];
    g_res = (id)a; g_tmp_res = round % 7 ? (id)b : nil; g_snap_res = (id)snap;
    unsigned n = 1 + round * 37 % 319;
    NSMutableArray *all = [NSMutableArray array];
    for (unsigned i = 0; i < n; ++i) {
        Allocation *o = [Allocation new]; o.texture = (i + round) % 4 == 0;
        o.allocatedSize = (round + i) * 8192;
        if (o.texture && i) o.heap = all[0];
        [all addObject:o];
        if ((i ^ round) & 1) tmp_res_add_at((id)o, (int)i % 29 + 1);
        else res_add_at((id)o, (int)i % 29 + 1);
        res_add_at((id)o, 92);
        if (i % 5 == 1) res_remove((id)o);
        if (i % 11 == 0) snap_res_add((id)o);
    }
    printf("%u %zu %zu %d ",round,g_res_qn,g_tmp_res_qn,res_pending());
    g_slow_commit_ns = round % 4 ? UINT64_MAX : 0;
    res_commit_retiring(round % 2 ? @[all.lastObject] : nil);
    printf("%lu %lu %lu %llu %llu %llu ",a.allocationCount,b.allocationCount,snap.allocationCount,
        (unsigned long long)g_res_alloc_bytes,(unsigned long long)g_tmp_res_alloc_bytes,(unsigned long long)g_snap_res_alloc_bytes);
    snap_res_remove_many((id)all);
    g_fence = round + 5; g_done = round + 2; g_sub_open = round % 3;
    Allocation *base = all[round%n], *view = [Allocation new];
    base.texture = YES; view.texture = YES; view.parentTexture = base;
    g_cb = all; g_tu_now = 3*round+1; g_tu_pass_no = round;
    tu_register((id)base,round+1,round%3);
    g_tu_now += 1; tu_wrote((id)view); tex_wf_note_id(base);
    if (round%5==0) tex_wf_note_rw_img();
    tu_rec *record = tu_find(view);
    printf("%u %u %u %u %llu %llu ",record->stamp.use,record->stamp.wr,record->pass,record->stamp.unheld_only,
        (unsigned long long)g_tex_wfence[tex_wf_slot((__bridge void *)base)],(unsigned long long)g_tex_wfence_rw_img);
    tu_register((id)view,round+2,1); tu_upgrade(base, view);
    record = tu_find(view); printf("%u %u ",record->stamp.use,g_tu.n);
    g_cb = nil; nvn_hm_clear(&g_tu,free); g_tu.klen = sizeof(uintptr_t);
    for (unsigned i=0;i<n;++i) defer_obj_at(all[i], i%7 == 0, round + i%6);
    if (round % 3 == 0) os_unfair_lock_lock(&g_smu);
    int back = defer_drain();
    if (round % 3 == 0) os_unfair_lock_unlock(&g_smu);
    printf("%d %lu %llu ",back,(unsigned long)g_deferred.count,(unsigned long long)defer_fence_now());
    defer_drain_buffers((__bridge CFSetRef)[NSSet setWithObject:all.lastObject]);
    g_done = g_fence; defer_drain_wait();
    for (id obj in all) res_remove(obj);
    res_commit();
    if (a.allocationCount || b.allocationCount || snap.allocationCount || res_pending() || g_deferred.count) abort();
    char line[1024]; mtl_res_stats(line,sizeof line);
    printf("%s %d %d %d %d %llu\n",strstr(line,", added "),logs,kicks,drains,retires,(unsigned long long)g_res_done);
    __weak id weak;
    @autoreleasepool { id o=[Allocation new]; weak=o; res_add(o); res_remove(o); }
    if (!weak) abort();
    @autoreleasepool { res_commit(); }
    if (weak) abort();
} }

static void diagnostics(unsigned round) { @autoreleasepool {
    g_dev = nil;
    NSError *e = nil;
    if (dev_cps(nil,&e) || e.code != 3) abort();
    e = nil; if (dev_rps(nil,&e) || e.code != 3) abort();
    e = nil; if (dev_mps(nil,&e) || e.code != 3) abort();
    if (dev_lib(@"",&e) || e || dev_fn(nil,nil,nil,NULL) || compiling) abort();
    uint64_t tex[256] = {0}, img[8] = {0};
    for (unsigned i=0;i<256;i++) tex[i] = i+round;
    for (unsigned i=0;i<8;i++) img[i] = (round & (1u<<i)) ? i+0x1000 : 0;
    printf("%d %d %llu %llu ",failures,c0_ssbo_base((int)(round%11)-2,(round/11)%4),
        (unsigned long long)tex_slot_h(tex,img,round),(unsigned long long)tex_slot_h(tex,img,32+round%8));
    heaps(round);
    g_mp_act_lv = round%3; g_mp_want=0;
    mem_pressure_event((round/3)%3);
    sys_mem_t m = sys_mem(); char desc[256];
    mem_pressure_said(desc,sizeof desc);
    printf("%d %llu %d %d %s ",m.ok,(unsigned long long)m.total,g_mp_cur,g_mp_want,desc);
    NSError *error = [NSError errorWithDomain:round&1 ? MTL4CommandQueueErrorDomain : @"IOGPU"
        code:round%8 userInfo:@{NSLocalizedDescriptionKey:round%3 ? @"InnocentVictim" : @"SubmissionsIgnored"}];
    for (unsigned i = 0; i < round%6; i++)
        error = [NSError errorWithDomain:@"Parent" code:1 userInfo:@{NSUnderlyingErrorKey:error}];
    int site = round % WS_N;
    ws_put(site, ws_t0(), round%2); ws_fb(round+1,0); ws_wake(round+1); ws_fb(round+1,0);
    printf("%d %d %d %llu %llu %llu ",gpu_err_has(error,5,0),gpu_err_only_victim(error,0,0),gpu_err_only_victim(error,1,0),
        (unsigned long long)g_ws_n[site],(unsigned long long)g_ws_blk[site],(unsigned long long)g_ws_wake_n);
    if (round % 9 == 1) ws_report(round,9);
    cp_end(round%8,cp_begin()); printf("%llu ",(unsigned long long)g_cp_calls[round%8]);
    if (round % 13 == 0) { g_cp_last = clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) - 5100000000ull; cp_report(); }
} }

void run_cases(void) {
    setenv("DM_NVN_CPUPROF","1",1);
    for (unsigned i = 0; i < 512; ++i) { diagnostics(i); compare(i); }
}
M
for side in metal_driver_pr23 metal_driver; do
    stage="$work/$side/dm/gfx/nvn"
    mkdir -p "$stage"
    cp engine/dm/gfx/nvn/nvn_mtl.m "$stage/"
    for part in formats metal_ops "$side"; do
        "$install" adapt "$part" "$work/$side"
    done
    extract "$stage/nvn_mtl.m"
    "${CC:-clang}" -Iengine/dm/gfx/nvn -fobjc-arc -O2 -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function \
        -Wno-unused-variable -c "$work/test.m" -o "$work/test.o"
    {
        echo "#[path=\"$PWD/native/metal_residency.rs\"] mod cache;"
        if [ "$side" = metal_driver ]; then
            nm -uj "$work/test.o" | grep -qx _res_commit_retiring
            nm -uj "$work/test.o" | grep -qx _defer_drain
            echo "#[path=\"$PWD/native/metal_helpers.rs\"] mod metal_helpers;"
            echo "#[path=\"$PWD/native/metal_m1_res.rs\"] mod residency;"
        fi
        echo 'unsafe extern "C" { fn run_cases(); } fn main() { unsafe { run_cases() } }'
    } >"$work/compare.rs"
    rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
        -Clink-arg="$work/test.o" -lobjc -lframework=Metal -lframework=Foundation \
        -lframework=QuartzCore "$work/compare.rs" -o "$work/compare"
    "$work/compare" >"$work/$side.out"
done
cmp "$work/metal_driver_pr23.out" "$work/metal_driver.out"
echo "Metal residency, retirement, error traversal and wait accounting matched 512 synthetic sequences"
