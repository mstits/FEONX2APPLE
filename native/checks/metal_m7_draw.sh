#!/bin/sh
# Run both sides through identical CPU-only recording and buffer callbacks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m7_draw.XXXXXXXX")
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
extract() {
    awk '
        /^extern uint32_t feo_draw_colors\(/ {print}
        /^static uint32_t draw_color_writes\(/ {emit=1}
        /^static void draw_\(const p_draw \*dw, const p_draw_idx \*di\);/ {emit=0}
        /^static __attribute__\(\(noinline\)\) uint8_t ad_sh_flags_build\(/ {emit=1}
        /^static uint64_t g_ad_seen_pass/ {emit=0}
        /^typedef struct .*feo_draw_reflection;/ {emit=1}
        /^feo_draw_reflection feo_draw_reflect\(/ {emit=1}
        /^static feo_draw_stages draw_stages/ {emit=0}
        /^extern feo_draw_mask feo_draw_access\(/ {emit=1}
        /^int feo_draw_tid\(/ {emit=0}
        /^_Static_assert\(sizeof\(p_draw\) == 48 && sizeof\(p_draw_idx\) == 56 && sizeof\(arena_at\) == 24/ {emit=1}
        /^static void draw_issue\(/ {emit=1}
        /^\/\/ Read marks in a probe frame/ {emit=0}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/draw.h"
    awk '
        /^static struct \{ unsigned ok; uint32_t sref, sref_b;/ {emit=1}
        /^static unsigned g_ed_dirty/ {emit=0}
        /^    NSUInteger width, height, area_width, area_height;/ {print "typedef struct {"; emit=1}
        /^static void draw_body\(const p_draw .*\{$/ {emit=0}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/raster.h"
    if [ "$1" = "$stage" ]; then return; fi
    awk '
        /^        if \(ed_need\) \{/ {emit=1; next}
        /^            if \(!g_wl.on && !S.dbnd.on && pc_tp/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/state.h"
    test -s "$work/state.h"
}

cat > "$work/record.m" <<'OBJC'
#import <Metal/Metal.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "nvn_dbnd.h"
#include "nvn_primitive.h"

#ifdef ADAPTED
#define TEST draw_after
#define HOST
#else
#define TEST draw_before
#define HOST static
#endif
enum { NTEX = 256, MDX_SLOTS = 65536 };
#define MTL_LEN_UNKNOWN UINT64_MAX
static uint64_t bits, trace;
#define FLAG(i) ((bits >> (i)) & 1)
static void note(uint64_t value) { trace = (trace ^ value) * 1099511628211ull; }
#define RED_ONCE(n, ...) note(1000+(n))
#define PD(...) note(500)
#define MLOG(...) ((void)0)
static uint64_t g_stat_pass, g_stat_draw, g_ua_rp_bar, g_fb_bar, g_mdx_fast;
static uint64_t g_md_masked_calls, g_md_masked, g_md_counted_calls, g_md_counted, g_mdx_icb_calls, g_mdx_icb_max;
static int g_mdx_icb_reject, g_nlc, g_ks_left, g_vsdump_on, g_geo_program, g_pso_fsfn;
static const uint8_t *g_pso_lmap;
typedef struct { nvn_refl rf; int stage; uint8_t ad_sh_flags; uint32_t sb_ro; } NvShader;
typedef struct { NvShader *sh[6]; uint8_t ad_lw, ad_lbl, ad_built; uint16_t ad_ltex; } NvProg;
static struct { int on; } g_pvm, g_mtk, g_geo_mesh, g_wl;
static struct { int fsp_pass; } g_rp;
static struct { int hd; } g_pass;
static struct { p_scissor sc; int has_sc; p_set_rt rt; } R;
static struct {
    int tf_on, rast_discard, has_vp, depth_clamp; const prog_t *bst[5];
    chmask_st chmask; p_prim_restart restart; uint32_t st_ref[2]; float vp[1][4], dr[2], blend_color[4];
    uint8_t vp_sw[1][4]; p_depth_bounds dbnd; p_poly_offset po; poly_st poly;
} S;
static NSUInteger g_rp_aw, g_rp_ah;
static int g_queue_origin_ll, g_dbnd_hw;
static uint64_t g_dbnd_empty, g_dbnd_draws;
#define dbnd_on() FLAG(12)
#define dbnd_hw() g_dbnd_hw
#define enc_dbnd(en,b) do {note(14); memcpy(g_ed.dbnd,b,8); g_ed.ok |= ED_DBND;} while(0)
static void enc_r_stencil_ref(id e,uint32_t f,uint32_t b){note(1);}
static void enc_r_viewport(id e,MTLViewport v){note(2);}
static void enc_r_scissor(id e,MTLScissorRect s){note(3);}
static void enc_r_cull(id e,MTLCullMode m){note(4);}
static void enc_r_winding(id e,MTLWinding m){note(5);}
static void enc_r_fill(id e,MTLTriangleFillMode m){note(6);}
static void enc_r_depth_bias(id e,float a,float b,float c){note(7);}
static void enc_r_depth_clip(id e,BOOL v){note(8);}
static void enc_r_blend_color(id e,float a,float b,float c,float d){note(9);}
#include "raster.h"
static void dynamic(unsigned ed_need, int pos_far, int vp_oll, uint8_t bc) {
    NSUInteger tw=1280,th=720; id en=nil;
#ifdef ADAPTED
    // The call site now lives in Rust. Exercise the same raster entry point
    // directly here. metal_more_replay tests its caller and invalidation.
    feo_draw_raster raster = {tw, th, g_rp_aw, g_rp_ah, ed_need, vp_oll, g_queue_origin_ll,
        pos_far, bc, !!g_wl.on, !!S.rast_discard, !!S.depth_clamp, S.poly.cull, S.poly.front,
        S.poly.mode, S.poly.offset_en};
    int skip = feo_draw_dynamic(en, &raster, &g_ed, &draw_dynamic_api);
    if (skip == 1 || skip == 2) PD("skipped draw");
    if (skip) return;
#else
    #include "state.h"
#endif
    note(98);
}

static void enc_r_draw(id e,NSUInteger p,NSUInteger v,NSUInteger n){note(10);note(p);note(v);note(n);}
static void enc_r_draw_instanced(id e,NSUInteger p,NSUInteger v,NSUInteger n,NSUInteger i,NSUInteger b){note(11);note(p);note(v);note(n);note(i);note(b);}
static void enc_r_draw_indirect(id e,NSUInteger p,uint64_t a){note(12);note(p);note(a);}
static void enc_r_draw_indexed(id e,NSUInteger p,NSUInteger n,NSUInteger t,uint64_t gpu,NSUInteger len,NSUInteger i,NSInteger v,NSUInteger b){
    note(13);note(p);note(n);note(t);note(gpu);note(len);note(i);note(v);note(b);
}
static void enc_r_draw_indexed_indirect(id e,NSUInteger p,NSUInteger t,uint64_t gpu,NSUInteger len,uint64_t a){
    note(14);note(p);note(t);note(gpu);note(len);note(a);
}
static void enc_r_exec_icb(id e,id c,uint64_t range){note(15);note(range);}
static void mdx_chain(uint64_t c,int i,NSUInteger p,NSUInteger t,uint64_t g,uint64_t n){note(16);note(c);note(i);note(p);note(t);note(g);note(n);}
typedef struct { uint64_t rec,ib; int prim,ty; uint64_t args,ixb; uint32_t ixlen; } ixc_ent;
typedef struct { uint64_t ib; int count; uint64_t gpu; } wide_ent;
typedef struct { uint64_t key[7],gpu,args; } trst_ent;
typedef struct { size_t off; uint8_t *cpu; uint64_t gpu; } arena_at;
static ixc_ent converted = {.args=401,.ixb=402,.ixlen=403};
static wide_ent widened = {.gpu=404};
static trst_ent compact = {.gpu=405,.args=406};
static uint8_t indices[4096], arena[8192] __attribute__((aligned(16)));
static id<MTLBuffer> g_quad_ib, g_fan_ib;
static uint64_t g_quad_gpu=321,g_fan_gpu=765;
static void quad_ib_make(void){note(17);}
static void fan_ib_make(void){note(18);}
HOST int ixc_wanted(const p_draw *d,const p_draw_idx *i) {return FLAG(7);}
static const ixc_ent *ixc_find(const p_draw *d,const p_draw_idx *i){return FLAG(8)?&converted:NULL;}
static uint32_t quad_strip_cpu(const p_draw *d,const p_draw_idx *i,uint64_t *gpu){*gpu=0xabcd;return FLAG(8)?4:0;}
static int trst_prepared(const trst_ent *t){return !!t;}
HOST size_t trst_capacity(int prim,uint32_t n){return (size_t)n*2;}
HOST int trst_active_for(const p_draw_idx *d,p_prim_restart restart){return d->prim==4 && restart.on;}
static const uint8_t *index_cpu_view_(const p_draw_idx *d,int drain){return FLAG(9)?indices:NULL;}
static int tri_restart_present(const p_draw_idx *d,const uint8_t *p,int w,uint32_t r){return FLAG(10);}
HOST int feo_ix_wide_wanted(const p_draw_idx *d,p_prim_restart r){return FLAG(11);}
#define wide_wanted(d) feo_ix_wide_wanted(d,S.restart)
static const wide_ent *wide_find(const p_draw_idx *d){return FLAG(12)?&widened:NULL;}
static int ib_gpu_addr_why(uint64_t a,uint64_t l,uint64_t *g,uint64_t *n,const char *why){*g=a+10;*n=l-1;return !FLAG(13);}
#define ib_gpu_addr(a,l,g,n) ib_gpu_addr_why(a,l,g,n,NULL)
HOST void nvn_vpool_note(uint64_t a,char *b,size_t n){}
HOST int mtl_gpu_addr(uint64_t a,uint64_t n,void **mb,uint64_t *off,uint64_t *gpu){*gpu=a+99;return !FLAG(14);}
HOST int feo_ix_pending(uint64_t a,uint64_t n){return FLAG(15);}
#define pend_hits(a,n) feo_ix_pending(a,n)
HOST arena_at feo_ix_arena(size_t n){note(n);return (arena_at){0,arena,900};}
#define arena_take_u(n,b) feo_ix_arena(n)
#ifdef ADAPTED
@interface DrawData : NSObject
@end
@implementation DrawData
- (void *)contents {return indices;}
@end
#endif
static id data;
static int mtl_addr(uint64_t a,uint64_t n,void **mb,uint64_t *off){*mb=(__bridge void *)data;*off=0;return !FLAG(16);}
static const p_multi_draw *g_mdx_range;
static uint64_t g_mdx_range_out, g_mdx_range_ib_gpu, g_mdx_range_ib_len, g_mdx_icb_range_gpu;
static uint32_t g_mdx_range_words;
static id g_enc;
static __unsafe_unretained id g_mdx_icb;
static const uint8_t *g_exec_cur = indices;
static struct {const uint8_t *next; const void *enc; uint64_t pass,cnt,ig,il; NSUInteger mp,it; int i;} g_mdxc,g_pvm_mdxc;
static void draw(const p_draw *d,const p_draw_idx *i){
    note(21);note(d?d->ind:i->ind);note(d?d->mdi_cnt:i->mdi_cnt);note(d?d->mdi_i:i->mdi_i);
    note(g_mdx_range_out);note(g_mdx_range_words);note(g_mdx_range_ib_gpu);note(g_mdx_range_ib_len);note(g_mdx_icb_range_gpu);
    if(g_mdx_icb)g_mdx_icb_reject=FLAG(5);
    g_mdxc=(typeof(g_mdxc)){FLAG(4)?g_exec_cur:NULL,(__bridge void *)g_enc,g_stat_pass,d?d->mdi_cnt:i->mdi_cnt,5,6,3,1,0};
    g_pvm_mdxc=g_mdxc;g_pvm_mdxc.next=FLAG(3)?g_exec_cur:NULL;
}
static void ubd_land(void){note(31);}
HOST void feo_lc_range(uint64_t lo,uint64_t hi){note(32);note(lo);note(hi);}
HOST void feo_lc_storage_all(void){note(33);}
#define lc_land_storage_range feo_lc_range
#define lc_land_storage_backed feo_lc_storage_all
extern int mdx_multi_span(uint64_t,int64_t,uint32_t,uint64_t,uint64_t *,uint64_t *);
static int pv_hw(void){return !FLAG(9);}
static uint32_t pv_mdx_extra_bst(const prog_t *const b[],const p_draw *d,const p_draw_idx *i){return 32;}
HOST int feo_ix_big(uint64_t addr){return FLAG(10);}
#define big_ind_should_resolve feo_ix_big
static int mdx_wanted(const p_draw *d,const p_draw_idx *i){return !FLAG(11);}
static int mdx_icb_ok_m(const p_multi_draw *m,uint32_t w){return FLAG(12);}
static int ib_is_sparse(uint64_t b){return FLAG(13);}
static int passdump(void){return FLAG(14);}
static uint32_t mdi_count(uint64_t c){note(34);return (bits>>27)&15;}
static void pv_mdx_draw_range(uint64_t o,uint32_t n){note(35);note(o);note(n);}
static int ran;
static uint64_t mdx_run_multi_ex(const p_multi_draw *m,uint32_t extra,int allow){note(36);note(extra);note(allow);ran=1;return FLAG(6)?0:100;}
static int mdxr_find_icb(uint64_t a,uint64_t c,int64_t s,uint32_t n,uint32_t w,uint64_t ib,uint8_t ty,uint8_t p,uint8_t icb,
                         uint64_t *o,uint64_t *g,uint64_t *l,void **b,uint64_t *range) {
    note(37);note(w);note(ib);note(ty);note(p);note(icb);
    if (!ran && FLAG(7)) return 0;
    if(icb){*b=(__bridge void *)data;*range=444;}
    else{*o=FLAG(8)?333:0;*g=666;*l=888;}
    return 1;
}
#define mdxr_find_sib(a,c,s,n,w,b,t,o,g,l) mdxr_find_icb(a,c,s,n,w,b,t,0,0,o,g,l,NULL,NULL)
#include "draw.h"

uint64_t TEST(uint64_t seed,int area,const p_draw *d,const p_draw_idx *i,const p_multi_draw *m,const nvn_rbind *bindings,int count,id value) {
    bits=seed;trace=0;data=value;g_enc=FLAG(2)?value:nil;ran=0;
    memset(arena,0,sizeof arena);
    memset(&S,0,sizeof S);
    for (int k=0;k<4096;k++) indices[k]=(uint8_t)(seed+k);
    S.restart=(p_prim_restart){FLAG(0),indices[2]};
    switch(area) {
    case 0: {
        static NvShader sh; NvProg pr={.sh={[1]=&sh}};
        sh.rf.nb=count; sh.sb_ro=(uint32_t)bits; sh.ad_sh_flags=0;
        sh.rf.b = count ? (nvn_rbind *)bindings : NULL;
        ad_prog_build(&pr);note(pr.ad_lw);note(pr.ad_lbl);note(pr.ad_ltex);note(sh.ad_sh_flags);
        sh.rf.color_known=FLAG(33);sh.rf.color_mask=bits>>38;
        S.chmask.mask=(uint32_t)bits;S.rast_discard=FLAG(34);g_pso_fsfn=FLAG(35);
        uint8_t map[8];for(int j=0;j<8;j++)map[j]=(bits>>(j*4))&15;
        g_pso_lmap=FLAG(36)?map:NULL;
        note(draw_color_writes(&pr));break;
    }
    case 1:
        g_mdx_icb=FLAG(19)?value:nil;g_mdx_icb_range_gpu=33;
        draw_issue(g_enc,3,d?d->prim:i->prim,d,i,FLAG(17)?&compact:NULL,FLAG(20)?100:0,FLAG(21)?200:0,400,FLAG(22));
        g_mdx_icb=nil;g_mdx_icb_range_gpu=0;
        for(int j=0;j<1024;j++)note(arena[j]);
        break;
    case 2:
        g_nlc=FLAG(0);g_mdx_icb_reject=0;
        g_md_masked_calls=g_md_masked=g_md_counted_calls=g_md_counted=g_mdx_icb_calls=g_mdx_icb_max=0;
        g_stat_draw=g_mdx_fast=g_ua_rp_bar=0;g_fb_bar=11;
        draw_multi(m);
        note(g_md_masked_calls);note(g_md_masked);note(g_md_counted_calls);note(g_md_counted);note(g_mdx_icb_calls);
        note(g_mdx_icb_max);note(g_stat_draw);note(g_mdx_fast);note(g_ua_rp_bar);note(g_mdx_icb_reject);
        break;
    default:
        memset(&g_ed,0,sizeof g_ed);
        g_ed.ok=(bits>>32)&1023;g_rp_aw=FLAG(4)?640:0;g_rp_ah=FLAG(5)?360:0;
        g_queue_origin_ll=FLAG(6);g_dbnd_hw=FLAG(7);g_pass.hd=FLAG(8);
        g_wl.on=FLAG(9);S.rast_discard=FLAG(10);S.depth_clamp=FLAG(11);S.has_vp=FLAG(13);
        S.st_ref[0]=(uint32_t)bits;S.st_ref[1]=bits>>32;
        S.vp[0][1]=(float)m->max;S.vp[0][2]=37;S.vp[0][3]=43;
        S.vp_sw[0][1]=FLAG(14);S.vp_sw[0][3]=FLAG(15);
        S.dr[0]=FLAG(16);S.dr[1]=FLAG(17);
        S.dbnd=(p_depth_bounds){FLAG(18),S.dr[0],S.dr[1]};
        R.rt.depth=(const tex_t *)indices;R.has_sc=FLAG(19);R.sc=(p_scissor){m->prim-10,m->itype,m->max,19};
        S.po=(p_poly_offset){1.5f,-2.f,3.f};S.poly=(poly_st){(bits>>20)&3,FLAG(22),(bits>>23)&3,(bits>>25)&7};
        S.blend_color[2]=.725f;
        dynamic((bits>>42)&1023,FLAG(52),FLAG(53),(bits>>54)&3);
        for(size_t k=0;k<sizeof g_ed;k++)note(((const uint8_t *)&g_ed)[k]);
        g_wl.on=0;break;
    }
    return trace;
}
#ifdef ADAPTED
void *draw_data(void){static DrawData *d; d=[DrawData new]; return (__bridge void *)d;}
#endif
OBJC
compile() {
    extract "$1"
    shift
    "${CC:-clang}" -O2 -mcpu="$cpu" -fobjc-arc -Wno-ignored-attributes -I"$nvn" -I"$nvn/include" -c "$work/record.m" "$@"
}
compile "$nvn" -o "$work/original.o"
compile "$stage" -DADAPTED -o "$work/ported.o"
rustc --edition 2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/original.o" -Clink-arg="$work/ported.o" -lframework=Foundation \
    native/checks/metal_m7_draw.rs -o "$work/draw"
"$work/draw"
