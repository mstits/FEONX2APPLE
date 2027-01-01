#!/bin/sh
# The pin's recording encoder doubles as a real Objective-C receiver. Test
# both paths against its exact payloads without submitting work to the GPU.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_encode.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver; do
    "$install" adapt "$part" "$work"
done
awk '
    /^    RO_CB_NEW,/ { print "enum {"; emit=1 }
    /^_Static_assert\(sizeof\(MTLViewport\)/ {emit=0}
    /^static inline uint64_t rec_obj\(|^static inline uint64_t rec_f\(/ {print}
    /^static inline .*uint64_t \*rec_putn\(/ {emit=1}
    /^\/\/ Hand over what is recorded/ {emit=0}
    /^@interface DmRecTable/ {emit=1}
    /^static inline void rec_table_addr_stride_n/ {emit=0}
    /^@implementation DmRecTable/ {emit=1}
    /^- \(void\)setTexture:/ {print "@end"; emit=0}
    /^static inline id rec_table_real/ {print}
    /^@interface DmRecEnc/ {print}
    /^- \(void\)setArgumentTable:.*atStages:|^- \(void\)barrierAfterQueueStages:/ {print}
    /^@implementation DmRecEnc/ {print}
    /^- \(void\)setRenderPipelineState:/ {emit=1}
    /^- \(void\)drawMeshThreadgroups:/ {emit=0}
    /^- \(void\)(setComputePipelineState|dispatchThreadgroups|dispatchThreadgroupsWithIndirectBuffer|writeTimestampWithGranularity):/ {print}
    emit {print}
    END {print "@end"}
' "$nvn/nvn_rec.h" > "$work/rec.h"

extract() {
    awk '
        /^extern void gp_end\(id\);/ {print}
        /^enum \{ GP_MAX =/ {emit=1}
        /^static void fbd_written\(/ {emit=0}
        /^static inline .*void enc_r_pso\(|^_Static_assert\(REC_BLK_WORDS/ {emit=1}
        /^\/\/ A GPU address below ZA_LOW/ {emit=0}
        /^static inline .*void enc_r_vbuf_vb\(|^extern void enc_r_vbuf_vb\(/ {emit=1}
        /^const struct \{$/ {pending=1; next}
        pending && /const void \*singleton;/ {emit=1}
        pending && emit {print "const struct {"}
        {pending=0}
        /^static void ubd_land_compute\(void\);/ {emit=0}
        /^static inline .*void enc_c_pso\(/ {emit=1}

        /^static inline .*void enc_c_dispatch\(/ {emit=1}
        /^static inline id enc_b_begin\(/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/encode.h"
    awk '
        /^enum \{ RPW_MAX =/ {emit=1}
        /^static int g_fb_tiled_bar/ {emit=0}
        /^static struct .* g_ad\[32\]/ {emit=1}
        /^static void ad_dump|^static inline void \*ad_owner/ {emit=0}
        /^static inline void ad_sync_ext|^static inline void ad_clear/ {emit=1}
        /^static int alias_scope/ {emit=0}
        /^extern void feo_m1_entry/ {emit=1}
        /^static inline id<MTL4RenderCommandEncoder> enc_r_begin_pass_ex/ {emit=0}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/barrier.h"
    awk '
        /^    int bg = barrier_game\(\);|^    feo_m1_entry\(/ {emit=1}
        emit && /^    \[e setArgumentTable:g_vt/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/entry.h"
    awk '
        /^    int alloc_i = -1; uint64_t fb_done/ {print "static void allocate(void) {"; emit=1}
        /^static void feo_m1_wait_allocator/ {emit=1}
        emit {print}
        emit && /^    \[g_cb beginCommandBufferWithAllocator:g_alloc4\[alloc_i\]\];/ {print "}"; exit}
        emit && /g_cm_last, allocprof_level, feo_m1_wait_allocator/ {
            print "};"; print "extern void allocate(void);"; exit
        }
    ' "$1/nvn_mtl.m" > "$work/allocator.h"
}
cat > "$work/trace.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef struct rec_blk rec_blk;
static rec_blk *g_rb_cur;
static uint64_t *rec_put_slow(uint32_t, uint32_t, uint32_t);
#include "rec.h"
static DmRecEnc *g_rec_enc_singleton;
static uint64_t g_cm_mdraws, g_fence;
static int g_seg_work;
static id<MTLDevice> g_dev;
static id<MTLSharedEvent> g_ev;
static uint64_t commit_now(void) { static uint64_t t; return t += 317; }
double mtl_gpu_ms(uint64_t f) { return f % 37; }
void dm_log(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap); putchar('\n');
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define ZA_LOW 0x100000ull
static void za_note_(const char *s, long slot, uint64_t gpu, int aside) {
    printf("low %s %ld %llu %d\n", s, slot, gpu, aside);
}
static void za_check(uint64_t gpu, const char *s, long slot) {
    if (gpu < ZA_LOW) za_note_(s,slot,gpu,0);
}
static int g_rec;
static id g_vt, g_ft, g_ct;
static uint64_t g_vt_addr[31], g_ft_addr[31], g_vbuf_set, g_vbuf_skip;
static uint32_t g_vt_stride[31], g_vt_valid, g_ft_valid, g_vt_stride_valid, g_vbuf_dirty;
static unsigned mesh_flushes;
static struct { int mesh_table, ad_flushed, ad_relaxed, clear_relaxed; uint32_t ad_mask; } g_rp;
static int rec_on(void) { return g_rec; }
static void geo_mesh_ft_change(void) { mesh_flushes++; }
#include "encode.h"
@interface Attachment : NSObject
@property id texture, resolveTexture, parentTexture, heap, buffer;
@property BOOL isSparse;
@property NSUInteger storeAction, loadAction, width, height, pixelFormat, level;
@end
@implementation Attachment @end
@interface Pass : NSObject
@property NSArray *colorAttachments;
@property id depthAttachment, stencilAttachment;
@property NSUInteger renderTargetWidth, renderTargetHeight;
@end
@implementation Pass @end
static int iteration;
static _Atomic int g_ad_ext_dirty;
static uint64_t g_bar_skip, g_bar_full;
static int barrier_game(void) {return iteration%19 != 0;}
static int alias_scope(void) {return iteration%7 != 0;}
static int sw_on(int mode) {return mode;}
static int barrier_prim_on(void) {return iteration%3 != 0;}
static MTL4VisibilityOptions resource_vis(void) {return iteration%5 ? 3 : 1;}
static void ad_dump(MTL4RenderPassDescriptor *d, int need, int relaxed) {
    if (!d) abort();
    printf("alias %d %d\n",need,relaxed);
}
static void *ad_owner(id<MTLTexture> t, void **base) {
    while (t.parentTexture) t = t.parentTexture;
    *base = (__bridge void *)t;
    return (__bridge void *)t.heap;
}
#define GAME_BARRIER_FULL 9
#define NVN_BARRIER_ORDER_PRIMITIVES_BIT 1
#include "barrier.h"
static void entry(id<MTL4RenderCommandEncoder> e, MTL4RenderPassDescriptor *d, int clear_only, uint32_t att_mask) {
    #include "entry.h"
}
static id pass(unsigned i, NSArray *textures) {
    Pass *p = [Pass new];
    NSMutableArray *colors = [NSMutableArray array];
    for (unsigned k = 0; k < 10; ++k) {
        Attachment *a = [Attachment new];
        if ((i+k)%5) a.texture = textures[(i*7+k)%textures.count];
        if ((i+k)%4) a.resolveTexture = textures[(i+3*k)%textures.count];
        a.storeAction = (i+k)%3; a.level = (i+k)%4; a.loadAction = (i+k)%2;
        if (k < 8) [colors addObject:a];
        else if (k == 8) p.depthAttachment = a;
        else p.stencilAttachment = a;
    }
    p.colorAttachments = colors;
    p.renderTargetWidth = i%17 ? 0 : 768;
    p.renderTargetHeight = i%19 ? 0 : 480;
    return p;
}

static void consume(void) {
    if (!g_rb_cur) return;
    for (unsigned k = 0; k < g_rb_cur->n; ) {
        uint64_t h = g_rb_cur->w[k++];
        unsigned objects = (h >> 16) & 0xffff, n = h >> 32;
        if (objects > n || k+n > g_rb_cur->n) abort();
        unsigned op = h & 65535;
        if (op == RO_T_ADDR || op == RO_T_ADDR_STRIDE || op == RO_R_TABLE) {
            g_rb_cur->w[k] = [(NSNumber *)(__bridge id)(void *)g_rb_cur->w[k] unsignedLongLongValue];
        }
        for (unsigned j = 0; j < objects; ++j) {
            uint64_t *o = &g_rb_cur->w[k+j];
            if (*o) { CFRelease((void *)*o); *o = 1; }
        }
        k += n;
    }
    fwrite(&g_rb_cur->n, sizeof(g_rb_cur->n), 1, stdout);
    fwrite(g_rb_cur->w, sizeof(uint64_t), g_rb_cur->n, stdout);
    g_rb_cur->n = 0;
}
static uint64_t *rec_put_slow(uint32_t op, uint32_t objects, uint32_t n) {
    static rec_blk b;
    consume(); g_rb_cur = &b;
    return rec_putn(op, objects, n);
}
#define MDIE(...) abort()
enum { ALLOC_MAX = 8, ALLOC_SHARE = 64, WS_ALLOC = 1 };
static id<MTL4CommandAllocator> g_alloc4[ALLOC_MAX];
static id g_cb;
static int g_alloc_n, g_alloc_cur, g_alloc_used;
static uint64_t g_alloc_fence[ALLOC_MAX], g_alloc_frame, g_alloc_shared, g_alloc_shares, g_alloc_grown, g_alloc_waits;
static uint64_t g_cm_sub_n, g_cm_sub_sum, g_cm_sub_max, g_cm_hist[7], g_cm_enc, g_cm_enc0, g_cm_mdraws0;
static uint64_t g_cm_big_z, g_cm_big_enc, g_cm_big_draws, g_cm_last;
static _Atomic uint64_t g_fb_done;
static int allocprof_level(void) { return iteration%41 == 0 ? 2 : 0; }
static int mtl_wait_at(uint64_t f, uint64_t timeout, int site) {
    if (timeout != UINT64_MAX || site != WS_ALLOC) abort();
    printf("wait %llu\n",f);
    return 1;
}
#include "allocator.h"
@interface Counters : NSObject @end
@implementation Counters
- (NSUInteger)allocatedSize { return ((NSUInteger)iteration%256) << 20; }
- (void)reset { puts("reset"); }
- (id)newCommandAllocatorWithDescriptor:(MTL4CommandAllocatorDescriptor *)d error:(NSError **)error {
    printf("new %s %d\n", d.label ? d.label.UTF8String : "", error != NULL);
    return [Counters new];
}
- (void)beginCommandBufferWithAllocator:(id)a { if (a != g_alloc4[g_alloc_cur]) abort(); }
- (uint64_t)queryTimestampFrequency { return 24000000; }
- (void)invalidateCounterRange:(NSRange)r { printf("reset %lu %lu\n",r.location,r.length); }
- (NSData *)resolveCounterRange:(NSRange)r {
    NSMutableData *data = [NSMutableData dataWithLength:r.length * 8];
    uint64_t *t = data.mutableBytes;
    for (NSUInteger k = 0; k < r.length; k++) t[k] = k%17 ? k*1001+991 : 0;
    return data;
}
@end

static void exercise(id e, unsigned i) {
    uint64_t k = 0x8877665533ull * i, a = i%11 ? k : i;
    id obj = i%5 ? e : nil;
    g_rec = i%2;
    unsigned slot = i%31;
    enc_r_vbuf_vb_s(e, slot, a, i);
    enc_r_vbuf_vb_s(e, slot, a, i);
    enc_r_vbuf_vb(e, slot, a);
    enc_r_vbuf(e, slot, a+1);
    enc_r_args(e, i%3 ? 2 : 1, a, slot);
    enc_r_args(e, i%3 ? 2 : 1, a, slot);
    enc_c_args(e, k, slot);
    if (!(i%13)) g_rp.mesh_table = 0;
    enc_r_mesh_table(e);
    enc_r_pso(e, obj); enc_r_dss(e, obj); enc_c_pso(e, obj);
    enc_r_viewport(e, (MTLViewport){i, i+1, i*0.7, i*1.2, 0.01, 0.99});
    enc_r_scissor(e, (MTLScissorRect){i, i*3, i*4, i*5});
    enc_r_cull(e, i%3); enc_r_winding(e, i%2); enc_r_fill(e, i%2);
    enc_r_depth_bias(e, i*0.4f, -(float)i, -0.0f); enc_r_depth_clip(e, i%2);
    enc_r_depth_bounds(e, i*0.01f, i*0.8f); enc_r_stencil_ref(e, i, ~i);
    enc_r_blend_color(e, 0.2f*i, 0.3f*i, 0.4f*i, 0.5f*i);
    enc_r_visibility(e, i%3, k);
    enc_r_draw(e, i%5, k, i); enc_r_draw_instanced(e, i%5, k, i, i+3, k+4);
    enc_r_draw_indirect(e, i%5, a);
    enc_r_draw_indexed(e, i%5, i, i%2, a, k, i, -(long)i, k+2);
    enc_r_draw_indexed_indirect(e, i%5, i%2, a, k+3, k>>7);
    enc_r_exec_icb(e, obj, a);
    MTLSize grid = MTLSizeMake(k, i*7, i), threads = MTLSizeMake(i+1, i+3, i+5);
    enc_c_dispatch(e, grid, threads); enc_c_dispatch_indirect(e, a, threads);
}
int main(void) {
    @autoreleasepool {
        setenv("DM_NVN_GPUPROF","5-8",1);
        setenv("DM_NVN_GPUPROF_MIN","0",1);
        g_rec_enc_singleton = [DmRecEnc new];
        id direct = [DmRecEnc new];
        g_vt = [DmRecTable new]; ((DmRecTable *)g_vt)->real = @1;
        g_ft = [DmRecTable new]; ((DmRecTable *)g_ft)->real = @2;
        g_ct = [DmRecTable new]; ((DmRecTable *)g_ct)->real = @3;
        NSMutableArray *textures = [NSMutableArray array];
        for (int j = 0; j < 120; j++) {
            Attachment *t = [Attachment new];
            t.heap = @(1+j/2); t.width = 431+j; t.height = 128+j; t.pixelFormat = 80+j;
            if (j && !(j%5)) t.parentTexture = textures[j-1];
            if (!(j%37)) t.buffer = @1;
            t.isSparse = !(j%17);
            [textures addObject:t];
        }
        id counters = [Counters new];
        g_dev = counters; g_ts_heap = counters; g_cb = counters;
        for (iteration = 1; iteration <= 1024; ++iteration) {
            atomic_store(&g_cur_frame, iteration < 128 ? 1 : iteration/3);
            atomic_store(&g_fb_done, iteration%11 ? iteration/2 : iteration-1);
            g_cm_enc += iteration%4; g_cm_mdraws += iteration%5;
            allocate();
            g_alloc_fence[g_alloc_cur] = iteration;
            printf("alloc %d %d %llu %llu %llu %llu %llu %llu %llu %llu %llu %llu\n",
                g_alloc_cur, g_alloc_n, g_alloc_shared, g_alloc_shares, g_alloc_grown, g_alloc_waits,
                g_cm_sub_n, g_cm_sub_sum, g_cm_sub_max, g_cm_big_z, g_cm_big_enc, g_cm_big_draws);
        }
        fwrite(g_cm_hist, sizeof(g_cm_hist), 1, stdout);
        for (int i = 0; i < GP_SLOTS; ++i) for (int j = 0; j < GP_HEAPS; ++j)
            g_gp_slots[i].heaps[j] = counters;
        atomic_store(&g_gp_slots[0].busy, 1);
        for (unsigned i = 0; i < 2304; ++i) {
            atomic_store(&g_cur_frame, 4+i/1024);
            g_stat_pass = i; g_ts_pend = i%3 ? -1 : (int)i; g_seg = i%17;
            id e = i%2 ? direct : g_rec_enc_singleton;
            id d = pass(i,textures);
            iteration = i;
            g_last_end_relaxed = i%9 != 0;
            g_game_barrier = (i%17) ? i%2 : 8;
            if (!(i%23)) atomic_store(&g_ad_ext_dirty, 1);
            uint32_t mask = i*2654435769u;
            entry(e, d, !(i%13), mask);
            rpw_note(d,mask);
            printf("pass %u %d %d %d %d %d %d %d %d %d %d %llu %llu %llu %llu %llu %llu %llu %llu\n",
                g_rp.ad_mask, g_rp.ad_flushed,g_rp.ad_relaxed,g_rp.clear_relaxed,g_ad_n,g_ad_all,
                g_prim_pend,g_game_barrier,g_rp_wrote_buf,g_rpw_n,rpw_has((__bridge void *)textures[i%120]),
                g_bar_skip,g_bar_full,g_ad_need,g_ad_free,g_ad_wr,g_ad_bufatt,g_ad_over,g_ad_skipped);
            gp_begin(e, i%5 ? 'R' : 'C', i%5 ? d : nil);
            exercise(e, i);
            g_stat_draw += i%21; g_gp_copies += i%7; g_gp_ubd += i%3;
            g_bw_load += 1024*i; g_bw_store += 512*i;
            gp_end(i%2 ? g_rec_enc_singleton : direct);
            gp_end(e);
        }
        consume();
        printf("sets %llu skips %llu dirty %u flushes %u\n",g_vbuf_set,g_vbuf_skip,g_vbuf_dirty,mesh_flushes);
        printf("draws %llu dispatches %u heap %d\n", g_cm_mdraws, g_gp_disp, g_gp_slot);
        if (g_gp_slot != 1 || !g_seg_work || g_gp_n != 1280) abort();
        gp_report(g_gp_slot, g_gp_slots[g_gp_slot].heaps_used, g_gp_n, 3, g_gp_lab, g_gp_frame);
    }
}
OBJC
compile() {
    "${CC:-clang}" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-variable \
        "$work/trace.m" -framework Metal -framework Foundation "$@"
}
extract "$nvn"
compile -o "$work/pin"
extract "$stage"
# Access the private allocator method without exporting a test symbol in the host.
cp native/metal_m1_encode.rs "$work/encode.rs"
cat >> "$work/encode.rs" <<'RS'
#[unsafe(no_mangle)]
unsafe extern "C" fn allocate() { unsafe { feo_m1_allocators.begin() } }
RS
rustc --edition=2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" --crate-type=staticlib \
    - -o "$work/libtables.a" <<RS
#[path="$PWD/native/metal_reports.rs"] mod reports;
#[path="$PWD/native/metal_pending.rs"] mod pending;
#[path="$work/encode.rs"] mod encode;
RS
compile "$work/libtables.a" -Wl,-dead_strip -o "$work/port"
"$work/pin" > "$work/pin.out"
"$work/port" > "$work/port.out"
cmp "$work/pin.out" "$work/port.out"
echo 'Metal matched 1024 allocator choices and 2304 encoder, table, barrier and profiler traces'

# Repeat the original table fixtures at the new replay boundary. This catches
# ABI mismatches in addition to exercising the separate table kernels.
extract_tables() {
    awk '
        /^static int g_rc_skip;/ {emit=1; next}
        /^\/\/ ---------- Occlusion queries/ {emit=0}
        /^\/\/ Only read copy sources/ {emit=1}
        /^\/\/ Shadows made from memory/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/reports.h"
    awk '
        /^enum \{ PEND_HB_BITS/ {emit=1}
        emit && /^static id g_cb;/ {exit}
        /^static uint64_t sbw_len\(/ {next}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/pending.h"
}
cat > "$work/order.m" <<'OBJC'
#include <stdatomic.h>
#include <stdint.h>
#include <sys/param.h>
#include <stdlib.h>
#include "nvn_hmap.h"
#define MDIE(...) abort()
static _Atomic uint64_t g_fence;
static int mode;
int mtl_ub_snap_mode(void) { return mode; }
static uint8_t rc_fallback(uint64_t addr, unsigned n, uint8_t *out) {
    (void)addr; (void)n; (void)out; return 0;
}
#include "conditional.h"
#ifdef PIN
// This trace exercises writes only. A read indicates a regression.
static uint8_t rc_source(uint64_t a, unsigned n, uint8_t *out, int *bad) {
    (void)a; (void)n; (void)out; (void)bad; abort();
}
#endif
#define main pending_test
#include "metal_pending.m"
#undef main
static void drw_note(uint64_t a, uint64_t n) { mix(a); mix(n); }
static void vk_gpu_write(uint64_t a, uint64_t n) { mix(a+n); }
static void post_shadow_wb(uint64_t a, uint64_t n) { mix(a^n); }
static int ubd_dirty(uint64_t a, uint64_t b) { mix(a); mix(b); return (a^b)&1; }
static void vc_gpu_write(uint64_t a, uint64_t n) { mix(a-n); }
static void trst_note_write(uint64_t a, uint64_t n, int advance) { mix(a+n+advance); }
int main(void) {
    if (pending_test(0, NULL)) abort();
    for (unsigned i = 0; i < 256; ++i) {
        pend_reset();
        mode = i%3; g_ub_short = i%2; g_sub_serial++;
        for (int k = 0; k < 128; ++k) {
            uint64_t addr = 0x100000000ull + (next()&3)*4096;
            uint64_t n = k == 127 ? i%2 : 4+(next()&7);
            if (k%7 == 0) g_args_seq++;
            if (k%11 == 0) g_drain_gen++;
            if (k%13 == 0) g_vk_made++;
            if (k%17 == 0) atomic_fetch_add(&g_fence, 1);
            if (k%19 == 0) rc_note(addr,2);
            sbw_note_inner(addr, n, k%5 ? SBW_GPU : SBW_REPORT, k%2);
            if (i%2) g_args_seq++;
            sbw_note(addr, n, SBW_GPU);
            mix(pend_add(addr, n, 1+k%3));
            pend_backing(addr+(i%2)*0x100000, n);
            mix(g_sbw_gen); mix(g_ubo_rc_gen); mix(g_hu_gen); mix(g_sbw_dedup_i);
            uint64_t packed = ucb_handle(addr+k, next());
            mix(packed); mix(ucb_handle_addr(packed)); mix(ucb_handle_addr(addr));
        }
        rc_forget();
        printf("writes %u %016llx\n", i, result);
    }
    release_tables();
}
OBJC
tables() {
    sed '/^\/\/ Only read copy sources/,$d' "$work/reports.h" > "$work/conditional.h"
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -I"$nvn" -I"$work" -fobjc-arc \
        -Inative/checks -Wno-unused-function -Wno-unused-variable "$work/order.m" "$@" -o "$work/pending"
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -I"$nvn" -I"$work" \
        native/checks/metal_reports.c "$@" -o "$work/reports"
}
extract_tables "$nvn"
tables -DPIN
"$work/pending" > "$work/pending.pin"
"$work/reports" > "$work/reports.pin"
extract_tables "$stage"
tables "$work/libtables.a" -Wl,-dead_strip
"$work/pending" > "$work/pending.port"
"$work/reports" > "$work/reports.port"
cmp "$work/pending.pin" "$work/pending.port"
cmp "$work/reports.pin" "$work/reports.port"
echo 'Metal write tracking and conditional reports matched 256 synthetic submissions each'

rustc --edition=2024 -Dwarnings -Ctarget-cpu="$cpu" --test native/metal_m1_encode.rs -o "$work/rules"
"$work/rules"
