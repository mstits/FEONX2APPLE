#!/bin/sh
# Replay CPU-only command lists through both the upstream and staged mask
# paths. Exercise real ARC sends against synthetic buffers and an encoder.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo_mask.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver; do "$install" adapt "$part" "$work"; done
unset DM_NVN_MDI_ICB
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

# Share the arena, GPU lookup failures and allocation trace with the existing
# index-conversion test. Replace only the Metal device and pipeline creation.
awk '
    /^#import/ {emit=1}
    /^static void rp_end/ {emit=0}
    /^@interface TraceBuffer/ {emit=1}
    /^@interface TraceDevice/ {emit=0}
    /^int mtl_gpu_addr\(/ {emit=1}
    /^static void at_addr/ {emit=0}
    /^static .*g_wr_epoch,/ {print;next}
    /^static struct .*restart;.*S;/ {next}
    /^#define dispatch_enc/ {next}
    /^static uint64_t nvn_sparse_gen/ {sub("static ", "");print;next}
    /^uint64_t nvn_sparse_backing_span/ {emit=1}
    emit {print}
' native/checks/metal_late_indices.m > "$work/arena.h"

cat > "$work/test.m" <<'OBJC'
#include "arena.h"
#include "dmsh_abi.h"
static uint64_t g_mdx_epoch, g_mdi_waits, g_mdx_seed;
static uint64_t g_fence;
static int hazards;
enum { SUB_HAZ_STORAGE, SIB_SLOTS = 8, PROG_ST_MESH = 64, PROG_ST_UNKNOWN = 128 };
static struct { const prog_t *bst[5]; } S;
static void rp_end(void) { trace(80); g_enc = 0; g_mdx_epoch += (seed >> 5) & 1; }
static void ubd_land(void) { trace(81); sparse += (seed >> 6) & 1; }
static int sub_haz_active(int mode) { (void)mode; return hazards > 0; }
static void sub_haz_range(uint64_t lo, uint64_t hi, int mode) { trace(lo); trace(hi); trace(mode); --hazards; }
static int pv_hw(void) { return seed & 1; }
static uint8_t prog_stage_mask(const prog_t *p) { return (uintptr_t)p; }
static int gfx_stage_bits(int s) { return (s & 31) | ((s & 0xc0) >> 3); }
static uint32_t pv_mdx_extra_bst(const prog_t *const bst[5], const p_draw *a, const p_draw_idx *i) {
    uint64_t addr = a ? a->ind : i->ind;
    return ((addr ^ (uintptr_t)bst[0] ^ (uintptr_t)bst[4] ^ seed) & 8) ? (32 | ((a ? a->mdi_cnt : i->mdi_cnt) ? 0 : 8)) : 0;
}
static int csh_has(const uint8_t *p) { (void)p; return seed & 16; }
static int passdump(void) { return !((seed >> 9) % 17); }
static int ixc_wanted(const p_draw *d, const p_draw_idx *i) { return d ? (d->prim == 7) : i->itype == 0; }
static void *realloc_or_die(void *p, size_t n, const char *s) { (void)s; void *r = realloc(p,n); assert(r); return r; }
static int ib_is_sparse(uint64_t addr) { return (addr & 256) != 0; }
static int sib_pages_for(uint64_t addr, uint64_t *gpu, uint32_t *off, uint32_t *count) {
    trace(addr); *gpu = addr + 0x500000000ull; *off = addr & 4095; *count = (addr >> 8) % 67;
    return *count && (addr & 31) != 5;
}
static void enc_c_dispatch(id enc, MTLSize groups, MTLSize width) {
    assert(enc); trace(90); trace(gpu_slot); trace(groups.width); trace(width.width);
}
static void enc_c_dispatch_indirect(id enc, uint64_t gpu, MTLSize width) {
    assert(enc); trace(91); trace(gpu_slot); trace(gpu); trace(width.width);
}
static void at_addr(id at, uint64_t a, int slot, const char *tag, int flags) {
    (void)at; (void)slot; (void)flags;
    gpu_slot = a;
    assert(a >= arena_gpu && a - arena_gpu < offset);
    // The MSL sparse headers have four trailing bytes of alignment padding.
    if (!strcmp(tag, "sparse multi-draw indirect range slot")) memset(arena + (a - arena_gpu) + 84, 0, 4);
}
arena_at feo_ix_arena(size_t n) { __unsafe_unretained id<MTLBuffer> b; return arena_take_u(n, &b); }
@interface MaskReceiver : NSObject
@property(copy) NSString *label;
@property NSUInteger length;
@property uint64_t gpuAddress;
@property(strong) NSMutableData *data;
@end
@implementation MaskReceiver
- (MTLResourceID)gpuResourceID { return (MTLResourceID){0x601000}; }
- (void *)contents { return self.data.mutableBytes; }
- (void)setArgumentTable:(id)t { trace(100 + !!t); }
- (void)setComputePipelineState:(id)ps { trace([ps unsignedIntValue]); }
- (void)barrierAfterEncoderStages:(MTLStages)after beforeEncoderStages:(MTLStages)before visibilityOptions:(MTL4VisibilityOptions)options {
    trace(102); trace(after); trace(before); trace(options);
}
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)options {
    trace(n); trace(options);
    MaskReceiver *b = [MaskReceiver new];
    b.length = n; b.gpuAddress = 0x602000 + n;
    b.data = [NSMutableData dataWithLength:16];
    return (id<MTLBuffer>)b;
}
- (id<MTLIndirectCommandBuffer>)newIndirectCommandBufferWithDescriptor:(MTLIndirectCommandBufferDescriptor *)d maxCommandCount:(NSUInteger)n options:(MTLResourceOptions)options {
    trace(d.commandTypes); trace(d.inheritBuffers); trace(d.inheritPipelineState); trace(n); trace(options);
    return (id<MTLIndirectCommandBuffer>)[MaskReceiver new];
}
@end
static MaskReceiver *g_dev;
static id<MTL4ComputeCommandEncoder> dispatch_enc(void) { trace(110); return (id<MTL4ComputeCommandEncoder>)g_dev; }
#define RED_ONCE(...) ((void)0)
#undef MDIE
#define MDIE(...) do { fprintf(stderr, __VA_ARGS__); abort(); } while (0)
#define mtl_wait_at(...) abort()
#include "driver.h"

static void summary(const uint8_t *stream, uint64_t result) {
    trace(result); trace(g_mdx_n); trace(g_mdxr_n); trace(g_mdx_c0_n);
    trace(g_mdx_stop ? (uintptr_t)g_mdx_stop - (uintptr_t)stream : UINT64_MAX);
    trace(g_mdx_tag); trace(g_mdx_ep); trace(g_mdx_sparse); trace(g_mdx_wr);
    trace(g_mdx_runs); trace(g_mdx_splits); trace(g_mdx_draws);
    trace(g_mdx_unknown); trace(g_mdx_rng_n); trace(g_mdx_lo); trace(g_mdx_hi);
    for (int j=0; j<g_mdx_rng_n; ++j) { trace(g_mdx_rng[j].lo); trace(g_mdx_rng[j].hi); }
    for (int j=0; j<g_mdxr_n; ++j) {
        const mdxr_ent *r = &g_mdxr[j];
        trace(r->ind); trace(r->out); trace(r->ib_gpu); trace(r->ib_len); trace(r->icb_range_gpu); trace(!!r->icb);
    }
    trace(offset);
    assert(fwrite(arena, 1, offset, stdout) == offset);
    memset(arena, 0, offset);
    offset = 0;
}
void exercise(uint32_t value, uint32_t round, const uint8_t *stream, const uint64_t *rest, uint64_t base) {
    @autoreleasepool {
        if (!storage) {
            storage = [TraceBuffer new]; storage.gpuAddress = arena_gpu;
            g_dev = [MaskReceiver new]; g_commit_blocks = [NSMutableArray array];
        }
        seed = value; g_sub_serial++; g_vbuf_write_epoch += 3;
        S.bst[0] = (const prog_t *)(uintptr_t)(value & 255);
        g_enc = seed & 1; hazards = (seed >> 10) % 32;
        g_exec_cur = g_exec_next = stream; g_rest = rest; g_nrest = 1;
        p_draw a = {.prim=round%9 ? 4 : 65, .ind=base, .mdi_cnt=base+61, .mdi_i=1};
        p_draw_idx i = {.prim=3, .itype=1, .ind=base+7, .mdi_cnt=base+45, .ibuf=base+256, .mdi_i=3};
        p_multi_draw m = {.prim=4, .itype=(int)(round%4)-1, .ind=base+9, .ibuf=base+800, .stride=(round&1)?-32:32, .cnt=base+23, .max=8+(int)(value%29)};
        g_mdx_range = round%7 ? NULL : &m;
        trace(round);
        uint64_t result = mdx_run_core(round%4==0?&a:NULL,round%4==1?&i:NULL,round%4==2?&m:NULL,round%13?0:32,round%17!=0);
        summary(stream, result);
        g_mdx_range = NULL; g_enc = (seed>>3)&1;
        a.ind += 0x700; a.mdi_cnt += 0x300;
        result = mdx_run_core(&a,NULL,NULL,0,1);
        summary(stream, result);
        if (g_sib_cur && g_sib_cur->sub == g_sub_serial) {
            uint32_t *c = g_sib_cur->curs.contents;
            trace(c[3]); c[1] = !(round%29); c[2] = !(round%17);
        }
        if (g_icb_cur && g_icb_cur->sub == g_sub_serial) {
            uint32_t *c = g_icb_cur->curs.contents;
            trace(c[2]); c[1] = round%7 ? value % 18000 : value % 310000;
        }
        for (void (^block)(void) in g_commit_blocks) block();
        [g_commit_blocks removeAllObjects];
        trace(g_sib_jobs_cap); trace(g_sib_ib_cap); trace(g_icb_cap);
    }
}
OBJC

extract() {
    awk '
        /^static const uint8_t \*g_exec_next;/ {emit=1}
        /^static void draw\(const p_draw \*dw, const p_draw_idx \*di\);/ {emit=0}
        /^#define MDX_SLOTS / {emit=1}
        /^typedef struct .* } feo_sparse_memo;|^static int ib_is_sparse\(.*\) \{/ {emit=0}
        /} sib_slot;/ {emit=1}
        /^static uint64_t mdx_run_ex\(/ {exit}
        emit && /^    static id<MTLComputePipelineState> ps, ps_range/ {
            print "    id ps=@1, ps_range=@2, ps_sib=@3, ps_sib_range=@4, ps_sib_copy=@5, ps_icb_plan=@6, ps_icb_enc=@7, at=@8;"
            setup=1
        }
        setup && /if \(!at\) \{ failed = 1;/ {setup=0; next}
        emit && !setup {print}
    ' "$1/nvn_mtl.m" > "$work/driver.h"
}
run() {
    side=$1
    dir=$2
    shift 2
    extract "$dir"
    if [ "$side" = port ]; then grep -q 'return feo_m6_mask' "$work/driver.h"; fi
    "${CC:-clang}" -O2 -fobjc-arc -fblocks -mcpu="$cpu" -Wall -Wextra -Werror         -Wno-unused-function -Wno-unused-variable -I"$work" -I"$nvn" -I"$nvn/include"         -c "$work/test.m" -o "$work/fixture.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu"         --cfg "$side" --cfg feo_host_msl -Clink-arg="$work/fixture.o" -l framework=Foundation         -l framework=Metal native/checks/metal_m6_mdx.rs -o "$work/$side"
    "$work/$side" > "$work/$side.bin"
}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
run reference "$nvn" "$@"
run port "$stage" "$@"
cmp "$work/reference.bin" "$work/port.bin"
echo 'Metal indirect jobs, dispatch ordering, invalidation and staging matched 384 replay streams'
