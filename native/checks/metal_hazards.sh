#!/bin/sh
# Differential CPU tests with the renderer's actual pending lists, inline
# overlays, completion ring and partial uniform shadow cache.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_hazards.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
src=engine/dm/gfx/nvn/nvn_mtl.m
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$src" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Leave unrelated whole-span tables to metal_write.sh. Each side sees
# the same conservative page filter and ordered arena copy callbacks.
extract() {
    awk '
        /^typedef struct .*volatile uint32_t .*} post_op;/ { print; print "static void post(post_op);" }
        /^static post_op \*g_post;/ {emit=1}
        /^static void sub_cut_\(/ {emit=0}
        /^enum { POST_BUFFER_COPY/ {emit=1}
        /^static int b2b_texture_dep\(/ {emit=0}
        /^enum { PEND_HB_BITS/ { emit=1 }
        /^\/\/ Other writes to guest memory/ { emit=0 }
        /^static inline unsigned pend_bucket\(/ { print }
        /^static int pend_put\(|^extern int feo_pend_put\(/ { emit=1 }
        /^static int pend_add\(/ { emit=0 }
        /^static uint64_t \*g_hw_sub;|^static uint64_t g_hw_sub_lo,|^static uint64_t g_ubp_made,|^static uint64_t g_ubp_why/ { print }
        /^typedef struct .*} ubd_ent;/ {print; print "static ubd_ent g_ubd[512]; static int g_nubd;"}
        /^static uint64_t ubd_shadow_\(/ {emit=1}
        /^\/\/ Encode the deferred copies in order/ {emit=0}
        /^static void ubd_read\(uint64_t lo, size_t n, void \*out\) {/ {emit=1}
        /^\/\/ Bindings the deferred updates cover/ {emit=0}
        /^enum { HW_N/ { emit=1 }
        /^\/\/ Coalesce contiguous, duplicate, and overlapping/ { emit=0 }
        /^    int ring = g_nhw_sub |^    if \(g_nhw_sub\) gw_note_evict/ {
            print "static void publish(uint64_t fence, uint64_t done) {"
            emit=1
        }
        /^static uint64_t gw_set_fence\(/ { emit=0 }
        /^static uint64_t gw_fence_since\(/ { emit=1 }
        /^int nvn_host_readable\(/ { emit=0 }
        /^enum { UBP_CACHE/ { emit=1 }
        /^\/\/ DM_NVN_UB_PARTIAL controls/ { exit }
        emit { print }
    ' "$1" > "$work/kernel.h"
}
cat > "$work/fixture.m" <<'C'
#import <Foundation/Foundation.h>
#include <assert.h>
#include <limits.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <time.h>

@protocol MTLBuffer
@property(readonly) void *contents;
@property(readonly) uint64_t gpuAddress;
@end
#ifdef PIN
#define API(f) pin_##f
#else
#define API(f) port_##f
void (*const feo_gwi_read)(void) = NULL;
uint64_t cpu_time(void) { return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID); }
#endif
@interface API(MockBuffer) : NSObject <MTLBuffer>
@property void *contents;
@property uint64_t gpuAddress;
@end
@implementation API(MockBuffer)
@end
typedef struct {uint64_t shadow;} ubd_memo_ent;
static ubd_memo_ent memo;
static ubd_memo_ent *ubd_memo(uint64_t lo,uint64_t hi) {
    assert(hi>lo); return &memo;
}
static id<MTLBuffer> output_block;
static size_t arena_alloc(size_t n, __strong id<MTLBuffer> *buf) {
    assert(n<=1024); *buf=output_block;return 0;
}
static _Atomic uint64_t g_done, g_fence;
static uint64_t g_gw_all, g_gw_evict_fence, g_hu_gen, g_gww;
static uint32_t g_sbw_gen;
static int g_sbw_over, mode;
static uint64_t calls, writes, marks, pushes, waits, newest, copies, after;
enum { GWR_BITS=10, GWR_SETS=1024, GW_BITS=15, GSR_N=16 };
typedef uint64_t gw_set;
static gw_set g_gwx[1];
static int nvn_sparse_alias(uint64_t lo, uint64_t hi) { return lo < hi && (lo & 64); }
static void gw_note_evict(uint64_t f) { if (f>g_gw_evict_fence) g_gw_evict_fence=f; }
static void gw_put_in(gw_set *t, unsigned bits, uint64_t a, uint64_t b, uint64_t f, uint64_t d) {
    assert(t);
    writes = (writes * 31 + a) ^ b ^ f ^ d ^ bits; calls++;
    if (bits == GWR_BITS && newest < f) newest = f;
}
static void gw_put(uint64_t a,uint64_t b,uint64_t f,uint64_t d) { gw_put_in(g_gwx,GW_BITS,a,b,f,d); }
static void ubwp_mark(uint64_t a,uint64_t b,uint64_t f) { marks = (marks * 17 + a) ^ b ^ f; }
#define gw_set_live(t,bits,a,b,d) ((a)<(b) && newest > (d))
#define gw_set_fence(t,bits,a,b,d) ((bits)==GWR_BITS && newest>(d) ? newest : 0)
#define gw_live_in(t,bits,a,b) ((mode & 2) != 0)
#define gwi_fence(t,a,b,d) ((void)(t),0)
#define ubwp_on() 0
#define ubwp_since_exact(a,b,d) 0
#define sbw_hits(a,b) (mode & 1)
#define nvn_host_readable(a,n) (!(mode & 4))
static struct { uint64_t lo,hi,fence; } g_gsr[GSR_N];
static pthread_mutex_t g_gsr_mu=PTHREAD_MUTEX_INITIALIZER;
static int g_gml_on;
static uint64_t g_gsr_n;
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
static uint8_t arena[1024*1024];
static size_t used;
static arena_at arena_sub_take(size_t n, __unsafe_unretained id<MTLBuffer> *buf) {
    (void)buf;
    size_t at=used;
    used+=n;
    assert(used <= sizeof arena);
    return (arena_at){at,arena+at,0x7000000000ull+at};
}
static int ubc_on(void) {return mode & 8;}
static uint64_t ubc_push(void *d, const void *s, size_t n) {
    memcpy(d,s,n); copies=copies*131+n; return ++pushes;
}
static void ubc_wait(uint64_t ticket) { waits=waits*31+ticket+1; }
static void completed(void) { after++; if (mode & 16) g_done=g_fence; }
#define UBP_T_AFTER_COPY() completed()
static uint64_t g_cbgen, backing;
static void pend_backing(uint64_t a, uint64_t n) {backing=backing*31+a+n;}
static int nvn_shadow_arm(uint64_t a, uint64_t n) {return (a^n)&7;}
#include "kernel.h"
static void post(post_op o) {
    static post_op ops[8192];
    g_post=ops; g_postcap=8192;
    assert(g_npost<g_postcap);
    g_post[g_npost++]=o;
}
#define PUT(x) (*out++ = (uint64_t)(x))
void API(deferred)(uint64_t *spans, int n, uint8_t *src, uint8_t *dst, uint8_t *read, uint64_t *out) {
    @autoreleasepool {
        API(MockBuffer) *input __attribute__((objc_precise_lifetime)) = [API(MockBuffer) new];
        input.contents=src; input.gpuAddress=0x7000000000ull;
        API(MockBuffer) *output=[API(MockBuffer) new];
        output.contents=dst; output.gpuAddress=0x7100000000ull; output_block=output;
        g_nubd=n; memo.shadow=0;
        for (int i=0;i<n;i++) {
            uint64_t *s=spans+3*i;
            g_ubd[i]=(ubd_ent){s[0],s[1],0,0,input.gpuAddress+s[2],s[2],input};
        }
        PUT(ubd_shadow(128,1152)); PUT(ubd_shadow(128,1152));
        ubd_read(128,1024,read);
        output_block=nil;
    }
}
void API(copies)(const uint64_t *values, size_t n, uint64_t *out) {
    g_b2b_n=g_b2b_over=g_b2b_notes_pend=0;
    g_cbgen++; g_npost=0;
    (void)g_b2b_runs; (void)g_b2b_bytes; (void)g_b2b_cuts;
    for (size_t i=0;i<n;i++) {
        uint64_t a=values[i*3+1], len=values[i*3+2];
        switch (values[i*3]) {
            case 0: post_shadow_wb(a,len); break;
            case 1: buffer_copy_note(a,len); break;
            case 2: post((post_op){.kind=3,.addr=a,.mode=(uint32_t)i}); break;
            case 3: g_cbgen++; break;
            default: abort();
        }
    }
    PUT(g_npost);
    post_shadow_coalesce();
    PUT(g_npost); PUT(backing); PUT(g_b2b_pending_gen); PUT(g_b2b_pending_hi);
    PUT(g_b2b_n); PUT(g_b2b_over);
    for (size_t i=0;i<g_npost;i++) {
        PUT(g_post[i].kind); PUT(g_post[i].addr); PUT(g_post[i].copy_end); PUT(g_post[i].mode);
        assert(!post_shadow_order(&g_post[i],&g_post[i]));
    }
    for (int i=0;i<g_b2b_n;i++) {PUT(g_b2b_lo[i]); PUT(g_b2b_hi[i]);}
    for (int i=0;i<512;i++) PUT(b2b_range_dep(i*133,43));
}
void API(begin)(uint64_t f,uint64_t done,int flags) {
    g_done=done; g_fence=f; mode=flags; used=0; g_nhw_sub=0;
    g_npend=g_npnode=g_nupd=0; g_pend_lv=0; g_pend_gen++;
    g_pend_min_lo=g_pend_max_hi=0; g_sbw_gen++; g_sbw_over=!!(flags&32);
    g_pend_over=!!(flags&64); g_gml_on=flags&128;
}
void API(put)(uint64_t a,uint64_t b,const uint8_t *src,uint64_t f,uint64_t d) {
    um_put(a,b,src,f,d);
}
void API(report)(uint64_t address) { hw_note(address); }
void API(publish)(void) { publish(g_fence,g_done); }
void API(query)(uint64_t a,uint64_t b,uint64_t d,uint64_t *out) {
    PUT(um_page_live(a,b,d)); PUT(um_range_live(a,b,d)); PUT(hw_sub_hits(a,b)); PUT(hw_live(a,b));
    PUT(gw_live(a,b)); PUT(gw_live_exact(a,b)); PUT(gw_fence_since(a,b,d));
    PUT(g_nhwr); PUT(g_hw_overflow_fence); PUT(g_hw_virtual_fence); PUT(g_gw_evict_fence);
    PUT(calls); PUT(writes); PUT(marks);
    if (g_um) {
        const um_ent *m=&g_um[um_slot(a>>12)]; PUT(m->page); PUT(m->fence); PUT(m->f_base);
    }
}
#ifdef PIN
void pin_overlay(uint64_t a,uint64_t b,uint8_t *dst,uint64_t done) { um_overlay(a,b,dst,done); }
#else
const um_ent *port_table(void) {return g_um;}
#endif
void API(pending)(uint64_t addr,uint64_t size,int kind,uint8_t *src) {
    int i=pend_put(addr,size,kind);
    if (i>=0 && kind==1 && src) {
        g_upd[g_nupd]=(upd_ent){addr,0,nil,src};
        g_pend_upd[i]=++g_nupd;
    }
}
int API(since)(uint64_t a,uint64_t b,int since,int *out) {return pend_since(a,b,since,out);}
const uint8_t *API(shadow)(uint64_t a,uint64_t b,int flags,uint64_t *out) {
    mode=flags;
    if (flags&256) g_sbw_gen++;
    uint64_t gpu=0; const uint8_t *cpu=NULL;
    int save_sbw=g_sbw_over, save_pend=g_pend_over;
    g_sbw_over |= !!(flags&512); g_pend_over |= !!(flags&1024);
    PUT(ubp_shadow(a,b,&gpu,&cpu)); PUT(gpu); PUT(g_ubp_ready);
    g_sbw_over=save_sbw; g_pend_over=save_pend;
    PUT(g_ubp_made); PUT(g_ubp_reused); PUT(g_ubp_refused);
    for (int i=0;i<6;i++) PUT(g_ubp_why[i]);
    PUT(g_gsr_n); PUT(g_done); PUT(pushes); PUT(waits); PUT(copies); PUT(after);
    return cpu;
}
void API(release)(void) {
    free(g_um); free(g_hw_sub); free(g_pend_lo); free(g_pend_hi); free(g_pend_kind);
    free(g_pend_upd); free(g_pend_node); free(g_upd); free(g_ubp_idx);
}
C
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -fobjc-arc $san -I"$work" -c "$work/fixture.m" "$@"
}
extract "$src"
compile -DPIN -o "$work/reference.o"
extract "$stage/nvn_mtl.m"
grep -q 'extern int feo_hz_shadow' "$work/kernel.h"
compile -o "$work/port.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" native/checks/metal_hazards.rs \
    -Clink-arg="$work/reference.o" -Clink-arg="$work/port.o" -lobjc -lframework=Foundation -o "$work/check"
"$work/check"
