#!/bin/sh
# Exercise pinned and staged host code with temporary shader tables, gzip
# streams, simulated descriptors and no Metal device or installed runtime.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_manifest.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Extract both implementations at the same boundaries. Wrap the three
# inline shader-loading sections, leaving their actual statements intact.
extract() {
    awk '
        /c1_full.tsv .* cb_extent.tsv header match:/ { emit=1 }
        /^static NSUInteger shmap_parse_bytes\(/ { emit=0 }
        /^static void shmap_load_tables\(/ { emit=1 }
        /^static void msl_sib_tables_load\(/ { emit=0 }
        /^static NSString \*pso_user_path\(void\) \{|^extern NSString \*pso_user_path\(void\);/ { emit=1 }
        /^\/\/ A library.s name for the pipeline archive/ { emit=0 }
        /^static inline uint32_t fn_off_bz\(|^static inline uint32_t fn_off_rop\(/ { print }
        /^static void fc_set_bool\(|^_Static_assert\(MTLDataTypeBool/ { emit=1 }
        /^static MTL4SpecializedFunctionDescriptor \*fn4_spec_desc\(/ { emit=0 }
        /^    FC_HOST_BORDER =/ { print "enum {"; emit=1 }
        /^static id<MTLFunction> fn_load\(/ { emit=0; defaults=1 }
        defaults && /^    (if \(hm & FC_HOST_BZ\)|feo_manifest_defaults\()/ {
            print "static void defaults(MTLFunctionConstantValues *cv, NSDictionary *fc) { uint32_t hm = fc_host_mask(fc);"
            emit=1
        }
        defaults && /^    return fn_spec\(/ { print "}"; defaults=emit=0 }
        /^        (uint32_t sbm = \(hm & FC_HOST_SB_FITS\)|cv = feo_manifest_specialize\()/ {
            print "static MTLFunctionConstantValues *specialize(MTLFunctionConstantValues *cv, NSDictionary *fc, uint64_t off, uint32_t sb_mask) {"
            print "    uint32_t hm = fc_host_mask(fc); struct { int none; } state, *o = &state;"
            emit=1
        }
        /^        o->cv = cv; o->d4 = fn4_spec_desc/ { print "    return cv; }"; emit=0 }
        /^extern uint32_t \*feo_manifest_extents/ { print }
        /^    (NSString \*ext = cb_ext\[\[pc hasSuffix:|o->cb_ext = feo_manifest_extents\()/ {
            print "static void extents(NSDictionary *cb_ext, NSString *pc, Ext *o) {"
            bounds=emit=1
        }
        bounds && /^    return o;/ { print "}"; bounds=emit=0 }
        /^static int stage_of\(NSString \*stage\)|^extern int stage_of\(/ { emit=1 }
        /^#define NVN_RT_RANGE_RO_IMPL/ { emit=0 }
        /^static int arch_prep_fn\(|^extern int feo_manifest_prepare\(/ { emit=1 }
        /^\/\/ Stage kinds present/ { emit=0 }
        /^static MTL4PipelineDescriptor \*mtl4_desc_sparse_off_false\(|^extern MTL4PipelineDescriptor \*feo_manifest_fallback/ { emit=1 }
        /^\/\/ Archive lookup that falls back/ { emit=0 }
        /^static int fn_ids\(MTL4PipelineDescriptor|^extern int feo_manifest_ids\(/ { emit=1 }
        /^static int fn_busy\(/ { emit=0 }
        /^static os_unfair_lock g_sparse_bad_lock/ { emit=1 }
        /^static void arch_pkg_drop_superseded\(/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" >"$work/sections.h"
}

cat >"$work/fixture.m" <<'M'
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <stdatomic.h>
#include <os/lock.h>
#include <zlib.h>
#include "dmsh_abi.h"
#include "nvn_hmap.h"
// Foundation can load Metal transitively. Keep every fixture class in
// its own namespace and redirect the fixture's Rust class lookup too.
#define MTLFunctionConstant ProbeFunctionConstant
#define MTLFunctionConstantValues ProbeFunctionConstantValues
#define MTL4FunctionDescriptor Probe4FunctionDescriptor
#define MTL4LibraryFunctionDescriptor Probe4LibraryFunctionDescriptor
#define MTL4SpecializedFunctionDescriptor Probe4SpecializedFunctionDescriptor
#define MTL4PipelineDescriptor Probe4PipelineDescriptor
#define MTL4RenderPipelineDescriptor Probe4RenderPipelineDescriptor
#define MTL4MeshRenderPipelineDescriptor Probe4MeshRenderPipelineDescriptor
#define MTL4ComputePipelineDescriptor Probe4ComputePipelineDescriptor
#define DMSH_CHAIN "fixture"
enum { NVN_RT_RESOURCE_STAGE = 6 };
static NSString *g_shmap_path;
static char g_fc_key;
static int fixture_mwa, tries;
static int mwa_on(void) { return fixture_mwa; }
static NSData *msl_data(NSString *path) { return [NSData dataWithContentsOfFile:path]; }
static void quiet(const char *fmt, ...) { (void)fmt; }
#define MLOG quiet
typedef struct { uint32_t *cb_ext, sb_ro; } Ext;
enum { FN_SPEC_BZ = 64, FN_SPEC_ROP = 128, FN_OFF_BORDER = 1, FN_OFF_BIAS_Z0 = 2,
       FN_OFF_POOL_MARK = 4, FN_OFF_SPARSE = 8, FN_OFF_GMEM_WIDE = 32 };
enum { MTLDataTypeInt = 29, MTLDataTypeUInt = 33, MTLDataTypeBool = 53 };
@interface MTLFunctionConstant : NSObject
@property NSUInteger index;
@end
@implementation MTLFunctionConstant @end
@interface MTLFunctionConstantValues : NSObject { @public uint64_t trace; }
- (void)setConstantValue:(const void *)p type:(NSUInteger)kind atIndex:(NSUInteger)pos;
@end
@implementation MTLFunctionConstantValues
- (void)setConstantValue:(const void *)p type:(NSUInteger)kind atIndex:(NSUInteger)pos {
    uint32_t v = 0;
    memcpy(&v, p, kind == MTLDataTypeBool ? 1 : 4);
    trace = 131 * trace + v + (kind << 32) + (pos << 40);
}
@end
@protocol MTLFunction @end
@protocol MTLLibrary
- (id<MTLFunction>)newFunctionWithName:(NSString *)name;
@end
@interface Library : NSObject <MTLLibrary> @end
@implementation Library
- (id<MTLFunction>)newFunctionWithName:(NSString *)name { return (id<MTLFunction>)[name copy]; }
@end
@interface MTL4FunctionDescriptor : NSObject
@property NSUInteger serial;
@property BOOL sparse;
@end
@implementation MTL4FunctionDescriptor @end
@interface MTL4LibraryFunctionDescriptor : MTL4FunctionDescriptor
@property(strong) id<MTLLibrary> library;
@property(copy) NSString *name;
@end
@implementation MTL4LibraryFunctionDescriptor @end
@interface MTL4SpecializedFunctionDescriptor : MTL4FunctionDescriptor
@property(strong) MTL4FunctionDescriptor *functionDescriptor;
@property(strong) MTLFunctionConstantValues *constantValues;
@end
@implementation MTL4SpecializedFunctionDescriptor @end
@interface MTL4PipelineDescriptor : NSObject <NSCopying>
@property(strong) MTL4FunctionDescriptor *vertexFunctionDescriptor, *fragmentFunctionDescriptor;
@property(strong) MTL4FunctionDescriptor *objectFunctionDescriptor, *meshFunctionDescriptor, *computeFunctionDescriptor;
@end
@implementation MTL4PipelineDescriptor
- (id)copyWithZone:(NSZone *)zone { (void)zone; return [[self class] new]; }
@end
#define KIND(c) @interface c : MTL4PipelineDescriptor @end @implementation c @end
KIND(MTL4RenderPipelineDescriptor)
KIND(MTL4MeshRenderPipelineDescriptor)
KIND(MTL4ComputePipelineDescriptor)
static uint64_t fn_id(MTL4FunctionDescriptor *f) { return f.serial; }
static int fd_sparse_off_true(MTL4FunctionDescriptor *f) { return f.sparse; }
static MTL4FunctionDescriptor *fd_sparse_off_false(MTL4FunctionDescriptor *f) {
    if (!f.sparse) return f;
    MTL4FunctionDescriptor *r = [MTL4FunctionDescriptor new]; r.serial = f.serial + 1024; return r;
}
static int err_compiler_died(NSError *e) { return e.code == 5; }
static id<MTLFunction> dev_fn(id<MTLLibrary> lib, NSString *name, MTLFunctionConstantValues *cv, NSError **out) {
    tries++;
    if ([name isEqual:@"fail"] || ([name isEqual:@"retry"] && tries == 1)) {
        *out = [NSError errorWithDomain:@"test" code:[name isEqual:@"retry"] ? 5 : 4 userInfo:nil]; return nil;
    }
    return cv ? [lib newFunctionWithName:name] : nil;
}
#include "sections.h"
static MTL4FunctionDescriptor *function(int i) {
    if (!(i % 11)) return nil;
    MTL4LibraryFunctionDescriptor *f = [MTL4LibraryFunctionDescriptor new];
    f.name = i % 7 == 0 ? @"fail" : i % 5 == 0 ? @"retry" : @"ok";
    if (i % 13) f.library = [Library new];
    MTL4FunctionDescriptor *result = f;
    if (i % 3) {
        MTL4SpecializedFunctionDescriptor *s = [MTL4SpecializedFunctionDescriptor new];
        if (i % 17) s.functionDescriptor = f;
        if (i % 2) s.constantValues = [MTLFunctionConstantValues new];
        result = s;
    }
    result.serial = 1 + i % 31;
    result.sparse = (i % 4) != 1;
    return result;
}
static void pipeline(int i) {
    MTL4PipelineDescriptor *d;
    switch (i % 4) {
        case 0: d = [MTL4RenderPipelineDescriptor new]; d.vertexFunctionDescriptor = function(i); break;
        case 1: d = [MTL4MeshRenderPipelineDescriptor new]; d.objectFunctionDescriptor = function(i); d.meshFunctionDescriptor = function(i + 7); break;
        case 2: d = [MTL4ComputePipelineDescriptor new]; d.computeFunctionDescriptor = function(i); break;
        default: d = [MTL4PipelineDescriptor new]; break;
    }
    d.fragmentFunctionDescriptor = function(i + 3);
    id<MTLFunction> keep[3] = {nil};
    tries = 0;
    int prepared = arch_prep_desc(d, keep);
    uint64_t ids[3] = {0};
    int n = fn_ids(d, ids);
    int known = sparse_desc_known_bad(d);
    if (i % 3) sparse_desc_mark_bad(d);
    MTL4PipelineDescriptor *c = mtl4_desc_sparse_off_false(d);
    printf("pipeline %d %d %d%d%d %d %llu %llu %d %d %d %lu %lu %lu %lu %lu\n",
        prepared, tries, !!keep[0], !!keep[1], !!keep[2], n, ids[0], ids[1], known, sparse_desc_known_bad(d), !!c,
        c.vertexFunctionDescriptor.serial, c.fragmentFunctionDescriptor.serial, c.objectFunctionDescriptor.serial,
        c.meshFunctionDescriptor.serial, c.computeFunctionDescriptor.serial);
}
static void constants(int i) {
    static const int indexes[] = {216,217,221,222,218,219,223,236,220,333};
    NSMutableDictionary *fc = [NSMutableDictionary dictionary];
    fixture_mwa = i % 2;
    for (int j = 0; j < 10; j++) if (((i * 73 + 7) >> j) & 1) {
        MTLFunctionConstant *c = [MTLFunctionConstant new]; c.index = indexes[j]; fc[@(j)] = c;
    }
    MTLFunctionConstantValues *cv = [MTLFunctionConstantValues new];
    fc_set_int(cv, 82, -i);
    defaults(cv, fc);
    uint64_t off = ((uint64_t)i * 73593147291ull) | (i << 4);
    MTLFunctionConstantValues *s = specialize(i % 3 ? cv : nil, fc, off, i % 4 ? i * 79 : 0);
    NSDictionary *map = objc_getAssociatedObject(s ?: cv, &g_fc_key);
    printf("fc %u %llu %llu", fc_host_mask(fc), cv->trace, s ? s->trace : 0);
    for (NSNumber *k in [map.allKeys sortedArrayUsingSelector:@selector(compare:)]) {
        NSArray *v = map[k]; printf(" %d:%s:%s", k.intValue, [v[0] UTF8String], [[v[1] description] UTF8String]);
    }
    putchar('\n');
}
M
cat >>"$work/fixture.m" <<'M'
void setup(const char *root) {
    @autoreleasepool {
        NSString *dir = @(root);
        g_shmap_path = [dir stringByAppendingPathComponent:@"map.tsv"];
        setenv("DM_SAVE", [dir stringByAppendingPathComponent:@"dl/save"].fileSystemRepresentation, 1);
        setenv("DM_PSO_USER", [dir stringByAppendingPathComponent:@"user.tsv"].fileSystemRepresentation, 1);
    }
}
static void manifest(int i) {
    NSString *path = pso_manifest_seed_path();
    NSData *raw = pso_manifest_read_data(path);
    NSString *text = pso_manifest_read(path);
    printf("seed %d %lu %d %lu %d %d\n", !!raw, raw.length, !!text, text.length,
        [path hasSuffix:@".gz"], [pso_manifest_downloaded_path() hasSuffix:@"dl/pso_manifest.tsv.gz"]);
    g_warm_capped = !(i % 5);
    g_warm_budget_stop = !(i % 7);
    pso_user_record("present\n");
    pso_user_record("old\n");
    pso_user_record("downloaded\n");
    pso_user_record("new-%d\n", i);
    pso_user_record("new-%d\n", i);
    pso_user_record("\n");
    printf("rows %zu %zu", g_pso_seen_n, g_pso_seen_cap);
    for (size_t j = 0; j < g_pso_seen_cap; j++) if (g_pso_seen[j].h1 && g_pso_seen_n < 100)
        printf(" %zu/%llu/%llu", j, g_pso_seen[j].h1, g_pso_seen[j].h2);
    putchar('\n');
    pso_seen_reset();
    fclose(g_pso_user); g_pso_user = NULL; g_pso_user_checked = 0;
}
static void tables(int i, const char *stage) {
    int ok = 0;
    NSMutableSet *full = nil; NSDictionary *values = nil;
    shmap_load_tables(g_shmap_path, g_shmap_path.stringByDeletingLastPathComponent, @"specimen", i % 2, &ok, &full, &values);
    printf("tables %d %lu %lu %d %d %d", ok, full.count, values.count,
        [full containsObject:@"vertex"], [full containsObject:@"pixel"], stage_of(@(stage)));
    for (NSString *name in @[@"vertex_b", @"pixel", @"unknown"]) {
        Ext e = {0}; extents(values, name, &e);
        printf(" %u", e.sb_ro);
        if (e.cb_ext) for (int j=0; j<16; j++) printf(" %u", e.cb_ext[j]);
        free(e.cb_ext);
    }
    putchar('\n');
}
void run(int i, const char *stage) {
    @autoreleasepool {
        manifest(i);
        tables(i, stage);
        constants(i);
        pipeline(i);
        fflush(stdout);
    }
}
uint64_t timed(unsigned count) {
    @autoreleasepool {
        g_warm_budget_stop = 0; g_warm_capped = 0;
        for (unsigned i = 0; i < count; i++) pso_user_record("old\n");
        uint64_t result = g_pso_seen_n;
        pso_seen_reset();
        fclose(g_pso_user); g_pso_user = NULL; g_pso_user_checked = 0;
        return result;
    }
}
M

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
for side in reference port; do
    if [ "$side" = reference ]; then extract "$nvn"; cfg=feo_reference
    else extract "$stage"; cfg=feo_port
    fi
    "$cc" -Wall -Wextra -Werror -Wno-unused-function -mcpu="$cpu" -O2 -fobjc-arc \
        -I"$nvn" -c "$work/fixture.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 --cfg "$cfg" --cfg feo_host_msl -Ctarget-cpu="$cpu" \
        -O -Dwarnings -Cpanic=abort -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation \
        native/checks/metal_manifest.rs -o "$work/$side"
done
nm -uj "$work/port.o" > "$work/imports"
for name in feo_manifest_record pso_manifest_read_data feo_manifest_tables feo_manifest_extents \
        feo_manifest_specialize feo_manifest_defaults feo_manifest_sparse feo_manifest_prepare feo_manifest_fallback; do
    grep -qx "_$name" "$work/imports"
done
for side in reference port; do
    "$work/$side" "$work/$side-data" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal manifest, shader metadata, specialization and archive descriptors matched the pin in 256 synthetic sessions'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$work/$side-data" "$side"
    done
fi
