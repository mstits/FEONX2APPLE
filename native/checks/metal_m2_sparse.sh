#!/bin/sh
# Keep the PR23 and PR26 sparse_make fixtures for the original tile checks.
# metal_more_texture compares PR26 with the current Rust constructor and release path.
# Queue events, staging contents, map operations and dirty stamps are observable.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo_sparse.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
export FEO_MSL_TABLE="$work/msl.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
cat > "$work/driver.m" <<'OBJC'
#import <Metal/Metal.h>
#include "nvn_obj.h"
#include "nvn_deswizzle.h"
#include "nvn_deswizzle_gpu.h"
#include <stdatomic.h>
#include <pthread.h>
#include <assert.h>

static uint8_t *mem;
static uint32_t mode, pass;
static uint64_t trace, stamp;
static void note(uint64_t x) { trace=(trace^x)*1099511628211ULL; }
void dm_log(const char *fmt,...) {}
#define MLOG(...) dm_log(__VA_ARGS__)
enum { WS_UPALLOC = 17 };
#define RED_ONCE(k,...) note(k)
#define MDIE(...) abort()
static void *realloc_or_die(void *p,size_t n,const char *s) {void *v=realloc(p,n);assert(v);return v;}
static int small_working_set(uint64_t n){return n && n<(6ull<<30);}
static int ws_on(void){return 1;}
static void ws_put(int site,uint64_t t,int blocked){note(site);note(blocked);}
static uint64_t ws_t0(void){return 1;}
static void res_commit(void){note(45);}
static void rec_publish(void){note(46);}
static void up_flush(void);
static void up_begin(void);
static _Atomic int g_up_pending,g_up_lost_n;
static int up_lost_take(id tex){return pass==4;}
static _Atomic uint64_t g_done,g_fence,g_cur_frame;
static id<MTL4ArgumentTable> g_up_ct;
static id<MTL4CommandBuffer> g_cb;
static int g_nvn_deswz_gpu,g_allocprof,t_tex_upload_lookup,g_up_sparse_untracked;
static uint64_t g_bp_up_bytes,g_up_cpu_count,g_direct_uploads,g_direct_dispatches;
static uint32_t g_zb[16],g_zb_tot[16];
static int g_zb_n;
static uint64_t g_zb_ser;

@interface Buffer : NSObject
@property NSUInteger length;
@property uint8_t *data;
@end
@implementation Buffer
-(void *)contents {if (!_data) _data=calloc(_length,1); return _data;}
-(void)dealloc {free(_data);}
@end
static void res_add(id b) {note(2);if([b respondsToSelector:@selector(length)]) note([b length]);}
static void tmp_res_add(id b) {note(3);note([b length]);}
static void res_remove(id b) {note(4);note([b length]);}
static void defer_obj_release(id b){note(5);note([b length]);}
@interface Device : NSObject
@property MTLTextureDescriptor *desc;
@end
@implementation Device
-(uint64_t)recommendedMaxWorkingSetSize {return 4ull<<30;}
-(id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)opts {
    note(opts); Buffer *b=[Buffer new]; b.length=n;return (id)b;
}
-(id<MTLBuffer>)newBufferWithBytesNoCopy:(void *)p length:(NSUInteger)n options:(MTLResourceOptions)opts deallocator:(id)block {
    note((uint8_t *)p-mem);return [self newBufferWithLength:n options:opts];
}
-(id<MTLTexture>)newTextureWithDescriptor:(MTLTextureDescriptor *)d {
    Device *tex=[Device new];tex.desc=d;return (id)tex;
}
-(id)forwardingTargetForSelector:(SEL)sel {return self.desc;}
-(NSUInteger)allocatedSize{return 0;}
-(id<MTLTexture>)newTextureViewWithPixelFormat:(NSUInteger)pf textureType:(NSUInteger)t levels:(NSRange)l slices:(NSRange)s {note(pf);note(l.length);note(s.length);return (id)[NSObject new];}
-(void)barrierAfterEncoderStages:(NSUInteger)a beforeEncoderStages:(NSUInteger)b visibilityOptions:(NSUInteger)v {note(71);}
-(id<MTLHeap>)newHeapWithDescriptor:(MTLHeapDescriptor *)d {return (id)[NSObject new];}
-(void)updateTextureMappings:(id)t heap:(id)h operations:(MTL4UpdateSparseTextureMappingOperation *)ops count:(NSUInteger)n {
    note(!!h);note(n);for(size_t i=0;i<n;i++) {const uint64_t *p=(const void *)&ops[i];for(size_t j=0;j<10;j++)note(p[j]);}
}
@end
static id<MTLDevice> g_dev; static Device *g_q4;
#define rec_queue_block(body) (body)()
static void fbd_written(id t){note(6);}
static void ds_cc_inv(id t){note(7);}
static void col_cc_inv(id t){note(8);}
#define tex_meta_set(...) note(9)
static MTLTextureDescriptor *tex_desc(const tex_t *t,int pkg) {
    MTLTextureDescriptor *d=[MTLTextureDescriptor new];d.width=t->d.width;d.height=t->d.height;
    d.mipmapLevelCount=t->d.levels;d.arrayLength=t->d.depth;return d;
}
static int zblock_on(void){return (mode>>8)&1;}
static int tex_cpu_wait(const tex_t *t){note(10);return (mode>>4)&1;}
static void sp_store_wait(const tex_t *t){note(11);}
uint64_t nvn_dirty_now(void){return ++stamp;}
void nvn_dirty_protect(const void *p,size_t n){note(n);}
void nvn_dirty_protect_sparse(const void *p,size_t n){note(12);note((const uint8_t *)p-mem);}
int nvn_dirty_since(const void *p,size_t n,uint64_t st){return (pass+st)%3!=0;}
int nvn_dirty_since_span(const void *span,const void *p,size_t n,uint64_t st){return (((const uint8_t *)p-mem)/4096+st)%5<2;}
int nvn_sparse_pool(const void *pool){return pool!=NULL;}
int nvn_sparse_protect(const void *pool,uint64_t a,uint64_t n){note(n);return mode&1;}
uint64_t nvn_sparse_copy(const void *pool,void *dst,uint64_t a,uint64_t n){note(a-(uintptr_t)mem);note(n);memcpy(dst,(void *)a,n);return 0;}
int nvn_sparse_pages(const void *pool,uint64_t a,uint64_t n,const uint8_t **out){
    for(uint64_t i=0;i<n;i+=4096) *out++=(const uint8_t *)(a+i);return 1;
}
int nvn_sparse_tile_state(const void *pool,uint64_t a,uint64_t n,uint64_t gen,uint64_t st){
    uint32_t i=(a-(uintptr_t)mem)/65536; note(i);note(gen);note(st);
    return (int)((mode+i*17+pass*13)%6)-1;
}
const uint8_t *nvn_sparse_tile_phys(const void *pool,uint64_t a){
    size_t i=(a-(uintptr_t)mem)>>16;return (mode&8)?NULL:mem+((i+pass/2)%5)*65536;
}
void nvn_sparse_protect_tile(const void *pool,uint64_t a,uint64_t n){note(13);note(a-(uintptr_t)mem);}
uint64_t nvn_dirty_own_writes(void){return stamp;}
uint64_t nvn_dirty_sparse_log_now(void){return pass*4;}
int nvn_dirty_sparse_log_take(uint64_t *cursor,uintptr_t *pages,size_t count){
    if(mode%19==0)return -1;
    *cursor=pass*4;
    for(int i=0;i<4;i++)pages[i]=(uintptr_t)mem+65536*((pass+i)%6);
    return 4;
}
int nvn_sparse_shadow_since(const void *pool,uint64_t addr,uint64_t n,uint64_t since){return mode%5==0;}
uint64_t nvn_dirty_sparse_writes(void){return pass+10;}
uint64_t nvn_sparse_shadow_gen(void){return pass+2;}
uint64_t nvn_sparse_gen(void){return pass+4;}
uint64_t nvn_sparse_log_seq(const void *p){return pass+1;}
int nvn_sparse_log_read(const void *p,uint64_t *seq,uint64_t (*out)[2],int max){
    *seq=pass+1;out[0][0]=(uintptr_t)mem+65536;out[0][1]=out[0][0]+131072;return 1;
}
extern int rb_packed_shift(int), rgb3_comp_bytes(int);
extern uint32_t rgb3_alpha_bits(int);
extern void rb_swap_rows(uint8_t *,size_t,size_t,size_t,size_t,size_t,int);
extern void rgb3_expand_rows(uint8_t *,size_t,size_t,size_t,size_t,size_t,int,uint32_t);
extern void tex_lsize(const tex_t *,unsigned,uint32_t *,uint32_t *,uint32_t *);
int nvn_deswz_gpu_direct_supported(const nvn_texdesc *d){return d->format==0x29 && d->target==4;}
int nvn_deswz_gpu_sparse_supported(void){return mode%5!=0;}
int nvn_deswz_gpu_direct_m4(id<MTL4ComputeCommandEncoder>e,id<MTL4ArgumentTable>t,id<MTLBuffer>p,size_t po,id<MTLBuffer>s,uint64_t so,const nvn_texdesc*d,unsigned l,id<MTLTexture>v){
    note(14);note(po);note(so);note(l);return l==1 && (mode&128);
}
int nvn_deswz_gpu_encode_layers_m4(id<MTL4ComputeCommandEncoder>e,id<MTL4ArgumentTable>t,id<MTLBuffer>p,size_t po,id<MTLBuffer>s,size_t bo,uint64_t so,int sparse,const nvn_texdesc*d,unsigned l,unsigned first,unsigned n,id<MTLBuffer>dst,uint64_t off,size_t row,size_t img){
    note(15);note(po);note(bo);note(sparse?so-(uintptr_t)mem:so);note(l);note(first);note(n);note(off);note(row);note(img);return mode%7==0 && l==1;
}
int mtl_addr(uint64_t addr,uint64_t len,void **buf,uint64_t *off){
    note(t_tex_upload_lookup);*buf=(__bridge void *)g_dev;*off=0;return mode%11!=0;
}
static int sp_pages_gpu(const void *pool,uint64_t a,uint64_t n,uint64_t *pt,int wrote){
    note(t_tex_upload_lookup);note(n);memset(pt,0,((n+4095)/4096)*8);return mode%13!=0;
}
#include "staging.inc"
static void up_begin(void) {
    if(g_up_cb)return;
    unsigned slot=g_up_seq++%3;
#include "acquire.inc"
    g_up_cb=(id)g_dev;g_up_ce=(id)g_dev;
    g_up_keep=[NSMutableArray array];g_up_texs=[NSMutableArray array];
}
static void up_flush(void){
    if(!g_up_cb)return;
    note(16);note(g_nup_blits);
    for(int i=0;i<g_nup_blits;i++){
        up_blit *b=&g_up_blits[i];
        note(b->off);note(b->row);note(b->image);note(b->slice);note(b->level);note(b->bar);note(!!b->tsrc);
        note(b->at.x);note(b->at.y);note(b->at.z);note(b->size.width);note(b->size.height);note(b->size.depth);
        if(b->src && b->image){
            uint8_t *data=(uint8_t *)b->src.contents+b->off;
            size_t len=b->image*b->size.depth;
            assert(b->off+len<=b->src.length);
            for(size_t j=0;j<len;j+=83)note(data[j]);
        }
    }
    unsigned slot=(g_up_seq-1)%3;
#include "mark.inc"
    g_up_cb=nil;g_up_ce=nil;g_up_block=nil;g_up_block_off=g_up_block_size=g_up_staging_bytes=0;
    g_up_keep=nil;g_up_views=nil;g_up_texs=nil;g_nup_blits=0;
    atomic_fetch_add(&g_up_pending,1);up_complete(slot);
}
#include "alloc.inc"
static id<MTLBuffer> up_big_src(uint64_t addr,uint64_t len,uint64_t *off,int may_split){
    if(mode&256)return nil;
    int in=1;
#include "source.inc"
static id<MTLBuffer> zero_buf(size_t n){static id<MTLBuffer> b; if(!b) b=[g_dev newBufferWithLength:n options:0];return b;}
#include "upload.inc"
#include "sparse.inc"
void prepare(uint8_t *arena){mem=arena;g_q4=[Device new];g_dev=(id)g_q4;g_up_ct=(id)g_dev;}
uint64_t check_staging(unsigned seed){@autoreleasepool {
    trace=mode=seed;
    size_t off;
    up_begin();
    for(unsigned i=0;i<11;i++){
        size_t bytes=((seed>>i)%43)*(1u<<20)+((seed>>(i+3))%513);
        id<MTLBuffer> b=up_alloc(bytes,&off);note(b.length);note(off);note(g_up_staging_bytes);
        b=up_shared_alloc((seed>>i)%132001,&off);note(b.length);note(off);
    }
    up_flush();
    for(int i=0;i<3;i++)if(g_up_idle_slot[i].used_ns)g_up_idle_slot[i].used_ns=1;
    up_idle_release();note(g_up_swaps);note(g_up_swap_bytes);note(g_up_idle_n);note(g_up_idle_bytes);
    note(g_up_slot_held_bytes);note(g_up_blocks_new);return trace;
}}
uint64_t check_upload(nvn_texdesc d,unsigned seed){@autoreleasepool {
    trace=mode=seed;g_nvn_deswz_gpu=seed&1;g_cb=(seed&4)?(id)g_dev:nil;
    tex_t t={.mem=mem,.d=d,.serial=seed,.pool=(seed&2)?(pool_t *)mem:NULL};
    nvn_tex_layout(&d,&t.L);assert(t.L.size>0 && t.L.size<=16u<<20);
    id<MTLTexture> prev=seed&32?[g_dev newTextureWithDescriptor:tex_desc(&t,1)]:nil;
    uint64_t st=0;unsigned taken=0;
    pkg_upload_(&t,seed&64?&st:NULL,nil,0,prev,&t,seed,&taken);
    up_flush();note(st);note(taken);note(g_up_cpu_count);note(g_up_sparse_untracked);note(g_bp_up_bytes);
    note(g_direct_uploads);note(g_direct_dispatches);note(g_zb_ser);note(g_zb_n);
    for(int i=0;i<g_zb_n;i++){note(g_zb[i]);note(g_zb_tot[i]);}
    return trace;
}}
uint64_t check_sparse(nvn_texdesc d,unsigned seed){@autoreleasepool {
    trace=mode=seed;g_done=g_fence;g_fence++;
    tex_t tex={.mem=mem,.d=d,.pool=(pool_t *)mem};
    tex_t *t=&tex; nvn_tex_layout(&d,&t->L);
    NvSparse *s=[NvSparse new];s->tex=(id)g_dev;
    uint32_t tw,th,td;int n=nvn_tex_sparse_tiles(&d,&tw,&th,&td);assert(n>0);
    int gpu=seed&1,is3d=d.target==2;
    MTLTextureDescriptor *desc=tex_desc(t,1);
    MTLSize ms=MTLSizeMake(2*tw,2*th,1);
#include "grid.inc"
    for(pass=0;pass<5;pass++) {
        int whole=(int[]){1,2,0,3,1}[pass];
        sparse_sync(s,t,whole);up_flush();
        if(pass==2 || pass==4){g_up_lost_n=pass==4 && mode%3==0; sparse_look(s,t);up_flush();}
        note(s->pnode_n);note(s->undrawn);note(s->stamp);note(s->gen);
        for(uint32_t l=0;l<=s->ntiled;l++)note(s->nmap[l]);
        if(is3d) {
            for(uint32_t i=0;i<s->per_layer;i++)note(s->mapped3d[i]);
            for(uint32_t j=0;j<s->ncols;j++)note(s->col_rc[j]);
        } else for(uint32_t i=0;i<s->layers*s->per_layer;i++)note(s->slot[i]);
    }
    return trace;
}}
OBJC
extract() {
    awk '/^static _Atomic uint64_t g_upload_gpu_ns;/ {emit=1}
         /^static dispatch_queue_t res_commit_q\(/ {emit=0}
         /^static void up_wait_zero\(.* \{$|^\/\/ Strong slots are shared/ {emit=1}
         /^\/\/ The upload command buffer was discarded/ {emit=0}
         emit || /^static uint64_t g_up_swaps, g_up_swap_bytes; static NSHashTable/ {print}' "$1" > "$work/staging.inc"
    awk '/^    if \(atomic_load\(&g_up_alloc_busy\[slot\]\)\)|^    feo_m2_acquire\(/ {emit=1}
         /^    \[g_up_alloc4\[slot\] reset\];/ {exit}
         emit {print}' "$1" > "$work/acquire.inc"
    awk '/^    if \(up_reuse\(\)\) g_up_slot_want|^    feo_m2_mark\(/ {emit=1}
         emit && /^    g_up_cb = nil;/ {exit}
         emit {print}' "$1" > "$work/mark.inc"
    awk '/^static id<MTLBuffer> up_alloc\(|^\/\/ Deswizzle parameter blocks/ {emit=1}
         /^\/\/ Memory pressure asked for a trim|^static id<MTLTexture> pkg_upload_\(/ {emit=0}
         emit || /^static uint64_t g_up_src_made;/ {print}' "$1" > "$work/alloc.inc"
    awk '/^    if \(!in \|\| !len\) return nil;|^    return in && len \?/ {emit=1}
         emit {print} emit && /^}/ {exit}' "$1" > "$work/source.inc"
    awk '/^static uint64_t sp_pages_n\(/ {print}
         /^static int g_partial_upload_on =|^extern void linear_copy_row\(/ {emit=1}
         /^\/\/ CPU snapshots of whole textures|^\/\/ ---------- Placement sparse textures/ {emit=0}
         emit {print}' "$1" > "$work/upload.inc"
    awk '/^#define SP_TILE |^    uint32_t \*x, \*y, \*z, \*tile;|^typedef struct \{ id<MTLHeap> heap; MTL4UpdateSparse|^_Static_assert\(sizeof\(tex_t\) == 128 && offsetof\(tex_t, d\)/ {emit=1}
         /^    uint32_t \*x, \*y, \*z, \*tile;/ {print "typedef struct {"}
         /^static id<MTLBuffer> zero_buf\(|^static NvSparse \*sparse_make\(/ {emit=0}
         /^static char g_sp_key;|^extern void sparse_look\(/ {if ($1=="extern")print;exit} emit {print}' "$1" > "$work/sparse.inc"
    awk '/^    s->gpu = gpu; s->is3d =|^    if \(is3d\) \{$/ && seen {emit=1}
         /^static NvSparse \*sparse_make\(/ {seen=1}
         /^    \/\/ Every usage a later view/ {emit=0}
         emit && /^    s->gpu = gpu;/ {start=1; gsub(/d\./,"desc.")}
         emit && start {gsub(/return nil;/,"abort();");print}
         emit && /^    s->gen = 0; s->stamp = 0;/ {exit}' "$1" > "$work/grid.inc"
}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    part=metal_driver_pr23
    if [ "$side" = port ]; then part=metal_driver_pr26; set -- "$@" --cfg port; fi
    stage="$work/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    for step in formats metal_ops "$part"; do "$install" adapt "$step" "$work"; done
    extract "$stage/nvn_mtl.m"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Werror -Wall -Wno-unused-function -Wno-unused-variable \
        -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" -c "$work/driver.m" -o "$work/driver.o"
    if [ "$side" = port ]; then
        nm -uj "$work/driver.o" > "$work/imports"
        for name in sparse_sync sparse_look feo_m2_upload feo_m2_stage feo_m2_shared_stage; do grep -qx "_$name" "$work/imports"; done
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation -lframework=Metal \
        native/checks/metal_m2_sparse.rs -o "$work/$side"
    for reuse in 0 1; do
        DM_NVN_UPLOAD_REUSE=$reuse DM_NVN_UPLOAD_IDLE_MS=600000 DM_NVN_UPLOAD_SRC_MB=1 \
            "$work/$side" > "$work/$side.$reuse"
    done
done
for reuse in 0 1; do cmp "$work/reference.$reuse" "$work/port.$reuse"; done
echo 'Metal upload staging, CPU/GPU fallback and 2D, 3D, array sparse updates matched 320 traces each with reuse off and on'
