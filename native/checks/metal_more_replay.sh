#!/bin/sh
# SPDX-License-Identifier: MIT
# Compare the actual pre-port draw tail and its replacement at the same
# pipeline-selection boundary. Record downstream encoder calls and state.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/render.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
install=${FEO_INSTALL:-target/release/feo-install}
nvn="$work/dm/gfx/nvn"
mkdir -p "$nvn"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER:&str=""; static SHADERS:[Shader;1]=[Shader::new(c"unused",c"",b"")];' >"$FEO_MSL_TABLE"
cp native/metal_library.rs native/metal_more_replay.rs "$work"
printf 'mod metal_library;\nmod metal_more_replay;\n' >"$work/test.rs"
rustc --edition=2024 --crate-type staticlib --cfg feo_host_msl -Dwarnings \
    -Cpanic=abort -Copt-level=3 -Ccodegen-units=1 -Ctarget-cpu="${FEO_CPU:-native}" \
    "$work/test.rs" -o "$work/render.a"

cat >"$work/fixture.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <assert.h>
#include <inttypes.h>
static uint64_t trace;
static uint32_t seed;
static void record(uint64_t x) { trace=(trace^x)*1099511628211ull; }
#define BIT(n) ((seed>>(n))&1)
#define PD(...) record(51)
#define RED_ONCE(n,...) record(n)
#define MLOG(...) record(52)
enum { VIS_SLOTS=8192, FB_DS_DEPTH=1, FB_DS_STENCIL=2, NVN_POLYGON_MODE_FILL=2 };
typedef struct { int prim; } p_draw, p_draw_idx;
typedef struct { uint64_t gpu; } trst_ent;
typedef struct { void *buf; uint32_t slot; } vis_slot;
typedef struct { int pos_far; } nvn_refl;
typedef struct { int x,y,w,h; } p_scissor;
@interface NvShader : NSObject { @public char key[32]; int stage; nvn_refl rf; }
@end
@implementation NvShader
@end
@interface NvProg : NSObject { @public NvShader *sh[6]; int8_t c_sw; }
@end
@implementation NvProg
@end
@interface Recorder : NSObject
@end
@implementation Recorder
- (void)setVertexAmplificationCount:(NSUInteger)n viewMappings:(const MTLVertexAmplificationViewMapping *)v {
    assert(n==1 && !v->viewportArrayIndexOffset); record(71); record(v->renderTargetArrayIndexOffset);
}
@end
static struct {int sm_pass,sm_lo,sm_cur,sm_applied,fsp_pass,has_vis,vis,late_res,vdraws;
    uint16_t att_wrote; uint32_t ds_dw,ds_dh,ds_sw,ds_sh;} g_rp;
static struct {NSUInteger tw,th; uint64_t serial; int hd,hs; uint8_t dup_omit;} g_pass;
static struct {int on;} g_wl,g_mtk,g_geo_mesh,g_pvm;
static struct {int rast_discard,depth_clamp,has_vp; float vp[1][4];
    struct {int on;} dbnd;
    struct {uint32_t cull:2,front:1,mode:2,offset_en:3;} poly;
    struct {uint64_t dt:1,dw:1,df:4;} ds;
} S;
static struct {struct {const void *depth;} rt; int has_sc; p_scissor sc;} R;
static int g_fsm_na,g_draw_cur_pull,g_queue_origin_ll,g_pc_rep_tp=1,g_dss_dirty,g_el_draws,g_kd_force;
static int g_vis_counting,g_vis_need,g_vis_cur,g_nvs,g_vscap;
static uint32_t g_vis_n,g_geo_count,g_draw_binst;
static uint64_t g_draw_cur_ds_pass,g_stat_draw,g_fb_bar,g_ua_rp_bar,g_vis_cur_pass,g_vis_unseen;
static uint64_t g_tess_ind,g_geo_indices,g_geo_index_bytes,g_geo_args;
static _Atomic uint64_t g_hy_draws;
static NSUInteger g_rp_aw,g_rp_ah;
static id g_vis;
static vis_slot *g_vs;
static __unsafe_unretained id g_enc_pso,g_enc_dss,g_draw_cur_ds;
static NvProg *g_geo_program;
static const p_draw *g_geo_vrange;
static char g_el_key[12];
static int draw_dynamic_api;
static unsigned g_ed_dirty;
#include "types.inc"

void *feo_res_resize(void *p,size_t n,const char *why) {
    record(n); void *r=realloc(p,n); assert(r); return r;
}
#define realloc_or_die feo_res_resize
static int pc_tp(void) { return seed%11!=0; }
static int vp_origin_ll(void) { return BIT(10); }
static int passdump(void) { return BIT(19); }
static int enc_label_on(void) { return BIT(2); }
static int stencil_draw_may_write(void) { record(72); return BIT(8); }
static int rpa_tri_prim(int p) { return p>=4 && p<=8; }
static id dss_get(int hd,int hs) {
    record(73); record(hd); record(hs); record(S.ds.df);
    return @(1+hd*2+hs+S.ds.df*4);
}
static void rpa_draw_far(NSUInteger w,NSUInteger h,int sc,const p_scissor *s,int vp,
        const float *v,int use,NSUInteger *x,NSUInteger *y) {
    record(74); record(use); *x=w-(seed%37); *y=h-(seed%13);
}
static int feo_draw_dynamic(id en,const feo_draw_raster *r,typeof(g_ed) *e,const void *api) {
    assert(api==&draw_dynamic_api && e==&g_ed);
    record(75);
    for(size_t i=0;i<sizeof *r;i++) record(((const uint8_t *)r)[i]);
    e->ok|=r->need; e->pos_far=r->far; e->vp_oll=r->origin; e->q_oll=r->queue_origin;
    e->bc=r->clamp; e->sc.width=seed%1024;
    return seed%17==0 ? 1+BIT(3):0;
}
static void pull_bind(id e,const nvn_refl *r,const p_draw *a,const p_draw_idx *b) {
    record(76);record(a!=NULL);record(b!=NULL);
}
static int bind_vbufs_ex(id e,const nvn_refl *r,unsigned used,uint64_t gen,int rep,
        const p_draw *a,const p_draw_idx *b,uint32_t bias) {
    record(77);record(used);record(gen);record(rep);record(a!=NULL);record(b!=NULL);record(bias);
    return seed%7 ? -1:3;
}
static void vconv_bind(id en,NvShader *vs,int on,const p_draw *a,const p_draw_idx *b) {
    record(78);record(on);record(a!=NULL);record(b!=NULL);
}
static feo_draw_stages draw_stages(NvProg *pr) { return (feo_draw_stages){pr->sh,{0}}; }
static void *feo_draw_bind(id en,NvProg *pr,const feo_draw_stages *st,const p_draw *a,const p_draw_idx *b,
        void *ps,uint8_t checked,uint8_t clamp,const uint8_t *map,int stage) {
    assert(st->program==pr->sh); record(79);record(checked);record(clamp);record(*map);record(stage);
    pr->c_sw=BIT(3);
    return seed%19 ? ps:NULL;
}
static void draw_passdump_cold(NvProg *pr,const p_draw *dw,const p_draw_idx *di,int p,
        MTLScissorRect sc,NSUInteger w,NSUInteger h) {record(80);record(sc.width);record(w);record(h);}
static void fbd_draw_note(NvProg *pr,NSUInteger mp,MTLScissorRect sc,int mesh) {
    record(81);record(mp);record(sc.width);record(mesh);
}
void udc_note_draw(NvProg *pr,uint32_t mask) {record(82);record(mask);}
void order_note(NvProg *pr) {record(83);}
void swrite_note(NvProg *pr) {record(84);}
void enc_r_pso(id en,id ps) {record(85);record([ps unsignedIntValue]);}
void enc_r_dss(id en,id ds) {record(86);record([ds unsignedIntValue]);}
void enc_r_visibility(id en,NSUInteger mode,NSUInteger off) {record(87);record(mode);record(off);}
static unsigned routes[10];
void fsp_encode(id en,NSUInteger mp,const p_draw *dw,const p_draw_idx *di) {record(88);routes[0]++;}
static void fsm_run(id en) {record(89);}
static void draw_pass_end(void) {record(90);}
#define rp_end() draw_pass_end()
static void mtk_encode(id en) {record(91);routes[1]++;}
static void geo_mesh_encode(id en) {record(92);routes[2]++;}
static void pv_mesh_encode(id en) {record(93);routes[3]++;}
static void wl_encode(id en) {record(94);routes[4]++;}
void enc_r_draw_indirect(id en,NSUInteger mp,uint64_t a) {record(95);record(a);routes[5]++;}
void enc_r_draw_indexed(id en,NSUInteger mp,NSUInteger n,NSUInteger ty,uint64_t a,NSUInteger len,
        NSUInteger inst,NSInteger v,NSUInteger base) {
    record(96);record(n);record(ty);record(a);record(len);record(inst);record(v);record(base);routes[6]++;
}
void enc_r_draw_indexed_indirect(id en,NSUInteger mp,NSUInteger ty,uint64_t a,NSUInteger len,uint64_t ind) {
    record(97);record(ty);record(a);record(len);record(ind);routes[7]++;
}
static void draw_issue(id en,NSUInteger mp,int p,const p_draw *dw,const p_draw_idx *di,
        const trst_ent *tr,uint64_t out,uint64_t gpu,uint64_t bytes,int chain) {
    record(98);record(mp);record(p);record(tr->gpu);record(out);record(gpu);record(bytes);record(chain);routes[8]++;
}
static void pm_mark_draw(id en,NvProg *pr,int pull,uint32_t bias,NSUInteger mp,int p,const p_draw *dw,
        const p_draw_idx *di,const trst_ent *tr,uint64_t out,uint64_t gpu,uint64_t bytes,id ps) {
    record(99);record(pull);record(bias);record(mp);record(p);record(tr->gpu);record(out);record(gpu);
    record(bytes);record([ps unsignedIntValue]);routes[9]++;
}
#include "driver.inc"
static void finish(id en,NvProg *pr,const p_draw *dw,const p_draw_idx *di,id ps) {
    uint8_t sb_checked=seed&127,bc=seed%3,draw_lmap[8]={seed%8};
    const nvn_refl *vertex=pr->sh[0]?&pr->sh[0]->rf:NULL;
    trst_ent entry={seed*9}; const trst_ent *tr=&entry;
    uint64_t mdx=seed,sib_ig=seed*11,sib_il=seed%2048,draw_pgen=seed+1;
    uint32_t raster_mask=seed%256,vused=seed%12,vbuf_bias=seed%32;
    int is_rep=pc_tp(),pm_split=BIT(6);
#include "tail.inc"
int main(void) {
    @autoreleasepool {
        Recorder *encoder=[Recorder new];
        NvProg *p=[NvProg new];
        NvShader *vs=[NvShader new],*fs=[NvShader new];
        g_vis=[NSObject new];
        seed=54321;
        for(int i=0;i<8192;i++) {
            seed=seed*1664525u+1013904223u;
            unsigned route=(seed>>21)%16;
            if(i%6==0) {
                g_pass.serial++;g_vis_cur=-1;g_rp.vis=BIT(1);g_el_draws=0;
                g_rp.att_wrote=0;g_rp.ds_dw=g_rp.ds_dh=g_rp.ds_sw=g_rp.ds_sh=0;
            }
            g_rp.fsp_pass=route==0;g_mtk.on=route==1;g_geo_mesh.on=route==2;
            g_pvm.on=route==3;g_wl.on=route==4;g_geo_program=route>=5 && route<=7?p:nil;
            g_tess_ind=route==5?seed:0;g_geo_count=route==6?seed:0;
            g_geo_indices=seed*3;g_geo_index_bytes=seed*4;g_geo_args=seed*7;g_draw_binst=seed/3;
            g_queue_origin_ll=BIT(14);g_dss_dirty=BIT(12);g_ed_dirty=BIT(3)?0:seed%1024;
            g_rp.sm_pass=BIT(11);g_rp.sm_lo=1;g_rp.sm_cur=1+seed%4;
            g_pass.tw=100+seed%1024;g_pass.th=80+seed%256;g_pass.dup_omit=seed%32;
            g_pass.hd=BIT(1);g_pass.hs=BIT(4);g_rp_aw=seed%37;g_rp_ah=seed%29;
            g_draw_cur_pull=BIT(15);g_rp.late_res=BIT(16);g_fsm_na=BIT(19);g_rp.vdraws=0;
            g_vis_counting=BIT(21);g_vis_need=seed%7!=0;g_rp.has_vis=seed%5!=0;
            g_vis_n=i%23 ? i%512:VIS_SLOTS;g_fb_bar=i+100;g_kd_force=1;
            S.rast_discard=seed%11==0;S.ds.dt=BIT(5);S.ds.dw=BIT(6);S.ds.df=seed%8;
            S.dbnd.on=seed%13==0;S.depth_clamp=BIT(5);S.poly.mode=seed%3;
            S.poly.cull=seed%4;S.poly.front=BIT(6);S.poly.offset_en=seed%8;
            R.rt.depth=BIT(13)?&R:NULL;
            p->sh[0]=seed%7?vs:nil;p->sh[1]=seed%9?fs:nil;p->sh[2]=BIT(3)?vs:nil;
            vs->stage=BIT(7)?4:0;vs->rf.pos_far=BIT(4);
            strcpy(fs->key,BIT(9)?"fc0123456789":"abcde123456");
            p_draw a={(int)(seed%12)-1};p_draw_idx b={a.prim};
            g_geo_vrange=BIT(7)?&a:NULL;
            finish(encoder,p,BIT(8)?&a:NULL,BIT(8)?NULL:&b,@(seed%5+1));
            record(g_stat_draw);record(g_ua_rp_bar);record(g_hy_draws);record(g_ed_dirty);
            record(g_vis_cur);record(g_vis_n);record(g_vis_cur_pass);record(g_vis_unseen);
            record(g_rp.vis);record(g_nvs);record(g_vscap);record(g_rp.vdraws);record(g_kd_force);
            record(g_rp.att_wrote);record(g_rp.ds_dw);record(g_rp.ds_dh);record(g_rp.ds_sw);record(g_rp.ds_sh);
            record(g_el_draws);record(g_el_key[0]);record(g_rp.sm_applied);record(S.ds.df);
            printf("%d %016" PRIx64 "\n",i,trace);
        }
        for(int j=0;j<10;j++) assert(routes[j]>=200);
        assert(g_nvs>200);
        for(int j=0;j<g_nvs;j++) {
            assert((__bridge id)g_vs[j].buf==g_vis);
            CFRelease(g_vs[j].buf);
        }
        free(g_vs);
    }
}
OBJC
for version in metal_driver_pr26 metal_driver; do
    cp engine/dm/gfx/nvn/nvn_mtl.m "$nvn/"
    for part in formats metal_ops "$version"; do "$install" adapt "$part" "$work"; done
    f="$nvn/nvn_mtl.m"
    awk '
        /^static struct .*uint32_t sref, sref_b;/ || /^enum { ED_SREF =/ || /^       ED_ALL_DYN =/ ||
        /^typedef struct .*} feo_masked;/ || /^typedef struct .*} feo_draw_stages;/ {print}
        /^    NSUInteger width, height, area_width, area_height;/{print "typedef struct {";p=1}
        p{print}
        /} feo_draw_raster;/{p=0}
    ' "$f" >"$work/types.inc"
    awk '/^static void feo_more_diagnostic\(/{p=1} /^void feo_draw_render\(/{p=0} p' "$f" >"$work/driver.inc"
    awk '/^void feo_draw_render\(/{draw=1}
        draw && (/^    if \(ps != g_enc_pso\)/ || /^    feo_more_request request =/){p=1}
        p{print}
        p && /^}/{exit}
    ' "$f" >"$work/tail.inc"
    lib=
    if [ "$version" = metal_driver ]; then
        grep -q feo_more_draw "$work/tail.inc"
        lib=$work/render.a
    else
        grep -q DM_NVN_DEPTHOVR "$work/tail.inc"
    fi
    xcrun clang -fobjc-arc -O2 -mmacosx-version-min=26.0 -Wl,-dead_strip \
        "$work/fixture.m" ${lib:+"$lib"} -framework Foundation -framework Metal -o "$work/fixture"
    for prefix in '' 'fc,ZZZ' ',abc'; do
        DM_NVN_DEPTHOVR="$prefix" "$work/fixture" >>"$work/$version"
    done
done
cmp "$work/metal_driver_pr26" "$work/metal_driver"
echo 'Metal draw finish matched 24,576 rounds across ten draw routes'
