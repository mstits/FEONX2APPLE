#!/bin/sh
# Compare descriptor fields, cache entries, alias callbacks and queue ordering
# from the previous and current adapters. No GPU or external shader is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_more_compute.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
sed -n '/^static NSMutableDictionary.*g_copy_t2t_pso;/,/^static int g_draw_tex_failed;/p' "$nvn/nvn_teardown_decl.inc" >"$work/cache.h"
cat >"$work/test.m" <<'OBJC'
#import <Metal/Metal.h>
#include <os/lock.h>
#include "nvn_obj.h"
#include "cache.h"
static unsigned trace, seed, fault;
static void event(unsigned a) { trace = trace * 16777619u + a; }

@interface Probe:NSObject
@property NSString *name;
@property NSString *label;
@property NSUInteger pixelFormat, usage, width, height;
@end
@implementation Probe
- (MTLFunctionType)functionType { return [_name isEqualToString:@"vs"] ? MTLFunctionTypeVertex : MTLFunctionTypeFragment; }
- (id)newFunctionWithName:(NSString *)name {
    if (fault==1 && [name isEqualToString:@"fsq"]) return nil;
    if (fault==2 && [name isEqualToString:@"fs"]) return nil;
    if (fault==3 && [name isEqualToString:@"fsa"]) return nil;
    Probe *p=[Probe new]; p.name=name; return p;
}
- (id)newArgumentTableWithDescriptor:(MTL4ArgumentTableDescriptor *)d error:(NSError **)e {
    event(10*d.maxTextureBindCount + 2*d.maxSamplerStateBindCount + d.maxBufferBindCount);
    return fault==4 ? nil : [Probe new];
}
- (id)newSamplerStateWithDescriptor:(MTLSamplerDescriptor *)d {
    event(31*d.supportArgumentBuffers + 13*d.magFilter + 3*d.minFilter + d.sAddressMode + d.tAddressMode);
    return fault==5 ? nil : [Probe new];
}
- (id)newDepthStencilStateWithDescriptor:(MTLDepthStencilDescriptor *)d {
    event(73*d.depthWriteEnabled + d.depthCompareFunction + 3*d.frontFaceStencil.stencilCompareFunction + d.backFaceStencil.depthStencilPassOperation);
    return [Probe new];
}
- (id)newBufferWithLength:(NSUInteger)n options:(NSUInteger)o { event(29*n+o); return [Probe new]; }
- (id)computeCommandEncoder { event(891); return self; }
- (void)barrierAfterQueueStages:(NSUInteger)a beforeStages:(NSUInteger)b visibilityOptions:(NSUInteger)v { event(a+13*b+v); }
- (void)barrierAfterStages:(NSUInteger)a beforeQueueStages:(NSUInteger)b visibilityOptions:(NSUInteger)v { event(a+7*b+v); }
- (void)copyFromBuffer:(id)a sourceOffset:(NSUInteger)x toBuffer:(id)b destinationOffset:(NSUInteger)y size:(NSUInteger)n { event(13*x+17*y+n+(a==b)); }
- (void)copyFromTexture:(id)t sourceSlice:(NSUInteger)s sourceLevel:(NSUInteger)l sourceOrigin:(MTLOrigin)o sourceSize:(MTLSize)z
    toTexture:(id)dst destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl destinationOrigin:(MTLOrigin)d {
    event(s+l+ds+dl+d.x+d.y+d.z+o.x+o.y*3+o.z*11+z.width*17+z.height*29+z.depth*41+(t!=dst));
}
- (void)endEncoding { event(19); }
@end
static id<MTLDevice> g_dev;
static id g_cb, g_present_cb[6], g_tf_enc;
static int g_last_end_relaxed, g_rc_skip, g_dss_dirty;
static id<MTLLibrary> host_lib(const char *name,NSError **e) {
    event(name[0]); return (id)g_dev;
}
static id rec_table(id table) { event(67); return table; }
static id<MTLRenderPipelineState> dev_rps(MTLRenderPipelineDescriptor *d,NSError **e) {
    MTLRenderPipelineColorAttachmentDescriptor *c=d.colorAttachments[0];
    event(c.pixelFormat*17 + c.writeMask + d.depthAttachmentPixelFormat*23 + d.stencilAttachmentPixelFormat*13);
    const char *name=d.fragmentFunction.name.UTF8String;
    while (*name) event(*name++);
    return (seed & 7) ? (id)[Probe new] : nil;
}
static MTLColorWriteMask mtl_color_write_mask(MTLPixelFormat pf,uint32_t mask) { return mask; }
static void m7_alias_res(id obj) { event(5); }
#define res_add m7_alias_res
static void res_commit(void) { event(7); }
static void tf_pass_end(void) { event(11); }
static NSUInteger resource_vis(void) { return (seed&3)+1; }
static void fbd_written(id t) { event(8); }
static void col_cc_inv(id t) { event(12); }
#define MLOG(...) ((void)0)
#define RED_ONCE(k,...) event(k)
#define PD(...) ((void)0)
#define PSO_DIRTY() event(109)
static void args_dirty_all(void) {event(101);}
static void feo_m7_dispatch_pass_done(void) { args_dirty_all(); g_dss_dirty=1; PSO_DIRTY(); }
static struct {int has_rt,has_sc; p_set_rt rt; p_scissor sc;} R;
static struct {chmask_st chmask;} S;
static tex_t textures[8];
static Probe *images[8];
static void *tex_mtl_replay_ref(const tex_t *t) { return (__bridge void *)images[t-textures]; }
#define tex_mtl_replay(t) ((__bridge id<MTLTexture>)tex_mtl_replay_ref(t))
static void rt_sub(const p_set_rt *r,int k,uint64_t *ser,int *lv,int *sl) { *ser=k; *lv=k%3; *sl=k%5; event(k); }
static int fmt_int_or_ds(NSUInteger f) { return f==12; }
static int mtl_fmt_block(NSUInteger f) {return f==13;}
static void sparse_gpu_wrote(const tex_t *rt) {event(rt->serial+77);}
static void tu_wrote(id d) {event(79);}
static void fb_snap_invalidate(uint64_t ser) {event(ser);}
static int bcp_before(const tex_t *t,id d,tex_t *o) {event(53); *o=*t; return t->serial&1;}
static unsigned mtl_pf_chmask(NSUInteger f) {return f&15;}
static void fam_mark_valid(id d) {event(81);}
static void gsb_store(const tex_t *rt,id d,unsigned lv,unsigned sl,unsigned n,const NVNcopyRegion *r) {event(3*lv+5*sl+n+r->width);}
static void bcp_after_to(const tex_t *rt,const tex_t *pair,unsigned lv,unsigned sl,const NVNcopyRegion *r) {event(7*pair->serial+r->width);}
static void ua_note_write(const tex_t *rt,id d,int c,int z) {event(83+rt->serial);}
#include "driver.h"

int feo_m7_dispatch_draw_layer(const feo_m7_dispatch_draw_job *j,NVNcopyRegion *r) {
    event(43*j->mask + j->channels + (j->clip!=NULL) + 7*(j->render.pipeline!=nil) + 13*(j->render.table!=nil));
    r->width=j->mask*3; return (int)((seed>>j->level)&3)-1;
}
int main(void) {
    g_dev=(id)[Probe new]; g_cb=[Probe new]; id other=[Probe new];
    for(int i=0;i<6;i++) g_present_cb[i]=[Probe new];
    seed=871;
    for (unsigned i=0;i<2048;i++) @autoreleasepool {
        seed=seed*1664525u+1013904223u;
        trace=0;
        fault=(i%37==0) ? (i/37)%6 : 0;
        if (i%37==0) {
            g_copy_t2t_failed=g_draw_tex_failed=g_dlss_alpha_failed=0;
            g_copy_t2t_pso=nil; g_draw_tex_pso=nil; g_dlss_alpha_cache=nil; g_mfx_word=nil;
        }
        unsigned d=seed>>31, stencil=d&((seed>>9)&1), scopy=stencil&((seed>>12)&1), square=(1-d)&((seed>>8)&1);
        unsigned pf=d?(stencil?260:252):70+(seed%6);
        feo_m7_dispatch_render render={0};
        if (!g_copy_t2t_failed && feo_m7_dispatch_copy_init())
            render=feo_m7_dispatch_copy_pipeline(pf,d,stencil,scopy,square,seed&1);
        event(3*(render.depth==g_copy_t2t_dss)+5*(render.depth==g_copy_t2t_dss_s)+11*(render.sampler==g_copy_t2t_samp[1])+(render.pipeline!=nil));
        event(dlss_alpha_pso(70+(seed%9))!=nil);
        R.has_rt=1; R.has_sc=seed&1; R.rt.n=1+seed%8; S.chmask.mask=seed;
        for (unsigned k=0;k<8;k++) {
            textures[k].serial=seed+k;
            R.rt.color[k]=(seed>>(k+12))&1 ? &textures[k]:NULL;
            images[k]=(seed>>k)&3 ? [Probe new]:nil;
            images[k].pixelFormat=10+((seed>>k)%7); images[k].usage=(seed>>k)&4;
        }
        p_draw_tex cmd={.d={0,0,32,48}};
        draw_tex(&cmd);
        event(g_copy_t2t_failed + 2*g_draw_tex_failed + 4*g_dlss_alpha_failed);
        g_tf_enc=seed&2 ? other:nil; g_last_end_relaxed=1;
        id cb=i%4==0 ? g_cb:i%4==1 ? other:g_present_cb[i%6];
        mfx_order(cb,(id)g_dev,MTLOriginMake(seed,seed>>1,i%5),MTLSizeMake(70,i,4),seed&8 ? other:nil);
        printf("%u %u %d %lu %lu %lu\n",i,trace,g_last_end_relaxed,g_copy_t2t_pso.count,g_draw_tex_pso.count,g_dlss_alpha_cache.count);
    }
}
OBJC
rustc --edition=2024 -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" --crate-type=staticlib native/metal_more_compute.rs -o "$work/libport.a"
for stage in metal_driver_pr26 metal_driver; do
    dir="$work/$stage"
    mkdir -p "$dir/dm/gfx/nvn"
    cp "$nvn/nvn_mtl.m" "$dir/dm/gfx/nvn/"
    for part in formats metal_ops "$stage"; do "$install" adapt "$part" "$dir"; done
    awk '
        /^typedef struct .*feo_m7_dispatch_render;/ {emit=1}
        /^_Static_assert\(sizeof\(feo_m7_dispatch_render\)/ {emit=0;print "extern int feo_m7_dispatch_draw_layer(const feo_m7_dispatch_draw_job *,NVNcopyRegion *);"}
        /^int feo_m7_dispatch_copy_init\(/ || /^extern int feo_more_draw_texture_init/ {emit=1}
        /^static int copy_t2t_draw\(/ {emit=0}
        /^static void draw_tex\(/ {emit=1;draw=1}
        draw && /^    os_unfair_lock_lock\(&g_rmu/ {emit=0;print "id t=g_dev, ss=g_dev;"}
        draw && /^    if \(has_src_t\) ua_before_read/ {emit=1;draw=0;next}
        /^\/\/ ---------- Compressed-alias pairs:/ {emit=0}
        /^static id<MTL4ArgumentTable> g_dlss_alpha_at;/ {emit=1}
        /^\/\/ One scaler per network and input box/ {emit=0}
        /^static os_unfair_lock g_mfx_word_lock/ {emit=1}
        /^\/\/ MetalFX.*internal work can sit idle/ {exit}
        emit{print}
    ' "$dir/dm/gfx/nvn/nvn_mtl.m" >"$work/driver.h"
    set --
    if [ "$stage" = metal_driver ]; then
        set -- "$work/libport.a"
        printf 'extern int feo_m7_dispatch_copy_init(void);\nextern feo_m7_dispatch_render feo_m7_dispatch_copy_pipeline(NSUInteger,int,int,int,int,int);\n' >>"$work/driver.h"
    fi
    "${CC:-clang}" -mcpu="$cpu" -mmacosx-version-min=26.0 -O2 -fobjc-arc -Werror -I"$nvn" -I"$nvn/include" \
        "$work/test.m" "$@" -framework Foundation -framework Metal -o "$work/run"
    "$work/run" >"$work/$stage.out"
    [ "$(wc -l <"$work/$stage.out")" -eq 2048 ]
done
cmp "$work/metal_driver_pr26.out" "$work/metal_driver.out"
echo "Metal pipeline, target and queue ordering matched 2048 cases"
