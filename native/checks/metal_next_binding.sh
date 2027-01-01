#!/bin/sh
# Offline exporter and tool policy. Use Metal descriptor objects only, with
# no device, installed runtime, game data or compiler service.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-next-binding.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
cpu=${FEO_CPU:-native}
mkdir -p "$stage"
for side in metal_driver_pr25 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$side"; do
        "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
    done
    cp "$stage/nvn_mtl.m" "$work/$side.m"
done

# Reuse the existing CPU shader and archive replies. Both exporters are
# tested with the same pre-port warmup callbacks, including the real PSO
# layouts, specialization validator and two-offset compute policy.
fixture=native/checks/metal_m4_warmup.sh
sed -n '/^#import <Metal\/Metal.h>/,/^#define MLOG/p' "$fixture" >"$work/check.m"
sed -n '
    /^@interface WarmTask :/,/^@implementation WarmTask @end/p
    /^@interface WarmItem :/,/^@implementation WarmItem @end/p
    /^@interface ArchCompat :/,/^@end/p
    /^static char g_arch_compat_tag;/p
    /^static nvn_hmap g_arch_ix[3]* =/p
    /^static _Atomic uint64_t g_arch_asks;/p
    /^static _Atomic uint64_t g_warm_shaders,/p
    /^static _Atomic uint64_t g_warm_arch_hits,/p
    /^static _Atomic uint64_t g_pb_built,/p
    /^static _Atomic uint64_t g_pt_hit_n,/p
    /^static _Atomic uint64_t g_mtk_arch,/p
    /^static _Atomic uint64_t g_cps_arch,/p
    /^static _Atomic long g_warm_done;/p
    /^static int g_compact_enabled;/p
    /^static pthread_mutex_t g_fn_mu =/p
    /^static pthread_cond_t g_fn_cv =/p
    /^#define PSO_FACE /p
    /^#define PSO_WHOLE /p
    /^static void warm_enqueue(/,/^}/p
    /^static NSMutableArray<WarmItem \*> \*g_warm_items;/p
    /^static os_unfair_lock g_warm_lock =/p
    /^static _Atomic int g_warm_ready;/p
' "$work/metal_driver_pr25.m" >> "$work/check.m"
sed -n '/^enum { FN_BUSY_MAX/,/^#include "entries.h"/ {
    /^OBJC$/d
    /^cat >>/d
    /^#include "entries.h"/d
    s/^static int fn_wait_ms/int fn_wait_ms/
    s/^static NSString \*arch_os_build/NSString *arch_os_build/
    s/return atomic_fetch_add(&tick, 37);/return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);/
    /^static NvShader \*warm_shader_z/a\
    printf("load:%s,%d,%d,%u ", key.UTF8String, stage, zero, gen);
    /^static MTL4RenderPipelineDescriptor \*pso_desc4/a\
    printf("render:%d,%llu ", unspec, off);
    /^static MTL4MeshRenderPipelineDescriptor \*mtk_desc4/a\
    printf("mesh:%d,%llu ", t != nil, off);
    /^static MTL4FunctionDescriptor \*fn4_of_b(/d
    /^static int fd_host_fc(/d
    p
}' "$fixture" >> "$work/check.m"
cat >> "$work/check.m" <<'OBJC'
static MTL4FunctionDescriptor *fn4_of_b(id f, uint64_t off) {
    printf("compute:%llu ", off);
    if (mode & 16) return [MTL4LibraryFunctionDescriptor new];
    return mode & 8 ? [MTL4SpecializedFunctionDescriptor new] : nil;
}
static int fd_host_fc(id fd) { return mode & 2; }
OBJC
awk '
    /^static nvn_hmap g_warm_seen =/ {emit=1}
    /^static void warm_load_begin\(/ {emit=0}
    /^\/\/ Compile-only prewarm captures / {emit=1}
    /^static void warm_finish\(/ {emit=0}
    /^extern NSArray \*feo_warm_paths\(/ {emit=1}
    /^\/\/ The prewarm lists. pipelines,/ {emit=0}
    emit {print}
' "$work/metal_driver_pr25.m" >> "$work/check.m"

cat >> "$work/check.m" <<'OBJC'
static int g_pre_export;
static NSString *g_pre_out;
static id g_warm_dict, g_warm_loads;
static _Atomic int g_fn_waits, g_fn_plain;
const char *dm_sh_chain(void) { return DMSH_CHAIN; }
void arch_pkg_reset(void) { puts("reset"); }
void mtl_init(void) { printf("init:%s\n", getenv("DM_PSO_MANIFEST")); }
void pso4_init(void) { printf("compiler:%d\n", g_depth_zero); }
static void shmap_load(void) { puts("map"); }
static void arch_batch_begin(void) { puts("begin"); }
static void arch_batch_end(void) { puts("end"); }
static void warm_load_begin(void) { puts("load"); }
static int compile_tasks(void) { return 1 + mode % 37; }
static int arch_pkg_recover(void) { puts("recover"); return 1; }
static int pso_prebuild(int n, int wait, dispatch_qos_class_t qos) {
    printf("pairs:%d,%d,%u\n", n, wait, qos); return mode & 4 ? -1 : 0;
}
static NSArray *warm_parse(NSArray *paths, long *lines) {
    *lines = mode + 11; return @[paths[0], @1];
}
static long pre_warm_lists(NSArray *paths, int threads) {
    printf("warm:%s,%d\n", [paths componentsJoinedByString:@","].UTF8String, threads);
    return mode * 137;
}
static int pre_bundle_out(NSString *path, long lines) {
    printf("bundle:%s,%ld\n", path.UTF8String, lines);
    return mode & 8 ? 2 : 1;
}
int feo_m5_export(id tasks, int n, long lines, id chain, id depth, id out, uint64_t start) {
    printf("export:%lu,%d,%ld,%s,%s,%s\n", (unsigned long)[tasks count], n, lines,
        [chain UTF8String], [depth UTF8String], [out UTF8String]);
    return mode & 2 ? 2 : 1;
}
#ifdef PRIOR
#define feo_m5_write prior_write
#endif
extern int feo_m5_write(NSDictionary *, NSString *, long, const NSUInteger *, uint64_t);
#include "export.h"

static void descriptors(int kind) {
    NSArray *descriptors;
    @autoreleasepool {
        WarmTask *t = [WarmTask new];
        t->kind = kind;
        t->key = @"compute"; t->vkey = @"vertex"; t->fkey = mode % 3 ? @"fragment" : @"";
        if (kind == 3 && (!(mode & 8) ^ (mode % 13 == 0))) t->tkey = @"task";
        t->rs = [NSMutableArray array];
        for (int j = 0; j < 4; ++j) {
            pso_skey row = {0};
            row.vs_stage = kind == 3 ? 4 : 0; row.fs_stage = mode % 37 ? 1 : 2;
            row.merged = j == 2; row.fz = j == 3; row.fz_desc.kind = mode % 23 ? 1 : 2;
            row.fz_desc.fx[mode % 32] = -1; row.fz_desc.fbmask = mode & 1;
            row.k.cfmt[0] = 80; row.k.cfmt[1] = 10;
            [t->rs addObject:[NSData dataWithBytes:&row length:sizeof row]];
        }
        descriptors = feo_m5_descriptors(t);
    }
    printf("%u:%d ", mode, kind);
    for (id d in descriptors) printf("%s ", class_getName([d class]));
    puts("");
}

static void writer(NSString *dir) {
    NSArray *rows = mode % 19 ? @[@{@"z":@(mode), @"a":@"α"}, @{}] : @[];
    NSDictionary *doc = @{@"depth":(mode & 1 ? @"near=-w" : @"near=0"), @"pipelines":rows};
    NSUInteger totals[] = { mode, mode * 2, mode + 7, mode % 37 };
    NSString *path = [dir stringByAppendingPathComponent:@"manifest"];
    if (mode % 11 == 1) path = [path stringByAppendingPathComponent:@"prewarm.tsv"];
    if (mode % 11 == 2) {
        path = [dir stringByAppendingPathComponent:@"collide"];
        [NSFileManager.defaultManager createDirectoryAtPath:[path stringByAppendingPathComponent:@"prewarm_export.json"]
                               withIntermediateDirectories:YES attributes:nil error:NULL];
    }
    int result = feo_m5_write(doc, path, mode + 17, totals, bp_now());
    printf("write:%d\n", result);
    for (NSString *file in @[@"prewarm_export.json", @"prewarm.tsv"]) {
        NSData *data = [NSData dataWithContentsOfFile:[path stringByAppendingPathComponent:file]];
        if (data) fwrite(data.bytes, 1, data.length, stdout);
        puts("");
    }
}

static void option(const char *name, const char *value) {
    if (value) setenv(name, value, 1); else unsetenv(name);
}
static void tool(const char *value) {
    const char *threads[] = {NULL, "", "0", "-1", "31", "3tail", " 77", "xyz"};
    option("DM_PSO_PREBUILD", value);
    option("DM_PSO_PREBUILD_OUT", mode % 5 == 0 ? NULL : mode % 5 == 1 ? "" : "destination");
    option("DM_PSO_ARCHIVE", mode % 7 == 0 ? "off" : mode % 7 == 1 ? NULL : "archive");
    option("DM_PSO_BUNDLE", "origin");
    option("DM_PSO_MANIFEST", mode % 11 == 0 ? "off" : mode % 11 == 1 ? NULL : "list");
    option("DM_PSO_PREBUILD_DEPTH", mode & 1 ? "zero" : NULL);
    option("DM_PSO_PREBUILD_THREADS", threads[mode % 8]);
    g_pre_tool = g_pre_export = 0; g_pre_out = nil;
    g_arch_cap = mode % 13 != 1; g_comp4 = mode % 17 ? (id)@1 : nil;
    g_depth_zero = mode % 19 == 1; g_fn_waits = mode % 37; g_fn_plain = mode % 31;
    int result = mtl_pso_prebuild_tool();
    printf("tool:%d,%d,%d,%d,%s,%s,%s,%s\n", result, g_pre_tool, g_pre_export, g_depth_zero,
        g_pre_out.UTF8String ?: "-", getenv("DM_PSO_MANIFEST") ?: "-",
        getenv("DM_PSO_ARCHIVE") ?: "-", getenv("DM_PSO_BUNDLE") ?: "-");
}
void exercise(const char *dir) {
    for (mode = 0; mode < 256; ++mode) @autoreleasepool {
        g_depth_zero = mode & 1; g_depth_dev_gen = mode + 1;
        for (int kind = 1; kind <= 3; ++kind) descriptors(kind);
        writer(@(dir));
        tool(mode & 1 ? NULL : "other"); tool("tool"); tool("export");
    }
}
OBJC

export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
cat > "$work/lib.rs" <<RS
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_late_warm.rs"] mod metal_late_warm;
#[path="$PWD/native/metal_library.rs"] mod metal_library;
#[path="$PWD/native/metal_m4_warmup.rs"] mod metal_m4_warmup;
unsafe extern "C" {
    fn exercise(dir: *const std::ffi::c_char);
}
fn main() {
    let dir = std::ffi::CString::new(std::env::args().nth(1).unwrap()).unwrap();
    unsafe { exercise(dir.as_ptr()) };
}
RS
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in metal_driver_pr25 metal_driver; do
    def=
    if [ "$side" = metal_driver_pr25 ]; then def=-DPRIOR; fi
    awk '
        /^static NSArray<MTL4PipelineDescriptor \*> \*pre_export_task\(|^extern id feo_next_binding_descriptors\(/ {emit=1}
        emit {print}
        /^int mtl_pso_prebuild_tool\(/ {last=1}
        last && /^}/ {exit}
    ' "$work/$side.m" >"$work/export.h"
    "${CC:-clang}" -Wall -Wextra -Werror -Wno-unused-variable -Wno-unused-function -Wno-unused-parameter \
        -Wno-deprecated-declarations -mmacosx-version-min=26.0 -fobjc-arc -O2 -mcpu="$cpu" $def $san \
        -I"$nvn" -I"$nvn/include" -c "$work/check.m" -o "$work/$side.o"
    MACOSX_DEPLOYMENT_TARGET=26.0 rustc "$@" --edition 2024 --cfg feo_host_msl -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Metal -lframework=Foundation \
        -Cpanic=abort -Dwarnings -O "$work/lib.rs" -o "$work/$side"
    mkdir "$work/output"
    "$work/$side" "$work/output" > "$work/$side.trace"
    mv "$work/output" "$work/$side-output"
    sed -E 's/(prewarm lines in )[0-9.]+ s/\1TIME s/' "$work/$side.trace" > "$work/$side.out"
done
nm -uj "$work/metal_driver.o" >"$work/imports"
for name in feo_m5_write feo_next_binding_descriptors feo_next_binding_tool; do
    grep -qx "_$name" "$work/imports"
done
cmp "$work/metal_driver_pr25.out" "$work/metal_driver.out"
echo 'Matched 256 Metal descriptor, script writer and tool rounds (768 tasks and 768 tool invocations).'
