#!/bin/sh
# SPDX-License-Identifier: MIT
# Compare queue barriers, byte-exact kernel arguments and mapping lifetimes.
# --metal also submits the extracted upload copies to an actual Metal 4 device.
set -eu
cd "$(dirname "$0")/../.."
case ${1:-} in
    --metal) hardware=--metal ;;
    "") hardware= ;;
    *) echo "Usage: $0 [--metal]" >&2; exit 2 ;;
esac
work=$(mktemp -d "${TMPDIR:-/tmp}/feo_tex.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
extract() {
    awk '
        /^static inline void enc_b_copy_(texture_buffer|buffer_texture|texture)\(/ {print}
        /^    __unsafe_unretained id<MTLBuffer> src;$/ && !found { print "typedef struct {"; emit=1;found=1 }
        emit {print}
        /^} up_blit;/ {emit=0}
        /^static void feo_tex_barrier\(/ {emit=1;print}
        /^extern void feo_tex_targets\(/ {exit}
    ' "$1" > "$work/blits.h"
    awk '
        /^        id<MTLTexture> from = nil;|^        feo_tex_blits\(/ {emit=1}
        /^    }$/ && emit {exit}
        emit {print}
    ' "$1" > "$work/encode.h"
    awk '/^    NSMutableSet \*targets = \[NSMutableSet setWithArray:g_up_texs\];/ {emit=1}
         /^    NSArray \*dsts = targets.allObjects;/ {exit}
         emit {print}' "$1" > "$work/targets.h"
    awk '
        /^static uint64_t g_gsb_stores,/ {emit=1}
        /^static id<MTLComputePipelineState> gsb_swz_pso\(/ {emit=0}
        /^typedef struct .* gsb_tmp_ent;/ {emit=1}
        /^static void gsb_missed\(.*\) \{/ {exit}
        emit {print}
    ' "$1" > "$work/store.h"
    awk '/^enum \{ PKG_IDLE_DS =/ {emit=1}
         /^static uint64_t pkg_evict_idle\(/ {emit=0}
         /^static void mem_trim_reclaim\(|^static uint64_t feo_tex_clock\(/ {emit=1}
         /^\/\/ Deswizzle parameter blocks/ {exit}
         emit {print}' "$1" > "$work/trim.h"
}
cat > "$work/check.m" <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <unistd.h>
#include "nvn_obj.h"
#include "nvn_deswizzle.h"

static uint64_t trace;
static uint32_t flags, sparse_tables, dispatches, split_stores, waits, mapped, host_matches;
static void mark(uint64_t v) {trace=(trace^v)*1099511628211ULL;}
static void shape(MTLSize d){mark(d.width);mark(d.height);mark(d.depth);}
static void origin(MTLOrigin p){mark(p.x);mark(p.y);mark(p.z);}
static id g_blit;
static void fbd_written(id d){mark(1);}
static void ds_cc_inv(id d){mark(2);}
static void col_cc_inv(id d){mark(3);}
static void tex_wf_note_tex(id d){mark(4);}
#include "blits.h"
static void encode(id<MTL4ComputeCommandEncoder> b, up_blit *g_up_blits, int g_nup_blits) {
#include "encode.h"
    NSArray *g_up_texs=@[];
#include "targets.h"
    mark(targets.count);
}
@interface Capture : NSObject
@property NSUInteger tag;
@property NSUInteger gpuAddress;
@property NSUInteger sampleCount;
@property NSUInteger width;
@property NSUInteger depth;
@property NSUInteger pixelFormat;
@property NSUInteger textureType;
@end
@implementation Capture
-(void)barrierAfterEncoderStages:(MTLStages)a beforeEncoderStages:(MTLStages)b visibilityOptions:(MTL4VisibilityOptions)v {
    mark(9);mark(a);mark(b);mark(v);
}
-(void)copyFromBuffer:(Capture *)s sourceOffset:(NSUInteger)o sourceBytesPerRow:(NSUInteger)p sourceBytesPerImage:(NSUInteger)i sourceSize:(MTLSize)sz toTexture:(Capture *)d destinationSlice:(NSUInteger)sl destinationLevel:(NSUInteger)lv destinationOrigin:(MTLOrigin)z {
    mark(10);mark(s.tag);mark(o);mark(p);mark(i);shape(sz);mark(d.tag);mark(sl);mark(lv);origin(z);
}
-(void)copyFromTexture:(Capture *)s sourceSlice:(NSUInteger)sl sourceLevel:(NSUInteger)lv sourceOrigin:(MTLOrigin)z sourceSize:(MTLSize)sz toBuffer:(Capture *)d destinationOffset:(NSUInteger)o destinationBytesPerRow:(NSUInteger)p destinationBytesPerImage:(NSUInteger)i {
    mark(11);mark(s.tag);mark(sl);mark(lv);origin(z);shape(sz);mark(d.tag);mark(o);mark(p);mark(i);
}
-(void)copyFromTexture:(Capture *)s sourceSlice:(NSUInteger)sl sourceLevel:(NSUInteger)lv sourceOrigin:(MTLOrigin)z sourceSize:(MTLSize)sz toTexture:(Capture *)d destinationSlice:(NSUInteger)ds destinationLevel:(NSUInteger)dl destinationOrigin:(MTLOrigin)oz {
    mark(12);mark(s.tag);mark(sl);mark(lv);origin(z);shape(sz);mark(d.tag);mark(ds);mark(dl);origin(oz);
}
@end
void copies(int hardware) {
    @autoreleasepool {
        Capture *objs[6];
        for(int k=0;k<6;k++){objs[k]=[Capture new];objs[k].tag=k+1;}
        encode((id)objs[0],NULL,0);
        for(uint32_t i=1;i<=256;i++){
            up_blit list[32]={0};
            int count=1+i%32;
            for(int k=0;k<count;k++){
                uint32_t r=(i*131+k)*2654435761u;
                unsigned kind=(r>>16)%3;
                list[k]=(up_blit){(id)objs[1],r,r/3,r/5,{r%32+1,i,k+1},kind==0?nil:(id)objs[2+(r%3)],
                    i%7,k%4,{k,i,1},kind==1?nil:(id)objs[2+((r>>7)%3)],kind==0,(r>>14)&1};
            }
            trace=i;
            encode((id)objs[5],list,count);
            printf("copies %u %llx\n",i,trace);
        }
        if(!hardware)return;
        id<MTLDevice> d=MTLCreateSystemDefaultDevice();
        id<MTL4CommandQueue> q=[d newMTL4CommandQueue];
        id<MTL4CommandBuffer> cb=[d newCommandBuffer];
        id<MTL4CommandAllocator> allocator=[d newCommandAllocator];
        id<MTLSharedEvent> event=[d newSharedEvent];
        id<MTLResidencySet> set=[d newResidencySetWithDescriptor:[MTLResidencySetDescriptor new] error:NULL];
        assert(q && cb && allocator && event && set);
        [q addResidencySet:set];
        for(unsigned i=1;i<=256;i++) @autoreleasepool {
            unsigned w=32+(17*i)%100, h=2+(5*i)%38, row=768, len=row*h;
            id<MTLBuffer> input=[d newBufferWithLength:len options:MTLResourceStorageModeShared];
            id<MTLBuffer> output=[d newBufferWithLength:len options:MTLResourceStorageModeShared];
            MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:i&1?MTLPixelFormatRGBA8Unorm:MTLPixelFormatBGRA8Unorm width:w height:h mipmapped:NO];
            desc.storageMode=MTLStorageModePrivate;
            id<MTLTexture> a=[d newTextureWithDescriptor:desc],b=[d newTextureWithDescriptor:desc];
            assert(a && b && input && output);
            for(unsigned j=0;j<len;j++) ((uint8_t *)input.contents)[j]=(j*13+i*77)^(j>>8);
            [set addAllocation:input];[set addAllocation:output];[set addAllocation:a];[set addAllocation:b];[set commit];
            [allocator reset];
            [cb beginCommandBufferWithAllocator:allocator];
            id<MTL4ComputeCommandEncoder> enc=[cb computeCommandEncoder];
            MTLSize z={w,h,1};
            up_blit ops[]={{input,0,row,len,z,a,0,0,{0},nil,0,0},
                {nil,0,0,0,z,b,0,0,{0},a,0,0},{output,0,row,len,z,nil,0,0,{0},b,1,1}};
            encode(enc,ops,3);
            [enc endEncoding];[cb endCommandBuffer];
            id<MTL4CommandBuffer> commands[]={cb};[q commit:commands count:1];[q signalEvent:event value:i];
            assert([event waitUntilSignaledValue:i timeoutMS:5000]);
            for(unsigned y=0;y<h;y++) assert(!memcmp((uint8_t *)input.contents+y*row,(uint8_t *)output.contents+y*row,w*4));
            [set removeAllAllocations];[set commit];
        }
        fprintf(stderr,"Metal 4 on %s matched 256 upload, copy and readback submissions\n",d.name.UTF8String);
    }
}

@interface NvPkg : NSObject { @public uint64_t stored; }
@end
@implementation NvPkg @end
static NvPkg *package;
static Capture *buffer;
static id tex_get(uint64_t serial){return flags&512?package:nil;}
static id<MTLBuffer> pkg_edges_gpu(NvPkg *pk,const tex_t *t,uint64_t *a,uint64_t *b,uint64_t *c) {
    *a=flags%16;*b=t->L.size-16;*c=16;
    return flags&1024?(id)buffer:nil;
}
#define MLOG(...) mark(27)
static int fmt_compressed(int f) { return (f>=0x41&&f<=0x50)||(f>=0x79&&f<=0x94); }
int nvn_sparse_pool(const void *pool){return !!(flags&1);}
int tex_from_storage(const tex_t *t){return !!(flags&32);}
int tex_storage_ok(const tex_t *t,int unc){return (flags>>unc)&1;}
int tex_cpu_written(const tex_t *t){return !!(flags&16);}
int nvn_ft_tracked(uint64_t serial){return !!(flags&128);}
int mtl_tex_gpu_owned(uint64_t serial){return !!(flags&256);}
int feo_transfer_package(uint64_t serial){return flags%3;}
extern int feo_m7_dispatch_storage_dst(const tex_t *),mtl_fmt_depth(NSUInteger),mtl_fmt_block(NSUInteger);
extern size_t feo_m7_dispatch_block_bytes(NSUInteger);
static int tex_storage_dst(const tex_t *t){return feo_m7_dispatch_storage_dst(t);}
static size_t mtl_pf_block_bytes(NSUInteger p){return feo_m7_dispatch_block_bytes(p);}
static uint64_t g_cbgen,g_wr_epoch,g_mdx_epoch;
static _Atomic uint64_t g_done;
static os_unfair_lock g_mu=OS_UNFAIR_LOCK_INIT;
static struct { uint64_t hi; int full; } g_big[1];
static struct { int res; } g_pools[1];
static int big_of(uint64_t a){return flags&2?0:-1;}
static int pool_held(uint64_t a,uint64_t n){return flags&4?0:-1;}
static int pool_in_gmem(void *p){return !!(flags&8);}
static void *realloc_or_die(void *p,size_t n,const char *why){void *r=realloc(p,n);assert(r);return r;}
static void tmp_res_add(id b){mark(43);}
static void res_remove(id b){mark(44);}
static uint64_t defer_fence_now(void){return g_cbgen+1;}
static void defer_kick(void){mark(45);}
static id<MTLBuffer> pool_buf(uintptr_t lo,uintptr_t hi){
    mapped++;mark(lo);mark(hi);
    if(flags&2048)return nil;
    Capture *b=[Capture new];b.gpuAddress=lo+0x30000000;
    return (id)b;
}
int mtl_gpu_addr(uint64_t a,uint64_t n,void **b,uint64_t *off,uint64_t *gpu){
    mark(a);mark(n);*gpu=a+0x40000000;return !(flags&4096);
}
static void gsb_missed(const tex_t *t,unsigned l,const char *why){mark(l);mark(*why);}
static id<MTL4ComputeCommandEncoder> dispatch_enc(void){mark(47);return (id)buffer;}
void enc_c_pso(id e,id ps){mark(48);}
void enc_c_args(id e,uint64_t gpu,NSUInteger i){mark(i);mark(gpu);}
void enc_c_dispatch(id e,MTLSize grid,MTLSize threads){dispatches++;shape(grid);shape(threads);}
static uint64_t sp_pages_n(uint64_t va,uint64_t n){return ((va+n+4095)>>12)-(va>>12);}
static int sp_pages_gpu(const void *pool,uint64_t va,uint64_t n,uint64_t *pt,int wrote){
    sparse_tables++;mark(va);mark(n);mark(wrote);
    for(uint64_t i=0;i<sp_pages_n(va,n);i++)pt[i]=va+4096*i;
    return !(flags&8192);
}
#define sbw_note(addr,size,kind) do {mark(addr);mark(size);} while(0)
static uint64_t bytes[131072],used;
@interface Arena : Capture @end
@implementation Arena
-(void *)contents {return bytes;}
@end
static size_t arena_alloc(size_t n,id<MTLBuffer> *b) {
    size_t off=used;used+=n;assert(used<=sizeof bytes);
    memset((uint8_t *)bytes+off,0,n);*b=(id)buffer;mark(n);return off;
}
#include "store.h"

#undef MLOG
#include <pthread.h>
static void log_trim(const char *format,...) {
    va_list args;
    va_start(args,format);
    vprintf(format,args);
    va_end(args);
    puts("");
}
#define MLOG(...) log_trim(__VA_ARGS__)
typedef struct { uint32_t n,serials,pinned;uint64_t bytes; } own_dead_stats;
typedef struct { uint64_t free,wired; } sys_mem_t;
static sys_mem_t sys_mem(void){return (sys_mem_t){42,43};}
static void snap_res_note(char *s,size_t len){s[0]=0;}
static uint64_t tick;
#define clock_gettime_nsec_np(kind) tick
#define dispatch_async(queue,body) (body)()
static _Atomic int g_gfx_teardown,g_mp_want,g_mp_census_busy;
static _Atomic uint64_t g_mp_freed,g_mp_trims,g_fence;
static uint64_t g_mp_census_ns,g_sub_serial;
static int g_budget_trim_lv;
static uint32_t g_budget_trim_last,g_sweep_last,g_tu_now,g_evict_why[5];
static pthread_mutex_t g_deferred_mu=PTHREAD_MUTEX_INITIALIZER;
@interface NvDeferredRelease : NSObject { @public id object; uint64_t fence; int keep_resident; } @end
@implementation NvDeferredRelease @end
static NSMutableArray<NvDeferredRelease *> *g_deferred;
@interface Budget : NSObject
@end
@implementation Budget
-(uint64_t)recommendedMaxWorkingSetSize{return 100000;}
-(BOOL)conformsToProtocol:(Protocol *)p{return p==@protocol(MTLResource);}
@end
static Budget *g_dev;
static uint64_t allocated;
extern int res_budget_pressure(uint64_t,uint64_t);
static uint64_t res_alloc_bytes_total(void){mark(1);return allocated;}
static uint64_t res_alloc_bytes_without_snapshots(void){return allocated;}
int mp_act_level(void){return (flags%5)!=0;}
static uint64_t res_bytes(id obj){return (uint64_t)(flags%36)<<20;}
static void res_top(const char *s){mark(2);}
static void mem_census(const char *s){mark(3);}
static int tu_mode(void){return flags%2;}
static int sw_on(int value){return value;}
static own_dead_stats tu_pass_pressure(int critical){mark(4);mark(critical);return (own_dead_stats){4,0,0,(uint64_t)(flags%11)<<20};}
static uint64_t trim_count(int id_,uint64_t age,unsigned *n){
    mark(id_);mark(age);*n=(flags>>id_)%12;return (uint64_t)*n<<20;
}
static uint64_t spare_trim(int all,unsigned *n){return trim_count(5,all,n);}
static void movie_trim(int all){mark(6);mark(all);}
static void wt_trim(int all){mark(7);mark(all);}
static uint64_t pkg_evict_idle(uint32_t idle,unsigned *n){return trim_count(8,idle,n);}
static uint64_t geo_big_trim(uint64_t idle,unsigned *n){return trim_count(9,idle,n);}
static uint64_t ubq_trim(uint64_t idle,unsigned *n){return trim_count(10,idle,n);}
static uint64_t b2tq_trim(uint64_t idle,unsigned *n){return trim_count(11,idle,n);}
static uint64_t sbq_trim(uint64_t idle,unsigned *n){return trim_count(12,idle,n);}
uint64_t nvn_shadow_trim(uint64_t done,uint64_t serial,uint64_t idle){mark(13);mark(done);mark(serial);mark(idle);return 0;}
uint64_t feo_m2_pressure(unsigned *n){return trim_count(14,0,n);}
static uint32_t pso_cache_pressure_trim(int critical){mark(15);mark(critical);return 0;}
void defer_drain_wait(void){mark(16);if(flags&4 && g_deferred.count)[g_deferred removeLastObject];}
static void res_commit(void){mark(17);if(flags&8)allocated/=2;}
uint64_t rh_trim_n(int all,unsigned *n){return trim_count(18,all,n);}
static int on_sub_thread(void){return flags&2;}
static void rec_publish(void){mark(19);}
enum { WS_DIAG = 4 };
static int mtl_wait_at(uint64_t fence,uint64_t ns,int why){waits++;mark(20);mark(fence);mark(ns);mark(why);return 0;}
#include "trim.h"
void trims(void) {
    @autoreleasepool {
        g_dev=[Budget new];
        for(unsigned i=1;i<=768;i++) @autoreleasepool {
            flags=i*2654435761u;trace=i;
            g_gfx_teardown=i%53==0;
            g_mp_want=i%5==0?2:i%11==0;
            g_mp_census_busy=i%3==0;
            g_tu_now=i%49==0?0:(i%101)*3;
            tick+=17000000000ULL;
            allocated=70000+flags%38000;
            g_done=i;g_fence=i%7?i+4:0;g_sub_serial=i*13;
            g_deferred=[NSMutableArray array];
            for(unsigned j=0;j<7;j++) {
                NvDeferredRelease *d=[NvDeferredRelease new];
                d->fence=i+j;d->keep_resident=(flags>>j)&1;d->object=g_dev;
                [g_deferred addObject:d];
            }
            mem_trim();
            mark(g_mp_freed);mark(g_mp_trims);mark(g_budget_trim_last);mark(g_budget_trim_lv);
            mark(g_mp_census_ns);mark(g_mp_census_busy);mark(g_sweep_last);mark(g_mp_want);
            printf("trim %u %llx\n",i,trace);
        }
        assert(waits>0 && g_mp_trims>0 && g_mp_freed>0);
        g_deferred=nil;g_dev=nil;
    }
}
uint64_t stores(uint32_t i,uint32_t seed){
    @autoreleasepool {
        trace=i;flags=seed;g_cbgen=i;g_done=i-1;
        g_big[0].hi=0x80000000;g_big[0].full=!!(seed&64);
        pool_t pool={.flags=(seed>>12)&0x203};
        tex_t t={.mem=(void *)(uintptr_t)(0x11000000+(seed&0x3ff0)+(i%29==0)),.pool=&pool,.serial=i};
        int formats[]={0x19,0x11,0x23,0x41,0x79,0x36,0x30,0x94};
        t.d=(nvn_texdesc){.target=i%11,.format=formats[(seed>>19)%8],.width=1024,.height=512,.depth=4,.levels=4,.gob_order=i%2,.samples=i%6==0?4:1};
        nvn_tex_layout(&t.d,&t.L);
        t.has_layout=seed&1;
        buffer=[Arena new];buffer.gpuAddress=0x820000000;
        buffer.sampleCount=i%11==0?4:1;buffer.width=i%13?1024:1025;buffer.depth=i%17?4:7;
        buffer.textureType=i%3?2:7;
        NSUInteger pf[]={70,80,10,113,250,253,130,186};buffer.pixelFormat=pf[(seed>>11)%8];
        int matches=gsb_host_ok(&t,(id)buffer);
        host_matches+=matches;
        mark(gsb_target(NULL));mark(gsb_target(&t));mark(matches);mark(gsb_host_ok(&t,nil));
        package=[NvPkg new];used=0;
        t.L.size=8ull<<20;t.L.layer_size=2ull<<20;
        gsb_geo geo={.base=i%31?0x4a000:t.L.size,.layer_stride=t.L.layer_size,.xb0=seed%290,.xb1=333+seed%700,
            .by0=i%45,.rows=8+i%46,.th=i%3,.td=i%4,.gobs_x=64,.blocks_y=32,.d3=i%5==0,.z0=3,.lin=i%17==0,.bpb=4,.level=i%4};
        id<MTL4ComputeCommandEncoder> ce=i%7==0?(id)buffer:nil;
        for(int j=0;j<2;j++){
            unsigned count=i%4?1:1+(seed>>13)%3;
            uint32_t before=dispatches;
            gsb_swz_one(&ce,i%41?(id)buffer:nil,&t,&geo,count,seed*27ull,2048,2048*512,j);
            split_stores+=dispatches-before>1;
            mark(!!ce);mark(g_gsb_tmp_n);mark(package->stored);
        }
        for(size_t k=0;k<used/8;k++)mark(bytes[k]);
        mark(g_gsb_stores);mark(g_gsb_bytes);mark(g_gsbh_n);mark(g_wr_epoch);mark(g_mdx_epoch);
        if(i%5==0)gsb_tmp_drop_range(0x11000000,0x12000000);
        if(i==768)g_done=UINT64_MAX;
        gsb_tmp_drain();mark(g_gsb_tmp_n);
        if(i==768) {
            assert(!g_gsb_tmp_n && host_matches && mapped && split_stores && sparse_tables && dispatches);
            printf("coverage %u %u %u %u %u %u\n",host_matches,mapped,split_stores,sparse_tables,dispatches,waits);
        }
        package=nil;buffer=nil;
        return trace;
    }
}
OBJC
for side in reference port; do
    module=metal_driver_pr25
    set --
    if [ "$side" = port ]; then module=metal_driver;set -- --cfg port;fi
    cp "$nvn/nvn_mtl.m" "$stage/"
    for step in formats metal_ops "$module";do "$install" adapt "$step" "$work";done
    extract "$stage/nvn_mtl.m"
    "${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" -c "$work/check.m" -o "$work/test.o"
    if [ "$side" = port ]; then
        nm -uj "$work/test.o" > "$work/imports"
        for name in feo_tex_blits feo_tex_targets feo_tex_store feo_tex_target feo_tex_host feo_tex_trim; do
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
        native/checks/metal_next_texture.rs -o "$work/$side"
    "$work/$side" $hardware > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal matched 256 upload batches, 768 writeback traces and 768 memory-pressure events'
