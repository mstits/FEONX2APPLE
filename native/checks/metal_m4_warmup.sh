#!/bin/sh
# Differential warmup checks run against the preceding renderer stage. Use
# Foundation and Metal descriptors only. No MTLDevice, games or GPU work.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m4_warmup.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
for adapter in metal_driver_pr23 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    stage_adapter=$adapter
    if [ "$adapter" = metal_driver ]; then stage_adapter=metal_driver_pr25; fi
    for part in formats metal_ops "$stage_adapter"; do
        "$install" adapt "$part" "$work"
    done
    cp "$stage/nvn_mtl.m" "$work/$adapter.m"
done
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

mkdir -p "$work/loose" "$work/empty" "$work/sparse"
printf 'image\n' > "$work/packed.img"
printf 'empty\n' > "$work/sparse.img"
printf 'map\n' > "$work/map"
touch "$work/loose/test.json" "$work/loose/first.metallib" "$work/loose/skip.txt" "$work/sparse/mixed.json"

# Keep the real counter types, task and payload objects, locks and PSO
# layouts. Only the outer compiler and shader library replies are synthetic.
cat > "$work/harness.m" <<'OBJC'
#import <Metal/Metal.h>
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <assert.h>
#include <pthread.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/sysctl.h>
#include "nvn_hmap.h"

@interface NvShader : NSObject { @public
    char key[24]; int stage, mesh_kind, mesh_notask; id<MTLFunction> fn;
    struct { int reads_prim_id; } rf;
} @end
@implementation NvShader @end
#include "nvn_pso_skey.h"
void dm_log(const char *fmt, ...) {
    va_list args; va_start(args, fmt); flockfile(stdout); vprintf(fmt, args); puts(""); funlockfile(stdout); va_end(args);
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
OBJC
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
    /^#define PSO_FACE /p
    /^#define PSO_WHOLE /p
    /^static void warm_enqueue(/,/^}/p
    /^static NSMutableArray<WarmItem \*> \*g_warm_items;/p
    /^static os_unfair_lock g_warm_lock =/p
    /^static _Atomic int g_warm_ready;/p
' "$work/metal_driver_pr23.m" >> "$work/harness.m"
cat >> "$work/harness.m" <<'OBJC'
enum { FN_BUSY_MAX = 256, FN_OFF_BORDER=1, FN_OFF_POOL_MARK=4, FN_OFF_SPARSE=8, FN_OFF_SB=16 };
static _Atomic int g_spec_own, g_compact_bases, g_compacted, g_compact_bad, g_pre_warm_failed;
static _Atomic int g_gfx_teardown, g_warm_stop, g_warm_compile_only, g_warm_budget_stop, g_warm_capped;
static _Atomic int g_depth_zero, g_arch_cap;
static _Atomic uint32_t g_depth_dev_gen;
static _Atomic uint64_t g_compact_ns, tick;
static int g_fn_nbusy, g_pre_tool;
static NSArray *g_arch_bundles, *g_arch4, *g_arch4p;
static NSString *g_arch_dir;
static id g_comp4;
static unsigned mode, used, probes, delayed;
static id named, fallback;
static uint64_t bp_now(void) { return atomic_fetch_add(&tick, 37); }
static int warm_budget_exceeded(void) { return g_warm_budget_stop; }
static void front_progress(const char *title, long done, long total) { printf("%s %ld %ld\n", title ?: "-", done, total); }
static NSString *warm_data_path(void) { return [g_arch_dir stringByAppendingPathComponent:@"warm_keys.bin"]; }
static NSString *pso_manifest_seed_path(void) { return g_arch_dir; }
static NSString *pso_manifest_downloaded_path(void) { return (mode & 1) ? g_arch_dir : warm_data_path(); }
static NSString *pso_user_path(void) { return (mode & 2) ? warm_data_path() : nil; }
@interface Probe : NSObject @end
@implementation Probe
- (id)newComputePipelineStateWithDescriptor:(id)d error:(NSError **)e { probes++; return mode & 4 ? nil : [NSObject new]; }
- (id)newRenderPipelineStateWithDescriptor:(id)d error:(NSError **)e { probes++; return mode & 8 ? nil : [NSObject new]; }
@end
static int arch_compact_takes(id a) { return mode & 16; }
static void arch_used(id a) { used++; }
static id arch_index_find_ex(id d, uint64_t *a, uint64_t *b) {
    *a = mode & 32 ? 0 : mode + 1; *b = mode + 3;
    return (mode & 64) || d == fallback ? named : nil;
}
static uint64_t arch_key(id d) { return mode & 8 ? 0 : mode + 2; }
static id mtl4_desc_sparse_off_false(id d) { return mode & 1 ? fallback : nil; }
static int arch_prep_desc(id d, id __strong *keep) { keep[2] = d; return mode % 7 != 0; }
static void arch_compat_mark_ok(ArchCompat *c) { c->state = 1; }
static id bundle_compute_unindexed(id d) { return mode & 2 ? @1 : nil; }
static id arch_lookup(id d, int plain, int *from_run) { *from_run = !!(mode & 32); return mode % 3 == plain ? @1 : nil; }
static int fn_ids(id d, uint64_t *keys) { keys[0] = mode + 1; return 1; }
static int fn_busy(const uint64_t *keys, int n) { return delayed != 0 && keys[0] == mode + 1; }
static int fn_wait_ms(void) { return 11; }
static id arch_capture_sparse_try(id d, NSError **e, int vd, int *cap, int wait, int *busy, id *fb) {
    if (busy && delayed) { *busy = 1; return nil; }
    assert(wait == (busy ? 0 : 11));
    *cap = !!((mode + vd) & 2);
    return mode % 7 ? @1 : nil;
}
static id arch_capture_cs_sparse_try(id d, NSError **e, int *cap, int wait, int *busy, id *fb) {
    return arch_capture_sparse_try(d, e, 0, cap, wait, busy, fb);
}
OBJC
cat >> "$work/harness.m" <<'OBJC'
static NvShader *warm_shader_z(NSString *key, int stage, int zero, uint32_t gen) {
    if (!(mode % 17)) return nil;
    NvShader *s = [NvShader new]; s->stage = stage;
    strlcpy(s->key, key.UTF8String, sizeof s->key);
    s->mesh_kind = stage == 4 ? 2 : stage == 3;
    s->mesh_notask = (mode & 8) != 0; s->rf.reads_prim_id = mode & 1;
    s->fn = (id)key;
    return s;
}
static NSString *shcache_key(NSString *k, int stage, int zero) { return k; }
static int sb_checked_need(NvShader *a, NvShader *b) { return mode & 64; }
static int fn_has_pool_mark(id f) { return mode & 4; }
static int pool_mark_skip_mode(void) { return mode & 8; }
static MTL4FunctionDescriptor *fn4_of_b(id f, uint64_t off) { return mode & 16 ? [MTL4LibraryFunctionDescriptor new] : nil; }
static int fd_host_fc(id d) { return 0; }
static id cps_new_b_a(id f, int off, NSError **e, int *arch) { *arch = mode & 1; return mode % 13 ? @1 : nil; }
static int sw_on(int mode) { return mode != 0; }
static int sb_fits_mode(void) { return mode & 4; }
static int sb_fits_elig3(NvShader *a, NvShader *b, NvShader *c) { return mode & 16; }
static int pso_key_keeps_src1_mrt(const pso_key *k, NvShader *s) { return mode & 4; }
static void pso_key_drop_mrt_for_dual(pso_key *k) { k->cfmt[1] = 0; }
static MTLRenderPipelineDescriptor *pso_desc(const pso_key *k, NvShader *v, NvShader *f, id fn, int m) {
    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
    if (mode % 7 == 2) d.label = PSO_FACE;
    if (mode % 7 == 3) d.label = PSO_WHOLE;
    d.rasterizationEnabled = mode % 11 != 3;
    return d;
}
static int pso_desc_formats_valid(id d, int *slot, uint32_t *fmt) { return mode % 19 != 0; }
static uint64_t pso_off(const pso_key *k, NvShader *fs, int m) { return k->sb_checked + m; }
static id mtk_nop_fragment(void) { return @1; }
static MTL4MeshRenderPipelineDescriptor *mtk_desc4(id d, id t, id m, id f, uint64_t off) {
    return mode % 5 ? [MTL4MeshRenderPipelineDescriptor new] : nil;
}
static id mtk_build(const pso_key *k, id t, id m, id f, NSError **e, int *a) { *a = mode & 1; return mode % 5 ? @1 : nil; }
static int pso_cls_cfmt(const uint32_t *fmt, NvShader *f, uint32_t *cls) { return mode & 2; }
static id bf_fn(id f, const int *fx, uint8_t mask, const uint8_t *map) { return mode % 5 ? @1 : nil; }
static int pull_conversion(NvShader *v, const pso_key *k) { return mode & 1; }
static MTLRenderPipelineDescriptor *pso_desc_pull(const pso_key *k, NvShader *v, NvShader *f) {
    return mode % 13 ? pso_desc(k, v, f, nil, 0) : nil;
}
static int pso_desc_has_src1_mrt(id d) { return mode & 2; }
static int pso_whole_direct(id d) { return mode & 1; }
static MTL4RenderPipelineDescriptor *pso_desc4(id d, int unspec, uint64_t off) {
    if (!(mode % 5)) return nil;
    MTL4RenderPipelineDescriptor *m = [MTL4RenderPipelineDescriptor new];
    if (mode & 2) {
        m.vertexDescriptor = [MTLVertexDescriptor vertexDescriptor];
        m.vertexDescriptor.attributes[mode % 31].format = MTLVertexFormatFloat;
    }
    return m;
}
static id pso_build_ex_a(id d, uint64_t off, NSError **e, int c, int *a) { *a = mode & 1; return mode % 7 ? @1 : nil; }
#import <CommonCrypto/CommonDigest.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#define DMSH_CHAIN "test-chain"
static int g_live_shaders;
static id<MTLDevice> g_dev;
static NSString *g_msl_dir, *g_shmap_path;
static NSDictionary *g_shmap;
@interface MslSibLib : NSObject { @public NSString *msl_dir; } @end
@implementation MslSibLib @end
static NSArray<MslSibLib *> *g_sib_libs;
static void live_configure(void) { g_live_shaders = mode % 31 == 3; }
static int rop_f16_need(void) { return mode & 2; }
static int mwa_on(void) { return mode & 1; }
static int hybrid_on(void) { return mode % 5; }
static int bc_sw_mode(void) { return mode % 4; }
static int pso_whole_on(void) { return mode & 32; }
static NSString *arch_os_build(void) { return @"test-build"; }
static const void *host_msl_bytes(const char *name, size_t *n) { *n = mode % 11; return "binary\0test"; }
#include "entries.h"

static void data_dump(NSData *data) {
    if (data) fwrite(data.bytes, 1, data.length, stdout);
    printf("|%lu|", (unsigned long)data.length);
}
static void fingerprints(unsigned i) {
    MslSibLib *s = [MslSibLib new];
    s->msl_dir = [g_arch_dir stringByAppendingPathComponent:@"packed"];
    g_sib_libs = i % 3 ? @[s] : nil;
    NSArray *dirs = @[@"loose", @"packed", @"empty", @"sparse", @"loose"];
    g_msl_dir = [g_arch_dir stringByAppendingPathComponent:dirs[i % dirs.count]];
    g_shmap = i & 4 ? @{@"zzz":@"three", @"aaa":@"one", @"Ω":@"two"} : nil;
    g_shmap_path = i & 1 ? [g_arch_dir stringByAppendingPathComponent:@"map"] : nil;
    g_depth_zero = i & 8;
    uint8_t env[32] = {0}, out[32];
    printf("env %d ", warm_keys_env_hash(env));
    NSData *hash = [NSData dataWithBytes:env length:sizeof env];
    data_dump(hash);
    warm_keys_rec_hash(out, env, i % 2 ? @[hash, hash] : nil);
    data_dump([NSData dataWithBytes:out length:sizeof out]);
}
static void cache(unsigned i) {
    nvn_hm_clear(&g_arch_ix, NULL); nvn_hm_clear(&g_arch_ix3, NULL);
    nvn_hm_clear(&g_warm_seen, NULL);
    warm_rec_begin();
    for (unsigned j = 0; j < i % 67; ++j) {
        uint64_t k = j % 13 + 1;
        printf("%d", warm_claim_key(j % 7 ? k : 0));
        warm_rec_note_key(j % 2 ? k : 0, k + 100);
        if (i % 7 || j < 3) nvn_hm_put(&g_arch_ix3, &(uint64_t){k + 100}, (__bridge void *)named);
        if (j % 5 == 1) warm_rec_note_non_arch_line(@"R\tx\n", 1);
        if (j % 3 == 1) warm_rec_note_non_arch_line(@"C\ty0\n", 2);
    }
    if (!(i % 9)) warm_rec_note_key(0, 0);
    if (!(i % 23)) warm_rec_note_non_arch_line(nil, 1);
    if (!(i % 53)) for (int j = 0; j < 4098; ++j) warm_rec_note_non_arch_line(@"C\ts\n", 2);
    uint32_t bad, lost, lines, r, c;
    NSData *text = nil;
    NSData *keys = warm_rec_finish(&bad, &lost, &text, &lines, &r, &c);
    printf("record %u %u %u %u %u\n", bad, lost, lines, r, c);
    WarmKeyRec *rec = [WarmKeyRec new];
    rec->lines = i; rec->rps = r; rec->cps = c; rec->mps = i + 2;
    rec->skip_fz = i % 4; rec->skip_stale = i & 1; rec->arch_hits = i / 2;
    memset(rec->env_hash, i, 32); memset(rec->file_hash, 255 - i, 32);
    rec->keys = keys; rec->n_keys = (uint32_t)keys.length / 16; rec->non_arch_text = text;
    NSMutableArray *records = [NSMutableArray array];
    for (unsigned j = 0; j <= i % 19; ++j) [records addObject:rec];
    warm_keys_save(records);
    NSMutableData *disk = [NSMutableData dataWithContentsOfFile:warm_keys_path()];
    data_dump(disk);
    NSArray<WarmKeyRec *> *loaded = warm_keys_load();
    assert(loaded.count == MIN(records.count, 16u));
    WarmKeyRec *one = loaded[0];
    assert(one->rps == r && one->cps == c && one->lines == i && one->mps == i + 2);
    printf("verified %d %u\n", warm_keys_verify_hit(one), used);
    if (i % 3 == 0) disk.length = disk.length - 1 - i % 99;
    else ((uint8_t *)disk.mutableBytes)[i % 112] ^= 0x81;
    [disk writeToFile:warm_keys_path() atomically:NO];
    printf("damaged %lu\n", (unsigned long)warm_keys_load().count);
}
OBJC
cat >> "$work/harness.m" <<'OBJC'
static void exercise_tasks(unsigned i) {
    g_warm_items = [NSMutableArray array];
    g_warm_compile_only = (i / 2) % 2; g_pre_tool = i % 7 == 1;
    g_comp4 = i % 11 ? @1 : nil; g_arch_cap = i % 13 != 1;
    g_warm_budget_stop = i % 23 == 1;
    nvn_hm_clear(&g_warm_seen, NULL);
    warm_rec_begin();
    for (int k = 1; k <= 3; ++k) {
        WarmTask *t = [WarmTask new];
        t->key = @"compute"; t->kind = k;
        t->vkey = @"vertex"; t->fkey = i % 3 ? @"fragment" : @"";
        if (k == 3 && !(i & 8)) t->tkey = @"task";
        t->rs = [NSMutableArray array];
        for (int j = 0; j < 4; ++j) {
            pso_skey row = {0};
            row.vs_stage = k == 3 ? 4 : 0; row.fs_stage = 1;
            row.merged = j == 2; row.fz = j == 3; row.fz_desc.kind = 1;
            row.k.cfmt[0] = 80; row.k.cfmt[1] = 10;
            [t->rs addObject:[NSData dataWithBytes:&row length:sizeof row]];
        }
        warm_task(t);
    }
    for (WarmItem *item in g_warm_items)
        printf("item %d %d %d %d %u %u\n", item->kind, item->archived, item->pull, item->off, item->pso.sb_checked, item->pso.cfmt[1]);
    NSData *text = nil;
    data_dump(warm_rec_finish(NULL, NULL, &text, NULL, NULL, NULL)); data_dump(text);
    g_warm_budget_stop = 0;
    if (!(i % 16)) {
        g_gfx_teardown = i % 32 == 0;
        NSMutableArray *tasks = [NSMutableArray array];
        for (unsigned k = 0; k <= i % 31; ++k) {
            WarmTask *t = [WarmTask new];
            t->kind = 2; t->key = @"test"; [tasks addObject:t];
        }
        warm_prog_t prog;
        warm_prog_begin(&prog, tasks.count);
        warm_prepare_run(tasks, &prog);
        warm_prog_end(&prog, i % 3);
        g_gfx_teardown = 0;
    }
}
static void capture(unsigned i) {
    delayed = 1;
    for (int k = 1; k <= 3; ++k) {
        warm_compile_capture_ex(k, fallback, i & 1, i & 2, @"mesh", 1, (i + k) & 1);
    }
    assert(g_warm_later.count == 3 && !feo_warm_deferred(0));
    delayed = 0; g_fn_nbusy = FN_BUSY_MAX;
    assert(!feo_warm_deferred(0));
    g_fn_nbusy = 0;
    while (feo_warm_deferred(1)) {}
    warm_compile_capture((i % 3) + 1, fallback, 0, i & 1, nil, 0);
    printf("counts %ld %llu %llu %llu %llu %llu %llu %d %d %d %d %u %llu %llu %llu %llu %llu\n",
        (long)g_warm_done, (uint64_t)g_warm_rps, (uint64_t)g_warm_cps, (uint64_t)g_warm_mps, (uint64_t)g_warm_compiled,
        (uint64_t)g_warm_arch_hits, (uint64_t)g_warm_skip_fz, (int)g_compacted, (int)g_compact_bases,
        (int)g_compact_bad, (int)g_pre_warm_failed, (unsigned)g_warm_rec_uncaptured, (uint64_t)g_compact_ns,
        (uint64_t)g_pb_base_ns, (uint64_t)g_cps_build_ns, (uint64_t)g_mtk_built, (uint64_t)g_mtk_dev);
}
OBJC
cat >> "$work/harness.m" <<'OBJC'
void check_round(unsigned i, const char *folder) {
    @autoreleasepool {
        mode = i; used = probes = 0;
        g_arch_dir = @(folder); g_compact_enabled = i & 2;
        named = [Probe new]; fallback = [MTL4RenderPipelineDescriptor new];
        ArchCompat *compat = [ArchCompat new];
        compat->state = i % 3 == 0;
        objc_setAssociatedObject(named, &g_arch_compat_tag, compat, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        g_arch4 = i & 4 ? @[named] : nil;
        g_arch4p = i & 8 ? @[named] : nil;
        g_arch_bundles = i & 2 ? @[named] : nil;
        fingerprints(i);
        cache(i);
        for (int kind = 0; kind < 2; ++kind) {
            id desc = kind ? (id)[MTL4ComputePipelineDescriptor new] : (id)[MTL4RenderPipelineDescriptor new];
            int compact = 99; uint64_t k2 = 0, k3 = 0;
            MTL4PipelineDescriptor *fb = nil;
            int hit = arch_index_has_sparse_ex(desc, i & 1, &compact, &k2, &k3, &fb);
            printf("lookup %d %d %llu %llu %d %u %u %d\n", hit, compact, k2, k3, fb == fallback, probes, used, (int)compat->state);
        }
        int skipped = -1;
        NSArray *lists = warm_paths(i % 11 == 0 ? "off" : i % 5 == 1 ? "explicit" : NULL);
        NSArray *filtered = warm_filter_paths(lists, pso_user_path(), i & 4, &skipped);
        printf("lists %lu %lu %d %d\n", (unsigned long)lists.count, (unsigned long)filtered.count, lists == filtered, skipped);
        exercise_tasks(i);
        capture(i);
    }
}
OBJC
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for adapter in metal_driver_pr23 metal_driver; do
    awk '
        /^(static|extern) NSArray<NSString \*> \*warm_filter_paths\(/ {emit=1}
        /^\/\/ Release unspecialized base pipelines/ {emit=0}
        /^static nvn_hmap g_warm_seen =/ {emit=1}
        /^static void warm_load_begin\(/ {emit=0}
        /^\/\/ Compile-only prewarm captures / {emit=1}
        /^static void warm_finish\(/ {emit=0}
        /^(static|extern) int prepare_workers\(/ {emit=1}
        /^static void warm_prepare\(/ {emit=0}
        /^static NSArray<NSString \*> \*warm_paths\(|^extern NSArray \*feo_warm_paths\(/ {emit=1}
        /^\/\/ The prewarm lists. pipelines,/ {emit=0}
        emit {print}
    ' "$work/$adapter.m" > "$work/entries.h"
    "$cc" -Wno-deprecated-declarations -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-parameter -Wno-unused-variable \
        -mcpu="$cpu" -O2 -fobjc-arc $san -I"$nvn" -I"$nvn/include" -c "$work/harness.m" -o "$work/$adapter.o"
    rustc "$@" --edition 2024 --cfg feo_host_msl --cfg "$adapter" -O -Dwarnings -Cpanic=abort \
        -Ctarget-cpu="$cpu" -Clink-arg="$work/$adapter.o" -lobjc -lframework=Metal -lframework=Foundation \
        native/checks/metal_m4_warmup.rs -o "$work/$adapter"
    DM_PSO_PREPARE_THREADS=3 "$work/$adapter" "$work" > "$work/$adapter.out"
done
nm -uj "$work/metal_driver.o" > "$work/imports"
for name in feo_warm_launch feo_warm_rec_begin feo_warm_index feo_warm_capture feo_warm_defer_run feo_warm_keys_load feo_warm_task; do
    grep -qx "_$name" "$work/imports"
done
cmp "$work/metal_driver_pr23.out" "$work/metal_driver.out"
echo 'Metal warmup matched 256 varied archive, capture, scheduling, cache and shader-task rounds'
