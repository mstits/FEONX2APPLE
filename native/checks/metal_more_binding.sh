#!/bin/sh
# CPU-only shadow hazards, feedback substitution, sparse aliases and mip ranges.
# The separate metal_m5_buffers comparison covers bitmap and writeback completion.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-more-binding.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cat > "$work/test.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <pthread.h>
#include "nvn_obj.h"
#include "nvn_refl.h"

@interface NvShader : NSObject {
@public nvn_refl rf; uint32_t sb_ro;
}
@end
@implementation NvShader @end
static struct { p_bind_buf ssbo[7][16]; } S;
typedef struct {
    uint64_t addr;
    uint32_t len, gen;
    uint64_t gpu;
    uint8_t *cpu;
    void *buf;
    uint32_t copy_len;
    uint8_t state;
} ubq_slot, sbq_slot;
typedef struct {
    uint64_t done; ubq_slot *slot; uint32_t cap, n, gen;
} mtl_ubq, mtl_sbq;
static mtl_ubq *g_ubq_cur_tab, *g_sbq_cur_tab;
enum { GSR_N = 16384 };
static struct { uint64_t fence, lo, hi; } g_gsr[GSR_N];
static pthread_mutex_t g_gsr_mu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_gsr_n, g_sbq_gpu, g_sbq_used, g_ubs_sub_gpu;
static int g_gml_on, g_sbw_over, g_pend_over;
static _Atomic uint64_t g_fence, g_reg_gen, g_ser_gen;
static uint64_t g_sub_reg_gen, dirty, sparse, epoch, invalidated, calls;
static uint32_t mode;
static int hazard(uint64_t a, uint64_t b, int which) {
    calls = calls * 257 + which + a + b;
    return mode % 8 == which;
}
static int pend_hits(uint64_t a, uint64_t n) { return hazard(a,n,1); }
static int sbw_hits_exact(uint64_t a, uint64_t hi) { return hazard(a,hi,2); }
static int hw_sub_hits(uint64_t a, uint64_t hi) { return hazard(a,hi,3); }
static int ubwp_since(uint64_t a, uint64_t hi, uint64_t done) { return hazard(a,hi+done,4); }
static int ubwp_since_exact(uint64_t a, uint64_t hi, uint64_t done) { return hazard(a,hi+done,5); }
static int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) { *lo=a; *hi=a+256; return 1; }
static uint64_t nvn_sparse_gen(void) { return sparse; }
static uint64_t nvn_dirty_now(void) { return dirty; }
static uint64_t treg_ep(void) { ++calls; return epoch; }
static void args_dirty_all(void) { ++invalidated; }
#include "code.h"

void exercise(void) {
    for (unsigned n=0; n<1024; ++n) @autoreleasepool {
        mode = n * 0x9e3779b9u;
        NvShader *sh = [NvShader new];
        uint64_t addr = 0x100000ull + n * 256;
        ubq_slot slot = {.addr=addr, .len=128, .gen=13, .copy_len=32+(mode%97)};
        mtl_ubq tab = {.done=n, .slot=&slot, .cap=1, .n=1, .gen=13};
        g_fence=n+91; g_gsr_n=GSR_N-(mode%3);
        g_ubq_cur_tab=g_sbq_cur_tab=&tab;
        g_sbw_over=mode%13==0; g_pend_over=mode%17==1; g_gml_on=mode%7!=3;
        S.ssbo[5][1]=(p_bind_buf){.addr=addr+(mode%3)*1024, .size=mode%19};
        nvn_rbind b = {.kind=NVN_RB_SBUFP, .reg=1, .rw=(mode>>5)&1};
        sh->rf.b=&b; sh->rf.nb=1; sh->sb_ro=(mode>>9)&2;
        printf("%u %d ", n, ubq_find_clean(addr, mode%140) != NULL);
        printf("%d ", ubq_find_clean(addr, 16) != NULL);
        printf("%d ", sbq_find(sh,addr,mode%95+1) != NULL);
        unsigned i=(g_gsr_n-1)%GSR_N;
        printf("%u %llu %llu %llu %llu %llu %llu %llu ",slot.state,g_gsr_n,g_gsr[i].fence,
               g_gsr[i].lo,g_gsr[i].hi,g_sbq_gpu,g_sbq_used,g_ubs_sub_gpu);

        g_draw_seq=n; g_fb_seq=mode%7 ? n : n+1; g_fb_pool_seq=mode%11 ? n : n+2;
        g_fb_pool_nt=mode%9; g_fb_n=mode%5;
        b.dtt=(mode>>8)%5; b.dpf=(mode>>12)%2;
        for (int j=0; j<8; ++j) {
            g_fb_pool_table[j].buf=(id)@(j+1);
            g_fb_pool_table[j].dtt=j%5; g_fb_pool_table[j].dpf=j%2;
        }
        for (int j=0; j<4; ++j) {
            g_fb_src[j]=(id)@(j%2); g_fb_dtt[j]=(mode&(1u<<j)) ? j : 0xff;
        }
        printf("%d %d ",[(NSNumber *)(id)fb_pool_table(&b) intValue],
               fb_snapshot_slot(mode%5 ? 1 : 2,(id)@((mode>>4)&1),b.dtt));

        g_sub_reg_gen=mode%3 ? n : 0; epoch=n;
        args_sync_dirty();
        if (mode&1) ++g_ser_gen;
        if (mode&2) ++g_reg_gen;
        if (mode&4) ++dirty;
        if (mode&8) ++sparse;
        args_sync_dirty(); args_sync_dirty();
        treg_t row={0};
        g_treg=&row; g_ntreg=1;
        row.ok=mode%17!=1; row.gone=mode%19==2; row.sp=(mode>>3)&1;
        row.view=(mode&1) ? (void *)&row : NULL;
        row.view_ser=mode%5 ? n : n+1; row.view_nl=(mode>>8)%6;
        row.t.d.target=(mode>>4)%9; row.t.d.levels=mode%16;
        row.has_v=(mode>>14)&1; row.v.set_levels=(mode>>11)&1;
        row.v.base_level=mode%7; row.v.nlevels=(mode>>9)%11;
        unsigned levels=treg_levels(mode%31 ? 0 : -1);
        printf("%llu %llu %u %llu\n",invalidated,g_args_sparse_seen,levels,calls);
        sh->rf.b=NULL;
    }
}
OBJC
cat > "$work/driver.rs" <<RS
#[path="$PWD/native/metal_late_buffers.rs"] mod buffers;
#[path="$PWD/native/metal_learning.rs"] mod learning;
#[path="$PWD/native/metal_m5_buffers.rs"] mod replay;
#[path="$PWD/native/gmem.rs"] mod gmem;
#[path="$PWD/native/border.rs"] mod border;
unsafe extern "C" { fn exercise(); }
fn main() { unsafe { exercise() } }
RS
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in metal_driver_pr26 metal_driver; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops "$side"; do
        "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
    done
    source="$stage/nvn_mtl.m"
    sed -n '/^typedef struct { int ok, view_pkg;/,/} treg_t;/p' "$source" > "$work/code.h"
    echo 'static treg_t *g_treg; static int g_ntreg;' >> "$work/code.h"
    awk '
        /^static uint64_t g_draw_seq, g_fb_seq,/ {emit=1}
        /^extern int feo_m5_image_depth/ {emit=0}
        /^extern id<MTLBuffer> feo_more_binding_pool|^static id<MTLBuffer> fb_pool_table\(/ {emit=1}
        /^static int g_args_hull;/ {emit=0}
        /^extern ubq_slot \*feo_buffer_snapshot\(/ {emit=1}
        /^\/\/ Bindless handle \(TEXU/ {emit=0}
        /^extern unsigned feo_more_binding_levels|^static inline unsigned treg_levels\(/ {emit=1}
        /^\/\/ Texture ID paired with a single-sampler/ {emit=0}
        emit {print}
    ' "$source" >> "$work/code.h"
    "${CC:-clang}" -O2 -mcpu="$cpu" -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -I"$nvn" -I"$nvn/include" $san -c "$work/test.m" -o "$work/$side.o"
    rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -Clink-arg="$work/$side.o" \
        -lobjc -lframework=Foundation "$work/driver.rs" -o "$work/$side"
    "$work/$side" >"$work/$side.out"
done
nm -uj "$work/metal_driver.o" >"$work/imports"
for name in validate pool feedback levels sync; do
    grep -qx "_feo_more_binding_$name" "$work/imports"
done
cmp "$work/metal_driver_pr26.out" "$work/metal_driver.out"
echo 'Metal shadow hazards, feedback, alias invalidation and mip ranges matched 1,024 scenarios.'
