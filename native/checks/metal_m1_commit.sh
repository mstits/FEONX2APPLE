#!/bin/sh
# Exercise the same renderer callbacks on both sides of the Rust boundary.
# Synthetic callbacks record order and model the side effects of sealing.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_commit.XXXXXXXX")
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
        /^static void sub_haz_range_\(.*\) \{/ || /^extern void feo_m1_hazard_range\(/ ||
        /^static void feo_m1_transform_end\(/ || /^static void sub_quiesce_encoders\(int land_all_ubd\) \{/ ||
        /^static int cb_write_pending\(.*\) \{/ || /^static int feo_m1_has_cb\(/ ||
        /^static void mtl_finish_gpu_at\(.*\) \{/ || /^void mtl_gpu_write_wait_fence\(.*\) \{/ {emit=1}
        /^\/\/ A submission.s CPU-side writes/ || /^static void cb_commit\(/ || /^static int fast_wake\(/ ||
        /^extern int feo_m1_fast_wake\(/ || /^#define mtl_finish_gpu\(\)/ || /^void mtl_present_flush\(void\);/ {emit=0}
        emit {print}
    ' "$src" >"$dir/driver.h"
done
awk '
    /^uint64_t mtl_sub_commit\(void\) \{/ {emit=1;next}
    /^    size_t n = g_npost;/ {emit=0}
    emit {print}
' "$work/reference/dm/gfx/nvn/nvn_mtl.m" >"$work/prefix.h"
cat >"$work/replay.c" <<'C'
#include <assert.h>
#include <stdlib.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stddef.h>
#include "nvn_obj.h"
#define MDIE(...) abort()
#define nil NULL
enum { SUB_HAZ_LC=1, SUB_HAZ_RTMD=2, SUB_HAZ_UBD=4, SUB_HAZ_RTMD_TEX=16,
       SUB_HAZ_RTMD_ALIAS=32, WS_FINISH=4, WS_DIAG=10, WS_UPALLOC=13, VIS_FOLD=1 };
static uint32_t flags;
static uint64_t trace;
static void note(uint64_t x) {trace=trace*0x9e3779b97f4a7c15ull+x;}
static int g_nlc,g_nrtmd,g_rtmd_flushing,g_nubd,g_ubd_has_copy,g_b2b_n,g_ts_pend,g_cut_copy;
static int g_nvs,g_vis_ring_i,g_sbw_over;
static uint64_t g_ubd_conflicts,g_cbgen,g_b2b_pending_gen,g_b2b_pending_hi;
static _Atomic uint64_t g_fence,g_sub_open,g_done;
static _Atomic int g_last_commit_error,g_up_pending,g_sub_thread_set;
static void *g_tf_enc,*g_side_enc,*g_cb;
typedef struct { void *buf; uint64_t fence; } vis_buf;
static vis_buf g_vis_ring[8];
static void lc_land_storage_range(uint64_t a,uint64_t b) {note(a^b);g_nrtmd=1;}
static void lc_land_tex(const tex_t *t) {note(t->L.size);g_nrtmd=1;}
static int rtmd_hits_range(uint64_t a,uint64_t b) {note(a+b);return flags&4;}
static int rtmd_overlaps_tex(const tex_t *t) {note(t->L.size+1);return flags&8;}
static int rtmd_overlaps_alias(const tex_t *t) {note(t->L.size+2);return flags&16;}
static void rt_mirror_drain(void) {note(1);g_nrtmd=0;}
static int ubd_overlaps_phys(uint64_t a,uint64_t b) {note(b-a);return flags&32;}
static void rp_end_at(const char *fn,int line) {assert(fn&&line>0);note(2);}
#define rp_end() rp_end_at(__func__,__LINE__)
static void ubd_land(void) {note(3);g_nubd=0;}
static void tf_pass_end(void) {note(4);g_tf_enc=NULL;}
static void side_end(void) {note(5);g_side_enc=NULL;}
static void enc_close_blit(void) {note(6);}
static void b2b_flush(void) {note(7);g_b2b_n=0;}
static void up_flush(void) {note(8);}
static void gmem_commit_patch(void) {note(9);}
static void lc_land(void) {note(10);g_nlc=0;}
static void rp_flush_at(const char *fn,int line) {assert(fn&&line>0);note(11);}
void treg_ghost_touch_sub(void) {note(12);}
void own_ghost_trim(void) {note(13);}
static void vc_commit(void) {note(14);}
static void treg_res_check(void) {note(15);}
void treg_finish_submission(void) {note(16);}
void dlss_retire_drain(void) {note(17);}
static void rt_preserve_bound(void) {note(18);}
static void queue_program_preserve(void) {note(19);}
static void pm_probe_commit(uint64_t fence) {note(20+fence);}
static void vis_post(uint32_t mode,uint64_t addr) {note(21+mode+addr);}
static void gw_commit(uint64_t fence) {note(22+fence);}
static void rc_commit(uint64_t fence) {note(23+fence);}
static void post_shadow_coalesce(void) {note(24);}
static int on_sub_thread(void) {return g_sub_thread_set && !(flags&0x80);}
static int b2b_range_dep(uint64_t a,uint64_t n) {note(a^n);return !!(flags&0x100);}
static int drw_valid(void) {return flags&0x200;}
static int drw_hits(uint64_t a,uint64_t n) {note(a+n);return !!(flags&0x400);}
static int pend_hits(uint64_t a,uint64_t n) {note(a-n);return !!(flags&0x800);}
static int sbw_hits(uint64_t a,uint64_t b) {note(a+b);return !!(flags&0x1000);}
static uint64_t gw_fence_since(uint64_t a,uint64_t b,uint64_t since) {note(a^b^since);return flags&0x2000 ? g_fence : 0;}
static int gw_live(uint64_t a,uint64_t b) {note(a|b);return !!(flags&0x4000);}
static int gpu_read_wait(int site) {note(site);g_cb=NULL;return 1;}
static void rec_publish(void) {note(25);}
static void up_wait_zero(_Atomic int *p,int site) {assert(p==&g_up_pending);note(26+site);}
uint64_t mtl_completed_fence(void) {return g_done;}
uint64_t mtl_active_fence(void) {return g_sub_open ? g_sub_open : g_fence;}
int feo_m1_wait_at(uint64_t id,uint64_t timeout,int site) {note(id+timeout+site);g_done=id;return 1;}
#define mtl_wait_at feo_m1_wait_at
int nvn_sparse_pool(const void *p) {return p&&!!(flags&0x8000);}
int nvn_sparse_backing_hits(const void *p,uint64_t a,uint64_t n,int (*hits)(uint64_t,uint64_t)) {
    assert(p); return hits(a+123,n) || hits(a+456,n);
}
void dm_log(const char *msg,...) {(void)msg;abort();}
#include "driver.h"
#ifdef PORT
extern uint64_t mtl_gpu_write_fence_since(uint64_t,uint64_t,uint64_t);
extern int mtl_gpu_write_pending_range(uint64_t,uint64_t),mtl_last_commit_error(void);
extern void mtl_gpu_write_wait_tex(const tex_t *);
#else
static uint64_t feo_m1_prepare_commit(int line) {
    (void)line;
    #include "prefix.h"
    return fence;
}
#endif
uint64_t run(uint32_t bits,uint64_t a,uint64_t n) {
    flags=bits;
    g_fence=(flags>>6)+100;g_done=g_fence-(flags&3);g_sub_open=flags&4?g_fence+1:0;
    g_nlc=flags&1;g_nrtmd=flags&2;g_rtmd_flushing=flags&4;g_nubd=flags&8;g_ubd_has_copy=flags&16;
    g_b2b_n=flags&32;g_ts_pend=7;g_cut_copy=1;g_sbw_over=flags&64;g_nvs=flags&128;
    g_tf_enc=flags&256?&flags:NULL;g_side_enc=flags&512?&flags:NULL;
    g_cb=flags&1024?&flags:NULL;g_cbgen=1;g_b2b_pending_gen=(flags>>17)&1;g_b2b_pending_hi=flags&2048;
    g_last_commit_error=(flags>>11)&1;g_sub_thread_set=(flags>>16)&1;
    g_vis_ring_i=flags&4096?(int)(flags%8):-1;
    tex_t t={.mem=(uint8_t *)a,.pool=(flags&8192)?(pool_t *)&flags:NULL,.L.size=n};
    sub_haz_range_(a,a+n,flags>>18);
    sub_haz_tex_(&t,flags>>23);
    if(flags&0x40000000) sub_quiesce_encoders(flags&1);
    note(feo_m1_prepare_commit(__LINE__));
    note(g_ubd_conflicts);note(g_ts_pend);note(g_cut_copy);
    if(g_vis_ring_i>=0) note(g_vis_ring[g_vis_ring_i].fence);
    note(cb_write_pending(a,n));note(mtl_gpu_write_fence_since(a,n,17));note(mtl_last_commit_error());
    note(mtl_gpu_write_pending_range(a,n));note(tex_gpu_write_fence(&t));
    mtl_gpu_write_wait_tex(&t);
    mtl_finish_gpu_at(WS_DIAG);
    return trace;
}
C
nvn=engine/dm/gfx/nvn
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
    "${CC:-clang}" -O2 -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function \
        $cflags -I"$dir" -I"$nvn" -I"$nvn/include" -c "$work/replay.c" -o "$dir/replay.o"
    rustc "$@" --edition 2024 -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings -O native/checks/metal_m1_commit.rs \
        -Clink-arg="$dir/replay.o" -o "$dir/check"
    "$dir/check" >"$dir/result"
done
cmp "$work/reference/result" "$work/port/result"
echo 'Metal submission boundaries and sparse read waits matched 16,384 state combinations'
