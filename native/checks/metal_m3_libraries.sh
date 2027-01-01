#!/bin/sh
# The original index check still covers the compact-table parser. Replay its
# real Foundation and synthetic bank workloads through the full library port.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m3_libraries.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr25; do
    "$install" adapt "$part" "$work"
done
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -fobjc-arc -O2 -I"$work" -I"$nvn" "$@"
}
extract_index() {
    awk '
        /^#define C1_BANK_SIZE/ { emit = 1 }
        /^static NSDictionary.*g_cb_ext;/ { next }
        /^static os_unfair_lock g_c1_lock/ { print; emit = 0 }
        /^static NSMutableDictionary.*\*g_shmap;/ { emit = 1 }
        /^@interface MslSibLib/ { emit = 0 }
        /^static NSMutableDictionary.*\*g_shlib;/ { emit = 1 }
        /^static NSString \*msl_dir_at\(/ { emit = 0 }
        /^static NSUInteger shmap_parse_bytes\(/ { emit = 1 }
        /^static void shmap_load_tables\(/ { emit = 0 }
        /^static id<MTLBuffer> c1_bank\(|^\/\/ Shader constant bank entries/ { emit = 1 }
        /^static NSMutableArray<WarmItem/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/entries.h"
}
link_port() {
    rustc "$@" --edition 2024 --cfg feo_host_msl -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/fixture.o" -lobjc -lframework=Foundation - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_library.rs"] mod metal_library;
#[path="$PWD/native/metal_shader_map.rs"] mod metal_shader_map;
#[path="$PWD/native/metal_m3_libraries.rs"] mod metal_m3_libraries;
RS
}
compare() {
    for side in reference port; do
        "$work/$side" > "$work/$side.out"
    done
    cmp "$work/reference.out" "$work/port.out"
}
extract_index "$nvn"
compile $san native/checks/metal_shader_map.m -framework Foundation -o "$work/reference"
extract_index "$stage"
compile -c native/checks/metal_shader_map.m -o "$work/fixture.o"
nm -uj "$work/fixture.o" > "$work/imports"
for name in feo_m3_stage feo_m3_library feo_m3_index feo_m3_constants; do
    grep -qx "_$name" "$work/imports"
done
link_port "$@"
compare
echo 'Metal dictionary fallback, routing and constant materialization matched 256 synthetic library lifetimes'

# Exercise the real slot locks, dispatch_data destructors, Foundation
# lookups, fallback order and labels without creating an MTLDevice. The
# probe retains exactly the input a device would receive through teardown.
extract_loader() {
    awk '
        /^static _Atomic uint64_t g_lib_data_n,/ { print }
        /^static NSMutableDictionary.*\*g_shmap;/ { emit=1 }
        /^#include "nvn_live.inc"/ { emit=0 }
        /^#define MSL_MAX_SIBS/ { emit=1 }
        /^#define g_msl_img_whole_state/ { print; emit=0 }
        /^static int arch_vm_room\(uint64_t \*free, uint64_t \*largest\);/ { emit=1 }
        /^\/\/ Shader mapping table \(output of tools/ { emit=0 }
        /^\/\/ c1_full.tsv .* cb_extent.tsv header match:/ { emit=1 }
        /^static void shmap_read\(void\) \{/ { reading=1 }
        reading && /^}/ { print; reading=0; next }
        /^\/\/ One specialization of a shader/ { emit=0 }
        /^static FILE \*g_pso_record;/ { emit=1 }
        /^\/\/ User manifest: shaders/ { emit=0 }
        /^static char g_lib_tag, g_lib_sha256, g_lib_file;/ { emit=1 }
        /^static id<MTLLibrary> lib_tag_host\(/ { emit=0 }
        /^static id<MTLLibrary> lib_tag_bytes\(|^static _Atomic int g_lib_copy_mode/ { emit=1 }
        /^\/\/ NVN depth mode/ { emit=0 }
        /^static _Atomic int g_depth_zero/ { print }
        /^static _Atomic uint32_t g_depth_dev_gen/ { print }
        /^void mtl_device_reset_depth\(|^extern void feo_m3_depth\(/ { emit=1 }
        /^\/\/ The Metal 4 function descriptor of each function/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/loading.h"
}
cat > "$work/probe.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#import <CommonCrypto/CommonDigest.h>
#import <stdatomic.h>
#import <pthread.h>
#import "msl_image.h"
#import "dmsh_abi.h"
#import "nvn_refl.h"
#import "../../host/programs_tsv.h"
#import <mach-o/dyld.h>
#import <libgen.h>
#define DMSH_CHAIN "synthetic"
#define DM_GAME_ID "sample"
#define DM_GAME_PROGRAM_ID 0
#define MDIE(...) abort()
typedef struct { const char *id; } dm_game_t;
static int dm_game_program_count(void) { return 1; }
static const dm_game_t *dm_game_by_program(int index) { return NULL; }
static int msl_trailer_log_missing(void) { return 0; }
static int g_c1_full_valid;
static NSMutableSet *g_c1_full;
static NSDictionary *g_cb_ext;

@interface ProbeLibrary : NSObject
@property(copy) NSString *label;
@property(strong) NSData *payload;
@end
@implementation ProbeLibrary @end
@interface Probe : NSObject @end
@implementation Probe
- (id<MTLLibrary>)library:(NSData *)bytes {
    ProbeLibrary *library = [ProbeLibrary new];
    library.payload = bytes;
    return (id)library;
}
- (id<MTLLibrary>)newLibraryWithData:(dispatch_data_t)d error:(NSError **)err {
    return [self library:(NSData *)d];
}
- (id<MTLLibrary>)newLibraryWithSource:(NSString *)s options:(MTLCompileOptions *)opts error:(NSError **)err {
    return [self library:[s dataUsingEncoding:NSUTF8StringEncoding]];
}
@end
static Probe *g_dev;
static NSString *live;
static int run;
static void dm_log(const char *fmt, ...) {
    if (strstr(fmt, "depth mode")) {
        va_list args; va_start(args, fmt); vprintf(fmt, args); va_end(args);
        putchar('\n');
    }
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
static void plain_compile_begin(void) {}
static id compile_done(id lib, NSError *error, NSError **out) { return lib; }
static int arch_vm_room(uint64_t *free, uint64_t *largest) {
    *free = *largest = (run % 5 == 1 ? 2ULL : 3ULL) << 30;
    return run % 7 != 1;
}
static NSData *msl_trailer_data(NSString *path) {
    return [path hasSuffix:@"trailer.metallib"] ? [NSData dataWithContentsOfFile:live] : nil;
}
static int msl_trailer_lib_map(NSString *path, msl_map *out, int *in_trailer) {
    *in_trailer = [path hasSuffix:@"trailer.metallib"];
    if (!*in_trailer) return 0;
    int fd = open(live.fileSystemRepresentation, O_RDONLY);
    assert(fd >= 0);
    size_t size = (size_t)lseek(fd, 0, SEEK_END);
    void *p = mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
    assert(p != MAP_FAILED);
    close(fd);
    *out = (msl_map){p, size, p, size};
    return 1;
}
static NSString *live_artifact(NSString *file) {
    return [file isEqual:@"live.metallib"] ? live : [file isEqual:@"source.metallib"] ?
        [live.stringByDeletingLastPathComponent stringByAppendingPathComponent:file] : nil;
}
#include "loading.h"

void probe(const char *root, int iteration) {
    @autoreleasepool {
        run = iteration;
        NSString *dir = @(root);
        NvShader *shader = [NvShader new];
        assert(shader->rf.b && shader->rf.bf && shader->rf.gptr);
        assert(shader->rf.b_cap == NVN_REFL_MAXB && shader->rf.gptr_cap == DMSH_GPTR_MAX);
        assert(shader->rf.bf_owned && shader->rf.bf->uv_attr[run % 32] == -1 &&
               shader->rf.bf->uv_aff_attr[run % 32] == -1);
        shader->rf.nb = run;
        for (int i = 0; i < run; i++) {
            shader->rf.b[i].aid = (uint16_t)(i * 3127 + run * 19);
            shader->rf.b[i].n = run % 8 ? (uint16_t)(run * 1007 - i) : 0;
        }
        printf("%lu %lu\n", shader_arg_len(shader), shader_arg_len([[NvShader alloc] initCompact]));
        atomic_store(&g_vs_loaded, run);
        mtl_set_depth_zero(run % 2);
        if (run % 3 == 1) mtl_device_reset_depth();
        printf("%d %d %u\n", atomic_load(&g_depth_zero), atomic_load(&g_vs_loaded), atomic_load(&g_depth_dev_gen));
        if (run % 3 == 0) unsetenv("DM_PSO_RECORD");
        else setenv("DM_PSO_RECORD", run % 3 == 1 ? "" : [dir stringByAppendingPathComponent:@"record"].fileSystemRepresentation, 1);
        pso_record("row-%d\n", run);
        assert((pso_record_file() != NULL) == (run % 3 == 2));
        if (g_pso_record) fclose(g_pso_record);
        g_pso_record = NULL; g_pso_record_checked = 0;
        live = [dir stringByAppendingPathComponent:@"live-data"];
        g_dev = [Probe new];
        g_msl_dir = [dir stringByAppendingPathComponent:@"primary"];
        MslSibLib *sib = [MslSibLib new];
        sib->msl_dir = [dir stringByAppendingPathComponent:@"보조"];
        sib->slot_idx = 1;
        g_sib_libs = [NSMutableArray arrayWithObject:sib];
        atomic_store(&g_lib_copy_mode, -1);
        if (run % 4) setenv("DM_MSL_LIB_COPY", run % 4 == 1 ? "0" : run % 4 == 2 ? "1" : "other", 1);
        else unsetenv("DM_MSL_LIB_COPY");
        romfs_img *img = NULL;
        assert(msl_image_file([g_msl_dir stringByAppendingPathComponent:@"shader.metallib"], &img) && img);
        NSMutableArray<ProbeLibrary *> *keep = [NSMutableArray array];
        for (NSString *rel in @[@"primary/shader.metallib", @"보조/shader.metallib", @"primary/live.metallib",
                                 @"primary/trailer.metallib", @"primary/source.metallib", @"primary2/shader.metallib"]) {
            NSString *path = [dir stringByAppendingPathComponent:rel];
            NSData *raw = msl_data(path);
            NSError *error = nil;
            ProbeLibrary *lib = (id)lib_from_file(path, &error);
            NSString *tag = objc_getAssociatedObject(lib, &g_lib_tag);
            NSString *full = objc_getAssociatedObject(lib, &g_lib_sha256);
            NSString *name = objc_getAssociatedObject(lib, &g_lib_file);
            printf("%d %lu %ld %s %s %s %s\n", run, raw.length, (long)error.code,
                (tag ?: @"-").UTF8String, (full ?: @"-").UTF8String, (name ?: @"-").UTF8String, (lib.label ?: @"-").UTF8String);
            if (raw) assert([raw isEqual:lib.payload]);
            if (lib) [keep addObject:lib];
        }
        assert(keep.count == 5);
        printf("%d %d %d %llu %llu\n", lib_borrow(), atomic_load(&g_msl_slots[0].whole_state),
            atomic_load(&g_msl_slots[1].whole_state), atomic_load(&g_lib_data_n), atomic_load(&g_lib_data_bytes));
        msl_image_reset();
        g_sib_libs = nil;
        setenv("DM_NVN_SHMAP", [dir stringByAppendingPathComponent:@"main.tsv"].fileSystemRepresentation, 1);
        setenv("DM_PROGRAMS", [dir stringByAppendingPathComponent:@"programs.tsv"].fileSystemRepresentation, 1);
        if (run % 11 == 0) { unsetenv("DM_MSL_DIR"); setenv("DM_ROOT", root, 1); }
        else setenv("DM_MSL_DIR", root, 1);
        shmap_read();
        for (MslSibLib *s in g_sib_libs) {
            msl_sib_tables_load(s);
            msl_sib_tables_load(s);
            printf("%d %d %d %lu\n", s->program, s->slot_idx, s->c1_full_valid, s->cb_ext.count);
        }
        printf("%lu %lu %d %lu %lu\n", g_shmap_tbl_n, g_shmap.count, g_c1_full_valid, g_c1_full.count, g_cb_ext.count);
        for (NSString *key in @[@"main", @"other", @"shared", @"derived", @"last"]) {
            printf("%s %d\n", (shmap_stage_only(key) ?: @"-").UTF8String, msl_lib_index(key));
        }
        g_sib_libs = nil; g_shlib = nil; g_up_keys = nil;
        g_shmap = nil; g_shmap_tbl_owner = nil;
        free(g_shmap_tbl); g_shmap_tbl = NULL; g_shmap_tbl_cap = g_shmap_tbl_n = 0;
        free(g_shmap_arena); g_shmap_arena = NULL; g_shmap_arena_len = g_shmap_arena_cap = 0;
        g_c1_full = nil; g_cb_ext = nil; g_c1_full_valid = 0;
        msl_image_reset();
        for (ProbeLibrary *library in keep) printf("%s\n", lib_digest(library.payload.bytes, library.payload.length).UTF8String);
    }
}
OBJC
for side in reference port; do
    if [ "$side" = reference ]; then extract_loader "$nvn"; cfg=feo_reference
    else extract_loader "$stage"; cfg=feo_port
    fi
    compile -Wno-unused-function -Wno-unused-parameter -c "$work/probe.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 --cfg "$cfg" --cfg feo_host_msl -O -Dwarnings -Cpanic=abort \
        -Ctarget-cpu="$cpu" -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation -lframework=Metal \
        native/checks/metal_m3_libraries.rs -o "$work/$side"
    "$work/$side" "$work/$side-data" > "$work/$side.out"
done
nm -uj "$work/port.o" > "$work/imports"
for name in feo_m3_image feo_m3_reset_images feo_m3_data feo_m3_copy_mode feo_m3_load feo_m3_routes_read feo_m3_add_sibling \
            feo_m3_shader_init feo_m3_shader_arguments feo_m3_depth feo_m3_record_file; do
    grep -qx "_$name" "$work/imports"
done
cmp "$work/reference.out" "$work/port.out"
cmp "$work/reference-data/record" "$work/port-data/record"
echo 'Metal shader initialization, depth, recording and file loading matched 256 synthetic sessions'
