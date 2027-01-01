#!/bin/sh
# Compare publication of Metal image buffers against the renderer immediately
# before this adapter. Reuse the registration histories and CPU ARC objects
# from the pinned image-table comparison. No device or game is required.
set -eu
case ${1:-} in
    "") device=no ;;
    --device) device=yes ;;
    *) echo "usage: $0 [--device]" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m5-image.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
for side in reference port; do
    tree="$work/$side"
    mkdir -p "$tree/dm/gfx/nvn"
    cp "$nvn/nvn_mtl.m" "$tree/dm/gfx/nvn/"
    driver=metal_driver
    if [ "$side" = reference ]; then driver=metal_driver_pr23; fi
    for part in formats metal_ops "$driver"; do "$install" adapt "$part" "$tree"; done
done
reference="$work/reference/dm/gfx/nvn/nvn_mtl.m"
port="$work/port/dm/gfx/nvn/nvn_mtl.m"
awk '
    /^enum \{ REG_LOG =/ { emit=1 }
    /^static int reg_read\(/ { end=1 }
    /^typedef struct \{ int ok, view_pkg;/ { emit=1; end=2 }
    /^enum \{ POOL_IDS_MAX =/ { print; getline; print }
    /^static void ids_push\(/ { emit=1 }
    /^static void ids_keep\(/ { end=1 }
    /^static (MTLTextureType ttype|int mtl_pf_dpf|size_t mtl_pf_bytes|MTLPixelFormat img_atomic_pf|MTLTextureUsage tbuf_usage|inline int pool_table_len)\(.*\) \{/ { emit=1; end=1 }
    /^static int (fmt_compressed|fmt_depth|pool_lk|pool_bridge_pair)\(.*\) \{/ { print }
    emit { print }
    end==1 && /^}/ || end==2 && /} treg_t;/ { emit=0; end=0 }
' "$nvn/nvn_mtl.m" > "$work/shared.h"

# Keep identical inputs to the buffer transaction on both sides. The
# shader-preparation fixture records its own generation changes before each
# allocation. The two allocation paths use the same simulated Metal objects.
awk '
    /^#define IMG_POOLS / { emit=1 }
    /^static int img_pool_elem\(/ { emit=0 }
    /} image_owner;$/ { emit=1 }
    /^\/\/ Resolve shader image writes before/ { emit=0 }
    /^static int bcp_img_pool_match\(/ { emit=1 }
    /^static uint64_t image_prepare_one\(/ { emit=0 }
    /^\/\/ Cache of prepared bindless image pool/ { emit=1 }
    /^static void iprep_collect_comp_fams\(/ { emit=0 }
    /^static int \*g_img_prep_ids;/ { emit=1 }
    /^static void image_prepare\(__unsafe_unretained/ { exit }
    emit { print }
' "$reference" > "$work/reference.h"

# Give the fixture's function-like macros callable addresses. Use a real
# descriptor pointer and atomic capacity as in the production registry.
sed -e 's/static treg_t g_treg\[ROWS\];/static treg_t rows_storage[ROWS], *g_treg = rows_storage;/' \
    -e 's/, g_tpool_n, g_ntreg/, g_ntreg/' \
    -e 's/^static int g_pool_walk/static _Atomic int g_tpool_n;\nstatic int g_pool_walk/' \
    -e 's/^void dm_log.*/void dm_log(const char *fmt, ...) { if (strstr(fmt, "[RED]")) emit(0xf000); }/' \
    -e 's/^#define RED_ONCE.*/static _Atomic int g_red_once[210];\n#define RED_ONCE(k, ...) do { if (!g_red_once[k]++) emit(0xf000); } while (0)/' \
    native/checks/metal_late_image.m > "$work/trace.m"
cat > "$work/operations.h" <<'C'
uint64_t (nvn_sparse_shadow_gen)(void) { return nvn_sparse_shadow_gen(); }
uint64_t (nvn_dirty_sparse_log_now)(void) { return nvn_dirty_sparse_log_now(); }
uint64_t (nvn_dirty_now)(void) { return nvn_dirty_now(); }
uint64_t (nvn_sparse_gen)(void) { return nvn_sparse_gen(); }
uint64_t (nvn_dirty_sparse_writes)(void) { return nvn_dirty_sparse_writes(); }
int feo_pool_len(int n, int cap) { return pool_table_len(n, cap); }
static uint64_t (img_seen_gpu)(void) { return img_seen_gpu(); }
static void (tex_wf_note_rw_img)(void) { tex_wf_note_rw_img(); }
static id<MTLTexture> (dummy_img_atomic)(int t, int p, int w) { return dummy_img_atomic(t, p, w); }
#define feo_m5_image_element img_pool_elem
C
sed -n '/^static uint64_t m5_image_log_position(/,/^#define img_pool_gpu /p' "$port" >> "$work/operations.h"
grep -q '^#define img_pool_gpu feo_m5_image_gpu' "$work/operations.h"
awk '
    /^static size_t img_pool_table_bytes\(/ {
        print "extern size_t feo_m5_image_bytes(void);"
        print "#define img_pool_table_bytes feo_m5_image_bytes"
        skip=1
    }
    /} image_owner;$/ { print "#include \"operations.h\""; skip=2 }
    /^static int bcp_img_pool_match\(/ { skip=0 }
    !skip { print }
    skip==1 && /^}/ { skip=0 }
' "$work/reference.h" > "$work/port.h"

set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    cp "$work/$side.h" "$work/image.h"
    "$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable -fobjc-arc \
        -I"$work" -I"$nvn" -I"$nvn/include" -c "$work/trace.m" -o "$work/$side.o"
    if [ "$side" = port ]; then
        nm -uj "$work/port.o" | grep -qx '_feo_m5_image_gpu'
    fi
    sed "s@../metal_late_image.rs@$PWD/native/metal_late_image.rs@" native/checks/metal_late_image.rs > "$work/$side.rs"
    if [ "$side" = port ]; then
        printf '#[path="%s/native/metal_m5_image.rs"] mod images;\n' "$PWD" >> "$work/$side.rs"
    fi
    rustc "$@" --cfg image_port --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation "$work/$side.rs" -o "$work/$side.bin"
    "$work/$side.bin" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal image buffer publication matched 256 histories and 6,144 walks'

# The remaining probes use CPU texture objects with real Objective-C method
# dispatch. Extract view selection, atomic validation and program scanning
# from the pin without the registration and shader loading machinery.
cat "$work/trace.m" > "$work/views.m"
cat >> "$work/views.m" <<'C'
#undef pf_atomic
static int (dev_atomic64)(void) { return ounce; }
#define DMY_NT 10
static uint64_t g_dummy_img_rid[DMY_NT][4];
@interface HistoryHeap : NSObject
@property NSUInteger type;
@end
@implementation HistoryHeap
@end
@interface HistoryTexture : NSObject
@property NSUInteger usage, textureType, pixelFormat, sampleCount, mipmapLevelCount;
@property (strong) HistoryHeap *heap;
@property (strong) HistoryTexture *parentTexture;
@end
@implementation HistoryTexture
@end
static HistoryTexture *input, *backing, *other;
static id<MTLTexture> g_fb_pool_root, g_fb_pool_snapshot;
static uint64_t g_fb_pool_dw_seq;
static int fit;
void *image_inputs(uint8_t tt, uint32_t pf, uint32_t parent_pf, uint32_t bits) {
    if (!input) { input = [HistoryTexture new]; backing = [HistoryTexture new]; }
    if (!other) { other = [HistoryTexture new]; other.heap = [HistoryHeap new]; }
    other.heap.type = (bits >> 9) & 1;
    backing.heap = (bits & 1024) ? other.heap : nil;
    input.heap = (bits & 2048) ? other.heap : nil;
    input.mipmapLevelCount = (bits & 4096) ? 1 : 3;
    g_fb_pool_root = (id<MTLTexture>)(bits & 8192 ? other : backing);
    g_fb_pool_snapshot = bits & 16384 ? (id<MTLTexture>)input : nil;
    ounce = bits & 1;
    fit = bits & 2;
    input.pixelFormat = pf;
    input.textureType = tt;
    input.sampleCount = bits & 4 ? 1 : 4;
    input.usage = bits & 8 ? 3 : 1;
    backing.pixelFormat = parent_pf;
    backing.usage = bits & 16 ? 3 : 1;
    input.parentTexture = bits & 32 ? backing : nil;
    g_ntreg = 1;
    g_treg[0].view = bits & 64 ? (__bridge void *)input : NULL;
    g_treg[0].view_sw = (bits >> 7) & 3;
    g_red_once[32] = 1;
    for (int i = 0; i < 10; i++) for (int j = 0; j < 4; j++) g_dummy_img_rid[i][j] = 500 + i * 4 + j;
    return (__bridge void *)input;
}
static uint64_t tex_fast_rid_meta(int tid, void **t, uint8_t *tt, uint32_t *pf) {
    *t = (__bridge void *)input; *tt = input.textureType; *pf = input.pixelFormat; return 123;
}
static id<MTLTexture> img_fit_for(int tid, id<MTLTexture> t, int cls, MTLTextureType tt, int atom, uint64_t *rid) {
    *rid = 456; return fit ? (id<MTLTexture>)backing : nil;
}
typedef struct { NvShader *sh[6]; int8_t c_img; } NvProg;
static unsigned visited;
#define image_prepare_shader(shader, stage) (visited |= 1u << (stage))
C
sed -n '
    /^typedef struct { MTLPixelFormat a, b; } pfv_pair;/,/^static MTLPixelFormat pf_srgb_linear(/p
    /^static MTLPixelFormat pf_srgb_linear(/,/^}/ { /^static MTLPixelFormat pf_srgb_linear(/!p; }
    /^static inline int pf_r32i(/p
    /^static inline int pf_atomic(/p
    /^static int tex_atomic_capable(/p
    /^static inline int nvn2_sw_class_bit(/,/^}/p
    /^static MTLPixelFormat tbuf_view_format(/,/^}/p
    /^static inline int img_needs_class_view_pf(/,/^}/p
    /^static int img_atomic_ok(.*) {/ ,/^}/p
    /^static void \*img_binding_tt(/,/^}/p
    /^static inline void fb_pool_note_depth_write(.*) {/ ,/^}/p
    /^static int fb_image_view(.*) {/ ,/^}/p
    /^static void image_prepare(__unsafe_unretained/,/^}/p
' "$nvn/nvn_mtl.m" | sed -e 's/^static MTLPixelFormat pf_srgb_linear/MTLPixelFormat pf_srgb_linear/' \
    -e 's/^static inline int nvn2_sw_class_bit/int nvn2_sw_class_bit/' \
    -e 's/^static int img_atomic_ok/int img_atomic_ok/' -e 's/^static void \*img_binding_tt/void *img_binding_tt/' \
    -e 's/__unsafe_unretained Nv/Nv/g' > "$work/methods.h"
# The binding calls the atomic validator, whose definition follows it.
echo 'int img_atomic_ok(id<MTLTexture>, const nvn_rbind *);' >> "$work/views.m"
cat "$work/methods.h" >> "$work/views.m"
sed -n '/^typedef struct m5_image_views {/,/^};/p' "$port" >> "$work/views.m"
cat >> "$work/views.m" <<'C'
int image_depth(void **root, void **snapshot) {
    *root = (__bridge void *)g_fb_pool_root; *snapshot = (__bridge void *)g_fb_pool_snapshot;
    g_fb_pool_dw_seq = 0; fb_pool_note_depth_write((id<MTLTexture>)input);
    return g_fb_pool_dw_seq != 0;
}
int image_feedback(const nvn_rbind *b) { return fb_image_view(0, b, (id<MTLTexture>)input); }
int image_writable(MTLPixelFormat pf, int target) { return img_pool_writable_format(pf, target); }
typedef struct { const nvn_rbind *b; int n; } bindings;
unsigned image_active(const bindings *stages, unsigned active, int8_t *cache) {
    NvProg p = {.c_img = *cache}; NvShader shaders[6] = {0};
    for (int i = 0; i < 6; i++) if (stages[i].b) {
        shaders[i].rf.b = (nvn_rbind *)stages[i].b; shaders[i].rf.nb = stages[i].n; p.sh[i] = &shaders[i];
    }
    visited = 0; image_prepare(&p, active); *cache = p.c_img; return visited;
}
C
sed -i.bak 's/^static size_t mtl_pf_bytes/size_t mtl_pf_bytes/' "$work/shared.h"
"$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable -fobjc-arc \
    -I"$work" -I"$nvn" -I"$nvn/include" -c "$work/views.m" -o "$work/views.o"
cat native/metal_m5_image.rs native/checks/metal_m5_image.rs > "$work/test_views.rs"
rustc "$@" --test --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/views.o" -lobjc -lframework=Foundation -lframework=Metal "$work/test_views.rs" -o "$work/test_views"
"$work/test_views" --test-threads=1
if [ "$device" = yes ]; then
    "$work/test_views" --ignored --test-threads=1
fi
