#!/bin/sh
# Feed the same layers, reflection and synthetic pipeline keys to each
# planner. Record the cache misses and pass decisions, without opening a GPU.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo_layers.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver; do "$install" adapt "$part" "$work"; done

cat > "$work/test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
@interface NvShader : NSObject {
@public int layer_out;
struct { int nb, bindless, dyn, pool, color_known, may_discard, writes_smask; uint32_t color_mask; nvn_rbind *b; } rf;
}
@end
@implementation NvShader
@end
@interface NvProg : NSObject { @public NvShader *sh[5]; }
@end
@implementation NvProg
@end
@interface Image : NSObject
@property NSUInteger width, height, sampleCount, depth, arrayLength;
@property MTLTextureType textureType;
@property MTLPixelFormat pixelFormat;
@end
@implementation Image
@end
static struct { int on, lo, hi; } g_sm_plan;
static struct { int on, n; uint32_t fmt; } g_fsp_plan;
static struct { uint32_t cfmt[8], dfmt, sfmt, samples; } g_pass;
static struct { int has_rt; p_set_rt rt; uint8_t clear_c[8], clear_d, clear_s; } R;
static struct { int rast_discard, tf_on; struct { int a2c; } ms; struct { int blend_en; } color;
    struct { int on; } restart; struct { uint32_t mask; } chmask; } S;
static uint64_t g_stat_pass, g_sm_nwait, g_fsp_nwait;
static uint32_t seed;
static int g_pso_amp, g_pso_lmap, g_comp4;
static const uint8_t streams[2], *g_exec_next = streams, *g_rg_redirect;
static MTLLogicalToPhysicalColorAttachmentMap *g_fsp_map[8];
static __unsafe_unretained id<MTLRenderPipelineState> g_fsp_ps[8];
typedef struct { int logic, atest; const void *fsfn; uint32_t sb_checked, formats[8]; uint8_t extra[372]; } pso_key;
static Image *image;
#define FSP_MARK streams
#define MLOG(...) ((void)0)
#define PD(...) do { if (0) fprintf(stderr,__VA_ARGS__); } while(0)
#define prog_swrites(p) 0
#define sm_mrt_on() (seed&2)
#define draw_samples_rt(p) ((seed%47)==9)
#define tex_mtl_replay(t) ((id<MTLTexture>)image)
#define mtl_fmt_block(f) ((f)==11)
#define mtl_fmt_depth(f) ((f)==12)
#define pf_int_kind(f) ((f)==13)
#define sw_mode(name,def) 1
#define sw_on(mode) (mode)
#define pso4_init() ((void)0)
#define sb_fits_elig3(...) (seed&4)
#define rg_plan(p,pr) (seed&8 ? &streams[1] : NULL)
static void trace(uint64_t x) { assert(fwrite(&x,8,1,stdout)==1); }
int sm_nc(const p_set_rt *rt) { return rt->n; }
int sm_rt_slice(const p_set_rt *a, const p_set_rt *b, int *l) { *l = seed%69; return (seed%23)!=6; }
int sm_scan(const uint8_t *p,const p_set_rt *rt,int cur,int *lo,int *hi,uint64_t *mask) {
    trace(p==&streams[1]); *lo=0; *hi=seed%9; *mask=(2ULL<<*hi)-1-(seed%13==1);
    return (seed&16) || (p==&streams[1] && (seed&32));
}
static id pso_get(NvProg *pr, id obj) {
    trace(g_pso_amp); for(int i=0;i<8;i++) trace(g_pass.cfmt[i]); return (seed%7) ? pr : nil;
}
static void pso_key_fill(pso_key *k,NvShader *v,NvShader *f,const uint32_t *cf,int a,int b,int c,int d) {
    memset(k,0,sizeof *k); memcpy(k->formats,cf,32); k->logic=seed%17==1; k->atest=seed%19==3;
    for(int i=0;i<8;i++) if(cf[i]) trace(100+i);
}
static id<MTLRenderPipelineState> sm_amp_get(pso_key *k,NvShader *v,NvShader *f) {
    trace(k->sb_checked);
    for(int i=0;i<8;i++) if(k->formats[i] && (seed%27)==(unsigned)i) return nil;
    return (id<MTLRenderPipelineState>)image;
}
#include "driver.h"
void exercise(uint32_t value,uint32_t round) {
    @autoreleasepool {
        seed=value;
        if(!image) image=[Image new];
        image.width=128; image.height=128; image.depth=32; image.arrayLength=seed%12+1;
        image.textureType=(MTLTextureType[]){3,5,6,7,2}[round%5]; image.pixelFormat=11+seed%32;
        image.sampleCount=seed%19==0 ? 4:1; g_comp4=seed%31!=9;
        g_rg_redirect=NULL;
        tex_t textures[8]={0}; R.rt.n=4+round%5; R.has_rt=1;
        for(int i=0;i<8;i++) {
            textures[i].serial=11+(i==2 && seed%11==1);
            R.rt.color[i]=(i==3 && seed%13==5) ? NULL:&textures[i];
            R.rt.cview[i].set_levels=1; R.rt.cview[i].base_level=(seed%7==1?i:0);
        }
        R.clear_c[4]=(seed%19==6);
        S.chmask.mask=seed%11 ? UINT32_MAX:0; S.restart.on=seed%31==7;
        NvProg *program=[NvProg new];
        nvn_rbind bindings[2]={{.kind=round%49},{.kind=seed%46,.rw=seed%29==2}};
        for(int i=0;i<2;i++) {
            program->sh[i]=[NvShader new]; program->sh[i]->rf.b=bindings; program->sh[i]->rf.nb=2;
            program->sh[i]->rf.color_mask=seed%19 ? 255:7; program->sh[i]->rf.color_known=1;
        }
        trace(rg_prog_ok(program)); sm_plan(program);
        trace(g_sm_plan.on); trace(g_sm_plan.lo); trace(g_sm_plan.hi); trace(g_sm_nwait); trace(!!g_rg_redirect);
        p_draw d={.prim=4,.count=3,.instances=1,.ind=seed%17==8};
        p_draw_idx di={.prim=seed%2 ? 4:5,.count=6,.instances=1};
        for(int i=0;i<2;i++) {
            fsp_plan(program, round&1 ? &d:NULL,round&1 ? NULL:&di);
            trace(g_fsp_plan.on); trace(g_fsp_plan.n); trace(g_fsp_plan.fmt); trace(g_fsp_nwait);
            trace(g_fsp_last_n); for(int k=0;k<8;k++) trace(!!g_fsp_ps[k]);
        }
    }
}
OBJC

run() {
    side=$1
    dir=$2
    shift 2
    awk -v side="$side" '
        side == "reference" && /^static NSUInteger mip_extent\(/ {single=1}
        /^static int rg_prog_ok\(/ {single=1}
        /^static void sm_plan\(/ {emit=1}
        /^\/\/ Experimental RT range candidate:/ {exit}
        single || emit {print}
        /^}/ {single=0}
    ' "$dir/nvn_mtl.m" > "$work/driver.h"
    if [ "$side" = port ]; then grep -q 'feo_m6_faces_plan' "$work/driver.h"; fi
    "${CC:-clang}" -O2 -fobjc-arc -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-parameter         -I"$work" -I"$nvn" -I"$nvn/include" -c "$work/test.m" -o "$work/fixture.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu"         --cfg "$side" -Clink-arg="$work/fixture.o" -l framework=Foundation -l framework=Metal         - -o "$work/$side" <<RS
#[cfg(port)]
#[path="$PWD/native/metal_m6_targets.rs"]
mod targets;
unsafe extern "C" { fn exercise(value: u32, round:u32); }
fn main() {
    let mut seed = 0x19a8_6b23u32;
    for r in 0..4096 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        unsafe { exercise(seed, r) };
    }
}
RS
    "$work/$side" > "$work/$side.bin"
}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
run reference "$nvn" "$@"
run port "$stage" "$@"
cmp "$work/reference.bin" "$work/port.bin"
echo 'Layer merging and face-split pipeline reuse matched 4096 synthetic passes'
