#!/bin/sh
# Exercise both real renderer stages with the production manifest, index,
# archive reader and batch workers. Only GPU loads, captures and VM vary.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_next_pipeline.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cat >"$work/test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <os/lock.h>
#include <stdatomic.h>
#include <stdio.h>
#include <unistd.h>
#include "nvn_hmap.h"

@protocol MTL4Archive @end
@class MTL4PipelineDescriptor, WarmTask;
typedef NSObject WarmItem;
@interface NvShader : NSObject { @public int8_t stage, has_pull, layer_out; int pulled; } @end
@implementation NvShader @end
@interface Device : NSObject
@property(nonatomic) uint64_t recommendedMaxWorkingSetSize;
@property(nonatomic,readonly) Device *architecture;
@property(nonatomic,readonly) NSString *name;
@end
@implementation Device
- (Device *)architecture { return self; }
- (NSString *)name { return @"Synthetic GPU"; }
@end
static Device *g_dev;
static int scenario, g_pre_tool, saves, installed;
static _Atomic int loads, pulls, g_warm_ready, g_warm_capped, g_warm_budget_stop, g_warm_compile_only;
static _Atomic int g_depth_zero, g_arch_cap_off, g_pkg_unkeyed_lost;
static _Atomic uint32_t g_pbase_arch_n, g_depth_dev_gen;
static _Atomic uint64_t g_warm_shaders, g_warm_arch_hits, g_warm_compiled, g_warm_skip_stale;
static os_unfair_lock g_pbase_lock, g_warm_seen_lock, g_warm_lock, g_pkg_lock;
static nvn_hmap g_warm_seen, g_pbase_arch, g_pbase_trimmed, g_pbase_warm, g_arch_ix, g_pbase_miss;
static NSMutableArray *g_warm_items;
static NSMutableDictionary *g_pkg_items;
static NSMutableSet *g_arch_opened;
static id g_comp4;
static NSArray *g_arch_ixf, *g_arch4, *g_arch4p;
static NSString *g_arch_dir;
static int g_arch_pkg_max_retries=5, g_pkg_last_requested, g_pkg_last_published, g_pkg_last_recovered;
static int g_pkg_last_missing_lost, g_pkg_last_missing_died, g_pkg_last_rejected, g_pkg_last_rounds;
void dm_log(const char *fmt, ...) {
    va_list args; va_start(args,fmt); vprintf(fmt,args); va_end(args); putchar('\n');
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
const char *dm_sh_chain(void) { return "synthetic"; }
#define DMSH_CHAIN dm_sh_chain()
static void hm_rel(void *p) { CFRelease(p); }
int hybrid_on(void) { return scenario%7!=0; }
static void pull_load(NvShader *s) { pulls++; s->pulled=1; }
NvShader *shader_load_z(NSString *name, int stage, int layer, int zero, uint32_t gen) {
    assert(!layer && !zero && gen==(unsigned)scenario);
    loads++; usleep(50);
    if ([name isEqualToString:@"absent"]) return nil;
    NvShader *s=[NvShader new]; s->stage=stage; s->has_pull=scenario%5!=0; s->layer_out=scenario%9==0;
    return s;
}
typedef struct { char vs[24],fs[24]; uint8_t vs_stage; unsigned char bytes[463]; } pso_skey;
static int feo_warm_decode(int mesh, const char *input, pso_skey *key) {
    int i=atoi(input); if (!i) return 0;
    snprintf(key->vs,24,"%c%d",mesh?'m':'v',i%3);
    if (mesh || i%5) snprintf(key->fs,24,"f%d",i%2);
    key->bytes[0]=i;
    return 1;
}
static NSString *shmap_stage_only(NSString *key) {
    return @{@"c":@"compute",@"v":@"vertex",@"f":@"pixel",@"t":@"task",@"m":@"mesh"}[[key substringToIndex:1]];
}
static int arch_vm_room(uint64_t *free, uint64_t *largest) {
    *free=*largest=scenario%11==0 ? 1 : scenario%11==1 ? 2ull<<30 : 8ull<<30;
    return scenario%11!=2;
}
static void arch_map_install(void) { installed++; }
void arch_compat_save(void) { saves++; }
void arch_compat_attach(id archive, NSString *name, uint64_t size, int trusted) {
    assert([name isEqual:archive] && size && trusted);
    printf("attach %s %llu\n",name.UTF8String,size);
}
NSString *arch_os_build(void) { return @"os\tfixture\n"; }
static uint64_t bp_now(void) { static uint64_t tick; return (tick+=200000); }
static int arch_pkg_on(void) { return scenario%4!=0; }
static int arch_pkg_recover(void) { return ++g_pkg_last_rounds; }
extern NSString *arch_keys_path(NSString *);
extern NSData *arch_keys_read_ver(NSString *,int *,int *);
extern int arch_keys_write(NSString *,NSData *,int);
extern uint64_t arch_file_size(NSString *,void *);
extern size_t feo_arch_index(nvn_hmap *,NSData *,id,int);
static int arch_file_ok(NSString *p) { return arch_file_size(p,NULL)!=0; }
static id<MTL4Archive> arch_open(NSString *p, NSError **err) {
    if (!arch_file_ok(p) || scenario%13==0) return nil;
    if (scenario%17==0) {
        *err=[NSError errorWithDomain:@"fixture" code:1 userInfo:@{NSLocalizedDescriptionKey:@"offline"}];
        return nil;
    }
    return (id<MTL4Archive>)p.lastPathComponent;
}
static const int g_warm_state;
static uint64_t g_warm_t0;
static _Atomic uint64_t g_warm_rps, g_warm_cps, g_warm_mps;
static _Atomic int g_sweep_warm, g_arch_cap, g_warm_bg, g_warm_running, g_warm_stop, g_pre_running, g_pre_next;
static NSArray *g_arch_bundles;
static dispatch_queue_t g_arch_q;
static uint64_t pbase_trim_archived(void) { return scenario%5; }
static void arch_flush(void) { puts("flush"); }
static void pso_prebuild_bg(void) { puts("pairs"); }
static void gpu_keep_quit(void) { puts("quit"); }
void arch_sweep(void) { puts("sweep"); }
void arch_flush_wait(void) { puts("wait"); }
void arch_warm_bg_all(int force) { printf("background %d\n",force); }
void feo_warm_finish_log(const int *state,uint64_t start,int compile,int compiler,int archives) {
    assert(state==&g_warm_state && start==g_warm_t0);
    printf("finish %d %d %d\n",compile,compiler,archives);
}
#include "shared.h"
#include "entries.h"

static void warm(void) {
    g_warm_items=nil; g_warm_shaders=loads=pulls=g_warm_ready=g_warm_skip_stale=0;
    g_warm_done=g_warm_capped=g_warm_budget_stop=g_warm_compile_only=g_pbase_arch_n=9;
    g_warm_budget_active=g_warm_mp_level=g_warm_avail_floor=g_warm_mp0=g_warm_avail_next_ns=g_warm_arch_hits=g_warm_compiled=9;
    uint64_t key=scenario;
    nvn_hm_put(&g_warm_seen,&key,(void *)1);
    nvn_hm_put(&g_pbase_arch,&key,(void *)1);
    nvn_hm_put(&g_pbase_trimmed,&key,(void *)1);
    nvn_hm_put(&g_pbase_warm,&key,(__bridge_retained void *)[NSObject new]);
    warm_load_begin();
    assert(!g_warm_seen.n && !g_pbase_arch.n && !g_pbase_warm.n && !g_pbase_trimmed.n);
    assert(!g_warm_done && !g_warm_capped && !g_warm_budget_stop && !g_warm_compile_only && !g_pbase_arch_n);
    assert(!g_warm_budget_active && !g_warm_mp_level && !g_warm_avail_floor && !g_warm_mp0 && !g_warm_avail_next_ns && !g_warm_arch_hits && !g_warm_compiled);
    g_warm_compile_only=scenario%3==0;
    g_pre_tool=scenario%8==0;
    int stage=scenario%4==0 ? 5 : 0;
    dispatch_apply(24, DISPATCH_APPLY_AUTO, ^(size_t i) {
        @autoreleasepool {
            NSString *key=i%3==0 ? @"absent" : @"resident";
            NvShader *s=warm_shader_z(key,stage,0,scenario);
            if (i%3==0) { assert(!s); return; }
            assert(s && s->stage==stage);
            assert(s->pulled==(!g_pre_tool && !g_warm_compile_only && !stage && s->has_pull && !s->layer_out && hybrid_on()));
            warm_enqueue(s);
        }
    });
    assert(loads==2 && g_warm_shaders==1 && g_warm_ready && g_warm_items.count==16 && !g_warm_loads.count);
    assert([NSSet setWithArray:g_warm_items].count==1);
    if (g_warm_compile_only || g_pre_tool) {
        int cap=small_working_set(g_dev.recommendedMaxWorkingSetSize)?2048:8192;
        for (int i=2;i<cap;i++) g_warm_dict[@(i)]=NSNull.null;
        assert(warm_shader_z(@"overflow",stage,0,scenario) && g_warm_dict.count==1);
    }
    NSMutableString *m=[NSMutableString stringWithString:@"# rows\nC\tc2\nC\tabsent\n"];
    for (int i=0;i<10+scenario%27;i++) {
        int row=1+(i*7+scenario)%31;
        [m appendFormat:@"R\t%d\n",row];
        if (!(i%4)) [m appendFormat:@"M\tt%d\t%d\nC\tc%d\n",i%3,row,i];
    }
    NSData *a=[m dataUsingEncoding:NSUTF8StringEncoding];
    NSData *b=[@"R\t0\nC\tc1\nR\t2\nM\t-\t3\nC\tc2\n" dataUsingEncoding:NSUTF8StringEncoding];
    WarmSeen *seen=scenario%2 ? warm_seen_new():nil;
    long lines=-1,skipped=-1;
    if (seen) {
        assert(!warm_parse_datas_ex(@[b],nil,0,&lines,&skipped,seen,1));
        assert(lines==-1 && skipped==-1);
    }
    NSArray<WarmTask *> *tasks=warm_order(warm_parse_datas_ex(@[a,b],@[@"one"],scenario%23,&lines,&skipped,seen,0));
    printf("warm %d %d %ld %ld %d %llu %lu\n",loads,pulls,lines,skipped,g_warm_capped,g_warm_skip_stale,tasks.count);
    for (WarmTask *t in tasks) {
        printf("%d/%d/%s/%s/%s/%s",t->kind,t->stage,(t->key?:@"-").UTF8String,(t->vkey?:@"-").UTF8String,(t->fkey?:@"-").UTF8String,(t->tkey?:@"-").UTF8String);
        for (NSData *row in t->rs) { assert(row.length==512); printf("/%u",((const pso_skey *)row.bytes)->bytes[0]); }
        puts("");
    }
}

static void archives(NSString *out) {
    NSFileManager *fm=NSFileManager.defaultManager;
    [fm removeItemAtPath:g_arch_dir error:NULL];
    [fm removeItemAtPath:out error:NULL];
    [fm createDirectoryAtPath:g_arch_dir withIntermediateDirectories:YES attributes:nil error:NULL];
    [fm createDirectoryAtPath:out withIntermediateDirectories:YES attributes:nil error:NULL];
    for (NSString *old in @[@"prewarm.tsv",@"prewarm-42.mtl4-json",@"Synthetic GPU-prewarm-04.keys",@"keep"])
        assert([@"old" writeToFile:[out stringByAppendingPathComponent:old] atomically:NO encoding:4 error:NULL]);
    g_arch_ixf=@[@"prev"]; g_arch4=@[@"run"]; g_arch4p=nil; g_arch_opened=nil;
    g_comp4=scenario%19 ? g_dev:nil;
    g_pkg_items=[NSMutableDictionary dictionary];
    g_pkg_last_rounds=installed=saves=0;
    g_pkg_unkeyed_lost=scenario%8==0;
    g_depth_zero=scenario%2; g_arch_cap_off=scenario%31==0;
    nvn_hm_clear(&g_arch_ix,NULL);
    for (int i=0;i<scenario%7;i++) {
        NSString *name=[NSString stringWithFormat:@"%@%02d.mtl4a",i%2?@"p":@"",i];
        NSString *path=[g_arch_dir stringByAppendingPathComponent:name];
        uint32_t image[20]={0xfeedfacf,0,0,13,1,40,0,0,49,40,0,0,0,0,72,0,8,0,(unsigned)scenario,(unsigned)i};
        memcpy(image+10,"AIR_PIPELINE",12);
        if ((i+scenario)%17==1) image[0]=0;
        assert([[NSData dataWithBytes:image length:sizeof image] writeToFile:path atomically:NO]);
        uint64_t keys[]={i+1,i+2,UINT64_MAX-i};
        if ((scenario+i)%4) assert(arch_keys_write(arch_keys_path(path),[NSData dataWithBytes:keys length:sizeof keys],(scenario+i)%2));
        if (i%2) assert([@"{}" writeToFile:[path.stringByDeletingPathExtension stringByAppendingPathExtension:@"mtl4-json"] atomically:NO encoding:4 error:NULL]);
    }
    for (int i=0;i<scenario%21;i++) {
        ArchPkgItem *it=[ArchPkgItem new];
        it->key=i%3 ? (uint64_t)i:UINT64_MAX-i;
        it->state=(scenario+i)%5; it->retries=i%3;
        g_pkg_items[@(it->key)]=it;
    }
    uint64_t key=scenario;
    nvn_hm_put(&g_pbase_miss,&key,(__bridge_retained void *)[NSObject new]);
    arch_adopt_files(scenario%2);
    arch_adopt_files(0);
    assert((!g_pbase_miss.n)==(saves>0));
    nvn_hm_clear(&g_pbase_miss,hm_rel);
    printf("adopt %d %d %lu %u %s %s %s\n",installed,saves,g_arch_opened.count,g_arch_ix.n,
        [g_arch_ixf componentsJoinedByString:@","].UTF8String,[g_arch4 componentsJoinedByString:@","].UTF8String,
        [(g_arch4p?:@[]) componentsJoinedByString:@","].UTF8String);
    int status=pre_bundle_out(out,scenario*31L);
    printf("publish %d %d %d %d %d %d %d %d\n",status,g_pkg_last_requested,g_pkg_last_published,g_pkg_last_recovered,
          g_pkg_last_missing_lost,g_pkg_last_missing_died,g_pkg_last_rejected,g_pkg_last_rounds);
    for (NSString *name in [[fm contentsOfDirectoryAtPath:out error:NULL] sortedArrayUsingSelector:@selector(compare:)]) {
        NSData *d=[NSData dataWithContentsOfFile:[out stringByAppendingPathComponent:name]];
        printf("%s %s\n",name.UTF8String,[d base64EncodedStringWithOptions:0].UTF8String);
    }
}

static void finish(void) {
    g_warm_t0=scenario+1; g_warm_rps=scenario%2; g_warm_cps=scenario%3; g_warm_mps=scenario%7;
    g_arch_bundles=scenario%5 ? nil:@[@"bundle"]; g_arch_cap=scenario%2;
    g_warm_stop=g_sweep_warm=0; g_warm_bg=scenario%4==0; g_warm_budget_stop=scenario%9==0;
    g_warm_running=1; g_warm_done=scenario*31; g_pre_running=scenario%3; g_pre_next=scenario*7;
    if (scenario%5==0) mtl_warm_stop();
    warm_finish();
    assert(!g_warm_dict && !g_warm_loads && !g_warm_running && g_warm_items.count==16);
    printf("sweep status %d\n",g_sweep_warm);
    mtl_warm_stop(); mtl_warm_stop();
    assert(g_warm_stop);
}
int main(int argc, char **argv) {
    assert(argc==2);
    @autoreleasepool {
        g_dev=[Device new]; g_arch_dir=[@(argv[1]) stringByAppendingPathComponent:@"captures"];
        g_arch_q=dispatch_queue_create("fixture", DISPATCH_QUEUE_SERIAL);
        nvn_hm_init(&g_arch_ix,8);
        nvn_hm_init(&g_pbase_miss,8);
        nvn_hm_init(&g_pbase_arch,8);
        nvn_hm_init(&g_pbase_warm,8);
        nvn_hm_init(&g_pbase_trimmed,8);
        nvn_hm_init(&g_warm_seen,8);
        for (scenario=0;scenario<256;scenario++) @autoreleasepool {
            g_dev.recommendedMaxWorkingSetSize=(scenario%2?4ull:24ull)<<30;
            warm();
            archives([@(argv[1]) stringByAppendingPathComponent:@"published"]);
            finish();
        }
    }
}
OBJC
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"fixture", c"", b"")];' > "$FEO_MSL_TABLE"
for adapter in metal_driver_pr25 metal_driver; do
    if [ -n "$san" ]; then
        # Apple Clang and nightly rustc require different ASan runtimes.
        # Instrument the implementation of each side with its own runtime.
        if [ "$adapter" = metal_driver_pr25 ]; then
            rt=$("$cc" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            san=
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$adapter"; do
        "$install" adapt "$part" "$work"
    done
    if [ "$adapter" = metal_driver_pr25 ]; then
        sed -n '
            /^static int small_working_set(/p
            /^static inline int stage_uses_depth(/p
            /^static NSString \*shcache_key(/,/^}/p
        ' "$stage/nvn_mtl.m" >"$work/shared.h"
    fi
    awk '
        /^static NSData \*arch_keys_read\(|^static NSString \*prewarm_prefix\(/ { print }
        /^enum ArchPkgState \{/ { emit=1 }
        /^@implementation ArchPkgItem / { print; emit=0 }
        /^enum \{ FEO_ARCH_RUN,/ { emit=1 }
        /^_Static_assert\(TASK_VM_INFO/ { emit=0 }
        /^static NSString \*warm_key\(|^@interface WarmTask :/ {emit=1}
        /^static uint64_t \(\*g_warm_avail_fn\)/ {emit=0}
        /^static int warm_keys_verify_hit\(/ {start=1}
        /^_Static_assert\(sizeof\(pso_skey\) == 512/ {emit=0}
        /^extern void \*feo_warm_seen_new\(/ {emit=1}
        /^static int feo_warm_decode\(/ {emit=0}
        /^static int feo_warm_stage\(|^extern void feo_warm_key_release\(/ {emit=1}
        /^static NSArray<WarmTask \*> \*warm_parse_datas\(/ {emit=0}
        /^(static void warm_finish|extern void warm_finish)\(/ {emit=1}
        /^\/\/ Wait for the background warm-up to finish/ {emit=0}
        /^extern int prepare_workers\(/ {emit=1}
        /^static NSArray<WarmTask \*> \*warm_order\(/ {emit=0; single=1}
        /^extern NSArray<WarmTask \*> \*warm_order\(/ {print; emit=0}
        /^\/\/ Opens newly written archive files/ {emit=1}
        /^static void arch_adopt_prebuilt\(/ {emit=0}
        /^static int pre_bundle_out\(/ {single=1}
        /^extern int pre_bundle_out\(|^extern void arch_adopt_files\(|^static void arch_adopt_files\(int prebuilt_only\);/ {print}
        emit || single { print }
        /^}/ {single=0; if(start){start=0;emit=1}}
    ' "$stage/nvn_mtl.m" > "$work/entries.h"
    "$cc" -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-variable -mcpu="$cpu" \
        -fobjc-arc $san -I"$nvn" -c "$work/test.m" -o "$work/$adapter.o"
    rustc "$@" --edition 2024 --cfg "$adapter" --cfg feo_host_msl -Ctarget-cpu="$cpu" \
        -O -Dwarnings -Cpanic=abort -Clink-arg="$work/$adapter.o" -lobjc -lframework=Foundation - -o "$work/$adapter" <<RS
#![no_main]
#[path="$PWD/native/metal_archive.rs"] mod metal_archive;
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_late_warm.rs"] mod metal_late_warm;
#[path="$PWD/native/metal_library.rs"] mod metal_library;
#[cfg(metal_driver)]
#[path="$PWD/native/metal_next_pipeline.rs"] mod metal_next_pipeline;
RS
    "$work/$adapter" "$work" >"$work/$adapter.out"
done
nm -uj "$work/metal_driver.o" >"$work/imports"
for name in warm_load_begin warm_shader_z warm_enqueue warm_order warm_parse_datas_ex arch_adopt_files pre_bundle_out warm_finish mtl_warm_stop; do
    grep -qx "_$name" "$work/imports"
done
cmp "$work/metal_driver_pr25.out" "$work/metal_driver.out"
echo 'Pipeline port matched 256 prewarm and archive sessions with 6144 concurrent shader requests'
