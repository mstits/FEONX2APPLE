#!/bin/sh
# SPDX-License-Identifier: MIT
# Compare the #26 implementation against the Rust port with the exact ARC
# class from each staged renderer. --metal adds device allocation checks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/placement.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
case ${1:-} in
    --metal) device=--metal ;;
    "") device= ;;
    *) echo "Usage: $0 [--metal]" >&2; exit 2 ;;
esac
extract(){
    awk '
        /^extern (void feo_m2_upload\(|id<MTLTexture> feo_placement_upload\()/ {p=1}
        /^\/\/ ---------- Placement sparse textures/ {p=0}
        /^#define SP(_TILE|_MIN|16_PAGE|16_UNIT) / {print}
        /^typedef struct sp_tl / {print}
        p {print}
    ' "$1" > "$work/upload.h"
    awk '/^typedef struct feo_sparse_index feo_sparse_index;/ {p=1}
         /^static int sp_cmp\(/ {p=0} p {print}' "$1" > "$work/sparse.h"
    awk '/^    uint32_t \*x, \*y, \*z, \*tile;/ {print "typedef struct {";p=1}
         /^_Static_assert\(sizeof\(tex_t\) == 128 && offsetof\(tex_t, d\)/ {p=0}
         /^static char g_sp_key;/ {p=1}
         /^\/\/ Zero newly created non-packaged textures:/ {exit}
         p {print}' "$1" > "$work/placement.h"
}
cat > "$work/check.m" <<'OBJC'
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_fmt_mtl.h"

static uint64_t digest;
static unsigned seed;
static int real,allocated,freed,copies,reused,directs,releases,groups,looks,drawn;
static int accepted[3];
static void mark(uint64_t n){digest=(digest^n)*1099511628211ULL;}
void dm_log(const char *s,...){mark(92);}
#define MLOG(...) dm_log(__VA_ARGS__)
#define MDIE(...) abort()
int feo_pkg_once(unsigned code){mark(code);return 1;}
#define RED_ONCE(k,...) do { if(feo_pkg_once(k)) MLOG(__VA_ARGS__); }while(0)
enum { TEX_META_PACKAGED=2,TEX_META_SPARSE_PLACED=3 };
extern int rb_packed_shift(int),rgb3_comp_bytes(int);
static int g_nvn_deswz_gpu,g_allocprof;
static __thread int t_tex_upload_lookup;
static id<MTLDevice> g_dev;
static nvn_texdesc current;
static pool_t pool;
static id owner;
static int fmt_compressed(int f){return (f>=0x41&&f<=0x50)||(f>=0x79&&f<=0x94);}
static int fmt_depth(int f){return f>=0x31&&f<=0x36;}
int nvn_sparse_pool(const void *p){return p && (((const pool_t *)p)->flags&0x200)!=0;}
int dm_sdk_ounce(void){return !real && (seed&1);}
int feo_pkg_writable(NSUInteger pf,int target){return !!(seed&4);}
static int img_pool_writable_format(NSUInteger pf,int target){return feo_pkg_writable(pf,target);}
int pf_atomic(NSUInteger pf){return pf==53||pf==54;}
void *feo_pkg_device(void){return (__bridge void *)g_dev;}
void feo_pkg_resident(id texture){mark(1);mark([texture width]);}
static void res_add(id t){feo_pkg_resident(t);}
void tex_meta_set(id t,const tex_t *tex,int kind,int gpu){mark(2);mark(kind);mark(gpu);}
int nvn_deswz_gpu_direct_supported(const nvn_texdesc *d){return d->format==0x29 && d->target==4 && d->depth>=32;}
void feo_m2_upload(const tex_t *t,id<MTLTexture> mt,id<MTLTexture> prev,uint64_t *stamp,const void *span,uint64_t since,unsigned *taken,unsigned levels,int direct,int *lookup) {
    assert(lookup==&t_tex_upload_lookup);
    mark(3);mark(mt.usage);mark(!!prev);mark(since);mark(levels);mark(direct);
    copies+=!!prev;directs+=!!direct;
    if(stamp)*stamp=since+1;
    if(taken)*taken=levels;
}
MTLTextureDescriptor *tex_desc(const tex_t *t,int pkg) NS_RETURNS_RETAINED {
    mark(pkg);
    if(!real && seed%61==0)return nil;
    MTLTextureDescriptor *d=[MTLTextureDescriptor new];
    uint32_t pf=0;nvn_fmt_to_mtl(t->d.format,&pf,NULL);
    d.pixelFormat=pf;
    d.textureType=t->d.target==2?MTLTextureType3D:t->d.target==4?MTLTextureType2DArray:MTLTextureType2D;
    d.width=t->d.width;d.height=t->d.height;
    d.mipmapLevelCount=t->d.levels;
    d.arrayLength=t->d.target==4?t->d.depth:1;
    d.depth=t->d.target==2?t->d.depth:1;
    d.storageMode=MTLStorageModePrivate;
    d.usage=MTLTextureUsageShaderRead;
    return d;
}
@interface ProbeTexture : NSObject
@property MTLTextureDescriptor *desc;
@property NSUInteger firstMipmapInTail,tailSizeInBytes,allocatedSize;
@property id parentTexture;
@end
@implementation ProbeTexture
-(id)forwardingTargetForSelector:(SEL)sel{return _desc;}
-(void)dealloc{freed++;}
@end
@interface ProbeDevice : NSObject @end
@implementation ProbeDevice
-(MTLSize)sparseTileSizeWithTextureType:(NSUInteger)ty pixelFormat:(NSUInteger)pf sampleCount:(NSUInteger)s sparsePageSize:(NSUInteger)p {
    mark(ty);mark(pf);mark(s);mark(p);
    uint32_t x,y,z;nvn_tex_sparse_tiles(&current,&x,&y,&z);
    return MTLSizeMake(seed%13?x*(ty==7?2:1):x+1,seed%31?y:y+1,seed%37?1:2);
}
-(MTLSizeAndAlign)heapTextureSizeAndAlignWithDescriptor:(MTLTextureDescriptor *)d{
    return (MTLSizeAndAlign){seed%17?64u<<20:(64u<<20)-1,4096};
}
-(id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)d {
    mark(d.placementSparsePageSize);mark(d.allowGPUOptimizedContents);mark(d.usage);
    if(seed%43==0)return nil;
    ProbeTexture *p=[ProbeTexture new];p.desc=d;allocated++;
    uint32_t x,y,z;
    p.firstMipmapInTail=nvn_tex_sparse_tiles(&current,&x,&y,&z)+(seed%29==0);
    p.tailSizeInBytes=seed%23?(current.target==2?16384*(1+seed%16):65536):8192;
    p.allocatedSize=seed%19?4000:270u<<20;
    return (id)p;
}
@end
#include "upload.h"
static pthread_mutex_t g_sp_mu=PTHREAD_MUTEX_INITIALIZER;
static sp_tl entries[17];
static sp_tl *sp_tl_of(uint32_t slot){assert(slot<17);mark(slot);return entries+slot;}
static void sp_release(uint32_t slot){assert(slot<17);mark(slot);releases++;}
static void sp16_slot_free(uint32_t slot){assert(slot<17);mark(slot);groups++;}
#include "sparse.h"
@interface NvPkg:NSObject { @public NvSparse *ps; } @end
@implementation NvPkg @end
static id tex_get(uint64_t serial){mark(serial);return owner;}
BOOL obj_is_tex(id obj){return [obj isKindOfClass:[ProbeTexture class]]||[obj conformsToProtocol:@protocol(MTLTexture)];}
void sparse_sync(NvSparse *s,const tex_t *t,int whole){assert(s->tex);mark(whole);mark(s->ntiled);}
void sparse_look(NvSparse *s,const tex_t *t){assert(s->tex);mark(s->per_layer);looks++;}
#include "placement.h"
static void inspect(NvSparse *s,const tex_t *t,id<MTLTexture> mt){
    assert(s->tex==mt && s->nmap && s->ntiled>0);
    mark(mt.usage);mark(s->gpu);mark(s->is3d);mark(s->tw);mark(s->th);mark(s->td);
    mark(s->layers);mark(s->per_layer);mark(s->tail_at);mark(s->tail_off);mark(s->layer_size);
    mark(s->mtw);mark(s->mth);mark(s->rx);mark(s->ry);mark(s->ncols);mark(s->col_units);mark(!!s->pidx);
    for(unsigned i=0;i<16;i++){
        mark(s->tiles_x[i]);mark(s->tiles_y[i]);mark(s->tiles_z[i]);mark(s->loff[i]);mark(s->loff_t[i]);
        mark(s->mtiles_x[i]);mark(s->mtiles_y[i]);mark(s->mloff[i]);
    }
    for(unsigned i=0;i<=s->ntiled;i++)assert(!s->nmap[i]);
    uint32_t *slots=s->is3d?s->col_slot:s->slot;
    size_t count=s->is3d?s->ncols*s->col_units:s->layers*s->per_layer;
    assert(slots && count && (!s->is3d||(s->mapped3d && s->col_rc)));
    for(size_t i=0;i<count;i++){assert(!slots[i]);if(i%7==0)slots[i]=1+i%17;}
    memset(entries,0,sizeof entries);
    for(unsigned i=0;i<17;i++)entries[i].p=i%3;
    s->undrawn=1;
    sparse_gpu_wrote(t);sparse_gpu_wrote(t);
    mark(s->undrawn);
    for(unsigned i=0;i<17;i++){mark(entries[i].drawn);drawn+=entries[i].drawn;}
}
static void placement(tex_t *t,unsigned i){
    __weak id weak=nil;
    @autoreleasepool {
        int gpu=i%2;
        id<MTLTexture> made=nil;
        NvSparse *s=nil;
        if(gpu){
            made=sparse_gpu_make(t);
            if(made){
                ProbeTexture *view=[ProbeTexture new];allocated++;
                view.parentTexture=made;owner=view;
                sparse_gpu_look(t,view);
                s=objc_getAssociatedObject(made,&g_sp_key);
            }
        }else{
            s=sparse_make(t,0,&made);
            NvPkg *pkg=[NvPkg new];pkg->ps=s;owner=pkg;
        }
        assert(!!made==!!s);
        weak=s;
        mark(!!s);
        if(s){
            accepted[t->d.target==1?0:t->d.target==4?1:2]++;
            inspect(s,t,made);
        }
        owner=nil;
    }
    assert(!weak);
}
static void upload(tex_t *t,unsigned i){
    @autoreleasepool {
        g_nvn_deswz_gpu=i%3!=0;g_allocprof=i%11==0;
        pool.flags=i%9==0?0x200:0;
        t->d.flags=i%7==0?0x10:0;
        MTLTextureDescriptor *d=tex_desc(t,1);
        if(d)d.usage=MTLTextureUsageShaderRead|MTLTextureUsageRenderTarget|MTLTextureUsagePixelFormatView|MTLTextureUsageShaderWrite;
        id<MTLTexture> reuse=d?[g_dev newTextureWithDescriptor:d]:nil;
        MTLTextureDescriptor *p=[d copy];
        if(p)switch((seed>>9)%12){
            case 1:p.width++;break;
            case 2:p.height++;break;
            case 3:p.mipmapLevelCount++;break;
            case 4:p.depth++;break;
            case 5:p.sampleCount=4;break;
            case 6:p.arrayLength++;break;
            case 7:p.pixelFormat=80;break;
        }
        id<MTLTexture> prev=i%8==0?reuse:p?[g_dev newTextureWithDescriptor:p]:nil;
        if(i%4==0)d.width++;
        if(i%5==0)d.usage=MTLTextureUsageShaderRead;
        uint64_t stamp=0;unsigned taken=0;
        id<MTLTexture> mt=pkg_upload_(t,i%13?&stamp:NULL,reuse,i%2?4:16,prev,t,seed,&taken);
        mark(!!mt);mark(mt==reuse);mark(stamp);mark(taken);
        reused+=mt&&mt==reuse;
    }
}
void run_cases(int hardware){
    @autoreleasepool{
        g_dev=(id)[ProbeDevice new];
        int formats[]={0x25,0x01,0x0b,0x29,0x41,0x79,0x2e,0x33,0x19,0x39};
        for(unsigned i=1;i<=1280;i++){
            seed=i*2654435761u;digest=i;
            int target=(int[]){1,2,4}[i%3];
            current=(nvn_texdesc){.target=target,.format=formats[(seed>>17)%10],.flags=0x20|(i%41?0:2),
                .width=256u<<(i%4),.height=256u<<((seed>>12)%3),.depth=target==2?(32u<<(i%3)):target==4?1+seed%5:1,
                .levels=1+(seed>>19)%9,.samples=i%59?1:4};
            pool.flags=0x200;
            tex_t t={.d=current,.pool=&pool,.mem=(void *)0x10000000,.serial=i};
            nvn_tex_layout(&t.d,&t.L);
            placement(&t,i);
            if(i%10==1){t.d.target=4;t.d.format=0x29;t.d.depth=32;t.d.width=t.d.height=64;t.d.levels=1;current=t.d;}
            upload(&t,i);
            printf("%u %llx %d %d\n",i,digest,allocated,freed);
        }
        assert(allocated==freed && copies && reused && directs);
        int on=!getenv("DM_NVN_SPARSE_TILES")||atoi(getenv("DM_NVN_SPARSE_TILES"));
        if(on)assert(accepted[0]&&accepted[1]&&accepted[2]&&releases&&groups&&looks&&drawn);
        else assert(!accepted[0]&&!accepted[1]&&!accepted[2]);
        fprintf(stderr,"Sparse placements %d 2D, %d arrays, %d volumes. Uploads reused %d, copied %d, direct %d\n",accepted[0],accepted[1],accepted[2],reused,copies,directs);
        if(hardware && on){
            g_dev=MTLCreateSystemDefaultDevice();assert(g_dev);
            real=1;
            int placed=0;
            for(unsigned i=0;i<256;i++) @autoreleasepool {
                unsigned width=256+128*(i%16),height=256+128*(i/16);
                current=(nvn_texdesc){.target=1,.format=0x25,.flags=0x20,.width=width,.height=height,.depth=1,.levels=1,.samples=1};
                tex_t t={.d=current,.pool=&pool,.mem=(void *)0x10000000,.serial=i+1};
                pool.flags=0x200;nvn_tex_layout(&t.d,&t.L);
                id<MTLTexture> mt=sparse_gpu_make(&t);
                if(mt){assert(mt.width==width && mt.height==height && mt.isSparse);placed++;}
                printf("hardware %u %d %lu\n",i,!!mt,(unsigned long)mt.usage);
                pool.flags=0;
                t.d.flags=0;t.d.width=16+i%16;t.d.height=16+i/16;
                nvn_tex_layout(&t.d,&t.L);
                uint64_t stamp=0;unsigned taken=0;
                id<MTLTexture> first=pkg_upload_(&t,&stamp,nil,4,nil,&t,i,&taken);
                assert(first && first.width==t.d.width && taken==1);
                id<MTLTexture> same=pkg_upload_(&t,&stamp,first,4,nil,&t,i,&taken);
                assert(first==same);
                int prior=copies;
                id<MTLTexture> second=pkg_upload_(&t,&stamp,first,16,first,&t,i,&taken);
                assert(second && second!=first && copies==prior+1);
            }
            fprintf(stderr,"%s created %d of 256 placement textures and passed 256 upload reuse checks\n",g_dev.name.UTF8String,placed);
            assert(placed);
        }
        g_dev=nil;
    }
}
OBJC
for side in reference port; do
    module=metal_driver_pr26
    set --
    if [ "$side" = port ];then module=metal_driver;set -- --cfg port;fi
    cp "$nvn/nvn_mtl.m" "$stage/"
    for step in formats metal_ops "$module";do "$install" adapt "$step" "$work";done
    extract "$stage/nvn_mtl.m"
    "${CC:-clang}" -O2 -mcpu="$cpu" -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" -c "$work/check.m" -o "$work/test.o"
    if [ "$side" = port ];then
        nm -uj "$work/test.o" > "$work/imports"
        for name in feo_placement_drop feo_placement_upload sparse_make sparse_gpu_look sparse_gpu_wrote sparse_gpu_make;do
            grep -qx "_$name" "$work/imports"
        done
    fi
    case ${FEO_SANITIZER:-} in
        "") ;;
        address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes "$@" ;;
        *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
    esac
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/test.o" -lobjc -lframework=Foundation -lframework=Metal \
        native/checks/metal_more_texture.rs -o "$work/$side"
    for enabled in 0 1;do
        DM_NVN_SPARSE_TILES=$enabled "$work/$side" $device > "$work/$side.$enabled"
    done
done
for enabled in 0 1;do cmp "$work/reference.$enabled" "$work/port.$enabled";done
echo 'Metal sparse placement and upload matched 1,280 traces each with sparse tiles off and on'
