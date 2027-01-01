#!/bin/sh
# Compare the actual pin and staged archive code. No Metal device, compiler,
# installed runtime, or user data is needed. Supply a synthetic architecture
# and a fixed VM gap. Stop just before the first GPU open.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/archive_cpu.XXXXXXXX")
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

cat >"$work/test.m" <<'M'
#import <Foundation/Foundation.h>
#include <mach-o/loader.h>
#include <mach-o/fat.h>
#include <libkern/OSByteOrder.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <unistd.h>
#include <os/lock.h>
#include <pthread.h>
#include "nvn_hmap.h"
#include <stdatomic.h>
#import <objc/runtime.h>
@protocol MTL4Archive @end
@class MTL4PipelineDescriptor;
@interface ArchCompat : NSObject { @public _Atomic int state; } @end
@implementation ArchCompat @end
static char g_arch_compat_tag;
static nvn_hmap g_arch_ix, g_arch_ix3;
static int lookups, seq;
static uint64_t arch_key(MTL4PipelineDescriptor *d) { (void)d; lookups++; return seq % 7; }
static uint64_t arch_key3(MTL4PipelineDescriptor *d) { (void)d; lookups++; return seq % 13; }
static id<MTL4Archive> arch_open(NSString *path, NSError **err) {
    NSString *name = path.lastPathComponent;
    if ([name hasPrefix:@"101"]) {
        *err = [NSError errorWithDomain:@"archive" code:3 userInfo:@{NSLocalizedDescriptionKey:@"bad file"}];
        return nil;
    }
    if ([name hasPrefix:@"9"]) return nil;
    return (id<MTL4Archive>)[NSString stringWithFormat:@"opened %@", name];
}
static void probe_batch(NSArray *opened, NSArray *ixs, NSArray *errors) {
    for (NSUInteger j = 0; j < opened.count; j++) {
        id a = opened[j], error = errors[j], ix = ixs[j];
        if ([error isKindOfClass:NSError.class]) error = [error localizedDescription];
        int number = -1;
        if ([ix isKindOfClass:NSArray.class]) { number = [ix[1] intValue]; ix = ix[0]; }
        printf("load %s %s %d %s\n", a == NSNull.null ? "-" : [a UTF8String],
            error == NSNull.null ? "-" : [error UTF8String], number,
            ix == NSNull.null ? "-" : [ix base64EncodedStringWithOptions:0].UTF8String);
    }
}
static int g_pre_tool, g_compact_enabled, permit, g_arch_period_max;
static unsigned char *g_compact_state;
static NSArray *g_compact_files;
static NSString *g_arch_dir;
static int arch_compact_allowed(void) { return permit; }
static NSString *arch_os_build(void) { return @"os\tfixture\n"; }
static uint64_t gap;
static int arch_vm_room(uint64_t *total, uint64_t *largest) { *total = *largest = gap; return 1; }
static void quiet(const char *fmt, ...) { (void)fmt; }
#define MLOG quiet
#include "parts.h"

uint64_t file_test(const char *p, void *out, int hint) {
    @autoreleasepool {
        NSString *path = @(p);
        uint64_t size = arch_file_size(path, out);
        if (hint && size && out) read_ahead(path, *(arch_reads *)out);
        return size;
    }
}

void scenario(const char *root, const char *file, const char *part, const char *list, int i) {
    @autoreleasepool {
        g_arch_dir = @(root);
        NSString *device = [g_arch_dir stringByAppendingPathComponent:@"runs"];
        g_pre_tool = i % 7 == 0;
        gap = (2ULL << 30) + (i % 11) * getpagesize();
        setenv("DM_PSO_BUNDLE", i % 13 == 0 ? "off" : root, 1);
        ArchPlan *p = arch_plan(device);
        printf("%d %s %s %s %s\n", i, p->bundle.lastPathComponent.UTF8String ?: "-",
            [p->parts componentsJoinedByString:@","].UTF8String ?: "-",
            [p->prewarm componentsJoinedByString:@","].UTF8String ?: "-",
            [p->run componentsJoinedByString:@","].UTF8String ?: "-");
        printf("admit %d\n", arch_admit(p, device));
        NSSet *opened = [NSSet setWithObject:[device stringByAppendingPathComponent:@"p31.mtl4a"]];
        adopt(device, opened, i % 2);
        long n = -1, m = -1;
        int ok = arch_part_number(@(part), @"GPU-part-", &n, &m);
        printf("part %d %ld %ld\n", ok, n, m);
        NSString *index = arch_keys_path(@(file));
        int complete = -1, version = -1;
        NSData *data = arch_keys_read_ver(index, &complete, &version);
        printf("index %d %d %d %d %s\n", arch_keys_old(index), complete, version, data != nil,
            [data base64EncodedStringWithOptions:0].UTF8String ?: "-");
        uint64_t ids[128];
        for (unsigned j = 0; j < 128; j++) ids[j] = (i + j * 17) % (1 + i % 89);
        NSData *d = [NSData dataWithBytes:ids length:(i % 129) * 8];
        nvn_hmap map;
        nvn_hm_init(&map, 8);
        id a = [NSObject new], b = [NSObject new];
        NSUInteger first = insert(&map, d, a);
        NSUInteger second = insert(&map, data, b);
        NSUInteger last = update(&map, d, b);
        NSArray *paths = [p->run valueForKey:@"lastPathComponent"];
        NSMutableArray *absolute = [NSMutableArray array];
        for (NSString *n in paths) [absolute addObject:[device stringByAppendingPathComponent:n]];
        batch_parts(absolute);
        batch_pre(device, paths);
        batch_run(device, paths);
        seq = i; lookups = 0;
        nvn_hm_init(&g_arch_ix, 8); nvn_hm_init(&g_arch_ix3, 8);
        ArchCompat *compat = [ArchCompat new];
        atomic_store(&compat->state, i % 3 - 1);
        objc_setAssociatedObject(a, &g_arch_compat_tag, compat, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        uint64_t k2 = 9, k3 = 11, k = i % 11;
        if (i % 8) nvn_hm_put(&g_arch_ix, &k, (__bridge void *)a);
        k = i % 15;
        if (i % 5) nvn_hm_put(&g_arch_ix3, &k, (__bridge void *)b);
        id found = arch_index_find_ex(nil, &k2, &k3);
        printf("lookup %d %llu %llu %d\n", lookups, k2, k3, found == a ? 1 : found == b ? 2 : 0);
        free(g_arch_ix.keys); free(g_arch_ix.vals);
        free(g_arch_ix3.keys); free(g_arch_ix3.vals);
        printf("map %lu %lu %lu", first, second, last);
        for (uint64_t k = 0; k < 90; k++) {
            void *v = nvn_hm_get(&map, &k);
            putchar(!v ? '-' : v == (__bridge void *)a ? 'a' : 'b');
        }
        putchar('\n');
        free(map.keys); free(map.vals);
        printf("write %d\n", arch_keys_write(index, i % 9 ? d : nil, i % 3));
        g_arch_period_max = i % 2 ? 2000 : 64;
        permit = i % 5 != 1;
        NSArray *names = [@(list) componentsSeparatedByString:@","];
        arch_compact_low_drop([NSSet setWithObject:names.lastObject]);
        arch_compact_pick(names);
        printf("compact %d %lu", g_compact_enabled, arch_compact_low_load().count);
        for (NSUInteger j = 0; j < names.count; j++)
            printf(" %d/%d", arch_tier(names[j]), g_compact_state ? g_compact_state[j] : -1);
        putchar('\n');
        free(g_compact_state); g_compact_state = NULL; g_compact_files = nil; g_compact_enabled = 0;
        arch_compat_load();
        printf("compat %lu\n", g_arch_compat_set.count);
        arch_compat_note(@"sample", i);
        arch_compat_save();
    }
}
M
# Include the real bodies inside both test drivers. Expose the prefetch,
# first-wins, replacement and adopted-file loops at their call boundaries.
extract() {
    awk '
        /^typedef uint64_t \(\*feo_arch_key_fn\)|^static id<MTL4Archive> arch_index_find_ex\(/ { emit = 1 }
        /^static id<MTL4Archive> arch_index_find\(/ { emit = 0 }
        /^    (NSMutableArray \*opened = \[NSMutableArray arrayWithCapacity:np\]|feo_arch_batch_t batch = .*FEO_ARCH_PARTS)/ {
            print "static void batch_parts(NSArray<NSString *> *paths) {"
            if ($1 == "NSMutableArray") print "    NSUInteger np = paths.count;"
            emit = reading = 1
        }
        reading && /^    NSMutableArray<id<MTL4Archive>> \*all =/ { print "    probe_batch(opened, ixs, errs); }"; emit = reading = 0 }
        /^static void pso_bundle_open_prewarm\(/ { pre = 1 }
        pre && /^    (NSMutableArray \*opened = |feo_arch_batch_t batch = )/ {
            print "static void batch_pre(NSString *dir, NSArray<NSString *> *names) {"
            if ($1 == "NSMutableArray") print "    NSUInteger nn = names.count;"
            emit = reading = 1
        }
        pre && reading && /^    for \(NSUInteger i = 0; i < nn; i\+\+\) \{$/ { print "    probe_batch(opened, ixs, why); }"; emit = reading = pre = 0 }
        /^            (NSUInteger nn = names.count; NSMutableArray \*opened =|feo_arch_batch_t batch = .*FEO_ARCH_RUN)/ {
            print "static void batch_run(NSString *g_arch_dir, NSArray<NSString *> *names) {"
            emit = reading = 1
        }
        reading && /^            NSMutableArray<id<MTL4Archive>> \*ixf/ { print "    probe_batch(opened, ixs, why); }"; emit = reading = 0 }
        /^enum \{ ARCH_KIND_RENDER|^enum \{ PSO_ARCH_COMPACT/ { print }
        /^static NSString \*arch_keys_path\(|^extern NSString \*arch_keys_path\(/ { emit = 1 }
        /^\/\/ g_arch_ix: DMPSOIX2/ { emit = 0 }
        /^static os_unfair_lock g_arch_compat_lock/ { emit = 1 }
        /^static void arch_compat_attach\(/ { emit = 0 }
        /^static void arch_compat_save\(void\) \{/ { emit = 1 }
        /^\/\/ Direct -\[MTL4Archive new\*/ { emit = 0 }
        /^typedef struct .*uint64_t off\[64\].*} arch_reads;/ { emit = 1 }
        /^static id<MTL4Archive> arch_open\(/ { emit = 0; ahead = 1 }
        ahead && /^    (int fd = open|feo_arch_prefetch)/ { print "static void read_ahead(NSString *path, arch_reads rd) {"; emit = 1 }
        ahead && /^    id<MTL4Archive> a = \[g_dev newArchiveWithURL:/ { print "}"; emit = ahead = 0 }
        /^@interface ArchPlan :/ { emit = 1 }
        /p->dir = @\(e\); p->gpu =/ { print "        p->dir = @(e); p->gpu = @\"GPU\";"; next }
        /^\/\/ Top-level mappings and reservations/ { emit = 0 }
        /^static int arch_admit\(/ { emit = 1 }
        emit && /^    uint64_t free, largest;/ { print "    printf(\"budget %llu %llu %u %u\\n\", bytes, os_skipped_bytes, files, os_skipped);" }
        /^static NSUInteger arch_bundle_index\(/ { emit = 0 }
        /^    nvn_hmap \*dst = ver == 3/ { print "static NSUInteger insert(nvn_hmap *dst, NSData *keys, id a) {"; emit = 1; next }
        /^static void pso_bundle_open\(/ { emit = 0 }
        /^static int arch_tier\(|^typedef struct .*} feo_arch_pick_t;/ { emit = 1 }
        /^static int arch_compact_takes\(/ { emit = 0 }
        /^static void arch_adopt_files\(int prebuilt_only\) \{/ {
            print "static void adopt(NSString *g_arch_dir, NSSet *g_arch_opened, int prebuilt_only) {"
            emit = adopting = 1
            next
        }
        adopting && /if \(!g_arch_dir \|\| !g_comp4/ { next }
        adopting && /^    uint64_t free_va =/ {
            print "    printf(\"adopt %llu %u %s\\n\", bytes, files, [names componentsJoinedByString:@\",\"].UTF8String); }"
            emit = 0
            next
        }
        adopting && /^        (NSData \*keys = ix\[0\]; const uint64_t \*kv|nkeys \+= feo_arch_index)/ {
            print "static NSUInteger update(nvn_hmap *map, NSData *data, id a) { NSArray *ix = @[data]; NSUInteger nkeys = 0;"
            emit = updating = 1
        }
        updating && /^        if \(\[ix\[1\] intValue\]\)/ { print "    return nkeys; }"; exit }
        updating { gsub(/&g_arch_ix/, "map") }
        emit { gsub(/g_dev.architecture.name/, "@\"GPU\""); print }
    ' "$1/nvn_mtl.m" > "$work/parts.h"
}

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
        -I"$nvn" -c "$work/test.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 --cfg "$cfg" --cfg feo_host_msl -Ctarget-cpu="$cpu" \
        -O -Dwarnings -Cpanic=abort -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation \
        native/checks/metal_archive_cpu.rs -o "$work/$side"
done
nm -uj "$work/port.o" > "$work/imports"
for name in arch_file_size arch_keys_read_ver feo_arch_prefetch feo_arch_plan feo_arch_budget feo_arch_pick feo_arch_index feo_arch_find feo_arch_batch; do
    grep -qx "_$name" "$work/imports"
done
for side in reference port; do
    "$work/$side" "$work" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal archive CPU matched 256 sessions with 1280 synthetic containers, index lookups, parallel open callbacks, admission, ordering and compaction'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$work" "$side"
    done
fi
