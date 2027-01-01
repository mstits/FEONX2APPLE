#!/bin/sh
# Differential CPU probe. Reuse the pin's injectable task-map callbacks
# and the export check's descriptor matrix. Only the device is synthetic.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m4_index.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
for which in metal_driver_pr23 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$which"; do
        "$install" adapt "$part" "$work"
    done
    cp "$stage/nvn_mtl.m" "$work/$which.m"
done
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

# Reuse the actual host's constant registry and the VM range provider from
# t_pso_admission. Every path in the renderer is scoped to this fixture.
sed -n '/^static char g_fc_key;/,/^static os_unfair_lock g_fn4_lock/ { /^static os_unfair_lock g_fn4_lock/!p; }' \
    "$work/metal_driver_pr23.m" > "$work/constants.inc"
sed -n '/^static int checks, failed, unknown, native, map_fail;/,/^@interface AdmissionDevice/ { /^@interface AdmissionDevice/!p; }' \
    engine/dm/gfx/tests/t_pso_admission.m > "$work/regions.inc"
sed -n '/^int main(/,/^    puts(/ {
    /check_labels/d
    /puts(/d
    s/^int main(void)/void check_descriptors(void)/
    /for (unsigned i =/a\
        scenario = i;
    p
}' native/checks/metal_late_export.m > "$work/descriptors.inc"
echo '}' >> "$work/descriptors.inc"
cat > "$work/test.m" <<'M'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#import <CommonCrypto/CommonDigest.h>
#include <mach/mach.h>
#include <mach-o/loader.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/sysctl.h>
#include <pthread.h>
#include <unistd.h>
#include "dmsh_abi.h"
#include "nvn_hmap.h"
#include "constants.inc"
#include "regions.inc"

static int scenario, warmed, failed_compiler, prepared;
static uint64_t ticks;
static char g_lib_tag;
static os_unfair_lock g_arch_retire_lk = OS_UNFAIR_LOCK_INIT;
static NSString *g_arch_retire_dir;
static int g_arch_retire_init, g_pre_tool;
static id<MTLDevice> g_dev;
static uint64_t bp_now(void) { return ++ticks; }
static void quiet(const char *format, ...) { (void)format; }
#define MLOG quiet
static void arch_died(NSError *e) { failed_compiler++; }
static id<MTLFunction> dev_fn(id<MTLLibrary> lib, NSString *name, MTLFunctionConstantValues *cv, NSError **out) {
    prepared++;
    return scenario % 23 ? (id)lib : nil;
}
#define task_info admission_task_info
#define vm_region_recurse_64 admission_region
#include "driver.inc"
#undef vm_region_recurse_64
#undef task_info
static int err_compiler_died(NSError *e) { return 0; }
static int arch_compact_takes(id<MTL4Archive> a) { return scenario % 3 == 0; }
static void arch_warm_kick(id<MTL4Archive> a, ArchCompat *c, int hi) { warmed += hi; }

@interface Fixture : NSObject @end
@implementation Fixture
- (id)architecture { return [AdmissionGPU new]; }
- (id)newArchiveWithURL:(NSURL *)url error:(NSError **)error { return [Fixture new]; }
- (id)newFunctionWithName:(NSString *)name { prepared++; return scenario % 23 ? self : nil; }
- (id)newRenderPipelineStateWithDescriptor:(id)d error:(NSError **)e { return scenario % 5 ? @"render" : nil; }
- (id)newComputePipelineStateWithDescriptor:(id)d error:(NSError **)e { return scenario % 7 ? @"compute" : nil; }
- (id)newRenderPipelineStateWithDescriptor:(id)d compilerTaskOptions:(MTL4CompilerTaskOptions *)o error:(NSError **)e {
    assert(o.lookupArchives.count == 1); return scenario % 11 ? @"render-compiler" : nil;
}
- (id)newComputePipelineStateWithDescriptor:(id)d compilerTaskOptions:(MTL4CompilerTaskOptions *)o error:(NSError **)e {
    assert(o.lookupArchives.count == 1); return scenario % 13 ? @"compute-compiler" : nil;
}
- (NSData *)serializeAsPipelinesScriptWithError:(NSError **)e { return [@"test" dataUsingEncoding:NSUTF8StringEncoding]; }
@end

static MTL4FunctionDescriptor *function(NSString *name) {
    MTL4LibraryFunctionDescriptor *fd = [MTL4LibraryFunctionDescriptor new];
    fd.name = name;
    id lib = [Fixture new];
    if (scenario % 9) objc_setAssociatedObject(lib, &g_lib_tag, @"library", OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    fd.library = lib;
    if (scenario % 4 == 1) return fd;
    MTLFunctionConstantValues *cv = [MTLFunctionConstantValues new];
    fc_set_int(cv, scenario % 31, -scenario);
    fc_set_uint(cv, 102, scenario * 3);
    fc_set_bool(cv, DMSH_SPARSE_OFF_FC, scenario & 4);
    return fn4_spec_desc(fd, cv);
}
static void check(MTL4PipelineDescriptor *d) {
    MTL4PipelineDescriptor *other = mtl4_desc_sparse_off_false(d);
    printf("key %llu %llu %llu %llu\n", arch_key(d), arch_key3(d), arch_key(other), arch_key3(other));
}
#include "descriptors.inc"

void check_lookup(int i) {
    @autoreleasepool {
        scenario = i; g_pre_tool = i % 3 == 0;
        g_comp4 = i % 19 ? (id)[Fixture new] : nil;
        id a = [Fixture new], b = [Fixture new];
        MTL4ComputePipelineDescriptor *cs = [MTL4ComputePipelineDescriptor new];
        MTL4RenderPipelineDescriptor *rs = [MTL4RenderPipelineDescriptor new];
        cs.computeFunctionDescriptor = function(@"compute"); rs.vertexFunctionDescriptor = function(@"vertex");
        MTL4PipelineDescriptor *d = i & 1 ? (id)cs : rs;
        arch_compat_attach(a, @"a", i % 17 ? 4096 : 1ull << 32, i % 4 != 0);
        ArchCompat *c = objc_getAssociatedObject(a, &g_arch_compat_tag);
        if (i % 5 == 1) arch_path_gone(a);
        if (i & 2) atomic_store(&c->opened, 1);
        if (i % 29 == 0) atomic_store(&c->state, -1);
        objc_setAssociatedObject(a, &g_arch_bundle_tag, @YES, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        if (i & 8) objc_setAssociatedObject(a, &g_arch_indexed_tag, @YES, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        objc_setAssociatedObject(a, &g_arch_kinds_tag, @(i % 4), OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        ArchUse *use = [ArchUse new];
        objc_setAssociatedObject(a, &g_arch_use_tag, use, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        g_arch4p = @[a]; g_arch4 = i % 11 ? @[b] : @[]; g_arch_bundles = @[a,b];
        uint64_t key = arch_key(i % 13 ? d : mtl4_desc_sparse_off_false(d));
        if (key && i % 7) nvn_hm_put(&g_arch_ix, &key, (__bridge void *)a);
        int run = -1, bundle = -1;
        MTL4PipelineDescriptor *other = nil;
        NSString *hit = arch_lookup_sparse_ex(d, !!(i & 16), &run, &bundle, &other);
        NSString *probe = (id)(i & 1 ? (id)bundle_compute_impl(cs, i & 32) : bundle_render(rs));
        printf("lookup %d %s %s %d %d %d %d %d %llu %d %d %d %llu %llu %llu %llu %llu %llu %llu\n",
            i, hit.UTF8String ?: "-", probe.UTF8String ?: "-", run, bundle, other != nil,
            atomic_load(&c->state), atomic_load(&c->opened), use->hits, warmed, prepared, failed_compiler,
            atomic_load(&g_arch_asks), atomic_load(&g_arch_hit_comp_n), atomic_load(&g_arch_hit_comp_ns),
            atomic_load(&g_arch_hit_unopen_n), atomic_load(&g_arch_hit_unopen_ns),
            atomic_load(&g_arch_hit_dir_n), atomic_load(&g_arch_hit_dir_ns));
        nvn_hm_clear(&g_arch_ix, NULL);
    }
}

void check_snapshot(const char *root, int i) {
    @autoreleasepool {
        scenario = i; g_pre_tool = 0; g_dev = (id)[Fixture new];
        g_arch_dir = @(root); setenv("DM_PSO_BUNDLE", root, 1); unsetenv("DM_OBSOLETE");
        unknown = i % 19 == 0; map_fail = i % 17 == 0;
        vm_lo = 4096; vm_hi = (2ull << 30) + (i % 100) * 4096; nr = i % 5;
        for (int j = 0; j < nr; j++) { regions[j].at = 8192 + j * 16384; regions[j].size = 1024 * (j + 1); }
        uint64_t total = 0, largest = 0;
        int ok = arch_vm_room(&total, &largest);
        arch_compat_load();
        ArchPlan *p = arch_plan(nil);
        NSMutableArray *list = [NSMutableArray array];
        pso_bundle_open(list, p); pso_bundle_open_prewarm(list, p);
        arch_compat_note(@"entry", i); arch_compat_save(); arch_compat_load();
        arch_mark(i % 2); int marker = arch_mark_left(arch_compact_marker(), arch_compact_stamp()); arch_mark(0);
        NSString *old = [g_arch_dir stringByAppendingPathComponent:@"old.mtl4a"];
        prewarm_script((id)[Fixture new], old);
        printf("snapshot %d %d %llu %llu %d %d %lu %lu %lu %u %u %lu %d %d\n", i, ok, total, largest,
            arch_admit(p, nil), g_arch_bundle_whole, g_arch_bundles.count, list.count, g_prewarm_files,
            g_arch_ix.n, g_arch_ix3.n, g_arch_compat_set.count, marker, arch_retire(old));
        nvn_hm_clear(&g_arch_ix, NULL);
    }
}
M

set --
san=
case ${FEO_SANITIZER:-} in
    "") ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all" ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    which=metal_driver
    if [ "$side" = reference ]; then which=metal_driver_pr23; fi
    if [ -n "$san" ]; then
        # Clang and Rust each require their own ASan runtime. Instrument
        # the implementation under test on each side of the comparison.
        if [ "$side" = reference ]; then
            rt=$("$cc" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            san=
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    awk '
        /^\/\/ ---- Metal 4 pipelines:|^\/\/ Metal 4 pipeline archives\./ { emit=1 }
        /^static void pso_bundle_open_prewarm\(/ { last=1 }
        emit { print }
        /^extern void pso_bundle_open_prewarm\(/ { exit }
        last && /^}/ { exit }
    ' "$work/$which.m" > "$work/driver.inc"
    "$cc" -fobjc-arc -mmacosx-version-min=26.0 -mcpu="$cpu" -O2 -Wall -Wextra -Werror \
        -Wno-incompatible-pointer-types -Wno-unused-function -Wno-unused-variable -Wno-unused-parameter \
        -I"$nvn" $san -c "$work/test.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg feo_host_msl \
        --cfg "feo_$side" -Clink-arg="$work/$side.o" -lobjc -lframework=Metal -lframework=Foundation \
        native/checks/metal_m4_index.rs -o "$work/$side"
    "$work/$side" "$work" > "$work/$side.out"
done
grep -q 'feo_m4_arch_lookup(' "$work/driver.inc"
cmp "$work/reference.out" "$work/port.out"
echo 'Metal archive matched 1,536 descriptors, 2,048 lookups and 256 bundle and VM snapshots'
