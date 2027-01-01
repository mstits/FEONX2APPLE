#!/bin/sh
# Exercise the pin's rectangle union, compact descriptor index and shader
# negative-cache hot path on CPU. The fixture stops at the slow-path boundary.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m6-depth.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
driver="$nvn/nvn_mtl.m"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat >"$work/pin.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#define MDIE(...) abort()
enum { REG_LOG=32768, FB_DS_DEPTH=1, FB_DS_STENCIL=2 };
static _Atomic uint64_t g_reg_gen;
extern int feo_fb_reg(uint64_t,int *,int *);
#define reg_read feo_fb_reg
extern int feo_fb_stencil(void);
#define stencil_draw_may_write feo_fb_stencil
static uint64_t pool_gen_cur(void) {return 45;}
static uint64_t fbc_gen_load(void) {return 97;}
static struct {
    int rast_discard, has_vp, tex_base;
    struct {int dt,dw,st;} ds;
    struct {uint32_t mask;} chmask;
    int st_wmask[2]; float vp[1][4];
} S;
static struct {struct {int depth;} rt;} R;
@interface NvShader : NSObject {
@public
    int layer_out,viewport_mask;
    uint64_t fb_c_pass,fb_c_setrt,fb_c_agen,fb_c_fgen,fb_c_spass,fb_c_ugen,fb_c_rcg,fb_c_ubdv,fb_c_pgen;
    int fb_c_np,fb_c_tb;
    int fb_c_cmask,fb_c_has_depth,fb_texu_mask;
    struct {int color_known,color_mask;} rf;
}
@end
@implementation NvShader @end
@interface NvProg : NSObject { @public NvShader *sh[2]; }
@end
@implementation NvProg @end
static int g_pend_over,g_sbw_over,g_npend,g_enc,g_fb_rebind,g_fb_n,missed;
static uint64_t g_setrt_n,g_fb_pass,g_stat_pass,g_fb_pool_seq,g_draw_seq,g_ubo_rc_gen,g_ubd_ver;
static uint64_t g_args_gen[2],g_args_ugen[2],g_ubo_sgen[2][16];
static uint32_t g_fb_wmask,g_fb_dwrote,g_fb_rmask,g_fb_dread;
static void fb_prepare_slow(__unsafe_unretained NvProg *pr) { missed=1; }
OBJC
sed -n '
    /^static void \*realloc_or_die(/,/^}/p
    /^static int fmt_depth(/p
    /^static struct { uint32_t cfmt/,/} g_pass;/p
    /^typedef struct { int ok, view_pkg;/,/^static treg_t \*g_treg;/p
    /^typedef struct { uint64_t ser, bar, tbar/,/^static fb_cache_t g_fbc/p
    /^static int g_fbd_mode/p
    /^static void fbd_full_pass(/,/^static void fbd_report(/{ /^static void fbd_report(/!p; }
    /^static inline int fb_texu_clean(/,/^}/p
    /^static int \*g_depth_tids,/,/^\/\/ Copy the pool table/p
    /^static inline .* void fb_prepare(/,/^}/p
' "$driver" >>"$work/pin.m"
cat >>"$work/pin.m" <<'OBJC'
fb_cache_t *pin_cache(void) {return g_fbc;}
void pin_write(const typeof(g_pass) *p, MTLScissorRect sc, const float *vp, int full) {
    g_pass=*p;
    g_fbd_any=R.rt.depth=g_pass.hd=S.ds.dt=S.ds.dw=1;
    S.has_vp=vp!=NULL;
    if(vp) memcpy(S.vp[0],vp,sizeof S.vp[0]);
    fbd_draw_note(nil,MTLPrimitiveTypeTriangle,sc,full);
}
const int *pin_index(treg_t *r, int n, uint64_t gen, int *count) {
    g_treg=r;g_ntreg=n;g_reg_gen=gen;depth_tids_sync();
    *count=g_ndepth_tids;
    return g_depth_tids;
}
void pin_fast(const uint32_t *x, uint32_t *out) {
    static NvProg *p;
    if(!p) {p=[NvProg new];p->sh[1]=[NvShader new];}
    NvShader *s=p->sh[1];
    g_pass.serial=s->fb_c_pass=1;
    g_setrt_n=s->fb_c_setrt=17;
    g_args_gen[1]=s->fb_c_agen=24;
    s->fb_c_fgen=97;
    g_fb_pass=g_stat_pass=s->fb_c_spass=49;
    g_ubo_rc_gen=s->fb_c_rcg=59;
    g_ubd_ver=s->fb_c_ubdv=67;
    s->fb_c_pgen=45;
    g_npend=s->fb_c_np=7;
    S.tex_base=s->fb_c_tb=31;
    g_args_ugen[1]=43;
    s->fb_c_ugen=34;
    s->fb_texu_mask=x[0]&65535;
    s->fb_c_cmask=(x[0]>>16)&255;
    s->fb_c_has_depth=x[0]>>24;
    S.chmask.mask=x[1];s->rf.color_known=1;s->rf.color_mask=x[2];
    S.rast_discard=x[3]&1;S.ds.dt=S.ds.dw=x[3]&2;S.ds.st=x[3]&4;
    g_fb_wmask=x[4];g_fb_dwrote=x[5];
    for(int k=0;k<16;k++)g_ubo_sgen[1][k]=(x[6]>>k&1)?35:31;
    g_enc=1;g_fb_n=3;g_draw_seq=85;missed=0;
    g_fb_rebind=x[7]==1;g_fb_pool_seq=x[7]==2?85:0;
    g_pend_over=x[7]==3;g_sbw_over=x[7]==4;
    if(x[7]==5)g_setrt_n++;
    if(x[7]==6)g_npend++;
    if(x[7]==7)S.tex_base++;
    if(x[7]==8)g_ubd_ver++;
    fb_prepare(p);
    out[0]=!missed;out[1]=g_draw_seq;out[2]=g_fb_n;out[3]=g_fb_wmask;out[4]=g_fb_dwrote;out[5]=s->fb_c_ugen;
}
OBJC
"${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
    -Wno-unused-variable -Wno-unused-parameter -I"$nvn" -I"$nvn/include" $san -c "$work/pin.m" -o "$work/pin.o"
cp native/metal_m6_depth.rs "$work/check.rs"
cat >>"$work/check.rs" <<RS
#[path="$PWD/native/checks/metal_m6_depth.rs"] mod trials;
fn main(){trials::run();}
RS
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    -Clink-arg="$work/pin.o" -lframework=Foundation "$work/check.rs" -o "$work/check"
"$work/check"
