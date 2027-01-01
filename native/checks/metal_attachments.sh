#!/bin/sh
# Synthetic NVN attachment tests. Extract both implementations directly from
# the renderer, with CPU objects replacing the Metal resources and encoders.
set -eu
cd "$(dirname "$0")/../.."
export LC_ALL=C
work=$(mktemp -d "${TMPDIR:-/tmp}/attachments.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

extract() {
    awk '
        /^enum \{ DS_CC_MAX =/ { emit=1 }
        /^static int g_rp_whole;/ { emit=0 }
        /^static struct .* g_rtm\[8\];/ {print}
        /^\/\/ Storage stored into in the command buffer/ { emit=1 }
        /^static void gsb_missed\(/ { emit=0 }
        /^typedef struct .* gsb_tmp_ent;/ {emit=1}
        /^static int gsb_is_temp\(/ { emit=0 }
        /^static int gsb_temp_dst\(/ { emit=1 }
        /^static void gsb_swz_emit\(/ {emit=0}
        emit {print}
    ' "$1" > "$work/cache.h"
    awk '
        /^        (uint64_t slo = 0, shi = t->L.size;|feo_gsb_band bands\[10\];)/ { emit=1 }
        /^    if \(!already_noted\) gsb_hold/ { emit=0 }
        emit { print }
    ' "$1" > "$work/bands.h"
    awk '/^enum \{ RTMD_MAX =/ {emit=1} /^static int g_nbcp;/ {emit=0} emit {print}' "$1" > "$work/queue.h"
    awk '/^typedef int \(\*feo_area_scan\)/ {emit=1} /^static void \*rp_begin_ex_\(/ {emit=0} emit {print}' "$1" > "$work/extent.h"
    awk '/^        if \(!has_col_cl && cc_e && pw \* ph/ {emit=1} /^    \/\/ Defer clean-clear state updates/ {emit=0} emit {print}' "$1" > "$work/area.h"
}

cat > "$work/check.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <os/lock.h>
#include <unistd.h>
#include "nvn_obj.h"
#include "nvn_deswizzle.h"

@interface Resource : NSObject
@property NSUInteger mipmapLevelCount, arrayLength, textureType, gpuAddress, loadAction;
@property double clearDepth;
@property uint32_t clearStencil;
@property (strong) Resource *parentTexture;
@end
@implementation Resource
@end
@interface Pass : NSObject
@property (strong) Resource *depthAttachment, *stencilAttachment;
@property NSUInteger renderTargetWidth, renderTargetHeight;
@end
@implementation Pass
@end

static Resource *objects[96], *g_gsb_st;
static Pass *pass;
static _Atomic uint64_t g_ds_cc_rel_gen, g_col_cc_rel_gen, g_done;
static uint64_t g_cbgen, fence, token, g_wr_epoch, g_mdx_epoch;
static int g_nrtmd, g_rtmd_flushing, g_cb=1, g_enc, flags;
static id g_blit;
static void note(uint64_t value) { token = token * 65599 + value; }
static void *realloc_or_die(void *p, size_t bytes, const char *reason) {
    void *q = realloc(p, bytes);
    if (!q) abort();
    return q;
}
static int mtl_fmt_depth(MTLPixelFormat f) { return 0; }
static int ad_owner(id t, void **base) { return 0; }
static void res_remove(id b) { note([b gpuAddress]); }
static void tmp_res_add(id b) { note([b gpuAddress]); }
static void defer_kick(void) { note(13); }
static uint64_t defer_fence_now(void) { return fence; }
static int gsb_is_temp(uint64_t addr, uint64_t lo, uint64_t hi) {
    note(lo); note(hi); return (flags & 1) && hi>lo;
}
static id<MTLBuffer> pool_buf(uintptr_t a, uintptr_t b) {
    note(a); note(b);
    if (flags & 2) return nil;
    Resource *r=[Resource new]; r.gpuAddress=a+0x1000000;
    return (id<MTLBuffer>)r;
}
#include "cache.h"

static int mtl_gpu_addr(uint64_t addr, uint64_t size, void **pb, uint64_t *po, uint64_t *pg) {
    *pg=addr+0x20000; return !(flags & 4);
}
static void emit(const gsb_geo *g, uint64_t src_off, uint64_t gpu, uint64_t off) {
    note(g->by0); note(g->rows); note(src_off); note(gpu); note(off);
}
#define gsb_swz_emit(CE,PS,T,G,N,S,SO,P,I,GPU,OFF,...) emit(G,SO,GPU,OFF)
#define sbw_note(addr,size,kind) note(addr)
static void bands(const tex_t *t, const gsb_geo *g, unsigned n, uint64_t pitch) {
    void *pb; int already_noted=0;
    uint64_t va=(uintptr_t)t->mem, pg=0, dst_off=0, po;
    {
#include "bands.h"
}
int nvn_sparse_alias(uint64_t a, uint64_t b) { return !!(flags & 8); }
int nvn_sparse_read_alias(uint64_t a, uint64_t b) { return !!(a & 0x20000); }
int tex_storage_overlap(const tex_t *a, const tex_t *b) {
    return (uintptr_t)a->mem < (uintptr_t)b->mem + b->L.size && (uintptr_t)b->mem < (uintptr_t)a->mem + a->L.size;
}
static void gsb_missed(const tex_t *t, unsigned level, const char *why) {
    note(t->serial); note(level); note((uint8_t)why[0]);
}
static void copy_event(NSUInteger sl, NSUInteger lv, MTLOrigin o, MTLSize s, size_t offset, size_t pitch, size_t image) {
    note(sl); note(lv); note(o.x); note(o.y); note(o.z); note(s.width); note(s.height);
    note(offset); note(pitch); note(image);
}
static int swap_event(uint64_t addr, size_t width, size_t rows, size_t count, int shift) {
    note(addr); note(width); note(rows); note(count); note(shift);
    return !(flags & 16);
}
static void swizzle(const tex_t *t, const gsb_geo *g, unsigned count, uint64_t addr, size_t pitch, size_t img) {
    note(t->serial); note(g->base); note(g->level); note(count); note(addr); note(pitch); note(img);
}
static int gsb_st_ensure(size_t size) { note(size); return !(flags & 32); }
static void gs_store(const tex_t *t) { note(t->serial); g_blit=objects[0]; }
#define gsb_target(t) ((t)->serial % 37 != 0)
#define gsb_host_ok(t,mt) ((t)->serial % 43 != 0)
#define rb_copy_shift(t,mt) ((int)((t)->serial % 3))
#define rb_swap_gpu(a,b,c,d,e,f,w,h,n,s) swap_event(a,w,h,n,s)
#define enc_b_copy_texture_buffer(be,mt,sl,lv,o,s,buf,off,p,i) copy_event(sl,lv,o,s,off,p,i)
#define gsb_swz_one(ce,ps,t,g,n,a,p,i,noted) swizzle(t,g,n,a,p,i)
#define gsb_swz_pso() nil
#define blit() nil
#define rp_end() abort()
#define enc_close_blit() note(10)
#define enc_b_end(b) note(11)
#define sub_haz_tex(t,mode) note(12)
#define nvn_sparse_pool(p) 1
#define gsb_store(t,mt,lv,sl,c,r) gs_store(t)
#include "queue.h"

#define AD_MASK_DEPTH 256
#define AD_MASK_STENCIL 512
#define MTL4RenderPassDescriptor Pass
static NSUInteger g_rp_aw, g_rp_ah;
static int g_rp_layered, g_rp_whole;
static struct {int sm_pass, fsp_pass;} g_rp;
static struct {uint8_t clear_c[8];} R;
static int rpa_scan(NSUInteger w, NSUInteger h, NSUInteger *x, NSUInteger *y) {
    note(77); *x=w/3; *y=h/3; return !(flags & 64);
}
#include "extent.h"
static void area(ds_cc_ent *cc_e, int clear_only, int has_col_cl, int att_mask, NSUInteger pw, NSUInteger ph) {
    Pass *pd=pass;
    int bare=0, fam_san_d=0, fam_san_s=0, fam_san_c[8]={0};
    g_rp_aw=g_rp_ah=0;
    if (clear_only == 1) {
#include "area.h"
    note(g_rp_aw); note(g_rp_ah);
}

void start(void) {
    for (int i=0;i<96;i++) {
        Resource *r=[Resource new]; r.mipmapLevelCount=8; r.arrayLength=32;
        r.textureType=i%3 ? MTLTextureType2DArray : MTLTextureTypeCubeArray;
        objects[i]=r;
    }
    pass=[Pass new]; pass.depthAttachment=objects[0]; pass.stencilAttachment=objects[1];
    g_gsb_st=objects[2]; g_gsb_st.gpuAddress=0x40000;
}
uint64_t clear_test(uint32_t i, uint32_t seed, uint32_t x, uint32_t y, double value) {
    flags=seed; token=0;
    if (i%173==0) { g_ds_cc_rel_gen++; g_col_cc_rel_gen++; }
    Resource *r=objects[i%96];
    id<MTLTexture> t=(id<MTLTexture>)r;
    ds_cc_ent *d=ds_cc_find(t,1);
    col_cc_ent *c=col_cc_find(t,1);
    note(d-g_ds_cc); note(c-g_col_cc);
    d->d_ok=!!(seed&1); d->s_ok=!!(seed&2); d->dval=value; d->sval=x;
    d->d_dw=x; d->d_dh=y; d->s_dw=y; d->s_dh=x;
    c->cc=(MTLClearColor){value,0,1,2}; c->ok=1;
    note(col_cc_eq(c->cc,(MTLClearColor){value,(seed&4)?-0.:0.,1,2}));
    r.parentTexture=i%5==0?objects[(i+95)%96]:nil;
    if (seed&8) ds_cc_inv(t);
    if (seed&16) col_cc_inv(t);
    if (seed&32) col_cc_inv_all();
    r.parentTexture=nil;
    note(c->ok); note(d->s_ok); note(d->d_ok);
    id<MTLTexture> q=(id<MTLTexture>)objects[(i+seed)%96];
    note(ds_cc_find(q,0)!=NULL); note(col_cc_find(q,0)!=NULL);
    pass.depthAttachment.clearDepth=(seed&128)?value:0;
    pass.stencilAttachment.clearStencil=(seed&256)?x:0;
    pass.depthAttachment.loadAction=pass.stencilAttachment.loadAction=MTLLoadActionClear;
    R.clear_c[0]=!!(seed&512);
    area((seed&1024)?d:NULL,(seed>>11)&1,(seed>>12)&1,(seed>>5)&0x300,4096,2048);
    return token;
}
uint64_t hold_test(uint64_t generation, uint64_t addr, uint64_t size, uint64_t base, uint64_t len) {
    g_cbgen=generation; gsb_hold((void *)addr,size);
    return (uint64_t)g_gsbh_n << 32 | (gsb_held((void *)base,len)<<1) | gsb_held((void *)addr,size);
}
uint64_t map_test(uint64_t addr, uint64_t size, uint64_t gen, uint64_t done, int drop) {
    flags=1; token=0; fence=gen; g_done=done;
    uint64_t gpu=0, off=0;
    if (drop) gsb_tmp_drop_range(addr,addr+size);
    note(gsb_temp_dst(addr,0,size,&gpu,&off)); note(gpu); note(off);
    gsb_tmp_drain(); note(g_gsb_tmp_n);
    return token;
}
uint64_t geometry_test(const nvn_texdesc *desc, const NVNcopyRegion *region, uint32_t level, uint32_t first, uint32_t n, uint32_t mode) {
    tex_t t={.d=*desc,.mem=(uint8_t *)0x2012010};
    nvn_tex_layout(desc,&t.L);
    flags=mode; token=0; gsb_geo g;
    if (gsb_geom(&t,level,first,n,region,&g)) return UINT64_MAX;
    note(g.base); note(g.layer_stride);
    uint32_t words[17]; memcpy(words,&g.xb0,sizeof words);
    for (unsigned k=0;k<17;k++) note(words[k]);
    bands(&t,&g,n,384);
    return token;
}
uint64_t queue_test(const nvn_texdesc *desc, uint64_t serial, uint64_t addr, uint32_t level, uint32_t first, uint32_t n, uint32_t mode) {
    flags=mode; token=0;
    tex_t t={.d=*desc,.mem=(uint8_t *)addr,.serial=serial};
    nvn_tex_layout(desc,&t.L);
    pool_t pool={0}; if (mode&256) t.pool=&pool;
    Resource *o=objects[(serial+((mode>>7)&1))%96];
    g_rtm[0]=(typeof(g_rtm[0])){t,(void *)CFBridgingRetain(o),level,first,n,0};
    g_nrtm=1;
    rt_mirror_defer();
    note(g_nrtmd); note(g_rtmd_env_lo); note(g_rtmd_env_hi);
    if (g_nrtmd) {
        rtmd_ent *m=&g_rtmd[g_nrtmd-1];
        note(m->t.serial); note(m->level); note(m->slice); note(m->n);
    }
    note(rtmd_hits_range(addr+0x20000,addr+0x22000));
    note(rtmd_overlaps_tex(&t)); note(rtmd_overlaps_alias(&t));
    if (mode&512) rt_mirror_drain();
    return token;
}
void finish(void) {
    rt_mirror_drain();
    atomic_store(&g_done,UINT64_MAX); gsb_tmp_drain();
    free(g_gsb_tmp); free(g_gsbh);
}
OBJC

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -fobjc-arc -I"$work" -I"$nvn" -I"$nvn/include" -Iengine/dm/gfx/tex -c "$work/check.m" "$@"
}
extract "$nvn/nvn_mtl.m"
# Link the reference against its own texture helpers. When benchmarking,
# also isolate this port with the exact same Rust texture helpers on both sides.
sides="reference port"
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    compile -o "$work/shared.o"
    sides="reference shared port"
fi
for fn in g_nvn_fmt_lut nvn_tex_layout nvn_tex_data_size nvn_tex_storage_class \
          nvn_tex_level_gobs nvn_tex_level_offset nvn_tex_level_tiles nvn_tex_sparse_tiles nvn_tbuf_rows \
          nvn_bl_offset nvn_swizzle nvn_deswizzle nvn_deswizzle_from nvn_deswizzle_geom nvn_deswizzle_region nvn_deswizzle_pick nvn_deswizzle_tile nvn_deswizzle_tile_3d nvn_deswizzle_visit; do
    set -- "$@" "-D$fn=ref_$fn"
done
"${CC:-clang}" $san -O2 -mcpu="$cpu" "$@" -c "engine/dm/gfx/nvn/nvn_tex.c" -o "$work/ref-layout.o"
"${CC:-clang}" $san -O2 -mcpu="$cpu" "$@" -c "engine/dm/gfx/tex/nvn_deswizzle.c" -o "$work/deswizzle.o"
compile $san "$@" -o "$work/reference.o"
set --
extract "$stage/nvn_mtl.m"
compile -o "$work/port.o"
nm -uj "$work/port.o" > "$work/imports"
for name in gsb_hold gsb_held gsb_geom gsb_retire gsb_drop gsb_reuse gsb_bands rtmd_hits rtmd_overlap rtmd_merge rtmd_plan cc_find cc_extent; do
    grep -qx "_feo_$name" "$work/imports"
done
for side in $sides; do
    set --
    if [ -n "$san" ]; then
        # The Apple Clang and nightly Rust ASan runtimes differ.
        if [ "$side" = reference ]; then
            rt=$("${CC:-clang}" -print-resource-dir)/lib/darwin
            set -- -Lnative="$rt" -ldylib=clang_rt.asan_osx_dynamic -Clink-arg="-Wl,-rpath,$rt"
        else
            set -- +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi
    fi
    if [ "$side" = reference ]; then
        set -- "$@" -Clink-arg="$work/ref-layout.o" -Clink-arg="$work/deswizzle.o"
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/$side.o" -lobjc -lframework=Foundation native/checks/metal_attachments.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
test "$(wc -l < "$work/port.out")" -eq 26669
echo 'Metal storage, mirror and clean-clear tests matched 26669 observations against the pinned renderer'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    cmp "$work/shared.out" "$work/port.out"
    for side in reference shared port port shared reference shared port reference reference port shared port reference shared shared reference port; do
        "$work/$side" "$side"
    done
fi
