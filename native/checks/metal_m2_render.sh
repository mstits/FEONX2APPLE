#!/bin/sh
# SPDX-License-Identifier: MIT
# Exercise the complete pass opener from both staged drivers. Metal provides
# the real attachment descriptors. Stand-ins for texture allocations and the
# encoder record the side effects without submitting GPU work.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/m2-render.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
nvn=engine/dm/gfx/nvn
install=${FEO_INSTALL:-target/release/feo-install}
cpu=${FEO_CPU:-native}
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"

extract() {
    awk '
        /^typedef struct .* feo_storage_span;/ {print}
        /^typedef struct .* gsb_geo;/ {emit=1}
        /^static void gsb_missed\(/ {emit=0}
        /^static void gsb_swz\(/ {emit=1}
        /^static void gsb_store\(|^extern void gsb_store\(/ {emit=1}
        /^static int g_nbcp;/ {emit=0}
        emit {print}
    ' "$1" > "$work/storage.h"
    awk '
        /^\/\/ Open-render-pass state:/ {state=1}
        state && /^typedef struct \{/ {emit=1}
        /^static nvn_rp_state_t g_rp;/ {print; emit=0; state=0}
        /^\/\/ ---------- Render passes: SetRenderTargets/ {emit=1}
        /^static id<MTL4RenderCommandEncoder> g_enc;/ && emit {print; emit=0}
        /^static struct .*cfmt\[8\], dfmt/ {emit=1}
        /^static int g_rp_layered;/ {print; emit=0}
        /^static struct .*g_sm_plan;|^static struct .*g_fsp_plan;|^typedef struct .* sd_att;|^static struct .*g_rtm\[8\];/ {print}
        emit {print}
    ' "$1" > "$work/types.h"
    awk '
        /^static _Atomic long g_ab_phase;|^extern long feo_m2_ab_len/ {emit=1}
        /^static uint64_t g_sd_dead_bytes,/ {emit=0}
        emit {print}
    ' "$1" > "$work/timing.h"
    awk '
        /^static uint64_t att_bytes_area\(|^extern uint64_t att_bytes\(/ {emit=1}
        /^void ts_after\(void\);/ {emit=0}
        /^enum \{ DS_CC_MAX =/ {emit=1}
        /^static int g_rp_whole;/ {emit=0}
        /^static int mtl_fmt_block\(.*\{/ {emit=1}
        /^extern int nvn_fmt_bc\(/ {emit=1}
        /^typedef struct \{ id<MTLTexture> base, shadow;/ {emit=0}
        /^int feo_m2_rp_shadow\(|^static MTLPixelFormat rt_view_fmt\(/ {emit=1}
        /^static void \*rp_begin_ex_ref\(int clear_only\);/ {emit=0}
        /^static void bare_dims\(NSUInteger \*w, NSUInteger \*h\);/ {emit=1}
        /^\/\/ There are pending clears but no draw in the pass/ {emit=0}
        /^static int scissor_full\(.*\{|^extern int feo_m2_rp_scissor\(/ {emit=1}
        /^static void fb_snap_invalidate\(uint64_t ser\);/ && emit {exit}
        emit {print}
    ' "$1" > "$work/open.h"
}
cat > "$work/fixture.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdio.h>
#include <stdatomic.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include "nvn_obj.h"
#include "types.h"
@interface Tile : NSObject
@property NSUInteger gpuAddress,width, height, depth, sampleCount, textureType, arrayLength, pixelFormat, usage, mipmapLevelCount, storageMode;
@property BOOL isSparse;
@property(strong) Tile *parentTexture;
@property NSUInteger parentRelativeLevel, parentRelativeSlice;
@end
@implementation Tile
-(id)heap { return nil; }
-(id)buffer { return nil; }
-(id)newTextureViewWithPixelFormat:(NSUInteger)pf {
    Tile *v=[Tile new]; v.parentTexture=self; v.width=self.width; v.height=self.height;
    v.textureType=self.textureType; v.depth=self.depth; v.arrayLength=self.arrayLength;
    v.sampleCount=self.sampleCount; v.mipmapLevelCount=self.mipmapLevelCount; v.pixelFormat=pf;
    return v;
}
@end
static Tile *tiles[10];
static tex_t textures[10];
static uint64_t digest;
static uint32_t bits;
static void mark(uint64_t value) { digest=(digest^value)*1099511628211ull; }
static void number(double x) { uint64_t u; memcpy(&u,&x,8); mark(u); }
static void record(MTL4RenderPassDescriptor *pd, uint32_t mask) {
    mark(mask); mark(pd.renderTargetWidth); mark(pd.renderTargetHeight); mark(pd.renderTargetArrayLength);
    for (unsigned i=0;i<10;i++) {
        MTLRenderPassAttachmentDescriptor *a=i<8?(id)pd.colorAttachments[i]:i==8?(id)pd.depthAttachment:(id)pd.stencilAttachment;
        mark(a.texture.pixelFormat); mark(a.level); mark(a.slice); mark(a.depthPlane);
        mark(a.loadAction); mark(a.storeAction);
        if (i<8) { MTLClearColor c=pd.colorAttachments[i].clearColor; number(c.red); number(c.green); number(c.blue); number(c.alpha); }
    }
    number(pd.depthAttachment.clearDepth); mark(pd.stencilAttachment.clearStencil);
}
static uint64_t g_fb_bar, g_pass_fb_bar, g_stat_pass, g_stat_draw, g_ua_rp_draws, g_ua_rp_bar;
static uint64_t g_fsp_npass, g_sm_npass, g_rt_sub_depth_n, g_bw_load, g_bw_store, g_pass_full_rw, g_zp_cleared, g_zp_game;
static _Atomic uint64_t g_ds_cc_rel_gen, g_col_cc_rel_gen;
static int g_nlc, g_lc_landing, g_pass_swrite, g_pass_swst, g_geo_omit_colors, g_dual_c0, g_rp_whole;
static int g_nrtmd, g_fsm_drain, g_imfit_npend, g_zp_open, g_nrtm, g_nbcrt, g_nua_pend, g_nbcp, g_nsd;
static int g_vis_on, g_vis_n, g_fsm_na, g_fsm_np, g_ks_left, g_el_w, g_el_h, g_el_draws, g_dss_dirty;
static char g_el_key[12];
static NSUInteger g_rp_aw, g_rp_ah;
static id g_blit,g_enc_pso,g_enc_dss;
static id<MTLBuffer> g_vis;
static id<MTLDevice> g_dev;
static uint32_t g_sd_pend, g_zp_n, g_ed_dirty;
static uint8_t g_sd_dup_mask;
static sd_att g_sd[10];
typedef struct {id<MTLTexture> base,shadow; NSUInteger level,slice,z;} bcrt_t;
static bcrt_t g_bcrt[8];
static struct { unsigned ok; float dbnd[2]; } g_ed;
enum { AD_MASK_COLOR=255, AD_MASK_DEPTH=1<<16, AD_MASK_STENCIL=1<<17, FB_DS_DEPTH=1, FB_DS_STENCIL=2,
       SD_ATT_MAX=10, ED_DBND=512, ED_ALL_DYN=1023, VIS_SLOTS=4096 };
extern int nvn_fmt_to_mtl(int,uint32_t *,uint8_t *), pso_color_valid(uint32_t), tex_need_pfv(MTLPixelFormat,MTLPixelFormat);
extern size_t mtl_pf_bytes(MTLPixelFormat);
extern void tex_lsize(const tex_t *,unsigned,uint32_t *,uint32_t *,uint32_t *);
extern double nvn_depth16_clear_value(double);
#ifdef PORT
extern int mtl_fmt_depth(MTLPixelFormat), mtl_fmt_block(MTLPixelFormat);
#endif
#define RED_ONCE(k,...) mark(k)
void dm_log(const char *format, ...) {
    va_list args; va_start(args, format);
    char text[1024]; vsnprintf(text, sizeof text, format, args);
    va_end(args);
    for(const unsigned char *p=(unsigned char *)text;*p;p++) mark(*p);
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#include "timing.h"
#undef MLOG
#define MLOG(...) ((void)0)
#define PD(...) ((void)0)
#define passdump() 0
#define ad_owner(t,p) ((void *)(uintptr_t)(bits&32))
#define bcp_img_seen_scan() ((void)0)
#define lc_take_rt(x) ((void)0)
#define rp_state_reset() memset(&g_rp,0,sizeof g_rp)
#define img_fit_upgrade() mark(13)
#define enc_close_blit() mark(14)
#define tex_mtl_replay(t) ((id<MTLTexture>)tiles[(t)->serial-1])
#define sparse_gpu_wrote(t) mark((t)->serial)
#define tu_wrote(t) mark(16)
#define bcp_wrote(t,base,level) mark(level)
#define tex_upgrade(t,b,u,f) (b)
#define tex_upgrade_pfv(t,b,w) (b)
#define defer_obj_unref(t) mark(18)
#define bcrt_attach(a,t,v,h) 0
#define feo_m2_rp_attach_shadow(a,t,v,h) 0
#define fam_is_valid(t) ((bits&64)==0)
#define fam_mark_valid(t) mark(20)
#define zp_take(t) ((bits&128)?(t):nil)
#define zp_close() mark(22)
#define ua_before_read(t,mt) mark(23)
#define ua_pend_add(t,mt,a,b,c,d) do {mark(b);mark(c);mark(d);} while (0)
#define fb_pool_note_depth_write(t) mark(25)
#define enc_r_begin(pd) (record(pd,~0u),(id)pd)
#define enc_r_end(e) mark(26)
#define bcrt_flush() mark(27)
#define enc_b_end(x) mark(28)
#define bcp_flush() mark(30)
#define ua_flush(x) mark(31)
#define pass_unused_load_mask(m) ((m)&(bits>>12))
#define pass_first_draw_cover_mask(pd,m) ((m)&(bits>>19))
#define vis_take() ((void)0)
#define vis_in_ring(b) 1
#define defer_obj_release(x) ((void)0)
#define res_add(b) ((void)0)
#define fsm_attach(p) ((void)0)
#define ks_note(p,n) ((void)0)
#define enc_label_on() 0
#define enc_r_begin_pass_ex(p,c,m) (record(p,m),(id)p)
#define fb_ds_note_write(x) mark(x)
#define fmt_compressed(x) 0
void td_note(id p, NSUInteger n) { mark(n); }
void ts_note(id p, NSUInteger n) { mark(n); }
static uint64_t g_wr_epoch, g_mdx_epoch;
static int g_rtmd_flushing, g_cb=1;
static id<MTLBuffer> g_gsb_st;
static void rt_mirror_drain(void);
static int bcrt_is(id<MTLTexture> t) { return 0; }
static void gsb_missed(const tex_t *t, unsigned level, const char *why) {
    mark(t->serial); mark(level); mark(why[0]);
}
static void copy_event(NSUInteger sl, NSUInteger lv, MTLOrigin origin, MTLSize size, size_t offset, size_t pitch, size_t image) {
    mark(sl); mark(lv); mark(origin.x); mark(origin.y); mark(origin.z);
    mark(size.width); mark(size.height); mark(offset); mark(pitch); mark(image);
}
static int swap_event(uint64_t addr, size_t width, size_t rows, size_t count, int shift) {
    mark(addr); mark(width); mark(rows); mark(count); mark(shift);
    return !(bits & 16);
}
static int gsb_st_ensure(size_t need) { mark(need); return !(bits & 32); }
int nvn_sparse_pool(const void *p) { return p!=NULL; }
int nvn_sparse_alias(uint64_t lo, uint64_t hi) { return 0; }
int nvn_sparse_read_alias(uint64_t lo, uint64_t hi) { return 0; }
int tex_storage_overlap(const tex_t *a, const tex_t *b) {
    return (uintptr_t)a->mem < (uintptr_t)b->mem+b->L.size && (uintptr_t)b->mem < (uintptr_t)a->mem+a->L.size;
}
#define gsb_hold(mem,n) mark(n)
#define sbw_note(addr,n,mode) mark(addr)
#define sub_haz_tex(t,mode) mark(12)
#define gsb_target(t) ((bits&256) && (t)->serial%37!=0)
#define gsb_host_ok(t,mt) ((t)->serial%43!=0)
#define rb_copy_shift(t,mt) ((int)((t)->serial%3))
#define rb_swap_gpu(a,b,c,d,e,f,w,h,n,s) swap_event(a,w,h,n,s)
#define enc_b_copy_texture_buffer(e,mt,sl,lv,o,s,buf,off,p,i) copy_event(sl,lv,o,s,off,p,i)
#define gsb_swz_one(ce,ps,t,g,n,a,p,i,noted) do {mark((t)->serial);mark((g)->base);mark((g)->level);mark(n);mark(a);mark(p);mark(i);mark(noted);} while (0)
#define gsb_swz_pso() nil
#define blit() nil
#define rp_end() (g_enc=nil)
#include "storage.h"
static int rt_depth_preattach_try(p_set_rt *rt) {
    if (!(bits&512)) return 0;
    *rt=R.rt;rt->depth=&textures[8];return 1;
}
static void bare_dims(NSUInteger *w,NSUInteger *h) { *w=137;*h=511; }
static int rpa_scan(NSUInteger w,NSUInteger h,NSUInteger *x,NSUInteger *y) { *x=w/4;*y=h/3;return 1; }
#ifdef PORT
#undef feo_m2_rp_attach_shadow
int feo_m2_rp_attach_shadow(MTLRenderPassAttachmentDescriptor *a,id<MTLTexture> t,const view_t *v,int active) {return 0;}
#endif
#include "open.h"
uint64_t render_trial(uint32_t round,uint32_t seed) {
    @autoreleasepool {
        bits=seed;digest=round+123;
        char value[64];
        snprintf(value,sizeof value,"ab:%u,%u/%u",seed%15,(seed>>8)%16,2+(round%14));
        setenv("DM_NVN_M2_PHASE",value,1);
        int mode_test=sw_mode("DM_NVN_M2_PHASE",1);
        g_bw_load=(uint64_t)round*10723497;g_bw_store=(uint64_t)round*16342405;
        if(ab_len()) ab_frame(round);
        mark(mode_test);mark(sw_on(mode_test));mark(mtl_sw_on(mode_test));
        mtl_ab_gpu(round,(seed%199)/7.,((seed>>16)%200)/9.);
        memset(&R,0,sizeof R); memset(&g_pass,0,sizeof g_pass);
        g_enc=nil;g_nsd=0;g_sd_pend=0;g_sd_dup_mask=0;g_bw_load=g_bw_store=g_pass_full_rw=0;
        g_ds_cc_rel_gen++;g_col_cc_rel_gen++;g_fb_bar=90;g_zp_n=0;g_rp_aw=g_rp_ah=0;
        R.has_rt=1;R.rt.n=round%9;R.dup_prefer=seed>>23;
        g_geo_omit_colors=round%17==0;g_dual_c0=round%19==0;
        g_rp_layered=round%13==0;g_rp_whole=round%23==0;
        g_fsp_plan.on=round%11==0;g_sm_plan.on=round%7==0;
        g_sm_plan.lo=1;g_sm_plan.hi=3;
        int mode=(round%3)==0;
        if (g_fsp_plan.on) {R.rt.n=2+(seed%7);g_fsp_plan.n=R.rt.n;g_fsp_plan.fmt=70;mode=0;}
        for(int i=0;i<9;i++){
            tex_t *t=&textures[i]; *t=(tex_t){0}; t->serial=i+1; t->d.format=0x25;
            unsigned x=(seed>>i)^(round*37u+i*1231u);
            Tile *tile=tiles[i]=[Tile new];
            tile.width=t->d.width=(round%5==0?4096:128u<<(x%5));
            tile.height=t->d.height=(round%5==0?2048:64u<<((x>>4)%6));
            tile.depth=t->d.depth=16;tile.arrayLength=8;
            tile.textureType=(NSUInteger[]){2,2,2,5,6,7}[(x>>8)%6];
            if(i==8) tile.textureType=2;
            tile.pixelFormat=i==8?(NSUInteger[]){250,252,260,253,261}[seed%5]:(NSUInteger[]){70,115,10,25,30,125,105,81}[x%8];
            tile.usage=MTLTextureUsageRenderTarget|MTLTextureUsagePixelFormatView;
            tile.sampleCount=1;tile.mipmapLevelCount=1;tile.storageMode=MTLStorageModePrivate;
            t->d.target=tile.textureType==7?2:(tile.textureType==2?1:4);t->d.levels=1;
            t->mem=(void *)(uintptr_t)(0x20000000ull+(uint64_t)i*0x10000000);
            if(seed%11==0) t->pool=(void *)(uintptr_t)0x1000;
            nvn_tex_layout(&t->d,&t->L);
            if(i==8) break;
            if(i>=R.rt.n) continue;
            R.rt.color[i]=(x%23==0)?NULL:t;
            R.rt.has_cview[i]=x%3!=0;
            R.rt.cview[i].set_layers=1;R.rt.cview[i].nlayers=x%6;
            R.rt.cview[i].min_layer=x%4;R.rt.cview[i].set_levels=(x%7)==1;R.rt.cview[i].base_level=x%3;
            R.rt.cview[i].set_format=x%13==1;R.rt.cview[i].format=(x>>6)%136;
            R.clear_c[i]=(seed>>i)&1; R.clear_c_bar[i]=x%3==0?99:0;
            R.cc[i]=MTLClearColorMake((double)i,0.25,-0.,1.);
            col_cc_ent *cc=col_cc_find((id)tile,1);cc->ok=x%2;cc->cc=R.cc[i];
            if(g_fsp_plan.on){
                tiles[0].textureType=3;tiles[0].pixelFormat=70;
                R.rt.color[i]=&textures[0];R.rt.has_cview[i]=1;R.clear_c[i]=0;
                R.rt.cview[i]=(view_t){.set_layers=1,.min_layer=(uint16_t)(R.rt.n-i-1),.nlayers=1};
            } else if (i && x%29==0) {R.rt.color[i]=R.rt.color[0];R.rt.has_cview[i]=0;}
        }
        if(!g_fsp_plan.on && (seed&8)) R.rt.depth=&textures[8];
        R.clear_d=seed&1; R.clear_s=(seed>>1)&1;R.cd=.625; R.cs=seed%253;
        ds_cc_ent *cc=ds_cc_find((id)tiles[8],1);cc->d_ok=cc->s_ok=seed%3==0;cc->dval=R.cd;cc->sval=R.cs;
        if(seed%7==0) cc->s_dh=cc->d_dh=cc->s_dw=cc->d_dw=96;
        R.sc=(p_scissor){-(int)(seed%6),0,(int)(seed%4096),(int)(seed%2048)};R.has_sc=seed%5;
        NSUInteger w,h;rt_dims(&w,&h);mark(w);mark(h);
        mark(scissor_full(&textures[0],&R.rt.cview[0],R.rt.has_cview[0]));
        tiles[0].gpuAddress=0x50000;
        g_gsb_st=(id)tiles[0];
        mark(rp_begin_ex_(mode)!=NULL);
        mark(g_pass.serial);mark(g_pass.att_bytes);mark(g_pass.tw);mark(g_pass.th);
        mark(g_pass.dw);mark(g_pass.dh);mark(g_pass.dfmt);mark(g_pass.sfmt);mark(g_pass.samples);
        mark(g_pass.dup_omit);mark(g_rp_aw);mark(g_rp_ah);mark(g_rp.att_wrote);mark(g_rp.unused_dc);
        mark(g_rp.ds_cc_cl);mark(g_rp.col_cc_cl);mark(g_rp.fsp_pass);mark(g_rp.sm_pass);
        mark(g_bw_load);mark(g_bw_store);mark(g_pass_full_rw);mark(g_sd_pend);mark(g_sd_dup_mask);mark(g_nsd);
        for(int i=0;i<8;i++){mark(g_pass.cfmt[i]);mark(g_rp.fsp_layer[i]);mark(R.clear_c[i]);}
        for(int i=0;i<g_nsd;i++){sd_att a=g_sd[i];mark(a.ser);mark(a.bytes);mark(a.lv);mark(a.sl);mark(a.idx);
            mark(a.depth);mark(a.load);mark(a.wrote);mark(a.rast);mark(a.fam_san);}
        for(int i=0;i<g_nrtm;i++){mark(g_rtm[i].n);mark(g_rtm[i].slice);}
        g_enc=nil;
        rt_mirror_defer();
        mark(g_nrtmd);mark(g_rtmd_env_lo);mark(g_rtmd_env_hi);
        if (g_nrtmd) rt_mirror_drain();
        mark(g_rtmd_flushing);
        NVNcopyRegion rr={(int)(round%9),(int)(seed%7),0,24,32,1};
        gsb_store(&textures[0],(id)tiles[0],0,0,1,&rr);
        gsb_store_buf(&textures[0],0,0,1,&rr,0x30000,256,8192);
        return digest;
    }
}
OBJC
rustc --edition 2024 -O -Dwarnings --test native/metal_m2_timing.rs -o "$work/phases"
"$work/phases"
for side in reference port; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    if [ "$side" = reference ]; then
        module=metal_driver_pr23
        set --
    else
        module=metal_driver
        set -- -DPORT
    fi
    for part in formats metal_ops "$module"; do "$install" adapt "$part" "$work"; done
    extract "$stage/nvn_mtl.m"
    "${CC:-clang}" -fobjc-arc -Wno-deprecated-declarations -mcpu="$cpu" -O2 -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" \
        "$@" -c "$work/fixture.m" -o "$work/$side.o"
    set --
    if [ "$side" = port ]; then set -- --cfg ported; fi
    rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation -lframework=Metal \
        native/checks/metal_m2_render.rs -o "$work/$side"
    DM_AB=24 "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
test "$(wc -l < "$work/port.out")" -eq 8192
echo "Metal render passes matched the previous driver in 8192 rounds"
