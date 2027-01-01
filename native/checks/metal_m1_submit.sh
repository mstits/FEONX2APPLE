#!/bin/sh
# Replay completion, guest waits and arena writes with deterministic clocks.
# Compile both the previous renderer and the production ABI bridge.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_submit.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
for side in reference port; do
    dir="$work/$side"
    stage="$dir/dm/gfx/nvn"
    mkdir -p "$stage"
    cp engine/dm/gfx/nvn/nvn_mtl.m "$stage/"
    action=metal_driver
    if [ "$side" = reference ]; then action=metal_driver_pr23; fi
    for part in formats metal_ops "$action"; do "$install" adapt "$part" "$dir"; done
    src="$stage/nvn_mtl.m"
    awk '
        /^typedef struct .*} (vis_slot|vis_list|post_op|post_rec|ubd_ent|upd_ent|arena_at);/ {print}
        /^enum \{ (WS_SYNC,|VIS_REPORT,|POST_BUFFER_COPY =)/ {print}
    ' "$src" >"$dir/types.h"
    awk '
        /^void mtl_sub_update\(.*\) \{/ || /^_Static_assert\(SUB_HAZ_STORAGE ==/ {emit=1}
        /^\/\/ A submission.s visibility buffer/ {emit=0}
        /^static int post_claim\(/ || /^static inline void post_counter_publish\(/ ||
        /^void feo_m1_release_logs\(/ || /^static uint64_t feo_m1_previous_end\(/ ||
        /^static void post_one\(/ || /^uint64_t mtl_completed_fence\(void\) \{/ ||
        /^static void post_early\(/ || /^int feo_m1_wait_event\(/ {emit=1}
        /^\/\/ A submission.s place on the GPU/ || /^\/\/ Keep g_ev at least/ ||
        /^static uint64_t g_sub_ready;/ || /^static int cb_write_pending\(/ ||
        /^#define mtl_finish_gpu/ || /^static void mtl_finish_gpu_at\(int site\) \{/ {emit=0}
        emit {print}
    ' "$src" >"$dir/queue.h"
    awk '
        /^    size_t n = g_npost;/ {emit=1}
        /^    NSArray<dispatch_block_t> \*commit_blocks/ {emit=0}
        /^    seg_clk \*sc = g_sclk; uint32_t seg_last = g_seg;/ {emit=1}
        /^    int lost_test = gpu_lost_test\(\);/ {emit=0}
        emit {print}
    ' "$src" >"$dir/register.h"
done
cat >"$work/replay.m" <<'M'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
typedef struct { uint32_t ncm; uint16_t cm[2]; _Atomic uint64_t t[2][2]; } seg_clk;
#include "types.h"
enum { POST_RING=512, DMSH_MESH_SCRATCH_DONE=3, UBD_MAX=512, SUB_HAZ_STORAGE=3 };
static uint64_t digest, now, speed, progress, signals, published;
static unsigned mode;
static void note(uint64_t x) { digest=(digest ^ x)*0x9e3779b97f4a7c15ull; }
static uint32_t words[512], scratch[4];
static _Alignas(8) unsigned char counters[512][32];
static post_rec g_postr[POST_RING];
static post_op *g_post;
static size_t g_npost, g_postcap;
static uint64_t g_vis_acc, g_sub_ready;
static _Atomic uint64_t g_done, g_fb_done, g_sub_open, g_fence, g_rc_complete, g_ws_post[5];
static _Atomic(uint32_t *) g_mesh_scr;
static pthread_mutex_t g_post_mu = PTHREAD_MUTEX_INITIALIZER, g_done_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_cv = PTHREAD_COND_INITIALIZER;
static void (*g_active_fence_between)(void);
static seg_clk clocks[512], *g_sclk;
static uint32_t g_seg;
static NSArray *g_gml_writebacks;
static int wake;
@interface WaitEvent : NSObject
@end
@implementation WaitEvent
- (BOOL)waitUntilSignaledValue:(uint64_t)v timeoutMS:(uint64_t)ms { note(v); note(ms); return wake; }
@end
static WaitEvent *g_ev;
void dm_log(const char *fmt,...) { (void)fmt; abort(); }
#define MLOG(...) dm_log(__VA_ARGS__)
#define MDIE(...) dm_log(__VA_ARGS__)
static void *realloc_or_die(void *p,size_t n,const char *why) { (void)why; return realloc(p,n); }
uint64_t guest_ns(void) { return now; }
static uint64_t gpu_ticks(void) { return now*3; }
static int seg_ts(void) { return mode&1; }
static uint64_t sub_place(const post_rec *r,uint64_t a,uint64_t b) { note(r->fence); note(r->t_ready); note(a); note(b); return a/3; }
static uint64_t rep_ticks(const post_op *o,seg_clk *sc,uint32_t last,uint64_t a,uint64_t b,uint64_t off) {
    return (o->type==16 ? a : b)+!!sc+o->seg+last+off;
}
static void gml_writeback(NSArray *logs,uint64_t f) { note(logs.count); note(f); }
void nvn_shadow_writeback(uint64_t addr,uint64_t n) {
    note(n);
    if(n==16) { uint64_t pair[2]; memcpy(pair,(void *)addr,16); note(pair[0]); note(pair[1]); }
}
void nvn_event_publish_gpu(volatile uint32_t *p, unsigned m,uint32_t v,uint64_t f) {
    assert(g_rc_complete>=f);
    *p=v; note(m); note(v); note(f); published++;
}
void nvn_queue_gpu_progress(void) { progress++; }
static void loop_hit_complete(void *shader,const volatile uint32_t *slot,uint64_t id) { note((uintptr_t)shader); note(*slot); note(id); }
static void seg_clk_put(seg_clk *c) { note(!!c); }
static void fence_ev_raise(uint64_t f) { signals+=f; }
static void rec_wake_for_fence(uint64_t f) { note(f); }
static int ws_on(void) { return !!(mode&2); }
static int fast_wake(void) { return !!(mode&4); }
static uint64_t ws_t0(void) { speed+=1000000; return speed; }
static void ws_put(int site,uint64_t start,int blocked) { note(site); note(start); note(blocked); }
static void ws_wake(uint64_t f) { note(f+1); }
static void cbs_fly_report(uint64_t f) { (void)f; abort(); }
uint64_t mtl_completed_fence(void),mtl_last_fence(void),mtl_active_fence(void);
int mtl_wait(uint64_t,uint64_t),mtl_wait_acq(uint64_t,uint64_t);

static ubd_ent g_ubd[512];
static upd_ent updates[1024], *g_upd=updates;
static uint32_t links[1024], *g_pend_upd=links;
static int g_nupd, g_nubd, g_ubd_has_alias, g_ubd_cov_over;
static uint64_t g_ubd_ver,g_ubd_deferred,g_hu_gen,g_mdx_epoch;
static uint8_t arena[65544];
static id g_blit;
static NSMutableData *pattern;
static int enc_open(void) { return mode&8; }
static int ubd_lazy(void) { return mode&16; }
static int ubd_on(void) { return !(mode&32); }
static arena_at arena_sub_take(size_t n,__unsafe_unretained id<MTLBuffer> *b) {
    *b=(id<MTLBuffer>)pattern;
    return (arena_at){n&7,arena,n*4};
}
static size_t arena_alloc(size_t n,__strong id<MTLBuffer> *b) { *b=(id<MTLBuffer>)pattern; return n&7; }
static void ubd_note_phys(uint64_t a,uint64_t b,int empty,uint64_t *lo,uint64_t *hi) {
    note(empty); *lo=a^32; *hi=b^32;
}
static int ubd_hits_scan(uint64_t lo,uint64_t hi) {
    for(int i=0;i<g_nubd;i++) if (lo<g_ubd[i].hi && g_ubd[i].lo<hi) return 1;
    return 0;
}
static void ubd_pf_add(uint64_t a,uint64_t b) { note(a);note(b); }
static void sub_haz_span(uint64_t a,uint64_t b,unsigned f) { note(a); note(b); note(f); }
static void rc_write(uint64_t a,uint64_t n,const void *p,unsigned period) { note(a); note(n); note(*(const uint8_t *)p); note(period); }
static void post_shadow_wb(uint64_t a,uint64_t n) { note(a); note(n); }
static int pend_add(uint64_t a,uint64_t n,int k) { note(a); note(n); note(k); return mode&64 ? -1 : g_nupd; }
int mtl_addr(uint64_t a,uint64_t n,void **b,uint64_t *off) {
    *b=(__bridge void *)pattern; *off=a^n; return 1;
}
@interface NSMutableData (Fake)
@end
@implementation NSMutableData (Fake)
- (void *)contents { return self.mutableBytes; }
- (void)fillBuffer:(id)buffer range:(NSRange)r value:(uint8_t)v { assert(buffer==self); note(r.location); note(r.length); note(v); }
@end
static id<MTLBlitCommandEncoder> blit_buf(uint64_t a,uint64_t b,uint64_t lo,uint64_t hi) {
    assert(!a&&!b); note(lo); note(hi); return (id<MTLBlitCommandEncoder>)pattern;
}
static void enc_b_copy_buffer(id e,id<MTLBuffer> b,size_t off,id d,uint64_t dst,size_t n) {
    assert(e==pattern&&b==(id)pattern&&d==pattern);note(off); note(dst); note(n);
}
#include "queue.h"
static void append(uint64_t fence) {
    #include "register.h"
}
static void move_fence(void) { g_fence++; g_sub_open=0; }
void prepare(void) { pattern=[NSMutableData dataWithLength:65544]; g_ev=[WaitEvent new]; g_mesh_scr=scratch; }
void enqueue(uint64_t id,uint32_t seed) {
    @autoreleasepool {
        size_t k=id%512;
        mode=seed; g_npost=0; g_fence=id; now=id*100;
        g_sub_ready=id*77; g_sclk=seed&1 ? &clocks[k] : NULL; g_seg=seed>>16;
        clocks[k].ncm=1; clocks[k].cm[0]=1; clocks[k].t[1][1]=now+3;
        g_gml_writebacks=seed&2 ? @[@1] : nil;
        uint64_t addr=(uint64_t)&counters[k][seed&7];
        words[k]=seed;
        if(seed&128) post((post_op){.kind=1,.val=words+k,.mode=seed%3,.v=seed+1});
        int count=(seed&32)?(seed%180):0;
        for(int j=0;j<count;j++) post((post_op){.kind=4+(j&1), .addr=23, .copy_end=54+j});
        if(seed&64) post((post_op){.kind=6,.val=words+k,.vis=(void *)(uintptr_t)8});
        if(seed&8) post((post_op){.kind=2,.v=seed,.addr=addr,.type=(seed>>7)%19,.seg=seed%8});
        if(seed&16) {
            void *slots=NULL;
            int single=!!(seed&256);
            if(single) slots=(void *)CFBridgingRetain(pattern);
            else {
                vis_list *l=malloc(sizeof *l+3*sizeof(vis_slot)); l->n=3;
                for(int j=0;j<3;j++) l->s[j]=(vis_slot){(void *)CFBridgingRetain(pattern),j};
                slots=l;
            }
            post((post_op){.kind=3,.v=single,.addr=addr,.mode=seed%2,.vis=slots,.type=seed%3});
        }
        if(seed&512) post((post_op){.kind=3,.mode=VIS_ZERO});
        append(id);
    }
}
uint64_t finish(uint64_t id,uint32_t seed) {
    @autoreleasepool {
        mode=seed|4; now+=17;
        wake=!!(seed&8);
        if(seed&2) note(mtl_wait_acq(id, 1));
        else note(mtl_wait(id,0));
        note(mtl_wait(id,wake && (seed&1) ? UINT64_MAX : 1000000));
        note(mtl_wait_at(id,0,WS_ALLOC));
        uint64_t c0=seed&32?now-5:0, c1=c0?now:0;
#ifdef PORT
        feo_m1_complete(id,c0,c1,1);
        if(id>512) feo_m1_complete(id-512,0,0,1);
#else
        post_complete(id,c0,c1);
        if(id>512) post_complete(id-512,0,0);
#endif
        note(mtl_wait_at(id,0,WS_ALLOC));
        note(mtl_completed_fence()); note(mtl_last_fence());
        g_sub_open=id+1; g_active_fence_between=move_fence;
        note(mtl_active_fence()); g_active_fence_between=NULL;
        note(scratch[3]); note(published); note(g_vis_acc); note(progress); note(signals);
        for(int i=0;i<5;i++) note(g_ws_post[i]);
        assert(g_done==id&&g_fb_done==id&&g_postr[id%512].claimed);
        return digest;
    }
}
uint64_t write_step(uint64_t a,uint32_t n,uint32_t v,uint32_t flags) {
    mode=flags; g_blit=(flags&128)?pattern:nil;
    g_ubd_has_alias=(flags>>8)&1; g_ubd_cov_over=(flags>>9)&1;
    if(g_nupd>=1000 || (flags&1024)) { g_nupd=0; g_nubd=0; }
    uint8_t data[256]; memset(data,(uint8_t)v,sizeof data);
    mtl_sub_update(data,a,n%256);
    if(n%8==0) mtl_sub_fill(a,n,v);
    note(g_nupd); note(g_nubd); note(g_ubd_ver); note(g_ubd_deferred); note(g_hu_gen); note(g_mdx_epoch);
    if(g_nupd) { note(g_pend_upd[g_nupd-1]); note(g_upd[g_nupd-1].lo); note(*g_upd[g_nupd-1].cpu); }
    for(int i=0;i<g_nubd;i++) { note(g_ubd[i].lo);note(g_ubd[i].hi);note(g_ubd[i].plo);note(g_ubd[i].phi);note(g_ubd[i].gpu);note(g_ubd[i].off); }
    return digest;
}
M
for side in reference port; do
    dir="$work/$side"
    set --
    cflags=""
    if [ "$side" = port ]; then
        case ${FEO_SANITIZER:-} in
            "") ;;
            address) cflags="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
            *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
        esac
        set -- "$@" --cfg port
        cflags="$cflags -DPORT"
    fi
    "${CC:-clang}" -O2 -fobjc-arc -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function -Wno-missing-field-initializers \
        $cflags -I"$dir" -c "$work/replay.m" -o "$dir/replay.o"
    rustc "$@" --edition 2024 -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings -O native/checks/metal_m1_submit.rs \
        -Clink-arg="$dir/replay.o" -lobjc -lframework=Foundation -o "$dir/check"
    "$dir/check" >"$dir/result"
done
cmp "$work/reference/result" "$work/port/result"
echo 'Metal queue matched 6,144 submissions with early waits, late feedback, mixed reports and 4,096 ordered arena writes'
