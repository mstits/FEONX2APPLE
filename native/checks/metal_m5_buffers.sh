#!/bin/sh
# Exercise the actual replay code on both sides of the Rust migration using
# CPU-backed buffers. Both use the same synthetic slots, descriptors and pools.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m5_buffers.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
install=${FEO_INSTALL:-target/release/feo-install}
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
awk '/^typedef struct .*} pool_ent;/ || /^typedef struct .*} pc_ent;$/ {print}' "$nvn/nvn_mtl.m" >"$work/types.h"
cat >"$work/test.m" <<'OBJC'
#import <Metal/Metal.h>
#import <mach/mach_time.h>
#import <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "nvn_gmem_map.h"
#include "nvn_border.h"
#include "types.h"

static uint32_t flags;
#define bit(n) ((flags >> (n)) & 1u)
static uint64_t trace;
static void note(uint64_t value) { trace = trace * 1000003 + value; }
#define MDIE(...) abort()
#define MLOG(...) ((void)0)
#define RED_ONCE(index,...) note(index)
#define res_add(b) note((b).gpuAddress)
#define res_commit() note(77)
#define defer_obj_release(b) note((b).length)
static void *realloc_or_die(void *p, size_t n, const char *name) { void *q = realloc(p,n); if (!q) abort(); return q; }

@interface TestBuffer : NSObject
@property(nonatomic,readonly) void *contents;
@property(nonatomic,readonly) NSUInteger length;
@property(nonatomic,readonly) uint64_t gpuAddress;
@end
@implementation TestBuffer
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(NSUInteger)options {
    static uint64_t next = 0x700000000;
    TestBuffer *b = [TestBuffer new]; b->_contents = calloc(1,n); b->_length = n;
    b->_gpuAddress = next; next += 0x400000; return (id<MTLBuffer>)b;
}
- (void)dealloc { free(_contents); }
@end
@interface NvShader : NSObject {
@public nvn_refl rf; uint32_t sb_ro, *cb_ext, ub_fix_short[16], ub_fix_need[16];
    uint8_t ub_fix_reg[16], ub_fix_init, ub_fix_n, logged, bd_sampu; char key[24]; uint64_t cbs_seen; uint32_t cbs_runs; _Atomic uint32_t sb_live;
}
@end
@implementation NvShader @end
static TestBuffer *g_dev;
static id<MTLBuffer> input, arena;
static os_unfair_lock g_mu = OS_UNFAIR_LOCK_INIT, g_rmu = OS_UNFAIR_LOCK_INIT;
static struct {
    p_bind_buf ubo[7][16], ssbo[7][16]; uint16_t ubo_set[7];
    uint64_t tex[7][256], samp[7][128]; uint8_t push[2][2048]; int tex_base, samp_base;
} S;
static _Atomic uint64_t g_gptr_bindings, g_gptr_reads, g_gptr_added, g_gptr_bytes;
static _Atomic uint64_t g_pool_gen, g_reg_gen, g_ser_gen, g_fbc_gen, g_fence;
static _Atomic int g_gmem_need_radix, g_border_any = 1, g_has_rect_tex;
static int g_gmem_active, g_pool_res_n, g_npool, g_nbig;
enum { REACH_SPAN=3, NTEX=256, SAMP_POOL_ZERO=-1, DMY_NT=16, UBQ_MAX=4096, SBQ_MAX=131072, GSR_N=16384 };
static pool_ent g_pools[16]; static int g_pidx[16];
static struct { int full; uint64_t lo,hi; } g_big[1];
static int big_can_drain_now(void) { return 0; }
static void big_prepare_gmem(void) {}
#define big_full_locked(...) abort()
static void pidx_sort(void) {}
static int addr_meets(uintptr_t lo, uintptr_t hi) { return (lo>>12)%7 || bit(1); }
static int pool_vtex_skippable_locked(const pool_ent *p) { return p->flags & 1; }
static void pool_materialize(pool_ent *p) { p->gpu = arena.gpuAddress + p->base; p->buf = arena; }
static int big_of(uint64_t ptr) { return -1; }
static int pool_held_base(uint64_t ptr, int n) { return g_npool ? (ptr >> 8) % g_npool : -1; }
static void mtl_vtouch_add(const void *a, uint64_t n) { note(n); }
static void mtl_pool_addressed(const void *a, uint64_t n) { if (bit(3)) ++g_pool_gen; }
static int pend_read(uint64_t a, uint64_t n, void *dst, int *kind) {
    uint64_t u = 0x00404000; memcpy(dst, &u, 8); return bit(8);
}
static int nvn_host_readable(uint64_t a, uint64_t n) { return !bit(12); }
static int mtl_addr_known(uint64_t a, uint64_t n) { return !bit(18); }
#include "map.h"

typedef struct {
    uint64_t addr; uint32_t len, gen; uint64_t gpu; uint8_t *cpu; void *buf; uint32_t copy_len; uint8_t state;
} ubq_slot, sbq_slot;
typedef struct { uint64_t done; ubq_slot *slot; uint32_t cap, n, gen; } mtl_ubq, mtl_sbq;
static mtl_ubq *g_ubq_cur_tab, *g_sbq_cur_tab;
static struct { uint64_t fence, lo, hi; } g_gsr[GSR_N];
static pthread_mutex_t g_gsr_mu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_gsr_n, g_sbq_gpu, g_sbq_used, g_ubp_ready;
static int g_gml_on, g_sbw_over, g_pend_over, g_nubd, g_npend, g_pc_rep_tp=1;
static uint64_t g_ubo_rc_gen, g_wr_epoch, g_ubd_ver, g_ub_short, g_sub_serial, g_arena_epoch, g_cbsize_gen[7];
static uint32_t g_pend_gen, g_sbw_gen;
static int g_dsp_game_bar, g_sb_flip;
static int pc_tp(void) { return !bit(11); }
static uint64_t pool_gen_cur(void) { return g_pool_gen; }
static uint64_t nvn_sparse_gen_fast(void) { return g_ubo_rc_gen; }
static int mtl_ub_snap_mode(void) { return flags % 3; }
static int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) { *lo = a; *hi = a + (bit(4) ? 200 : 4096); return !bit(7); }
static int mtl_addr(uint64_t a, uint64_t n, void **b, uint64_t *off) {
    *b = (__bridge void *)input; *off = 0; return !bit(15);
}
static int mtl_gpu_addr(uint64_t a, uint64_t n, void **b, uint64_t *off, uint64_t *gpu) {
    *gpu = input.gpuAddress; return mtl_addr(a,n,b,off) && (!bit(13) || n <= 192);
}
static int pend_hits(uint64_t a, uint64_t n) { return bit(16); }
static int pend_last(uint64_t a, uint64_t n) { return pend_hits(a,n) && g_npend ? 0 : -1; }
static int pend_read_at(int at, uint64_t a, uint64_t n, void *out, int *kind) {
    *kind = 2; if (!bit(22)) return 0; memset(out, 0x55, n); return 1;
}
static int sbw_hits(uint64_t a, uint64_t e) { return bit(9); }
static int hw_sub_hits(uint64_t a, uint64_t e) { return bit(10); }
static int ubd_hits(uint64_t a, uint64_t e) { return bit(6); }
static int ubd_covers(uint64_t a, uint64_t e) { return bit(8); }
static void ubd_read(uint64_t a, size_t n, void *out) { memset(out,0x21,n); }
static uint64_t ubd_shadow(uint64_t lo, uint64_t hi) { return 0x400000; }
static int gw_live(uint64_t a, uint64_t e) { return bit(17); }
int nvn_sparse_read_alias(uint64_t a, uint64_t e) { return bit(21); }
static int ubp_get(uint64_t a, uint64_t e, uint64_t *gpu, const uint8_t **cpu) {
    *cpu = input.contents; *gpu = 0x600000; return bit(19);
}
static int ubp_shadow(uint64_t a, uint64_t e, uint64_t *gpu, const uint8_t **cpu) { return ubp_get(a,e,gpu,cpu); }
static void ubc_wait(uint64_t n) { note(101); }
#define ubwp_since(...) 0
#define ubwp_since_exact(...) 0
#define sbw_hits_exact sbw_hits
static int tex_slot0_id(void) { return bit(13) ? S.tex_base : -1; }
static uint64_t bound_handle(uint64_t h) {
    uint32_t t = h & 0xfffff, s = (uint32_t)h >> 20;
    return (t ? t + (uint64_t)S.tex_base : 0) | (s ? s + (uint64_t)S.samp_base : 0) << 20;
}
static uint64_t bound_tex(int st, int r) { return r < 256 ? bound_handle(S.tex[st][r]) : 0; }
static uint64_t c2_handle(int st, unsigned off) { return bound_tex(st, (off>>3)&255); }
static int bound_samp_id(uint64_t h) { return h && !(h>>20) ? -1 : (int)(h>>20); }
static int bound_tex_id(uint64_t h) { return !h ? -1 : h & 0xfffff ? (int)(h & 0xfffff) : tex_slot0_id(); }
static uint64_t g_args_gen[7], g_sub_reg_gen, g_treg_trans_gen, g_psnap_gen;
static uint64_t fbc_gen_load(void) { return g_fbc_gen; }
static int sw_mode(const char *name, int mode) { return 0; }
static int sw_on(int mode) { return 0; }
static int g_nsreg = 64; static samp_par *g_sreg; static uint8_t *g_sreg_ok;
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
static uint64_t allocations;
static arena_at arena_take_u(size_t n, __unsafe_unretained id<MTLBuffer> *b) {
    *b = arena; memset(arena.contents, 0xbc, n);
    return (arena_at){0, arena.contents, arena.gpuAddress + 4096 * ++allocations};
}
static arena_at arena_take(size_t n, __strong id<MTLBuffer> *b) {
    __unsafe_unretained id<MTLBuffer> out; arena_at at=arena_take_u(n,&out); *b=out; return at;
}
static uint64_t cb_len(NvShader *sh, int reg, uint64_t n) { return sh->cb_ext && sh->cb_ext[reg] ? MIN(n,sh->cb_ext[reg]) : n; }
static const pc_ent *pc_get(uint64_t a, uint64_t n) { return NULL; }
static int pc_holds(const pc_ent *p,uint64_t a,uint64_t n) { return a+n<=p->end; }
static int vbp_lookup(uint64_t gen,uint64_t a,uint64_t n,pc_ent *p,uint64_t *gpu) { return 0; }
static void vbp_insert_addr(uint64_t gen,uint64_t a,const pc_ent *p) {}
static id<MTLBuffer> zero_bank(void) { return arena; }
static uint64_t zero_bank_gpu(void) { return 0x81000000; }
#define dm_gfx_addr_note(...) ((void)0)
#define blit_buf(...) 0
static void enc_b_copy_buffer(int blit, id<MTLBuffer> src, uint64_t off, id<MTLBuffer> dst, uint64_t at, uint64_t n) {
    memcpy((uint8_t *)dst.contents+at,(uint8_t *)src.contents+off,n); g_wr_epoch++;
}
static void sub_fill_buffer(uint64_t addr, uint64_t n, uint32_t value, void *buf, uint64_t off) { note(value); }
uint64_t nvn_sparse_gen(void) { return bit(15) ? 0 : g_sub_serial; }
const uint8_t **nvn_sparse_buffer_pages(uint64_t a, uint64_t *size, uint64_t direct) {
    if (bit(10)) return NULL;
    const uint8_t **p = calloc(8,sizeof *p); p[0] = input.contents; return p;
}
static uint64_t sp_pages_n(uint64_t a,uint64_t n) { return ((a+n+4095)>>12)-(a>>12); }
#include "uniform.h"
OBJC
cat >>"$work/test.m" <<'OBJC'
static uint32_t g_tu_now;
static int g_ntreg = 256, g_res_check_on, g_ubp_idx[1];
static struct { uint64_t serial; } g_pass;
static struct { int ok, gone, retired; void *view; tex_t t; uint32_t used; uint64_t transient_sub; } g_treg[256];
static uint64_t g_dummy_tex_rid[DMY_NT][4], g_srid_g[64];
static uint64_t dummy_samp_rid(void) { return 777; }
static int dummy_tex(int type, int format) { return 1; }
static int samp_known(int id) { return id>=0 && id<64; }
static int samp_fast(int id) { return id%4; }
static int treg_is_rect(int id) { return id%7==2; }
static int samp_rect(int sid,int border,uint64_t *out) { *out = sid + 100; return 1; }
static uint64_t samp_rid(int sid) { return sid+200; }
static int tex_storage_live(const tex_t *t) { return 1; }
static int treg_fam_valid(int tid,id<MTLTexture> t) { return tid%11 != 4; }
static uint64_t tex_fast_rid_meta(int tid, void **out, uint8_t *vtt, void *unused) {
    *out=(__bridge void *)input; *vtt=2; return tid+300;
}
static id<MTLTexture> tex_fit_view(int tid, id<MTLTexture> t, MTLTextureType tt, uint64_t *rid) {
    *rid=tid+400; return tid%13 ? t : nil;
}
static uint32_t tbuf_lead(int tid, id<MTLTexture> t) { return tid&63; }
static unsigned treg_levels(int tid) { return tid%3; }
static int nvn_aniso_tex(unsigned n) { return n>1; }
static int pend_since(uint64_t a, uint64_t b, int n, int *out) { return bit(2); }
#define res_check(...) ((void)0)
#include "tables.h"
#include "slots.h"
#undef MLOG
#include <stdarg.h>
static void event(const char *format, ...) {
    char msg[8192];
    va_list args;
    va_start(args, format);
    vsnprintf(msg, sizeof msg, format, args);
    va_end(args);
    for(const char *p=msg; *p; ++p) note((unsigned char)*p);
}
#define MLOG(...) event(__VA_ARGS__)
enum { ZA_SHOW = 4, ZA_TEXT = 176 };
static char g_za[ZA_SHOW][ZA_TEXT]; static uint32_t g_za_n; static uint64_t g_za_total;
typedef struct cbs_list cbs_list;
#define gpu_err_only_victim(...) 0
#include "diagnostics.h"
static uint64_t g_hu_gen, g_rc_change_gen, g_drain_sub, g_drain_gen;
static _Atomic uint64_t g_sub_serial_pub;
static int g_drw_over, g_vk_n, g_sbw_w;
static void *g_rc_reports;
static int pool_peek(uint64_t a) { return g_npool ? (int)((a>>12)%g_npool) : -1; }
static void nvn_shadow_writeback(uint64_t a, uint64_t n) { note(a); note(n); }
uint64_t nvn_shadow_gen(void) { return g_ubd_ver; }
int nvn_shadow_active(void) { return bit(4); }
int nvn_shadow_arm_gml(const uint64_t *lo, const uint64_t *hi, const uint8_t *hot, int n) {
    for (int i=0;i<n;i++) { note(hi[i]-lo[i]); note(hot[i]); }
    if (bit(8)) g_ubd_ver++;
    return bit(6);
}
static void drw_note(uint64_t lo,uint64_t n) { note(lo); note(n); g_drw_over = bit(12); }
static void rc_gpu_write_ranges(const uint64_t *lo,const uint64_t *hi,int n) { note(n); }
static void vk_gpu_write_ranges(const uint64_t *lo,const uint64_t *hi,int n) { note(n+1); }
static void ubd_dirty_ranges(const uint64_t *lo,const uint64_t *hi,int n) { note(n+2); }
static int gwi_put(int *w,const uint64_t *lo,const uint64_t *hi,size_t step,int n,uint64_t fence) {
    note(n+3); return bit(5);
}
#define sbw_note(...) note(718)
#define clock_gettime_nsec_np(...) 15000000ULL
#include "learn.h"
#undef clock_gettime_nsec_np
static void exercise_logs(uint32_t iteration) {
    static id<MTLBuffer> bitmap;
    if (!bitmap) bitmap = [g_dev newBufferWithLength:GML_BYTES options:0];
    memset(bitmap.contents,0,GML_BYTES);
    for(int i=1;i<g_gmem_n;i++) if((i+iteration)%3) ((uint32_t *)bitmap.contents)[i>>5] |= 1u<<(i&31);
    g_sub_serial_pub = g_sub_serial; g_vk_n=bit(10); g_drain_sub=g_sub_serial; g_drw_over=0;
    g_rc_reports=bit(13) ? &g_rc_change_gen : NULL;
    g_rc_change_gen += bit(4); g_drain_gen += bit(7); g_pend_gen += bit(5);
    NvGmlLog *log=[NvGmlLog new]; log->b=bitmap; log->map=g_gmem_buf; log->predicted=bit(11);
    note(gml_take(g_gmem_buf));
    gml_writeback(@[log,log],g_fence);
    for(int i=0;i<3;i++) note(gml_take(g_gmem_buf));
    note(g_gml_logs); note(g_gml_miss); note(g_gml_gen); note(g_gml_n); note(g_gml_snap_key);
    note(g_sbw_gen); note(g_ubo_rc_gen); note(g_hu_gen); note(g_sbw_over); note(g_gml_arm_hit);
}
static void exercise_feedback(NvShader *sh, uint32_t seed) {
    g_za_n=seed%6; g_za_total+=g_za_n;
    for (int i=0;i<ZA_SHOW;i++) snprintf(g_za[i],ZA_TEXT,"test address %d",i);
    int count=seed%251;
    for (int i=0;i<count;i++) {
        sh->cbs_seen=0;
        snprintf(sh->key,sizeof sh->key,"shader%u",(i+seed)%401);
        cbs_note(sh); cbs_note(sh);
    }
    cbs_list *list=cbs_take();
    cbs_fly_put(seed,list);
    ind_fly_put(sh->key,seed,8,(__bridge void *)input);
    cbs_fly_report(seed); cbs_fly_report_trylock(g_fence+1);
    cbs_feedback(list,(NSError *)input,"synthetic");
    note(g_cbs_tally_n); note(g_cbs_failures);
}

static void digest(const void *p, size_t n) {
    const uint8_t *b = p;
    for (size_t i=0; i<n; i++) note(b[i]);
}
uint64_t run_buffers(uint32_t iteration, uint32_t mode, const uint64_t *handles) {
    @autoreleasepool {
        static NvShader *sh;
        if (!sh) {
            sh = [NvShader new]; g_dev = [TestBuffer new];
            input = [g_dev newBufferWithLength:65536 options:0];
            arena = [g_dev newBufferWithLength:131072 options:0];
            g_sreg = calloc(64,sizeof *g_sreg); g_sreg_ok = calloc(64,1);
            for(int i=0;i<64;i++) {
                g_sreg_ok[i]=i%3!=0; g_sreg[i].ws=5; g_sreg[i].border[0]=0.5;
                g_srid_g[i]=i%9 ? 0 : i+500;
            }
            for(int i=0;i<DMY_NT;i++) for(int j=0;j<4;j++) g_dummy_tex_rid[i][j]=900+4*i+j;
        }
        trace=0; flags=mode;
        int st = iteration%7;
        ++g_pool_gen; ++g_reg_gen; ++g_ser_gen; ++g_arena_epoch; ++g_sub_serial; ++g_fence;
        ++g_ubo_rc_gen; ++g_cbsize_gen[st]; ++g_args_gen[st]; ++g_tu_now; ++g_treg_trans_gen;
        memcpy(input.contents,handles,4096);
        memcpy(S.tex[st],handles,sizeof S.tex[st]); memcpy(S.samp[st],handles+32,sizeof S.samp[st]);
        S.tex_base = (mode>>25)&7; S.samp_base=(mode>>27)&15;
        g_sbw_over = bit(23); g_pend_over=bit(24); g_gml_on=bit(25); g_npend=bit(26); g_nubd=bit(27);
        g_has_rect_tex = bit(18);
        nvn_rbind bindings[16]={0};
        sh->rf.b=bindings; sh->rf.nb=1+iteration%16; sh->rf.border=1; sh->bd_sampu=0;
        sh->rf.sblen_fits=1; sh->sb_live=0; sh->ub_fix_init=0; sh->logged=0;
        uint32_t extents[16]={0};
        sh->cb_ext=bit(14) ? extents : NULL;
        for (int i=0;i<16;i++) {
            uint64_t size=(uint64_t[]){0,8,128,192,256,304,640,1024,4096,6144}[(iteration+i)%10];
            S.ubo[st][i]=(p_bind_buf){st,i,(uintptr_t)input.contents,size};
            S.ssbo[st][i]=S.ubo[st][i]; extents[i]=128;
            bindings[i]=(nvn_rbind){.kind=NVN_RB_CBUF,.reg=i,.fixw=(uint16_t)(1+((mode>>(i%8))%200))};
        }
        S.ubo_set[st]=mode;
        note(ub_padded_prepare_sh(sh,st,0)); note(ub_padded_prepare_sh(sh,st,1));
        __unsafe_unretained id<MTLBuffer> output=nil;
        for(int i=0;i<16;i++) {
            for(int repeat=0;repeat<2;repeat++) {
                note(cbuf_slot_u(sh,st,bindings+i,g_pool_gen,&output));
                note(output.gpuAddress);
            }
            note(cbsize_table_u(st,&output));
            note(g_ubpad_blits); note(g_ubs_made); note(g_ubs_bytes); note(g_ubs_reused); note(g_ubs_direct);
            note(g_ub_short); note(g_gsr_n); digest(arena.contents,64);
            bindings[i].kind=(int[]){NVN_RB_SAMP,NVN_RB_SAMPT,NVN_RB_SAMPI,NVN_RB_SAMPU}[(mode+i)%4];
            bindings[i].off=(mode+i)%24; bindings[i].sreg=(i%5==0 ? 255 : (i+2)%16);
            bindings[i].soff=i%5 ? i+1 : 0; bindings[i].raw_id=(i&1); bindings[i].bw=1;
        }
        for(int pass=0;pass<3;pass++) {
            ubo_local_rc rc={0};
            if (pass==1) { ++g_npend; ++g_args_gen[st]; }
            if (pass==2) { ++g_reg_gen; ++g_ubo_rc_gen; }
            for (int i=0;i<16;i++) {
                nvn_rbind *b=bindings+i;
                note(ubo_handle(st,b->reg,b->off)); note(ubo_local_handle(&rc,st,b->reg,b->off));
                note(ubo_bind_handle(st,b)); note(ubo_local_bind_handle(&rc,st,b));
                note(sampu_id(st,b,pass-1)); note(sampu_id_rc(&rc,st,b,pass-1));
                note(bind_sid(st,b)); note(bind_sid_rc(&rc,st,b)); note(samp_tex_id(sh,st,b));
            }
            note(border_need(sh,st)); note(sh->bd_sampu); note(border_need(sh,st));
        }
        for(int i=0;i<256;i++) {
            g_treg[i].ok=i%5; g_treg[i].retired=i%7==3; g_treg[i].t.serial=i+87;
            g_treg[i].transient_sub=i&1 ? g_sub_serial : 0;
        }
        nvn_rbind b={.kind=bit(4) ? NVN_RB_SAMPH : NVN_RB_TEXH, .reg=iteration%16,
            .off=8*(iteration%3),.dtt=bit(5)?9:2,.dpf=iteration%4,.soff=bit(6)?9:0,.sreg=255};
        for(int i=0;i<6;i++) {
            if(i==2) { ++g_pass.serial; ++g_arena_epoch; }
            if(i==3) ++g_reg_gen;
            if(i==4) { ++g_npend; ++g_treg_trans_gen; }
            if(i==5) ++g_sub_serial;
            note(htab_gpu(st,&b,&output));
            note(g_htab_last->n); note(g_stat_htab_builds); note(g_stat_htab_reads); note(g_psnap_gen);
            digest(g_htab_last->ser,8*g_htab_last->n);
            digest(g_htab_last->elems,8*(g_htab_last->n+1));
            if(b.kind==NVN_RB_TEXH && b.dtt==9) digest(g_htab_last->lead,4*(g_htab_last->n+1));
        }
        for(int i=0;i<256;i++) note(g_treg[i].used);
        uint32_t lengths[192]={0};
        b.kind=bit(7)?NVN_RB_SBUFP:NVN_RB_UBOP;
        b.sbx=1+iteration%32;
        sblen_put_len(lengths,&b,((uint64_t)mode<<8)|12,iteration*7);
        sb_note(sh,&b,&S.ubo[st][b.reg],mode%512); note(sh->sb_live);
        sb_note_addr(sh,&b,mode,bit(9),bit(10)); note(sh->sb_live);
        storage_initial_store(&S.ubo[st][b.reg],iteration%20,mode);
        for (int i=0;i<2;i++) note(sbuf_sparse(lengths,&b,0x18000+4*(mode%1024),12000,mode%15000));
        digest(lengths,sizeof lengths); note(g_sbuf_epoch);
        if (iteration<256) {
            g_npool=iteration%16;
            for(int i=0;i<g_npool;i++) {
                uint64_t lo = (iteration%8==2 && i==g_npool-1 ? 1ull<<41 : 0) + 0xfffe0000ull + 0x9000*i;
                g_pidx[i]=i;
                g_pools[i]=(pool_ent){.lo=lo,.hi=lo+4096*(1+((mode>>i)%13)),.base=lo,.reach=(mode>>(i%16))&3,.flags=bit(i)};
            }
            id<MTLBuffer> map=gmem_map_ex(bit(0));
            note(map.length); digest(map.contents,map.length); note(g_gmem_n);
            ++g_pool_gen; note(gmem_map_ex(0).gpuAddress);
        }
        struct nvn_gptr sites[16]={0};
        for (int i=0;i<16;i++) { sites[i].reg=i; sites[i].off=8*i; }
        sh->rf.gptr=sites; sh->rf.ngptr=16;
        gmem_discover(sh,st); gmem_discover(sh,st); note(g_gptr_reads); note(g_gptr_bytes);
        sh->rf.gptr=NULL; sh->rf.b=NULL; sh->cb_ext=NULL;
        exercise_feedback(sh,iteration); exercise_logs(iteration);
        return trace;
    }
}
OBJC
for side in reference port; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    driver=metal_driver
    if [ "$side" = reference ]; then driver=metal_driver_pr23; fi
    for part in formats metal_ops "$driver"; do "$install" adapt "$part" "$work"; done
    source="$stage/nvn_mtl.m"
    awk '/^static id<MTLBuffer> g_gmem_buf,/{show=1} /^\/\/ An argument block holds/{show=0} show' "$source" >"$work/map.h"
    awk '
        /^enum \{ CB_MISS_MAX =|^extern int feo_m5_missing/{show=1}
        /^static inline unsigned treg_levels/{show=0}
        /^static int samp_tex_id\(/{show=1}
        /^\/\/ pso_key.border of a draw/{show=0}
        show
    ' "$source" >"$work/uniform.h"
    awk '/^#define HTAB_SNAPS/{show=1} /^static uint32_t g_dispatch_dim\[/{show=0} show' "$source" >"$work/tables.h"
    awk '/^static inline uint64_t ub_bound\(/{show=1} /^\/\/ Whether a block of sh can be patched/{show=0} show' "$source" >"$work/slots.h"
    awk '
        /^typedef struct .*volatile uint32_t .*} post_op;/ { print }
        /^static int post_shadow_order\(/ { emit = 1 }
        /^\/\/ A draw can name the same writable buffer/ { emit = 0 }
        /^@interface NvGmlLog :|^@implementation NvGmlLog @end/ { print }
        /^enum \{ GML_WORDS =/ { emit = 1 }
        /^    if \(!b\) \{ b = \[g_dev newBufferWithLength:GML_BYTES/ && emit {print "    return shadow; }";exit}
        emit { print }
    ' "$source" > "$work/learn.h"
    awk '
        /^enum \{ CBS_KEY =/{show=1}
        /^\/\/ A uniform slot bound shorter/{show=0}
        /^#define CBS_FLY 64/{show=1}
        /^typedef struct \{$/{show=0}
        show
    ' "$source" >"$work/diagnostics.h"
    "${CC:-clang}" -fobjc-arc -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -Wno-unused-variable -Wno-unused-but-set-variable \
        -I"$nvn" -I"$nvn/include" -I"$work" -c "$work/test.m" -o "$work/$side.o"
    rustc --edition=2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -Clink-arg="$work/$side.o" \
        -lobjc -lframework=Foundation native/checks/metal_m5_buffers.rs -o "$work/$side"
    "$work/$side" >"$work/$side.out"
done
nm -uj "$work/port.o" > "$work/imports"
for name in directory discover prepare slot sizes read sampler pair border table sparse bounded store tally flight collect notify writeback; do
    grep -qx "_feo_m5_$name" "$work/imports"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal raw memory directories matched 256 scenarios and uniform replay, sparse storage and handle tables matched 1024 cases'
