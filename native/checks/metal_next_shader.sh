#!/bin/sh
# Compare real reference and staged draw code using synthetic ARC objects.
# Neither side needs a GPU, compiled shader libraries or a game profile.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/shader.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
install=${FEO_INSTALL:-target/release/feo-install}
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"fixture", c"", b"")];' > "$FEO_MSL_TABLE"
for side in metal_driver_pr25 metal_driver; do
    root="$work/$side"
    stage="$root/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    for step in formats metal_ops "$side"; do
        "$install" adapt "$step" "$root"
    done
    source="$stage/nvn_mtl.m"
    # Extract the renderer's actual state, classes, and ABI assertions.
    sed -n '
        /^#define C1_BANK_SIZE/,/^static os_unfair_lock g_c1_lock/p
        /^static NSString \*g_shmap_path/p
        /^@interface MslSibLib/,/^static NSMutableArray<MslSibLib/p
        /^static NSString \*msl_dir_at(/,/^}/p
        /^extern NSString \*msl_dir_at(/p
        /^\/\/ c1_full.tsv .* cb_extent.tsv header match:/,/^extern feo_manifest_tables_t/p
        /^static void shmap_load_tables(/,/^static void msl_sib_tables_load(/{ /^static void msl_sib_tables_load(/!p; }
        /^static void msl_sib_tables_load(/,/^}/p
        /^static const char \*feo_shader_chain(/,/^_Static_assert(sizeof(feo_shader_catalog)/p
        /^static void feo_m3_register(/,/^}/p
        /^static void feo_m3_primary(/,/^}/p
        /^extern void feo_m3_register(/p
        /^extern void feo_m3_primary(/p
        /^static NSDictionary \*feo_m3_extents(/,/^}/p
        /^extern void msl_sib_tables_load(/p
        /^extern NSDictionary \*feo_m3_extents(/p
        /^static int g_mwa_on/,/^enum {/{ /^enum {/!p; }
        /^\/\/ Shader constant bank entries/,/^static NSMutableArray<WarmItem/{ /^static NSMutableArray<WarmItem/!p; }
        /^extern void \*pso_gen_peek(/,/^static nvn_hmap g_pso_fail/{ /^static nvn_hmap g_pso_fail/!p; }
    ' "$source" > "$root/catalog.h"
    awk '
        /^\/\/ ---------- Draw state|^\/\/ ---------- Render passes: SetRenderTargets/ {emit=1}
        /^typedef struct .*sd_att;|^enum .*SD_ATT_MAX =|^static .*g_sd\[SD_ATT_MAX\]|^static uint32_t g_sd_pend;|^static uint8_t g_sd_dup_mask;/ {print}
        /^    uint64_t sbufu_addr\[8\], sbufu_len\[8\];/ {print "typedef struct {";emit=1}
        /^\/\/ One specialization of a shader/ {emit=0}
        /^@class NvRayProgram/ {emit=1}
        /^static uint64_t g_args_seq =/ {emit=1}
        /^static inline int args_changed/ {emit=0}
        emit {print}
        /^} [SR];|^@implementation NvProg @end/ {emit=0}
    ' "$source" > "$root/types.h"
    sed -n '/^\/\/ Size of an attachment-less pass/,/^_Static_assert(sizeof S == 36336/{ /^_Static_assert(sizeof S == 36336/!p; }' "$source" > "$root/draw.h"
done
cat > "$work/test.m" <<'OBJC'
#import <Metal/Metal.h>
#import <os/lock.h>
#import <pthread.h>
#include <stdatomic.h>
#include <assert.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "nvn_hmap.h"
#include "dmsh_abi.h"
#define NTEX 256
#define DMSH_CHAIN "test"
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define MDIE(...) abort()
#define PD(...) dm_log(__VA_ARGS__)
#define RED_ONCE(k, ...) do { if (!atomic_fetch_add_explicit(&g_red_once[k],1,memory_order_relaxed)) MLOG("[RED] " __VA_ARGS__); } while (0)
void dm_log(const char *fmt,...) {
    va_list ap; va_start(ap,fmt); vprintf(fmt,ap); va_end(ap); puts("");
}
#include "types.h"

static uint64_t events;
static void note(uint64_t n) { events = events*101+n; }
static int live;
@interface Entry : NSObject @end
@implementation Entry
- (instancetype)init { if ((self=[super init])) live++; return self; }
- (void)dealloc { live--; }
@end
static void retire(id object) { assert([object isKindOfClass:Entry.class]); note(live); }
@interface Bank : NSObject
@property(strong) NSMutableData *data;
@property uint64_t gpuAddress;
@end
@implementation Bank
- (void *)contents { return self.data.mutableBytes; }
@end
@interface Device : NSObject { uint64_t serial; } @end
@implementation Device
- (id)newBufferWithLength:(NSUInteger)n options:(NSUInteger)options {
    assert(!options);
    Bank *b=[Bank new]; b.data=[NSMutableData dataWithLength:n]; b.gpuAddress=++serial<<24; return b;
}
- (NSUInteger)encodedLength { return 12345; }
- (void)barrierAfterEncoderStages:(NSUInteger)after beforeEncoderStages:(NSUInteger)before visibilityOptions:(NSUInteger)options {
    note(after); note(before); note(options);
}
@end
static Device *g_dev;
static void res_add(id<MTLBuffer> b) { assert(b.contents); note(b.gpuAddress); }
typedef struct {const char *id;} dm_game_t;
static int dm_game_program_count(void) {return 3;}
static const dm_game_t *dm_game_by_program(int slot) {
    static const dm_game_t names[]={{"sample"},{"second"},{"third"}};
    return slot<3 ? &names[slot] : NULL;
}
static _Atomic int reads;
static NSData *msl_data(NSString *path) {
    atomic_fetch_add(&reads,1);
    return [NSData dataWithContentsOfFile:path];
}
#include "catalog.h"

// These callbacks observe the exact program and encoder events requested
// by each implementation. The registry retains the objects by serial.
static NSMutableDictionary<NSNumber *,NvProg *> *registry;
static uint64_t serial=100;
uint64_t nvn_new_serial(void){return ++serial;}
void prog_serial_put(uint64_t key,NvProg *o){registry[@(key)]=o; note(key);}
void prog_serial_del(uint64_t key){assert(registry[@(key)]);[registry removeObjectForKey:@(key)];note(~key);}
void *prog_get_ref(const prog_t *p){return (__bridge void *)registry[@(p->serial)];}
#define prog_get(p) ((__bridge NvProg *)prog_get_ref(p))
uint8_t prog_stage_mask(const prog_t *p){return prog_get(p)->stages;}
void prog_fold_gs(NvProg *o){
    for(int i=0;i<5;i++)note(o->sh[i] ? o->sh[i]->key[0] : 0);
}
static id<MTL4RenderCommandEncoder> g_enc;
static struct {int order,vbar,late_res,vdraws;} g_rp;
static int g_pass_swrite,g_pass_swst,g_rc_skip,g_fb_tiled_bar,g_pso_dirty,g_dss_dirty;
static unsigned g_ed_dirty,g_vbuf_dirty;
static uint16_t g_vbuf_ubd_clean;
static uint64_t g_order_vbar,g_vbuf_write_epoch,g_stat_pass,g_pso_st_sgen,g_mpso_sgen;
static _Atomic int g_gfx_teardown,g_red_once[210];
static _Atomic uint64_t g_fbc_gen;
static inline void fbc_gen_bump(void){atomic_fetch_add_explicit(&g_fbc_gen,1,memory_order_release);}
static MTL4VisibilityOptions resource_vis(void){return 1+(g_stat_pass&2);}
static void rp_end_at(const char *msg,int line){assert(!strcmp(msg,"order_draw") && line>0);note(42);g_enc=nil;}
#define rp_end() rp_end_at(__func__,__LINE__)
#define PSO_DIRTY_PROG() do {g_pso_dirty=1;} while(0)
#define ED_ALL_DYN 0xabffu
#define sw_mode(k,d) (d)
#define sw_on(v) (v)
#include "draw.h"
static void mtl_bump_teardown(void){note(999);}

static uint32_t seed=23;
static uint32_t rnd(void){seed=seed*1664525+1013904223;return seed;}
static void table(NSString *dir,NSString *file,NSString *data){
    assert([data writeToFile:[dir stringByAppendingPathComponent:file] atomically:NO encoding:NSUTF8StringEncoding error:nil]);
}
static void library(NSString *dir,int n) {
    g_sib_libs=[NSMutableArray array];
    g_c1_full_valid=0; g_c1_full=nil; g_cb_ext=nil;
    NSString *path=[dir stringByAppendingPathComponent:@"map.tsv"];
    NSString *game=n&8 ? @"second" : @"sample";
    NSString *header=[NSString stringWithFormat:@"# chain b-test inputs %d ",n];
    table(dir,@"inputs.tsv",n%5 ? [NSString stringWithFormat:@"game\t%@\ninputs\t%d\n",game,n] : @"");
    table(dir,@"c1_full.tsv",[NSString stringWithFormat:@"%@\nfull\n",n&1?header:@"bad"]);
    table(dir,@"cb_extent.tsv",[NSString stringWithFormat:@"%@\nfull\t0:%d\n",n&2?header:@"bad",n+1]);
    reads=0;
    @autoreleasepool {
        feo_m3_primary(path,dir,@"sample");
        feo_m3_register(1+n%3,1,path,dir);
    }
    dispatch_apply(4,dispatch_get_global_queue(0,0),^(size_t i){
        @autoreleasepool { if(i&1) msl_sib_tables_load(g_sib_libs[0]); else (void)feo_m3_extents(1); }
    });
    MslSibLib *s=g_sib_libs.firstObject;
    assert(reads==2 && s->tables_loaded==1);
    assert([msl_dir_at(1) isEqual:dir] && msl_dir_at(0)==g_msl_dir && msl_dir_at(2)==g_msl_dir);
    assert(feo_m3_extents(2)==g_cb_ext && feo_m3_extents(1)==s->cb_ext);
    printf("table %d %d %d %d %d %d %d\n",s->program,s->slot_idx,g_c1_full_valid,s->c1_full_valid,
        [s->c1_full containsObject:@"full"],[s->cb_ext[@"full"] length]!=0,reads);
    NvShader *shader=[NvShader new];
    strcpy(shader->key,n&4?"full_b":"short");
    shader->msl_lib=n%3;
    shader->geo_vertices=n%13==0;
    shader->rf.has_c1=1;
    shader->rf.c1_len=256*(n%11);
    shader->rf.c1=calloc(1,shader->rf.c1_len);
    if(n%7 && shader->rf.c1_len) shader->rf.c1[0]=n%22;
    c1_ensure(shader); c1_ensure(shader);
    assert(!shader->rf.c1);
    printf("bank %d %llu %zu %zu %llu\n",shader->c1_zero,shader->c1_gpu,shader->c1off,g_c1_bank_off,g_c1_count);
    if(n%6==0) shader->ae=(id)g_dev;
    shader->rf.nb=1; shader->rf.b[0].aid=n;
    NSUInteger len=shader_arg_len(shader);
    shader->rf.b[0].aid++;
    printf("length %lu %lu\n",len,shader_arg_len(shader));
    const char *values[]={NULL,"","0","00","1","yes","off"};
    if(values[n%7])setenv("DM_NVN_METALWA",values[n%7],1);else unsetenv("DM_NVN_METALWA");
    g_mwa_on=-1; note(mwa_on());setenv("DM_NVN_METALWA","0",1);note(mwa_on());
    @autoreleasepool {
        nvn_hmap warm={.klen=4},trimmed={.klen=4};
        for(int k=0;k<n%23;k++)nvn_hm_put(&warm,&k,(__bridge_retained void *)[Entry new]);
        NSMutableArray *drop=n%3==0 ? [NSMutableArray array] : nil;
        note(pso_gen_drain_warm(&warm,&trimmed,n%2 ? retire:NULL,drop));
        note(live);note(drop.count);note(trimmed.n);
        free(trimmed.keys);free(trimmed.vals);
    }
    assert(!live);
}
OBJC
cat >> "$work/test.m" <<'OBJC'
static void draw(int n) {
    memset(&S,0xa5,sizeof S);
    g_rc_skip=g_fb_tiled_bar=1;
    g_gfx_teardown=n%5==0;
    g_pso_dirty=g_dss_dirty=g_state_inited=0;
    g_vbuf_ubd_clean=0x81;
    if (n%16==0) g_args_seq=g_vattr_gen=g_pso_st_sgen=g_cbsize_gen[3]=UINT64_MAX;
    state_reset();
    assert(fwrite(&S,1,sizeof S,stdout)==sizeof S);
    state_restore_caches();
    note(g_rc_skip); note(g_fb_tiled_bar);note(g_state_inited);note(g_pso_dirty);note(g_dss_dirty);
    note(g_ed_dirty); note(g_vbuf_dirty); note(g_vbuf_ubd_clean); note(g_vbuf_unaligned_mask);
    note(g_fbc_gen);note(g_args_seq);note(g_vattr_gen);note(g_vstream_gen);note(g_pso_st_sgen);note(g_mpso_sgen);
    for(int i=0;i<7;i++){note(g_args_gen[i]);note(g_cbsize_gen[i]);}
    S.has_vp=n&1; R.has_sc=n&2;
    R.sc=(p_scissor){rnd(),rnd(),rnd(),rnd()};
    for(int i=0;i<4;i++) S.vp[0][i]=(int32_t)rnd()/100000.f;
    if(n%19==3)S.vp[0][0]=NAN;
    if(n%17==7)S.vp[0][2]=NAN;
    if(n%23==1)S.vp[0][3]=INFINITY;
    NSUInteger w,h; bare_dims(&w,&h);note(w);note(h);
    NvProg *p=n%31 ? [NvProg new] : nil;
    unsigned kinds[]={1,2,4,6,7,16,28,30,33,43,45};
    for(int i=0;p && i<6;i++){
        if(!(n&(1<<i)))continue;
        NvShader *s=p->sh[i]=[NvShader new];
        s->rf.color_known=rnd()>>31;s->rf.color_mask=rnd();
        s->rf.omap_known=rnd()>>31;s->rf.omap=rnd();
        s->sb_ro=rnd();s->rf.nb=rnd()%6+1;
        for(int j=0;j<s->rf.nb;j++){
            s->rf.b[j]=(nvn_rbind){.kind=kinds[rnd()%11],.rw=rnd()>>31,.reg=rnd()%33};
        }
    }
    uint64_t ds=((uint64_t)rnd()<<32)|rnd();
    memcpy(&S.ds,&ds,8);S.st_wmask[0]=rnd();S.st_vmask[1]=rnd();
    S.color.blend_en=rnd();S.chmask.mask=rnd(); S.rast_discard=n%11==1;
    tex_t texture={.serial=1000+n};
    R.has_rt=n%13!=0;R.rt.depth=n%4?&texture:NULL;R.rt.n=n%9;
    for(int i=0;i<8;i++)R.rt.color[i]=i<R.rt.n && rnd()%5 ? &texture : NULL;
    g_sd_dup_mask=n%4==0?rnd():0;g_sd_pend=rnd()&2047;g_nsd=10;
    for(int i=0;i<10;i++)g_sd[i]=(sd_att){.idx=i<8?i:-1,.depth=i<8?0:i-7};
    g_stat_pass=n;g_enc=n%17?(id)g_dev:nil;
    g_rp.order=n%3;g_rp.vdraws=(n/3)%4;g_rp.vbar=0;g_rp.late_res=n%7==1;
    g_pass_swrite=g_pass_swst=0;
    if(n%2) order_note(p);
    order_draw(p,n%5==1);
    swrite_note(p);order_note(p);
    for(int i=0;i<3;i++)udc_note_draw(p,rnd());
    note(stencil_draw_may_write());note(prog_swrites(p));note(rt_draw_write_slots(&R.rt,p?p->sh[1]:nil));
    note(g_enc!=nil);note(g_rp.order);note(g_rp.vdraws);note(g_rp.vbar);note(g_rp.late_res);
    note(g_pass_swrite); note(g_pass_swst);note(g_vbuf_write_epoch); note(g_order_vbar);note(g_sd_pend);note(g_red_once[79]);
    assert(fwrite(g_sd,1,sizeof g_sd,stdout)==sizeof g_sd);
    printf("events %d %llu\n",n,events);
}
int main(int argc,const char **argv) {
    assert(argc==2);
    @autoreleasepool {
        g_dev=[Device new];g_msl_dir=@"primary";
        for(int n=0;n<1024;n++) @autoreleasepool {
            if(n<256) library(@(argv[1]),n);
            draw(n);
        }
        registry=[NSMutableDictionary dictionary];
        prog_t sources[64]={0};
        for(int i=0;i<64;i++){
            NvProg *p=[NvProg new]; p->stages=(i%31)+1;
            for(int j=0;j<5;j++) if(p->stages&(1<<j)){
                p->sh[j]=[[NvShader alloc]initCompact];p->sh[j]->key[0]='A'+i%26;
            }
            sources[i].serial=i+1;prog_serial_put(i+1,p);
        }
        const prog_t *saved[5]={0};
        for(int n=0;n<2048;n++) @autoreleasepool {
            S.prog=bind_stages(&sources[2*(n%32)],1);
            S.prog=bind_stages(&sources[1+2*((n/32)%32)],30);
            if(n==0)memcpy(saved,S.bst,sizeof saved);
            if(n%600==599){memcpy(S.bst,saved,sizeof saved);g_pso_dirty=0;prog_resolve();}
            assert(S.prog && registry[@(S.prog->serial)]);
            printf("stage %llu %u %llu %d %lu\n",S.prog->serial,S.prog->magic,events,g_pso_dirty,registry.count);
        }
        assert(serial>612 && registry.count==576);
    }
}
OBJC
for side in metal_driver_pr25 metal_driver; do
    root="$work/$side"
    "${CC:-clang}" -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -mcpu="$cpu" -O2 $san -I"$nvn" -I"$nvn/include" -I"$root" -c "$work/test.m" -o "$root/test.o"
    rustc "$@" --edition 2024 --cfg feo_host_msl -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" \
        -Clink-arg="$root/test.o" -lframework=Foundation -lframework=Metal -lz \
        native/checks/metal_next_shader.rs -o "$root/run"
    "$root/run" "$work" > "$root/out"
done
cmp "$work/metal_driver_pr25/out" "$work/metal_driver/out"
echo 'Metal shader port matched 256 library lifetimes, 1024 pass states and 2048 combined programs'
