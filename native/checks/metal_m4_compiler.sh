#!/bin/sh
# Exercise both actual staged renderers with synthetic compiler responses,
# runtime ivars and private temporary archives. No GPU device is requested.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m4-compiler.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
for part in metal_driver_pr23 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for adapter in formats metal_ops "$part"; do
        "$install" adapt "$adapter" "$work"
    done
    cp "$stage/nvn_mtl.m" "$work/$part.m"
done
grep -q '^static void arch_write_batch(' "$work/metal_driver_pr23.m"
grep -q '^} feo_m4_wave = {' "$work/metal_driver.m"
# Reuse the live renderer's object declarations on each side.
sed -n '
/^static id<MTLDevice> g_dev;/p
/^static id<MTL4Compiler> g_comp4;/p
/^static NSArray<id<MTL4Archive>> \*g_arch4,/p
/^static int g_compact_enabled;/p
/^static NSArray<NSString \*> \*g_compact_files;/p
/^static unsigned char \*g_compact_state;/p
/^static _Atomic int g_compact_periods,/p
/^static dispatch_queue_t g_arch_q;/p
/^static _Atomic uint64_t g_arch_deaths;/p
/^static _Atomic uint64_t g_arch_discarded;/p
/^enum ArchPkgState {/,/^@implementation ArchEpoch @end/p
/^static NSArray<id<MTL4Archive>> \*g_arch_ixf,/p
/^@interface ArchUse :/,/^static _Atomic int g_sweep_warm,/p
/^static ArchEpoch \*g_ep;/,/^static dispatch_group_t g_arch_pending;/p
/^static NSArray<id<MTL4Archive>> \*g_arch_bundles;/p
/^static int g_pre_tool,/p
/^enum { ARCH_FLUSH_INTERVAL_S/p
/^static _Atomic uint64_t g_ser_held_ns,/p
/^enum { ARCH_SER_BATCH/,/^static int arch_batch_limit(/p
/^static os_unfair_lock g_arch_sweep_lock/p
/^static _Atomic int g_arch_cap_off;/p
/^enum { FN_BUSY_MAX/,/^static uint64_t g_fn_busy/p
/^static int fn_busy(/p
/^static NSString \*side_entry(/,/^}/p
/^    FC_HOST_BORDER =/i\
enum {
/^    FC_HOST_BORDER =/,/^};/p
' "$work/metal_driver_pr23.m" >"$work/state.inc"

cat >"$work/check.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <CommonCrypto/CommonDigest.h>
#import <objc/runtime.h>
#include <sys/sysctl.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <pthread.h>
#include <unistd.h>
#include "dmsh_abi.h"
#include "state.inc"
#include "nvn_teardown_decl.inc"
#define MLOG dm_log
void dm_log(const char *fmt, ...) { (void)fmt; }
enum { FN_OFF_SPARSE=8, FN_OFF_SB=16, MTL_QUIT_ARCH_MS=100 };
static _Atomic int g_warm_stop, g_warm_running, g_warm_bg, g_gmem_need_radix, g_depth_zero;
static _Atomic int scripts, bases, rejected, archived, hits, attempts, deleted, writes, marks, constants, order;
static int seed, gate, rounds;
static NSString *g_shmap_path;
static id<MTL4Compiler> g_arch_warm_comp;
static uint64_t bp_now(void) { return 9000000000000ULL; }
static int ser_begin(void) { gate++; return seed % 23 == 0; }
static int ser_try_begin(void) { gate++; return 1; }
static void ser_end(void) { assert(gate == 1); gate--; }
static void plain_compile_begin(void) {}
static void plain_compile_end(void) {}
static int arch_recent_present(void) { return 0; }
static int mtl_has_window(void) { return 0; }
static void arch_died(id e) { rejected++; }
static int err_compiler_died(id e) { return e != nil; }
static void prewarm_script(id writer,id path) { scripts++; }
static void arch_pkg_period_done(ArchEpoch *ep,int ok) { if (ok) archived++; else rejected++; }
static void arch_compat_save(void) {}
static void arch_compat_note(id name,uint64_t size) { assert(size > 0); hits++; }
static NSString *arch_keys_path(NSString *path) { return [path stringByAppendingString:@".keys"]; }
static int arch_keys_write(id path,id keys,int full) { return seed % 13 != 0 && [keys writeToFile:path atomically:YES]; }
static void arch_mark(int on) { marks += on + 2; }
static void arch_mark_at(int trim,int on) { marks += on + trim; }
static NSString *arch_trim_marker(void) { return @"marker"; }
static NSString *arch_trim_stamp(void) { return @"stamp"; }
static int arch_mark_left(id p,id s) { return seed % 19 == 0; }
const char *arch_trim(const char *src,const char *dst) {
    return seed % 7 && [@"trim" writeToFile:@(dst) atomically:YES encoding:4 error:nil] ? NULL : "uncut";
}
static id arch_open(id path,NSError **e) { return seed % 29 ? g_dev : nil; }
static int arch_prep_desc(id d,id __strong *keep) { keep[0] = [NSObject new]; return seed % 17 != 0; }
static void arch_path_gone(id a) { deleted++; }
static void arch_compact_low_drop(id names) { deleted += (int)[names count]; }
static int arch_pkg_on(void) { return g_pre_tool; }
static int arch_capturing(void) { return g_arch_cap && !g_arch_cap_off; }
static id arch_capture(id desc,NSError **e,int vd,int *cap) {
    ArchPkgItem *item = g_pkg_items[desc];
    assert(item->state==ARCH_PKG_PENDING);
    item->state = item->retries > seed%4 ? ARCH_PKG_WRITTEN : (vd ? ARCH_PKG_LOST_BUILDABLE : ARCH_PKG_LOST_UNCONFIRMED);
    attempts++; return desc;
}
static id arch_capture_cs(id desc,NSError **e,int *cap) { return arch_capture(desc,e,0,cap); }
static ArchEpoch *ep_new(void) {
    ArchEpoch *ep = [ArchEpoch new]; ep->ser = (id)g_dev; ep->busy=dispatch_group_create();
    ep->deaths=g_arch_deaths; ep->keys=[NSMutableData dataWithLength:8]; return ep;
}
static void mtl_warm_stop(void) {}
void mtl_arch_save(int,int);
static void arch_flush_from(ArchEpoch *);
static void pso4_init(void) {}
static void shmap_load(void) {}
static int hybrid_on(void) { return 1; }
static int prepare_on(void) { return 0; }
static void arch_sweep(void) {}
static NSString *arch_os_build(void) { return @"os\tsynthetic\n"; }
static const char *dm_sh_chain(void) { return "pipeline"; }
#define DMSH_CHAIN dm_sh_chain()
static int sb_fits_mode(void) { return seed & 1; }
static int sw_on(int n) { return n; }
typedef void romfs_img;
static void *msl_image_file(NSString *p,romfs_img **img) { return [p.lastPathComponent hasPrefix:@"absent"] ? NULL : (void *)1; }
static int msl_trailer_has_path(id path) { return 0; }
static uint8_t msl_lib_index(id key) { return 0; }
static NSString *msl_dir_at(uint8_t i) { return g_arch_dir; }
static NSData *msl_data(NSString *path) {
    NSString *key = [path.lastPathComponent componentsSeparatedByString:@"_"].firstObject;
    if ([key hasPrefix:@"absent"]) return nil;
    NSMutableDictionary *json=[@{@"chain":@"pipeline", @"entry":key, @"entry_z":[key stringByAppendingString:@"z"]} mutableCopy];
    if ([key hasPrefix:@"mesh"]) json[@"mesh_stage"]=@1;
    if ([key hasPrefix:@"layer"]) json[@"layer_out"]=@YES;
    if ([key hasPrefix:@"primitive"]) json[@"raster"]=@{@"primitive_id":@1};
    if ([key hasPrefix:@"pull"]) json[@"pull"]=@{@"entry":@"p0",@"entry_z":@"pz"};
    return [NSJSONSerialization dataWithJSONObject:json options:0 error:nil];
}
static id lib_from_file(id path,NSError **e) { return (id)g_dev; }
static uint32_t fc_host_mask(id values) { return (unsigned)seed; }
static void fc_set_bool(id cv,NSUInteger k,BOOL b) { constants+=(int)k+b; }
static void fc_set_uint(id cv,NSUInteger k,uint32_t x) { constants+=(int)k+(int)(x>>30); }
static void fc_set_mwa(id cv,id fc) {}
static MTL4FunctionDescriptor *fn4_spec_desc(MTL4LibraryFunctionDescriptor *d,id cv) { return d; }
static MTL4FunctionDescriptor *fn4_of_b_sb(id f,uint64_t off,uint32_t sb) {
    if (seed % 11 == 0) return nil;
    MTL4LibraryFunctionDescriptor *d=[MTL4LibraryFunctionDescriptor new]; d.name=@"compute"; d.library=(id)g_dev;
    if (seed%3) return d;
    MTL4SpecializedFunctionDescriptor *s=[MTL4SpecializedFunctionDescriptor new]; s.functionDescriptor=d; return s;
}
static id fn_dev_b_sb(id f,uint64_t off,uint32_t sb) { return @(off); }
static id fn_dev(id f) { return f; }
static id arch_lookup_sparse_ex(id d,int plain,int *run,int *bundle,MTL4PipelineDescriptor **fb) {
    *run=seed%7==1; *bundle=seed%7==2; return *run||*bundle ? @"found":nil;
}
static id bundle_compute_unindexed(id d) { return seed % 13 == 4 ? @"bundle":nil; }
static id mtl4_desc_sparse_off_false(id d) { return d; }
static int fd_sparse_off_true(id fd) { return 1; }
static int sparse_stage_known_bad(id f,id b,id c) { return seed%5==1; }
static void sparse_stage_mark_bad(id f,id b,id c) { rejected++; }
static NSError *failure(void) { return [NSError errorWithDomain:@"synthetic" code:5 userInfo:@{NSLocalizedDescriptionKey:@"fault \n  on\tfunction"}]; }
static id dev_cps(NSNumber *f,NSError **e) {
    attempts++;
    if (((f.intValue&8) && seed%4==0)||seed%31==0) { if(e)*e=failure(); return nil; }
    return @"device";
}
static id arch_capture_cs_sparse(id d,NSError **e,int *cap) {
    if (cap) *cap=seed%6!=0;
    bases++; return seed%37 ? @"archive":nil;
}
static id arch_capture_sparse(id d,NSError **e,int vd,int *cap) { return arch_capture_cs_sparse(d,e,cap); }
static int fn_ids(id d,uint64_t *k) { k[0]=1; return 1; }
static id bundle_render(id d) { return g_dev; }
static int arch_index_has_sparse(MTL4PipelineDescriptor *d,int plain,int *need,uint64_t *out,MTL4PipelineDescriptor **fb) {
    MTL4RenderPipelineDescriptor *m=(id)d;
    assert(m.rasterSampleCount==1 && m.vertexDescriptor && m.colorAttachments[7].rgbBlendOperation==MTLBlendOperationUnspecialized);
    NSString *v=[(MTL4LibraryFunctionDescriptor *)m.vertexFunctionDescriptor name];
    NSString *f=[(MTL4LibraryFunctionDescriptor *)m.fragmentFunctionDescriptor name];
    int h=(int)((v.hash ^ f.hash) & 0x7fff);
    if (rounds==1) order=(int)((unsigned)order*31+h);
    return (h&7)==0;
}
static id arch_capture_sparse_try(id d,NSError **e,int vd,int *cap,int wait,int *busy,id *fb) {
    int i=attempts++;
    if (rounds==1 && i%7==3) { *busy=1; return nil; }
    if (i%11==0 && rounds==1) { *e=failure(); return nil; }
    return g_dev;
}
static void res_add(id t) { hits++; }
@interface NvShader : NSObject { @public id ulib, fn; } @end
@implementation NvShader @end
@interface Fixture : NSObject @end
@implementation Fixture
- (MTLFunctionType)functionType { return MTLFunctionTypeKernel; }
- (BOOL)serializeAsArchiveAndFlushToURL:(NSURL *)url error:(NSError **)e {
    assert(gate==1); writes++;
    if (seed%11==0) { *e=failure(); return NO; }
    return [@"full-file" writeToURL:url atomically:YES encoding:4 error:e];
}
- (id)newRenderPipelineStateWithDescriptor:(id)d error:(id *)e { return seed%5 ? self:nil; }
- (id)newRenderPipelineStateWithDescriptor:(id)d compilerTaskOptions:(id)o error:(id *)e { return seed%9 ? self:nil; }
- (id)newFunctionWithName:(NSString *)name { return [name isEqual:@"bad"] ? nil:self; }
- (id)functionConstantsDictionary { return @{@"constants":@1}; }
- (id)newFunctionWithDescriptor:(id)d error:(NSError **)e { if(seed%47==0){*e=failure();return nil;} return self; }
- (id)newComputePipelineStateWithDescriptor:(id)d options:(NSUInteger)o reflection:(id *)r error:(NSError **)e { return self; }
- (id)newComputePipelineStateWithAdditionalBinaryFunctions:(id)functions error:(NSError **)e { return self; }
- (id)newVisibleFunctionTableWithDescriptor:(id)d { return seed%13 ? self:nil; }
- (id)functionHandleWithFunction:(id)f { return self; }
- (void)setFunction:(id)f atIndex:(NSUInteger)i { hits+=(int)i; }
@end
#include "driver.inc"
OBJC
cat >>"$work/check.m" <<'OBJC'
void trial(int i,const char *root,uint64_t *out) { @autoreleasepool {
    seed=i; rounds=i%9==0 ? 4:1;
    g_dev=(id)[Fixture new]; g_arch_dir=@(root);
    g_shmap_path=[g_arch_dir stringByAppendingPathComponent:@"map.tsv"];
    g_arch_q=nil; g_arch_pending=dispatch_group_create(); g_arch_batch=nil;
    g_arch_new=g_arch_new_vd=g_arch_deaths=g_arch_discarded=0;
    g_gfx_teardown=g_warm_stop=g_warm_running=g_warm_bg=g_arch_cap_off=0;
    g_sweep_pairs=g_compacted=g_compact_bad=g_compact_closed=g_compact_periods=g_compact_enabled=0;
    g_arch_cap=1; g_comp4=(id)g_dev; g_ep=ep_new();
    g_arch_bundles=nil; g_depth_zero=i%2;
    g_pre_running=g_pre_done=g_pre_next=g_pre_built=g_pre_archived=g_pre_skipped=g_pre_failed=g_pre_deferred=g_pre_nolib=0;
    g_pre_tool=0; g_pre_out=nil;
    hits=attempts=constants=order=0;
    int n=pso_prebuild(rounds,i%2,QOS_CLASS_USER_INITIATED);
    dispatch_group_wait(bg_group(),DISPATCH_TIME_FOREVER);
    *out++=n; *out++=g_pre_done; *out++=g_pre_built; *out++=g_pre_archived; *out++=g_pre_skipped;
    *out++=g_pre_failed; *out++=g_pre_deferred; *out++=g_pre_nolib; *out++=constants; *out++=order;
    *out++=pso_prebuild(1,1,QOS_CLASS_USER_INITIATED);
    prebuild_skip_sweep(); *out++=g_sweep_pairs;
    *out++=compile_tasks();
    free(g_pre_later); g_pre_later=NULL; g_pre_later_n=g_pre_later_cap=0;

    g_cps_arch=g_cps_run=g_cps_built=0; hits=attempts=bases=constants=rejected=0;
    g_warm_running=i%3==0; g_compact_enabled=i%2; g_pre_tool=i%4==1;
    if(i%5)g_arch_bundles=@[(id)g_dev];
    int archived_out=-1; NSError *e=nil;
    id ps=cps_new_b_sb((id)g_dev,(i&1)?0:8,(unsigned)i,&e,&archived_out);
    dispatch_group_wait(bg_group(),DISPATCH_TIME_FOREVER);
    *out++=ps!=nil; *out++=archived_out; *out++=e.code;
    *out++=g_cps_arch; *out++=g_cps_run; *out++=g_cps_built;
    *out++=attempts; *out++=bases; *out++=rejected; *out++=g_compacted; *out++=g_compact_bad;
    NvShader *sh=[NvShader new]; sh->fn=g_dev; sh->ulib=i%17 ? g_dev:nil;
    NSArray *vis=@[@"a",i%23?@"b":@"bad",@"c",i%41?@"d":@1];
    NSIndexSet *want=[NSIndexSet indexSetWithIndexesInRange:NSMakeRange(i%3,i%6)];
    NSMutableArray *cache=[NSMutableArray array];
    id<MTLComputePipelineState> base=i%7==2 ? (id)g_dev:nil;
    id<MTLVisibleFunctionTable> table=i%11==3 ? (id)g_dev:nil;
    e=nil; g_gmem_need_radix=i&1;
    if(i%47==0)want=[NSIndexSet indexSetWithIndex:0];
    ps=cps_new_rt_vft(sh,@"entry",vis,want,cache,&base,&table,&e);
    *out++=ps!=nil; *out++=base!=nil; *out++=table!=nil; *out++=e.code;
    *out++=hits; *out++=constants;
    for (id item in cache) *out++=item!=NSNull.null;
    if(!cache.count) out+=4;

    // Detached periods, waves, failure accounting, trim probes and compaction.
    g_warm_running=g_compact_enabled=g_compact_bad=g_compacted=g_pre_tool=0;
    g_arch_q=dispatch_queue_create("wave",DISPATCH_QUEUE_SERIAL);
    g_arch_trim=-1; g_arch_seq=g_arch_batching=g_arch_flush_gen=0;
    scripts=archived=rejected=marks=writes=hits=deleted=gate=0;
    g_pre_out=i%2?g_arch_dir:nil;
    g_compact_enabled=i%3==0; g_compacted=g_compact_enabled;
    g_compact_files=@[[g_arch_dir stringByAppendingPathComponent:@"old"]];
    g_warm_flush_ms=-1; g_warm_flushes=0;
    g_warm_bg=g_warm_running=i%7==1;
    g_arch_ser_batch=1+i%4; arch_batch_begin();
    for(int j=0;j<=i%5;j++){
        g_ep->n=3+(i+j)%7; g_ep->vd=(i+j)%3==0; g_ep->cs=(i+j)%4==0; g_ep->ms=(i+j)%5==0;
        g_ep->crashed=(i+j)%17==0; g_ep->failed=(i+j)%31==0;
        g_ep->unkeyed=(i+j)%7==0; g_ep->probe=(id)g_dev;
        g_arch_new+=g_ep->n; g_arch_new_vd+=g_ep->vd;
        if(j==0 && (i&1))arch_flush(); else arch_flush_full(g_ep);
        dispatch_sync(g_arch_q,^{});
    }
    arch_batch_end();
    mtl_arch_save(5000,i%3==2); dispatch_sync(g_arch_q,^{});
    assert(!gate && !g_arch_batch.count);
    *out++=scripts; *out++=archived; *out++=rejected; *out++=marks; *out++=writes; *out++=hits;
    *out++=deleted; *out++=g_arch_discarded; *out++=g_arch_new; *out++=g_arch_new_vd; *out++=g_arch_seq;
    *out++=g_warm_flushes; *out++=g_compact_periods; *out++=g_compact_closed; *out++=g_compact_bad;

    g_arch_q=nil; g_compact_enabled=g_compacted=g_warm_running=attempts=0; g_pre_tool=1;
    g_pkg_last_rounds=0; g_pkg_unkeyed_lost=i%3; g_arch_pkg_max_retries=1+i%4;
    g_pkg_items=[NSMutableDictionary dictionary];
    for(int j=0;j<i%13;j++){
        ArchPkgItem *item=[ArchPkgItem new]; item->state=(j+i)%5;
        item->desc=(id)@(j); item->vd=item->state==ARCH_PKG_LOST_BUILDABLE; item->compute=!item->vd && j%2;
        g_pkg_items[@(j)]=item;
    }
    *out++=arch_pkg_recover(); *out++=attempts; *out++=g_pkg_last_rounds;
    assert(!g_pre_running && !g_pre_flushing && !g_compact_harvests);
} }
OBJC
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
set --
san=
case ${FEO_SANITIZER:-} in
    "") ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) exit 2 ;;
esac
for side in reference adapted; do
    src="$work/metal_driver_pr23.m"
    if [ "$side" = adapted ]; then src="$work/metal_driver.m"; fi
    awk '
        /^static _Atomic uint64_t g_cps_arch,/ { emit=1 }
        /^static void pso_col4\(/ { emit=0 }
        /^static _Atomic int g_pre_running,/ { emit=1 }
        /^static void \*pso_get_\(/ { emit=0 }
        emit { print }
        /^static void arch_at_exit\(void\) {/ && adapted { emit=0 }
    ' adapted="$([ "$side" = adapted ] && echo 1 || echo 0)" "$src" >"$work/driver.inc"
    "$cc" -fobjc-arc -O2 -mcpu="$cpu" -I"$nvn" -Wno-incompatible-pointer-types -Wno-unused-function \
        -Wno-deprecated-declarations $san -c "$work/check.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 --cfg feo_host_msl --cfg "$side" -Cpanic=abort -O -Dwarnings \
        -Ctarget-cpu="$cpu" native/checks/metal_m4_compiler.rs -Clink-arg="$work/$side.o" \
        -lobjc -lframework=Foundation -lframework=Metal -o "$work/$side"
    env -u DM_PSO_PAIRS -u DM_PSO_ARCH_TRIM -u DM_PSO_ARCH_WARM_FLUSH_MS \
        "$work/$side" "$work" >"$work/$side.out"
done
cmp "$work/reference.out" "$work/adapted.out"
echo 'Metal compiler matched 512 synthetic prebuild, compute, visible-function, archive and recovery trials.'
