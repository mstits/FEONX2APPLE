#!/bin/sh
# Compare the package and descriptor path with the previous staged driver.
# The only storage supplied is generated in memory. With --metal, use a real
# device for edge buffer promotion, texture views and usage upgrades as well.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_pkg.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
install=${FEO_INSTALL:-target/release/feo-install}
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
case ${1:-} in
    "") hardware=0 ;;
    --metal) hardware=1 ;;
    *) echo 'Usage: metal_m2_pkg.sh [--metal]' >&2; exit 2 ;;
esac
cat > "$work/table.rs" <<'RS'
const COMPILER:&str="descriptor test";
static SHADERS:[Shader;1]=[Shader::new(c"test",c"",b"")];
RS
export FEO_MSL_TABLE="$work/table.rs"
cat > "$work/check.m" <<'OBJC'
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include "nvn_mtl.h"
#include "nvn_owner.h"
#include "nvn_refl.h"
#include "nvn_dirty.h"
#include <assert.h>
#include <unistd.h>
#pragma clang attribute push(__attribute__((objc_externally_retained)), apply_to = function)
int nvn_fmt_to_mtl(int, uint32_t *, uint8_t *);
static id<MTLDevice> g_dev;
static id<MTLTexture> imported;
void *dm_gl_retain_texture_2d(uint32_t name) { return (__bridge_retained void *)imported; }
static _Atomic uint64_t g_fence, g_cur_frame;
static uint64_t g_sub_serial, trace, logs;
static unsigned mode, dirty, pending;
static void note(uint64_t n) { trace = trace*65537+n; }
void dm_log(const char *s, ...) { (void)s; logs++; }
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
#define MDIE(...) abort()
#define res_add(o) note(10 + ((o)!=nil))
#define defer_obj_unref(o) ((void)(o))
#define defer_obj_release(o) ((void)(o))
#define b2b_texture_dep(t) (pending==1)
#define pend_hits(a,n) (pending==2)
#define g_sbw_over (pending==3)
#define sbw_hits_exact(a,b) (pending==4)
#define gw_live_exact(a,b) ((void)(a),(void)(b),pending==5)
#define vtex_add(s,p,a,b) note((s)+(b)-(a))
#define sub_haz_tex(t,flag) note((t)->serial)
#define fam_owner(base,out) nil
#define fam_is_valid(base) ((mode&3)!=0)
#define blit() nil
#define enc_b_copy_texture(e,s,sl,lv,so,sz,d,dl,dv,doo) (void)(e), (void)(so), note(((sz).width<<28)+((sz).height<<16)+((sz).depth<<10)+((sl)<<5)+(lv))
#define tex_wf_note_id(t) note(12)
#define tu_upgrade(a,b) note(13)
static char g_atomic_raw_key;
@interface NvAtomicRaw : NSObject { @public id<MTLTexture> raw; } @end
@implementation NvAtomicRaw @end
@interface Device : NSObject @end
@implementation Device
- (BOOL)supportsFamily:(MTLGPUFamily)n { return n <= MTLGPUFamilyApple9; }
- (BOOL)supportsTextureSampleCount:(NSUInteger)n { return n==2||n==4; }
- (id<MTLBuffer>)newBufferWithLength:(NSUInteger)n options:(MTLResourceOptions)o { return nil; }
@end
void mtl_vtouch_add(const void *m, uint64_t n) { note(n); }
int nvn_sparse_pool(const void *p) { return 0; }
void nvn_dirty_protect(const void *a,size_t n) { note(n); }
uint64_t nvn_dirty_now(void) { note(mode); return mode+1000; }
uint64_t nvn_dirty_own_writes(void) { return 0; }
const void *nvn_dirty_span(const void *a,size_t n) { return a; }
int nvn_dirty_since_span(const void *span,const void *a,size_t n,uint64_t stamp) { note(n+stamp); return dirty; }
void nvn_dirty_describe(const void *a,const void *span,char *s,size_t n) { note(n); s[0]=0; }
int dm_sdk_ounce(void) { return !(mode&8); }
static int img_pool_writable_format(MTLPixelFormat pf,int target) { return pf!=40 && pf!=0; }
static void wt_drop_pool(const void *pool) { note(30); }
static void ua_drop_pool(const void *pool) { note(32); }
static void ua_upgrade(id<MTLTexture> a,id<MTLTexture> b) { note(34); }
static void vc_set_free(void *p) { assert(!p); }
void gws_drop_range(uintptr_t lo,uintptr_t hi) { note(hi-lo); }
void gws_drop_pool(const pool_t *p) { note(31); }
void cpu_tex_drop_pool(const void *p) { note(28); }
void movie_tex_reinit(const tex_t *t) { note(t->serial); }
void movie_tex_drop_pool(const void *p) { note(29); }
void treg_drop_serial_views(const uint64_t *sers,uint32_t n) { note(n); }
static void treg_finalize_pool(const void *pool,void (^drop)(const uint64_t *,size_t)) { drop(NULL,0); }
static void tex_zero_fill(id<MTLTexture> t) { note(35); }
static void tex_zero_fill_rt(const tex_t *t,id<MTLTexture> mt) { note(36); }
static id<MTLTexture> zp_take(id<MTLTexture> t) { return (mode&7)==6 ? t : nil; }
static id<MTLTexture> fam_decompress(const tex_t *t,id<MTLTexture> base,MTLTextureUsage add) { return nil; }
#include "driver.h"
#pragma clang attribute pop

void test_init(int hardware) {
    g_dev=hardware ? MTLCreateSystemDefaultDevice() : (id<MTLDevice>)[Device new];
    assert(g_dev);
}

void test_desc(nvn_texdesc spec,uint32_t seed,uint32_t pf,uint64_t mask,uint64_t *out) { @autoreleasepool {
    tex_t t={.d=spec,.serial=seed};
    mode=seed; g_nvn2_sw_latched_mask=mask; g_nvn2_sw_unlatched_made=0;
    *out++=img_usage(&t,pf); *out++=g_nvn2_sw_unlatched_made;
    *out++=nvn2_sw_class_bit((seed%13)-1,(seed%5)-1,seed&1);
    *out++=pf_atomic(pf); *out++=gpu_samples(seed%24);
    MTLTextureDescriptor *d=tex_desc(&t,seed&2);
    *out++=d.pixelFormat; *out++=d.textureType; *out++=d.storageMode; *out++=d.usage;
    *out++=d.width; *out++=d.height; *out++=d.depth; *out++=d.arrayLength;
    *out++=d.sampleCount; *out++=d.mipmapLevelCount; *out++=logs;
    if (d && (seed&1)) pfv_latch_add(d.pixelFormat,d.textureType);
} }

void test_edges(uint8_t *bytes,size_t length,uint32_t seed,uint64_t *out) { @autoreleasepool {
    mode=seed; trace=0; dirty=seed%19==0; pending=0;
    tex_t t={.mem=bytes,.serial=seed,.L={.size=length,.layer_size=16384},.d={.format=37,.levels=1}};
    NvPkg *p=[NvPkg new]; p->sparse=seed%29==0; p->span=seed%37==0?NULL:bytes; p->stamp=seed;
    g_cur_frame=seed+12; g_sub_serial=seed+40;
    pkg_hash_take(p,&t); pkg_edges_take(p,&t);
    *out++=p->hash; *out++=p->nph; *out++=p->up_frame; *out++=p->up_sub;
    for (uint32_t i=0;i<p->nph;i++) note(p->ph[i]);
    *out++=p->edge_n[0]; *out++=p->edge_n[1];
    *out++=g_pkg_edge_allocs; *out++=g_pkg_edge_bytes;
    if (seed&2) {
        uint64_t a,b,off; id<MTLBuffer> buf=pkg_edges_gpu(p,&t,&a,&off,&b);
        note(a); note(off); note(b); note(buf.length);
        if (buf && (seed&4)) pkg_edges_take(p,&t);
    }
    dirty=seed%17==0; pending=seed%13;
    *out++=pkg_inner_written(p,&t); *out++=pkg_edges_clean(p,&t);
    if (length) bytes[(seed&1)?length-1:0]^=1;
    *out++=pkg_edges_clean(p,&t); *out++=p->stamp;
    if (p->nph) pkg_miss_report(p,&t,seed);
    *out++=p->missed; *out++=g_pkg_edge_skips;
    pkg_edges_drop(p);
    *out++=g_pkg_edge_fail_bytes; *out++=trace;
    assert(!g_pkg_edge_allocs && !g_pkg_edge_bytes);
} }

void test_pool(uint32_t seed,uint64_t *out) { @autoreleasepool {
    trace=0; pool_t pool={.flags=(seed&1)?NVN_MEMORY_POOL_FLAGS_PHYSICAL:0};
    tex_t t={.pool=&pool,.mem=(uint8_t *)0x100000,.L={.size=seed*100},
             .d={.target=1,.format=37,.width=32,.height=32,.depth=1,.levels=1,.flags=(int)(seed&0x1c)}};
    NSMutableArray *kept=[NSMutableArray array];
    for (unsigned i=0;i<128;i++) { @autoreleasepool {
        t.off=i*4096; t.serial=seed*256+i+1; mtl_tex_init(&t);
        NvPkg *p=[NvPkg new]; p->pool=&pool; p->hash=i;
        pkg_share_put(&t,p); assert(pkg_shared(&t)==p);
        p->retired=(i+seed)%17==0;
        if ((seed+i)%3) [kept addObject:p];
    } }
    nvn_hmap *map=nvn_hm_get(&g_pkg_share,&t.pool);
    *out++=map->cap; *out++=map->n; *out++=g_image_desc.n;
    for (unsigned i=0;i<128;i++) { @autoreleasepool {
        t.off=i*4096; t.d.format=(seed+i)%2?0x38:0x25;
        NvPkg *p=pkg_shared(&t); note(p?p->hash+1:0);
    } }
    *out++=map->n; *out++=g_pkg_share.n;
    mtl_alias_drop_range(&pool,t.mem,seed,seed*7);
    mtl_alias_drop_pool(&pool);
    *out++=g_image_desc.n; *out++=g_pkg_share.n; *out++=trace;
} }

void test_upgrade(uint32_t seed,uint64_t *out) { @autoreleasepool {
    trace=0; mode=seed;
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:16<<(seed%3) height:16<<(seed%3) mipmapped:YES];
    d.storageMode=MTLStorageModePrivate;
    if (seed%4==1) { d.textureType=MTLTextureType2DArray; d.arrayLength=1+seed%5; }
    if (seed%4==2) { d.textureType=MTLTextureType3D; d.depth=1+seed%5; }
    if (seed%4==3) d.textureType=MTLTextureTypeCube;
    d.usage=MTLTextureUsageShaderRead;
    id<MTLTexture> base=[g_dev newTextureWithDescriptor:d]; assert(base);
    tex_t t={.d={.target=1,.format=37}};
    *out++=obj_is_tex(base); *out++=tex_atomic_alias(base);
    id<MTLTexture> next=tex_upgrade_pfv(&t,base,MTLPixelFormatRGBA8Unorm_sRGB); assert(next && next!=base);
    *out++=next.textureType; *out++=next.width; *out++=next.depth;
    *out++=next.usage; *out++=next.arrayLength; *out++=next.mipmapLevelCount;
    NvPkg *p=[NvPkg new]; p->tex=next;
    *out++=obj_is_tex(p);
    id<MTLTexture> twin=pkg_tex_for_fmt(p,0x38,0,1);
    *out++=twin.pixelFormat; *out++=twin.parentTexture==next; *out++=twin==pkg_tex_for_fmt(p,0x38,0,1);
    *out++=next==pkg_tex_for_fmt(p,0x38,1,0);
    tex_meta_set(twin,&t,TEX_META_PACKAGED,seed&1);
    NvTexMeta *meta=objc_getAssociatedObject(next,&g_tex_meta_key);
    assert(meta && meta->kind==TEX_META_PACKAGED && meta->nvn_format==37 && meta->sparse_gpu==(seed&1));
    pkg_replace_texture(p,base); assert(!p->twin && p->tex==base);
    p->spare=next; spare_note(p);
    unsigned n=0; *out++=spare_trim(1,&n); *out++=n; *out++=trace;
} }

void test_import(uint32_t seed,uint64_t *out) { @autoreleasepool {
    trace=0;
    const MTLPixelFormat formats[]={MTLPixelFormatR8Unorm,MTLPixelFormatRG8Unorm,
        MTLPixelFormatRGBA8Unorm,MTLPixelFormatRGBA8Unorm_sRGB,MTLPixelFormatR32Float};
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:formats[seed%5]
        width:16+seed%32 height:1+seed%13 mipmapped:(seed&1)!=0];
    imported=[g_dev newTextureWithDescriptor:d]; assert(imported);
    pool_t pool={.flags=NVN_MEMORY_POOL_FLAGS_PHYSICAL};
    tex_t t={.serial=seed+100000,.pool=&pool};
    *out++=mtl_tex_init_gl(&t,seed);
    *out++=t.d.format; *out++=t.d.target; *out++=t.d.width; *out++=t.d.height;
    *out++=t.d.levels; *out++=t.d.depth; *out++=imported==tex_get(t.serial);
    mtl_alias_drop_pool(&pool);
    *out++=trace; imported=nil;
} }
OBJC

set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    cp "$nvn/nvn_mtl.m" "$stage/"
    for part in formats metal_ops; do "$install" adapt "$part" "$work"; done
    if [ "$side" = reference ]; then
        "$install" adapt metal_driver_pr23 "$work"
    else
        "$install" adapt metal_driver "$work"
        set -- "$@" --cfg pkg_port
    fi
    awk -v side="$side" '
        /^__attribute__.*dm_gl_retain_texture_2d\(/ {next}
        /^static BOOL obj_is_tex\(|^extern BOOL obj_is_tex\(/ {emit=1}
        emit {print}
        /^static id<MTLTexture> tex_upgrade_pfv\(/ {emit=0; if (side=="port") exit}
        /^static MTLTextureType ttype\(.*\) \{|^static int mtl_pf_dpf\(.*\) \{/ {helper=1}
        helper {print}
        helper && /^}/ {helper=0}
        /^static int (pool_lk|pool_bridge_pair)\(.*\) \{/ {print}
    ' "$stage/nvn_mtl.m" > "$work/driver.h"
    "${CC:-clang}" -mcpu="$cpu" -Wall -Werror -Wno-unused-function -O2 -fobjc-arc \
        -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" -c "$work/check.m" -o "$work/check.o"
    rustc "$@" --cfg feo_host_msl --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/check.o" -lobjc -lframework=Foundation -lframework=Metal -lframework=CoreFoundation \
        native/checks/metal_m2_pkg.rs -o "$work/$side"
    DM_NVN_DIRTYCHECK=1 DM_NVN_LAZY_SW=1 "$work/$side" "$hardware" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal package descriptors, shared-page snapshots and pool lifetimes matched'
if [ "$hardware" = 1 ]; then echo 'Metal texture upgrades, sRGB views, GL imports and spare retirement matched on this device'; fi
