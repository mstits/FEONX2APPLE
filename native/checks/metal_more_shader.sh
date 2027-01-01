#!/bin/sh
# Differential registry tests with synthetic descriptors and real Metal
# buffer and sampler allocation when a device is available.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/shader-more.XXXXXXXX")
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
cat > "$work/test.m" <<'OBJC'
#import <Metal/Metal.h>
#import <os/lock.h>
#import <objc/runtime.h>
#include <assert.h>
#include <stdatomic.h>
#include "nvn_obj.h"

static id<MTLDevice> g_dev;
static uint64_t events;
static void note(uint64_t n){events=events*109+n;}
void dm_log(const char *fmt,...){
    va_list args;va_start(args,fmt);vprintf(fmt,args);va_end(args);puts("");
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define MDIE(...) abort()
static NSMutableDictionary *g_shmap;
static char game[24];
#define DM_GAME_ID game
#define DMSH_CHAIN "test"
static const char *feo_shader_chain(void){return DMSH_CHAIN;}
typedef struct {int accesses;} feo_m3_routes;
static feo_m3_routes feo_routes;
void feo_m3_routes_read(const feo_m3_routes *routes,const char *name,const char *chain){
    assert(routes==&feo_routes);
    feo_routes.accesses++;
    g_shmap=[@{ @(name):@(chain) } mutableCopy];
}

typedef struct vc_set {void *value;} vc_set;
typedef struct {uint32_t pf;} vc_key;
typedef struct NvWtAlias NvWtAlias;
#include "types.h"
@implementation NvPkg @end
@implementation NvSparseTbuf @end
@interface NvSparse : NSObject { @public int gpu; uint64_t stamp, block; } @end
@implementation NvSparse @end
@interface NvImageHeap : NSObject { @public _Atomic uint64_t valid_wh; uint8_t compressed; } @end
@implementation NvImageHeap @end
@interface Texture : NSObject
@property(strong) Texture *parentTexture;
@property(strong) NvImageHeap *family;
@property uint64_t size;
@end
@implementation Texture @end
static Texture *base,*twin,*sample,*other;
static NvPkg *pkg;
static id owner;
static char g_tbuf_sparse_key;
static treg_t *g_treg;
static int g_ntreg=4,g_pool_walk;
static uint32_t g_tu_now;
static uint64_t g_sub_serial,g_retired_used_sub,g_stat_sparse_clean_reuse;
static _Atomic unsigned g_image_heap_comp_n;
static _Atomic uint64_t g_arena_made,g_arena_live,g_arena_live_bytes,g_arena_freed,g_arena_freed_bytes;
static uint64_t written,generation,epoch;
static int invalidate;
static unsigned slow;
void *own_peek_ref(uint64_t serial){note(serial);return (__bridge void *)owner;}
uint64_t nvn_dirty_sparse_writes(void){note(11);return written;}
uint64_t nvn_sparse_gen(void){note(12);return generation;}
uint64_t nvn_dirty_now(void){note(13);return written;}
uint64_t nvn_dirty_span_gen(const void *span){note(14);return *(uint64_t *)span;}
int nvn_sparse_since(const void *pool,uint64_t lo,uint64_t len,uint64_t gen,uint64_t stamp){
    note(pool!=NULL);note(lo);note(len);note(gen);note(stamp);
    return written>=lo && written-lo<len && generation!=gen && written!=stamp;
}
static int sp_pidx_has_any(const NvSparse *s,const uint64_t *blocks,int n){
    note(n);
    for(int i=0;i<n;i++) if(blocks[i]==s->block)return 1;
    return 0;
}
static uint64_t treg_ep(void){note(epoch);if(invalidate)g_treg[1].view_ser=0;return epoch;}
#define tex_by_id_ref observed_miss
void *observed_miss(int index){
    note(index);slow++;
    if(index<0 || index>=g_ntreg || !g_treg[index].ok)return NULL;
    g_treg[index].view_rid+=17;
    return g_treg[index].view;
}
static NvImageHeap *fam_owner(id<MTLTexture> tex,uint64_t *size){
    Texture *t=(id)tex;*size=t.size;note(t.size);return t.family;
}
static int fam_is_valid(id<MTLTexture> t){
    uint64_t size;
    NvImageHeap *f=fam_owner(t,&size);return !f || !f->compressed || f->valid_wh==size;
}
static void fam_track_pool_serial(NvImageHeap *f,uint64_t serial,uint64_t wh){note(serial);note(wh);note(f->valid_wh);}
void treg_sampled_pkg_add(int index){note(100+index);}
void treg_sampled_pkg_del(int index){note(200+index);}
static vc_set storage[2];
id<MTLTexture> vc_get(id<MTLTexture> t,const vc_key *k){note(k->pf);return k->pf==17 ? t:nil;}
id<MTLTexture> vc_set_get(vc_set *s,const vc_key *k){
    note(k->pf);note(s==&storage[1]);return s?(__bridge id)s->value:nil;
}
int feo_m3_put(uint64_t key,const void *pool,const vc_key *k,id<MTLTexture> v,vc_set **slot){
    note(key==(uintptr_t)(__bridge void *)base);note(pool!=NULL);note(k->pf);
    if(!slot)return 0;
    if(!*slot)*slot=&storage[slot==&pkg->sample_views];
    (*slot)->value=(__bridge void *)v;return 1;
}
void res_add_at(id<MTLBuffer> b,int line){assert(line>0);note(b.length);note(b.storageMode);}
#define res_add(b) res_add_at(b,__LINE__)
void res_remove(id<MTLBuffer> b){note(b.length);note(b.storageMode);}
#include "driver.h"
static int warmed;
static void warm_start(void){warmed++;shmap_load();}
static void exercise_map(void){
    strcpy(game,"initial");
    dispatch_apply(256,dispatch_get_global_queue(0,0),^(size_t i){
        @autoreleasepool { shmap_read_once();assert([g_shmap[@"initial"] isEqual:@"test"]); }
    });
    assert(feo_routes.accesses==1 && !warmed);
    for(int i=0;i<256;i++){
        shmap_load();
        assert(warmed==1);
        g_shmap=nil;
        snprintf(game,sizeof game,"synthetic-%d",i);
        shmap_read();shmap_read();
        assert([g_shmap[@(game)] isEqual:@"test"] && feo_routes.accesses==2+i);
    }
}
static void exercise_gpu(int n){
    if(!g_dev)return;
    int priv=n&1;
    size_t len=256+(n*613)%65536;
    feo_arena a=feo_arena_create(len,len/2,priv);
    assert(a.buf && !!a.cpu!=priv && !a.used && !a.fence && a.len>=len);
    assert(a.gpu==[(__bridge id<MTLBuffer>)a.buf gpuAddress]);
    if(a.cpu)memset(a.cpu,n,len);
    feo_arena_retire(a.buf,a.len,priv,!!(n&2));
    note(g_arena_made);note(g_arena_live);note(g_arena_live_bytes);note(g_arena_freed);
    note(g_arena_freed_bytes);note(g_gb_made);note(g_gb_live_bytes);
    g_samp_zero=nil;g_samp_zero_u=nil;g_samp_zero_v=NULL;
    id<MTLSamplerState> normal=samp_pool_zero(),rect=samp_pool_zero_u();
    assert(normal && rect && normal==samp_pool_zero() && rect==samp_pool_zero_u());
    assert(g_samp_zero_v==(__bridge void *)normal);
    assert(g_samp_zero_rid==normal.gpuResourceID._impl && g_samp_zero_u_rid==rect.gpuResourceID._impl);
}
static void exercise(int n){
    static uint64_t span;
    span=n+1;written=16+n%15;generation=n+99;epoch=n+1;
    g_pool_walk=n%5==0;g_tu_now=n+300;g_sub_serial=n+200;
    g_image_heap_comp_n=n%3;invalidate=n%11==1;
    pkg=[NvPkg new];pkg->tex=(id)base;pkg->twin=(id)twin;pkg->view=(id)sample;
    pkg->mem=16;pkg->size=8;pkg->pool=&span;pkg->stamp=19;
    pkg->span=n&4?&span:NULL;pkg->movie_gen=n%7==2;
    pkg->sparse=n%3==0;pkg->sp_untracked=n%13==4;
    pkg->vgen=n%7==5?generation:80;
    owner=n%19==0?nil:n%17==3?other:pkg;
    NvSparse *ps=[NvSparse new];ps->gpu=n%5==2;ps->block=n%4;ps->stamp=n;
    if(n%3==1)pkg->ps=ps;
    NvSparseTbuf *buf=[NvSparseTbuf new];buf->stamp=n;buf->mapped_end=n%13;buf->sp_untracked=n%7==1;
    objc_setAssociatedObject(base,&g_tbuf_sparse_key,n%9 ? buf:nil,OBJC_ASSOCIATION_RETAIN);
    treg_t *r=&g_treg[1];memset(r,0,sizeof *r);
    r->ok=n%7!=0;r->view_pkg=n&1;r->view=(__bridge void *)sample;
    r->view_dirty=n%3==0?written:0;r->view_rgen=n%4?span:2;
    r->view_tt=n;r->view_pf=n+777;r->view_rid=n+112;r->view_ser=n%7==1?0:epoch;
    r->t.serial=n+21;r->t.pool=(void *)&span;r->t.mem=(void *)(uintptr_t)(16+(n%17==0));r->t.L.size=8;
    r->retired=n%4!=0;r->sampled_pkg=n%4!=3;
    uint64_t blocks[]={1,3};
    r->t.d.target=NVN_TEXTURE_TARGET_BUFFER;
    note(feo_registry_physical(r,1,blocks,2));
    r->t.d.target=1;
    note(feo_registry_physical(r,n%4==1?-1:1,blocks,n%3));
    note(pkg->wseen);note(pkg->vseen);note(g_stat_sparse_clean_reuse);
    Texture *selected=@[base,twin,sample,other][n%4];
    treg_pkg_stamp(r,(id)selected);
    note(r->view_stamp);note(r->view_dirty);note(r->view_span==&span);
    note(treg_view_fresh(r));
    int i=n%13==1?-1:n%17==0?6:1;
    void *view=NULL;uint8_t tt=98;uint32_t pf=78;
    note(tex_fast(i)!=NULL);
    note(tex_fast_rid_meta(i,&view,&tt,&pf));note(view==r->view);note(tt);note(pf);
    note(tex_fast_rid_meta(i,NULL,NULL,NULL));note(r->used);note(r->used_sub);note(g_retired_used_sub);
    base.family->valid_wh=n%3==2?8:16;base.family->compressed=n%5!=0;
    r->view_fam=n%7?(__bridge void *)base.family:NULL;r->view_fam_wh=n%4==0?8:16;
    r->im=(__bridge void *)other;r->im_of=n%7==0?NULL:r->view;
    note(treg_fam_valid(i,(id)selected));note(treg_fam_pool_ok(i,(id)selected,r->t.serial));
    vc_key key={.pf=n%23};
    NvPkg *found=nil;
    note(vc_get_registered((id)selected,&key,r->t.serial,&found)!=nil);
    note(found==pkg);
    note(vc_put_registered((id)selected,r->t.pool,&key,(id)other,found));
    note(vc_get_registered((id)selected,&key,r->t.serial,&found)==(id)other);
    note(ttype(n%16-3,n));note(tbuf_align(n));note(treg_log_want());
    printf("%d %u %llu\n",n,slow,events);
}
int main(void){
    @autoreleasepool {
        setenv("DM_NVN_TREG_ID","34",1);setenv("DM_TBUF_ALIGN","0x201",1);
        exercise_map();
        g_treg=calloc(g_ntreg,sizeof *g_treg);
        base=[Texture new];twin=[Texture new];sample=[Texture new];other=[Texture new];
        sample.parentTexture=twin;twin.parentTexture=base;
        base.family=[NvImageHeap new];sample.family=base.family;
        base.size=8;sample.size=16;
        g_dev=MTLCreateSystemDefaultDevice();
        fprintf(stderr,"Shader registry Metal device %s\n",g_dev?g_dev.name.UTF8String:"unavailable (registry only)");
        for(int i=0;i<2048;i++)@autoreleasepool{
            if(i<512)exercise_gpu(i);
            exercise(i);
        }
        free(g_treg);
    }
}
OBJC
for side in reference port; do
    root="$work/$side"
    stage="$root/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    adapter=metal_driver
    if [ "$side" = reference ];then adapter=metal_driver_pr26;fi
    for step in formats metal_ops "$adapter"; do
        "$install" adapt "$step" "$root"
    done
    source="$stage/nvn_mtl.m"
    sed -n '
        /^@interface NvPkg : NSObject/p
        /^@interface NvSparseTbuf : NSObject/,/^@end/p
        /^typedef struct { int ok, view_pkg;/,/} treg_t;/p
    ' "$source" > "$root/types.h"
    sed -n '
        /^static inline uint64_t vc_addr(/p
        /^\/\/ Shader mapping table (output/,/^\/\/ c1_full.tsv/p
        /^static void shmap_read(void) {/,/^}/p
        /^static const char \*feo_shader_game_id(/,/^_Static_assert(sizeof(feo_shader_startup)/p
        /^int feo_registry_physical(/,/^}/p
        /^extern void \*tex_by_id_ref(int);/p
        /^extern int feo_registry_physical(/,/^    offsetof(treg_t, used_sub) == 592,/p
        /^static vc_set \*\*vc_package_set(/,/^static void vc_put(/{ /^static void vc_put(/!p; }
        /^extern .*vc_get_registered(/p
        /^extern .*vc_put_registered(/p
        /^extern NSUInteger feo_shader_alignment(/p
        /^static NSUInteger tbuf_align(NSUInteger al) {/p
        /^static int treg_log_want(void) {/,/^}/p
        /^extern int treg_log_want(/p
        /^static MTLTextureType ttype(/,/^}/p
        /^extern MTLTextureType ttype(/p
        /^static void treg_pkg_stamp(/,/^}/p
        /^extern void treg_pkg_stamp(/p
        /^static inline .*int treg_view_fresh(/,/^}/p
        /^extern int treg_view_fresh(/p
        /^static inline .*void \*tex_fast(/,/^}/p
        /^extern void \*tex_fast(/p
        /^extern id<MTLTexture> tex_float_fit(/,/^static inline int treg_is_rect(/{ /^static inline int treg_is_rect(/!p; }
        /^typedef struct { void \*buf; uint8_t \*cpu; uint64_t gpu; size_t used, len;/,/^static const feo_arena_device feo_scratch/p
    ' "$source" > "$root/driver.h"
    "${CC:-clang}" -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -mcpu="$cpu" -O2 $san -I"$nvn" -I"$nvn/include" -I"$root" -c "$work/test.m" -o "$root/test.o"
    rustc "$@" --edition 2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -Cpanic=abort -O -Ctarget-cpu="$cpu" \
        -Clink-arg="$root/test.o" -lframework=Foundation -lframework=Metal \
        native/checks/metal_more_shader.rs -o "$root/run"
    "$root/run" > "$root/out"
done
cmp "$work/reference/out" "$work/port/out"
echo 'Metal shader startup and texture registry matched across 256 map reads and 2048 registry states'
