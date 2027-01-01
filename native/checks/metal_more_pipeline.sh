#!/bin/sh
# Compare the PR26 and current coordinators. A deterministic virtual device
# supplies VM measurements, task completions, and prebuild handoff events.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_more_pipeline.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
sed -n '/^static NSArray<NSString \*> \*warm_filter_paths(/,/^}/p' "$nvn/nvn_mtl.m" | sed 's/^static //' >"$work/filter.h"
cat >"$work/test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#include <mach/mach.h>
#include <pthread.h>
#include <stdatomic.h>
#include <os/lock.h>
#include <unistd.h>
#include "nvn_hmap.h"
#include "filter.h"

typedef NSString WarmTask;
typedef struct { uint64_t token[112]; } pbase_key;
typedef int feo_warm_state;
static const feo_warm_state g_warm_state;
static int scenario, released, g_warm_started, g_pre_tool, g_compact_enabled, g_pre_tail_ms, g_pre_later_n;
static _Atomic int g_warm_running, g_warm_bg, g_warm_stop, g_gfx_teardown, g_warm_compile_only, g_warm_capped;
static _Atomic int g_pre_running, g_pre_next, g_pre_done, g_pre_flushing, g_pre_warm_failed;
static _Atomic int g_warm_budget_stop, g_arch_cap, g_sweep_warm;
static _Atomic uint64_t g_warm_rps, g_warm_cps, g_warm_mps, g_warm_skip_fz, g_warm_skip_stale, g_warm_arch_hits, g_mp_n[3];
static _Atomic uint32_t g_pbase_arch_n;
static pthread_mutex_t g_fn_mu=PTHREAD_MUTEX_INITIALIZER;
static os_unfair_lock g_pbase_lock, g_warm_seen_lock;
static nvn_hmap g_pbase, g_pbase_arch, g_pbase_warm, g_pbase_trimmed, g_warm_seen, g_arch_ix;
static uint64_t tick, g_warm_t0;
static NSUInteger g_prewarm_files;
static id g_comp4;
static NSString *g_arch_dir;
static NSMutableDictionary *g_warm_dict, *g_warm_loads;
static dispatch_group_t background;
static void bg_async(dispatch_queue_t q,dispatch_block_t b) {
    dispatch_group_async(background,q,b);
}
@interface Device : NSObject
@property uint64_t recommendedMaxWorkingSetSize, currentAllocatedSize;
@end
@implementation Device @end
static Device *g_dev;
@interface Base : NSObject @end
@implementation Base
- (void)dealloc { os_unfair_lock_assert_not_owner(&g_pbase_lock); released++; }
@end
extern uint32_t pso_gen_drain_warm(nvn_hmap *,nvn_hmap *,void (*)(id),NSMutableArray *);
static int ram_info(const char *name,void *out,size_t *sz,void *newp,size_t len) {
    assert(!strcmp(name,"hw.memsize") && *sz==8 && !newp && !len);
    *(uint64_t *)out=12ull<<30;
    return scenario%7==0 ? -1:0;
}
static kern_return_t vm_info(mach_port_t port,int flavor,int *out,uint32_t *count) {
    assert(port==mach_task_self() && flavor==TASK_VM_INFO && *count==TASK_VM_INFO_COUNT);
    ((task_vm_info_data_t *)out)->phys_footprint=(uint64_t)(scenario%9)<<30;
    return scenario%11==0 ? KERN_FAILURE:KERN_SUCCESS;
}
#define sysctlbyname ram_info
#define task_info vm_info
static uint64_t available(void) { return (uint64_t)(scenario%12+1)<<29; }
static uint64_t bp_now(void) { return tick+=600000000; }
void dm_log(const char *fmt,...) {
    va_list ap; va_start(ap,fmt); vprintf(fmt,ap); va_end(ap); putchar('\n');
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
void *front_metal_layer(void) { return getenv("WINDOW"); }
void front_progress(const char *title,long n,long total) { printf("progress %s %ld %ld\n",title?:"-",n,total); }
#define FRONT_PROGRESS_DEFINED
static void warm_task(WarmTask *task);
static NSArray *warm_parse_cap(NSArray *paths,long cap,long *lines,long *skipped);
static NSArray *warm_parse(NSArray *paths,long *lines) { return warm_parse_cap(paths,0,lines,NULL); }
static NSArray *warm_paths(const char *e) {
    if (e && !strcmp(e,"off")) return nil;
    return scenario%5==0 ? @[@"seed"]:@[@"seed",@"community",@"user"];
}
NSString *pso_user_path(void) { return scenario%6 ? @"user":nil; }
int hybrid_on(void) { return scenario%3!=0; }
int prepare_workers(void) { return 1+scenario%12; }
void pso4_init(void) { puts("init"); }
void warm_load_begin(void) {
    g_warm_capped=g_warm_budget_stop=g_warm_compile_only=0;
    g_warm_dict=[NSMutableDictionary dictionary]; g_warm_loads=[NSMutableDictionary dictionary];
}
void warm_finish(void) { puts("finish"); g_warm_running=0; }
static int warm_keys_env_hash(uint8_t *p) { memset(p,scenario,32); return scenario%7!=0; }
NSArray *warm_order(NSArray *tasks) { return tasks.reverseObjectEnumerator.allObjects; }
void feo_m4_batch(int begin) { printf("batch %d\n",begin); }
static void arch_batch_begin(void) { feo_m4_batch(1); }
static void arch_batch_end(void) { feo_m4_batch(0); }
void arch_flush_wait(void) { puts("flush"); }
void arch_sweep(void) { puts("sweep"); }
static void arch_adopt_prebuilt(void) { puts("adopt"); }
static void prebuild_skip_sweep(void) { puts("skip"); }
static int pso_prebuild(int workers,int wait,dispatch_qos_class_t qos) {
    assert(!wait && qos==QOS_CLASS_USER_INITIATED);
    int n=scenario%11-1;
    g_pre_next=n; g_pre_done=n-1;
    g_pre_running=scenario%7==0;
    g_pre_tail_ms=scenario==7 ? 900:0;
    printf("prebuild %d %d\n",workers,n);
    return n;
}
int feo_warm_defer_run(const feo_warm_state *s,int wait) { assert(s==&g_warm_state); return wait; }
// The fixture intercepts the cache request. It exercises the prepare jobs,
// and fails if a record operation unexpectedly runs in this coordinator.
static void unexpected(void) { abort(); }
#define warm_keys_load unexpected
#define warm_keys_save unexpected
#define warm_keys_verify_hit unexpected
#define warm_keys_rec_hash unexpected
#define warm_seen_new unexpected
#define warm_parse_datas_ex unexpected
#define warm_parse_datas unexpected
#define warm_rec_begin unexpected
#define warm_rec_finish unexpected
#include "entries.h"

static NSArray *warm_parse_cap(NSArray *paths,long cap,long *lines,long *skipped) {
    long n=paths.count;
    *lines=(cap && n>cap)?cap:n;
    if (skipped) *skipped=n-*lines;
    g_warm_capped=n>*lines;
    printf("parse %s %ld %ld\n",[paths componentsJoinedByString:@","].UTF8String,cap,*lines);
    return [paths subarrayWithRange:NSMakeRange(0,*lines)];
}
static void warm_task(WarmTask *task) {
    printf("task %s\n",task.UTF8String);
    g_warm_done++;
    if (scenario%13==0) g_warm_stop=1;
    if (scenario%17==0) g_gfx_teardown=1;
    if (scenario%11==0) g_mp_n[2]++;
    if (scenario%9==0) g_dev.currentAllocatedSize=64ull<<30;
}
void feo_warm_prog_begin(const feo_warm_state *s,warm_prog_t *p,long total,int workers) {
    assert(s==&g_warm_state);
    *p=(warm_prog_t){.total=total,.workers=workers};
    printf("begin %ld %d\n",total,workers);
}
void feo_warm_prog_end(const feo_warm_state *s,const warm_prog_t *p,long hits,__typeof__(&front_progress) show,int offline) {
    assert(s==&g_warm_state && show==front_progress);
    printf("end %ld %d %ld %d\n",p->total,p->workers,hits,offline);
}
void feo_warm_launch(const feo_warm_state *s,NSArray *tasks,warm_prog_t *p,int offline,
        int (*exceeded)(void),int (*defer)(int),void (*run)(void *,size_t),__typeof__(&front_progress) show,long qos) {
    assert(s==&g_warm_state && p && show==front_progress && qos==QOS_CLASS_USER_INITIATED && defer(1));
    printf("launch %d %lu\n",offline,tasks.count);
    for (size_t i=0;i<tasks.count && !exceeded();i++) run((__bridge void *)tasks,i);
}
__attribute__((noinline)) void feo_m5_prepare_cache(const feo_m5_control *api,id paths,id user,long max,int skipped,const uint8_t *env,uint64_t started) {
    printf("cache %ld %d %d %llu\n",max,skipped,env ? env[0]:-1,started);
    assert(user==pso_user_path() && api->progress && api->done==&g_warm_done);
    long lines,unused;
    NSArray *tasks=api->parse_paths(paths,max,&lines,&unused);
    if (scenario%2) api->prepare(tasks,lines);
    else {
        api->begin(api->progress,lines);
        api->batch_begin();
        api->run(tasks,api->progress);
        api->batch_end();
        api->end(api->progress,scenario%7);
    }
    api->finish(); api->prebuild();
}
static void release_base(void *p) { CFRelease(p); }
static void trim(void) {
    released=0;
    nvn_hm_clear(&g_pbase_trimmed,NULL);
    for (int i=0;i<scenario%25;i++) {
        pbase_key k={{scenario,i}};
        if (i%4) nvn_hm_put(&g_pbase,&k,(__bridge_retained void *)[Base new]);
        if (i%3) nvn_hm_put(&g_pbase_arch,&k,(void *)1);
        if (i%5==1) nvn_hm_put(&g_pbase_warm,&k,(__bridge_retained void *)[Base new]);
    }
    g_pbase_arch_n=g_pbase_arch.n;
    uint64_t n=pbase_trim_archived();
    assert(!g_pbase_arch_n && !g_pbase_arch.n && !g_pbase_warm.n && released==(int)n);
    printf("trim %llu %u %u\n",n,g_pbase.n,g_pbase_trimmed.n);
    nvn_hm_clear(&g_pbase,release_base);
}
int main(void) {
    @autoreleasepool {
        background=dispatch_group_create();
        g_dev=[Device new];
        nvn_hm_init(&g_pbase,sizeof(pbase_key)); nvn_hm_init(&g_pbase_arch,sizeof(pbase_key));
        nvn_hm_init(&g_pbase_warm,sizeof(pbase_key)); nvn_hm_init(&g_pbase_trimmed,sizeof(pbase_key));
        nvn_hm_init(&g_warm_seen,8);
        for (scenario=0;scenario<256;scenario++) @autoreleasepool {
            tick=g_warm_started=g_warm_capped=g_warm_stop=g_gfx_teardown=g_warm_running=g_warm_bg=g_warm_done=g_warm_budget_stop=0;
            g_pre_tool=scenario%23==0; g_comp4=scenario%4 ? g_dev:nil; g_arch_cap=scenario%3==1;
            g_arch_ix.n=scenario%9; g_compact_enabled=scenario%17==0; g_prewarm_files=scenario%6;
            g_arch_dir=scenario%5 ? @"fixture":nil;
            g_dev.recommendedMaxWorkingSetSize=(uint64_t)(scenario%10)<<30;
            g_dev.currentAllocatedSize=(uint64_t)(scenario%4)<<30;
            g_warm_avail_fn=scenario%8==0 ? available:NULL;
            setenv("DM_PSO_MANIFEST",scenario%19==0?"off":scenario%11==0?"explicit":"",1);
            setenv("DM_PSO_WARM_MAX",scenario%3==0?"1":scenario%3==1?"2":"0",1);
            setenv("DM_PSO_PREBUILD",scenario%6==0?"0":"1",1);
            setenv("DM_NVN_MEM_PRESSURE",scenario%5==0?"0":"2",1);
            printf("prepare mode %d\n",prepare_on());
            warm_start(); warm_start();
            dispatch_group_wait(background,DISPATCH_TIME_FOREVER);
            printf("budget %d\n",warm_budget_exceeded());
            assert(g_warm_started==2 && !g_warm_running);
            printf("state %d %d %d %d %d %d %llu %ld %d %d\n",scenario,g_warm_compile_only,g_warm_bg,g_warm_capped,
                g_warm_budget_stop,g_warm_mp_level,g_warm_avail_floor,g_warm_done,g_warm_dict!=nil,mtl_warm_wait(0));
            g_gfx_teardown=g_warm_stop=g_sweep_warm=g_warm_budget_active=0;
            g_warm_rps=scenario%2; g_warm_cps=scenario%3; g_warm_mps=scenario%5;
            long offline=pre_warm_lists(@[@"first",@"second"],1+scenario%12);
            assert(offline==2 && !g_warm_dict && !g_warm_loads);
            trim();
        }
    }
}
OBJC
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"fixture", c"", b"")];' > "$FEO_MSL_TABLE"
for adapter in metal_driver_pr26 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$adapter"; do
        "$install" adapt "$part" "$work"
    done
    awk '
        /^static _Atomic long g_warm_done/ {emit=1}
        /^static nvn_hmap g_warm_seen =/ {emit=0}
        /^extern int (feo_warm_wait|mtl_warm_wait)\(/ {emit=1}
        /^\/\/ Opens newly written archive files/ {emit=0}
        /^extern int feo_warm_poll\(|^static int feo_warm_pending\(/ {emit=1}
        /^\/\/ ---- The prebuild tool:/ {emit=0}
        /^(static|extern) long pre_warm_lists\(/ {emit=1}
        /^\/\/ The bundle form/ {emit=0}
        /^    _Atomic uint64_t \*rps, \*cps, \*mps, \*fz, \*stale, \*hits;/ {print "typedef struct {";emit=1}
        /^_Static_assert\(sizeof\(ds_st\)/ {emit=0}
        emit {print}
    ' "$stage/nvn_mtl.m" >"$work/entries.h"
    set --
    san=
    case ${FEO_SANITIZER:-} in
        "") ;;
        address)
            if [ "$adapter" = metal_driver_pr26 ]; then
                san=-fsanitize=address
                rt=$("$cc" -print-resource-dir)/lib/darwin
                set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
            else
                set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
            fi ;;
        *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
    esac
    "$cc" -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-variable -mcpu="$cpu" -fobjc-arc $san \
        -I"$nvn" -c "$work/test.m" -o "$work/$adapter.o"
    rustc "$@" --edition 2024 --cfg "$adapter" --cfg feo_host_msl -Ctarget-cpu="$cpu" \
        -O -Dwarnings -Cpanic=abort -Clink-arg="$work/$adapter.o" -lobjc -lframework=Foundation - -o "$work/$adapter" <<RS
#![no_main]
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_late_warm.rs"] mod metal_late_warm;
#[path="$PWD/native/metal_library.rs"] mod metal_library;
#[path="$PWD/native/metal_next_shader.rs"] mod metal_next_shader;
#[path="$PWD/native/metal_pipeline.rs"] mod metal_pipeline;
#[path="$PWD/native/pipeline.rs"] mod pipeline;
#[cfg(metal_driver)]
#[path="$PWD/native/metal_more_pipeline.rs"] mod metal_more_pipeline;
RS
    for mode in 0 1 auto; do
        DM_PSO_PREPARE="$mode" WINDOW=1 "$work/$adapter"
    done >"$work/$adapter.out"
done
nm -uj "$work/metal_driver.o" >"$work/imports"
for name in pbase_trim_archived warm_budget_exceeded mtl_warm_wait feo_start_prepare warm_prog_begin warm_prog_end \
            warm_prepare warm_prepare_run prepare_prebuild pre_warm_lists feo_start_background feo_start_warm; do
    grep -qx "_$name" "$work/imports" || { echo "Missing Rust import $name" >&2; exit 1; }
done
cmp "$work/metal_driver_pr26.out" "$work/metal_driver.out"
echo 'Metal prewarm matched 768 foreground, background and automatic startup sessions, offline lists and base trims'
