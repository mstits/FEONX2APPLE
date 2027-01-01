#!/bin/sh
# Compare the staged compiler with its PR23 predecessor. The test process uses
# synthetic Objective-C compiler replies, never a GPU device or real archive.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m4-captures.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
for side in reference adapted; do
    adapter=metal_driver
    if [ "$side" = reference ]; then adapter=metal_driver_pr23; fi
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$adapter"; do
        "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
    done
    cp "$stage/nvn_mtl.m" "$work/$side.m"
done
grep -q '^} feo_m4_capture = {' "$work/adapted.m"
grep -q '^static int fn_claim(' "$work/reference.m"
# Use the same host declarations, public ivars and callback ABI on both sides.
cat >"$work/host.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <pthread.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <errno.h>
#include <unistd.h>
#include "nvn_hmap.h"
void dm_log(const char *fmt, ...) { (void)fmt; }
#define MLOG dm_log
uint64_t now_ns(void), bp_now(void);
_Atomic uint64_t dm_present_ns;
static void plain_compile_end(void), arch_died(NSError *);
OBJC
sed -n '
    /^static id<MTLDevice> g_dev;/p
    /^static id compile_done(/,/^}/p
    /^static _Atomic int g_warm_stop;/p
    /^static char g_lib_tag,/p
    /^static id<MTL4Compiler> g_comp4;/p
    /^static NSArray<id<MTL4Archive>> \*g_arch4,/p
    /^enum { PSO_ARCH_COMPACT =/,/^static unsigned char \*g_compact_state;/p
    /^extern NSMutableSet<NSString \*> \*feo_arch_lines(/p
    /^extern void feo_arch_save(/p
    /^static dispatch_queue_t g_arch_q;/p
    /^static _Atomic uint64_t g_arch_deaths;/p
    /^enum ArchPkgState {/,/^@implementation ArchEpoch @end/p
    /^static nvn_hmap g_arch_ix =/p
    /^static NSArray<id<MTL4Archive>> \*g_arch_ixf,/p
    /^static NSMutableSet<NSString \*> \*g_arch_opened;/p
    /^@interface ArchUse :/,/^static _Atomic int g_sweep_warm,/p
    /^@interface ArchCompat :/,/^static os_unfair_lock g_arch_compat_lock/ { /^static os_unfair_lock g_arch_compat_lock/!p; }
    /^static ArchEpoch \*g_ep;/,/^static dispatch_group_t g_arch_pending;/p
    /^static NSArray<id<MTL4Archive>> \*g_arch_bundles;/p
    /^static int g_pre_tool,/p
    /^static NSUInteger g_prewarm_files;/p
    /^@interface ArchPlan :/,/^extern feo_arch_batch_t feo_arch_batch(/p
' "$work/reference.m" >>"$work/host.m"
cat >>"$work/host.m" <<'OBJC'
// External dependencies at the edges of the extracted driver. The fake device
// and all input decisions and counters are supplied by Rust.
int arch_retire(NSString *), fd_sparse_off_true(MTL4FunctionDescriptor *);
static int arch_compact_allowed(void) { return 1; }
uint64_t arch_key(MTL4PipelineDescriptor *);
MTL4PipelineDescriptor *mtl4_desc_sparse_off_false(MTL4PipelineDescriptor *);
NSString *pso_user_path(void), *arch_keys_path(NSString *);
int arch_keys_old(NSString *);
NSUInteger feo_arch_index(nvn_hmap *, NSData *, id, int);
static void arch_map_install(void) {}
static int pso4_on(void) { return 1; }
static int arch_admit(ArchPlan *p, NSString *d) { (void)p; (void)d; return 1; }
static void arch_compat_load(void) {}
static ArchPlan *arch_plan(NSString *d) {
    ArchPlan *p = [ArchPlan new]; p->dir = d;
    p->run = @[@"p99.mtl4a", @"42.mtl4a", @"31.mtl4a", @"p9.mtl4a", @"8.mtl4a", @"3.mtl4a"]; return p;
}
static void pso_bundle_open(NSMutableArray *list, ArchPlan *p) { (void)list; (void)p; }
static void pso_bundle_open_prewarm(NSMutableArray *list, ArchPlan *p) { (void)list; (void)p; }
static void arch_compat_attach(id a, NSString *n, uint64_t size, int trusted) {
    (void)n; (void)size; (void)trusted; ArchCompat *c = [ArchCompat new]; c->state = 1;
    objc_setAssociatedObject(a, &g_arch_compat_tag, c, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}
static id<MTL4Archive> arch_open(NSString *p, NSError **e) {
    (void)e; return [p.lastPathComponent hasPrefix:@"p99"] ? nil : (id<MTL4Archive>)p;
}
@class NVNGPUArchiverFolder;
static int g_arch_lock_fd, g_pso4_done, active, freezes;
static os_unfair_lock g_pso4_lk = OS_UNFAIR_LOCK_INIT;
static _Atomic int g_gfx_teardown;
static dispatch_group_t bg_group(void) { abort(); }
static void guest_clock_freeze_for(int reason, int state) {
    if (reason != 4 || state == active) abort();
    active = state; freezes += state;
}
NSString *nvn_gpuarchiver_app_dir(void) { return nil; }
NSArray *nvn_gpuarchiver_claim(NSString *d, int *f) { (void)d; (void)f; abort(); }
int nvn_gpuarchiver_remove(NSString *d, NSArray *a) { (void)d; (void)a; abort(); }
static void bg_async(dispatch_queue_t q, dispatch_block_t b) { (void)q; (void)b; abort(); }
#include "driver.inc"
static void arch_at_exit(void) {}
void flushed(int full);
static void arch_flush_from(ArchEpoch *ep) { (void)ep; flushed(0); }
static void arch_flush_full(ArchEpoch *ep) { (void)ep; flushed(1); }
void enable_device(id device) { g_dev = device; pso4_init(); pso4_init(); if (active || freezes != 1) abort(); }
void reset_period(id compiler, int tool, int enabled, int initial, int limit) {
    arch_pkg_reset(); g_pre_tool = tool; g_arch_cap = enabled; g_arch_cap_off = 0;
    g_arch_new = g_arch_new_vd = g_arch_deaths = 0; g_arch_period_max = limit;
    g_ep = ep_new(); g_ep->comp = compiler; g_ep->n = initial;
}
void finish_period(int ok) { arch_pkg_period_done(g_ep, ok); }
void enter_compile(void) { plain_compile_begin(); }
void exit_compile(void) { plain_compile_end(); }
void set_timeout(int ms) { g_pre_tool = 0; g_ser_wait_ms = ms; }
int writers(void) {
    pthread_mutex_lock(&g_ser_mu); int n = g_ser_want; pthread_mutex_unlock(&g_ser_mu); return n;
}
int wait_count(void) { return atomic_load(&g_fn_waits); }
uint64_t identity(id lib, unsigned r) {
    MTL4LibraryFunctionDescriptor *f = [MTL4LibraryFunctionDescriptor new];
    f.library = lib; f.name = [NSString stringWithFormat:@"entry_%u", r];
    objc_setAssociatedObject(lib, &g_lib_tag, @(r % 31), OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    if (!(r & 1)) return fn_id(f);
    MTL4SpecializedFunctionDescriptor *s = [MTL4SpecializedFunctionDescriptor new];
    s.functionDescriptor = f;
    return fn_id(s);
}
void period_summary(uint64_t *out) {
    ArchEpoch *e = g_ep;
    uint64_t values[] = {e->active, e->n, e->vd, e->cs, e->ms, e->failed, e->crashed, e->unkeyed,
        e->keys.length, !!e->probe, g_arch_new, g_arch_new_vd, g_arch_cap_off, g_arch_deaths, g_pkg_unkeyed_lost,
        g_pkg_items.count, g_fn_nbusy, g_fn_waits, g_fn_plain, g_ser_compiles, g_ser_plain, g_ser_want};
    memcpy(out, values, sizeof values);
    for (ArchPkgItem *it in g_pkg_items.allValues) {
        out[22] += it->key * (1 + it->state); out[23] += !!it->desc + 2*!!it->reason + 4*it->compute + 8*it->vd;
    }
}
void sweep(unsigned r, uint64_t *out) {
    g_pre_tool = 0; g_sweep_warm = r % 11 != 0; g_sweep_pairs = r % 4; g_warm_stop = r % 13 == 0;
    for (unsigned j = 0; j < g_arch_use.count; ++j) {
        ArchUse *u = g_arch_use[j]; u->hits = (r >> j) % 8; u->keys = ((r + j) * 7) % 29; u->gone = (r+j)%17 == 0;
    }
    arch_sweep();
    for (ArchUse *u in g_arch_use) *out = 2 * *out + u->gone;
    NSSet *low = arch_compact_low_load();
    for (ArchUse *u in g_arch_use) *out = 2 * *out + [low containsObject:u->path.lastPathComponent];
}
void warm(unsigned r, uint64_t *out) {
    g_pre_tool = r % 29 == 0; g_warm_stop = r % 17 == 0;
    ArchCompat *c = [ArchCompat new];
    c->no_fast = r % 7 == 0; c->opened = r % 11 == 0; c->state = (int)(r % 3) - 1; c->gone = r % 5 == 0;
    id a = g_arch_run.firstObject;
    arch_warm_kick(a, c, r & 1); arch_warm_drain();
    arch_warm_one(a, c);
    *out = 4 * c->opened + c->warming;
}
void startup(uint64_t *out) {
    uint64_t values[] = {g_arch_seq, g_arch4.count, g_arch4p.count, g_arch_ixf.count, g_arch_run.count,
        g_arch_use.count, g_arch_opened.count, g_arch_cap, g_ep_t0};
    memcpy(out, values, sizeof values);
    for (ArchUse *u in g_arch_use) out[9] = (out[9] * 257) + u->keys*4 + u->pf*2 + !!u->a;
}
OBJC
echo 'static SHADERS: [Shader;1] = [Shader::new(c"test", c"", &[])]; const COMPILER: &str = "synthetic";' >"$work/table.rs"
export FEO_MSL_TABLE="$work/table.rs"
check() {
    san=$1; shift
    for side in reference adapted; do
        awk '
            /^(static|extern) ArchEpoch \*ep_new\(/ { emit=1 }
            /^\/\/ Metal opens a pipeline archive/ { emit=0 }
            /^static id<MTL4Compiler> g_arch_warm_comp/ { emit=1 }
            /^static int pso4_compiler\(void\) \{/ { emit=0 }
            emit { print }
        ' "$work/$side.m" | sed -E '
            /^static (int (arch_recent_present|ser_begin|ser_try_begin|fn_claim|fn_busy|fn_wait_ms)|void (ser_end|fn_release|arch_pkg_period_done)|id<MTL(Render|Compute)PipelineState> (arch_capture[^ (]*|plain_spec))\(/s/^static //
        ' >"$work/driver.inc"
        "$cc" -mcpu="$cpu" -I"$nvn" -I"$nvn/include" -fobjc-arc -O2 -Wall -Wextra -Werror \
            -Wno-unused-variable -Wno-unused-function -Wno-incompatible-pointer-types \
            $san -c "$work/host.m" -o "$work/host.o"
        rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Coverflow-checks=yes -Dwarnings \
            --cfg "$side" --cfg feo_host_msl native/checks/metal_m4_captures.rs -Clink-arg="$work/host.o" \
            -lframework=Foundation -lframework=Metal -o "$work/$side"
        dir=$(mktemp -d "$work/$side.XXXXXXXX")
        DM_PSO_ARCHIVE="$dir/archives" "$work/$side" >"$work/$side.log"
    done
    test -s "$work/reference.log"
    cmp "$work/reference.log" "$work/adapted.log"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        rt=$("$cc" --print-resource-dir)/lib/darwin
        check -fsanitize=address,undefined -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
        check "" +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
echo 'Metal 4 matched 4096 capture and warmup rounds, 512 sweeps and 256 contention rounds'
