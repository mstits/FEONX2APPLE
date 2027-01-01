#!/bin/sh
# Exercise both driver sections with real ARC slot lifetimes and CPU buffers.
# No Metal device or shader library is required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_surfaces.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

cat > "$work/driver.m" <<'OBJC'
#import <Foundation/Foundation.h>
#include <pthread.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <unistd.h>
#include "nvn_obj.h"
#include "nvn_hmap.h"
#include "nvn_dirty.h"
#include "../tex/nvn_deswizzle.h"
#include "../tex/nvn_fmt_mtl.h"

enum { IMAGE_NOT_SHARED = 0x73, MTLResourceStorageModeShared = 0 };
#define MDIE(...) abort()
#define MLOG(...) ((void)0)
#define res_add(...) ((void)0)
#define res_remove(...) ((void)0)
#define on_sub_thread() (mode & 128)
#define dirtycheck() 0
#define realloc_or_die(ptr, size, what) realloc(ptr, size)
typedef NSUInteger MTLPixelFormat;
extern int rgb3_comp_bytes(int);
extern int rb_packed_shift(int);
static int tex_need_pfv(MTLPixelFormat a, MTLPixelFormat b) { return (a ^ b) > 1; }
@protocol MTLBuffer
@property void *contents;
@end
@interface Buffer : NSObject <MTLBuffer>
@end
@implementation Buffer
@synthesize contents;
- (void)dealloc { free(contents); }
@end
@interface Device : NSObject
@end
@implementation Device
- (id<MTLBuffer>)newBufferWithLength:(size_t)n options:(int)opts {
    (void)opts;
    Buffer *b = [Buffer new]; b.contents = calloc(n,1); return b;
}
@end
@interface NvWtAlias : NSObject { @public uint8_t *mem; } @end
@implementation NvWtAlias @end
@interface NvPkg : NSObject {
@public
    _Atomic int wt_ok;
    _Atomic uint64_t wt_gen, wt_own_gen, wt_stamp;
    uint64_t wt_flushed, wt_own_flushed, size;
    uintptr_t mem;
    const void *span;
    tex_t *wt_t;
    int fmt;
}
@end
@implementation NvPkg @end

static Device *g_dev;
static NvPkg *pkgs[2];
static NvWtAlias *alias;
static _Atomic int g_wt_pending;
static unsigned mode;
static uint64_t g_spare_idle_ns, notes, writes, stamp, waits, clamps;
static pool_t pools[4];
os_unfair_lock g_smu;
// Pool hashes depend on ASLR. CPU promotions from unrelated pools may commute.
static int movies;
void own_note(uint64_t serial) { notes = movies ? notes * 31 + serial : notes + (serial+1)*(serial+7); }
void own_epoch(void) { notes = notes * 31 + 901; }
int own_tex_live_locked(uint64_t serial) { return (serial % 5) != 2; }
uint64_t nvn_dirty_now(void) { return stamp; }
const void *nvn_dirty_span(const void *p, size_t n) { return p && n && !(mode & 32) ? p : NULL; }
void nvn_dirty_protect(const void *a, size_t n) { writes += n + (uintptr_t)a; }
int nvn_dirty_since_cached(const void **ptr,const void *a,size_t n,uint64_t st) {
    // A refreshed handle still represents the same registered pool.
    if (mode & 64) *ptr = (const void *)1;
    return stamp > st && ((uintptr_t)a ^ n ^ mode) % 3u;
}
int nvn_dirty_since_span(const void *p,const void *a,size_t n,uint64_t st) {
    return nvn_dirty_since_cached(&p,a,n,st);
}
int nvn_sparse_pool(const void *p) { return p && (mode & 1); }
void mtl_gpu_write_wait_tex(const tex_t *t) { waits += t->serial; }
int mtl_gpu_write_pending_range(uint64_t a,uint64_t n) { return a && n && (mode & 2); }
int mtl_tex_gpu_owned(uint64_t s) { return s && (mode & 4); }
static int alias_shared(const tex_t *t) { return t && (mode & 8); }
static int mem_any(const uint8_t *p, uint64_t n) { return p && n && (mode & 16); }
static id tex_get(uint64_t s) { return s && (mode & 256) ? g_dev : nil; }
static NvPkg *pkg_shared(const tex_t *t) { return pkgs[t->serial & 1]; }
static NvWtAlias *wt_alias_get(NvPkg *p, uint64_t now) { (void)p; (void)now; return alias; }
static void wt_flush_one_pkg(NvPkg *);
static int linear_fit(const tex_t *t, uint32_t *pf, void **b, uint64_t *off, size_t *row) {
    (void)t; (void)pf; (void)b; (void)off; (void)row; return (mode & 512)!=0;
}
#include "storage.h"
#include "movie.h"
#include "patches.h"

static uint64_t patch_hash;
static void wt_flush_list(wt_patch_t *list, size_t n) {
    wt_box wave[WT_WAVE_MAX]; int nwave = 0;
    struct { int bar; } g_up_blits[1];
    int g_nup_blits = 1;
    for (size_t i=0;i<n;i++) {
        wt_patch_t *p=&list[i];
        id mt = (__bridge id)p->pkg;
        g_up_blits[0].bar=0;
#include "wave.h"
        const uint8_t *bytes=(const uint8_t *)p;
        for (size_t j=16;j<=offsetof(wt_patch_t,flight);j++) patch_hash=patch_hash*131+bytes[j];
        patch_hash=patch_hash*131+g_up_blits[0].bar;
        wt_patch_release(p);
    }
    free(list);
}
#include "flush.h"
void setup(void) {
    g_dev=[Device new];
    alias=[NvWtAlias new];
    for (int i=0;i<2;i++) {
        pkgs[i]=[NvPkg new]; pkgs[i]->wt_ok=1; pkgs[i]->wt_gen=1;
    }
    for (int i=0;i<4;i++) {
        pools[i].mem=(void *)(0x1000000ul+(size_t)i*0x1000000);
        pools[i].size=0x1000000;
    }
}

void state_step(const nvn_texdesc *d, uint64_t ser, unsigned bits, unsigned op,
                size_t offset, size_t len, uint64_t *out) {
    mode=bits;
    pool_t *p=&pools[(ser/5)%4];
    p->flags=(bits>>12)&0x201;
    tex_t tx={.d=*d,.pool=p,.serial=ser,.mem=p->mem+offset,.L={.size=len},.has_layout=(bits>>11)&1};
    tex_t *t=&tx;
    if (bits & 1024) t->pool=NULL;
    if (bits & 8192) t->mem=NULL;
    if (bits & 16384) stamp++;
    uintptr_t lo=(uintptr_t)t->mem,hi=lo+len;
    int ret=0;
    switch(op) {
        case 0: mtl_tex_gpu_written(t); break;
        case 1: mtl_tex_storage_cpu_written(t); break;
        case 2: mtl_tex_cpu_written(t); break;
        case 3: ret=mtl_tex_cpu_rewritten(t); break;
        case 4: ret=mtl_tex_cpu_flushed(t); break;
        case 5: cpu_unc_drop(); break;
        case 6: cpu_tex_drop_pool(p); break;
        case 7: gws_drop_pool(p); break;
        case 8: gws_drop_range(lo,hi); break;
        case 9: ret=tex_cpu_content(t); break;
        case 10: mtl_tex_linear_cpu_written(t); break;
        case 11: {
#include "retire.h"
            break;
        }
        case 12: cpu_unc_take(t); break;
    }
    *out++=ret; *out++=mtl_cpu_tex_count(); *out++=tex_cpu_written(t);
    *out++=tex_from_storage(t); *out++=tex_unc(t); *out++=tex_storage_ok(t,tex_unc(t));
    *out++=tex_storage_readable(t); *out++=linear_gpu_may_write(t); *out++=linear_storage_ok(t);
    *out++=pair_shape(t); *out++=gws_owned(lo,hi); *out++=g_gws_clear_gen;
    *out++=writes; *out++=waits; *out++=notes; *out++=g_ngws;
    uint64_t h=0;
    const gws_span *spans=g_gws;
    for (size_t i=0;i<g_ngws;i++) {
        const gws_span *s=spans+i;
        h=h*37+s->lo; h=h*37+s->hi; h=h*37+s->stamp; h=h*37+s->seen; h=h*37+s->taken; h=h*37+(uintptr_t)s->rg;
    }
    *out++=h;
}
int compare_pair(const nvn_texdesc *a,const nvn_texdesc *b) {return pair_of(a,b);}

void movie_step(const nvn_texdesc *d, uint64_t ser, unsigned op, unsigned width, unsigned height,
                const uint8_t *src,uint8_t *dst,uint64_t *out) {
    @autoreleasepool {
        movies=1;
        pool_t *p=&pools[0];
        tex_t tx={.d=*d,.pool=p,.serial=ser,.mem=p->mem,.L={.size=65536}};
        tex_t *t=&tx;
        int ret=0;
        switch(op) {
          case 0: ret=mtl_tex_movie_write(t,src,width,height,272);break;
          case 1: movie_tex_retire(t);break;
          case 2: movie_tex_reinit(t);break;
          case 3: mtl_tex_movie_drop(t);break;
          case 4: movie_tex_drop_pool(p);break;
          case 5: movie_trim(1);break;
          case 6: movie_kept_flush();break;
          case 7: movie_kept_add(ser);break;
        }
        *out++=ret;
        *out++=mtl_tex_movie_active(t);
        uint64_t cur_gen=0,owner_ser=0,up_ser=0; int matched=0;
        pthread_mutex_lock(&g_movie_mu);
#include "snapshot.h"
        pthread_mutex_unlock(&g_movie_mu);
        if (op==8 && matched) {
            movie_tex_t *entry=movie_lookup_locked(t);
            entry->uploaded_gen=entry->gen;
            entry->uploaded_serial=ser;
        }
        NVNcopyRegion r={.xoffset=1,.yoffset=1,.width=(int)width,.height=(int)height};
        *out++=movie_read_texels(t,0,0,&r,dst,272);
        *out++=matched; *out++=cur_gen; *out++=owner_ser; *out++=up_ser;
        *out++=g_nmovie_kept; *out++=notes; *out++=g_movie_live_n;
    }
}
void patch_step(const nvn_texdesc *d, const NVNcopyRegion *r, unsigned level, unsigned layer,
                unsigned bits, const uint8_t *src, uint8_t *dst, uint64_t *out) {
    mode=bits;
    tex_t tx={.d=*d,.serial=1+(bits&1),.mem=dst};
    nvn_tex_layout(d,&tx.L);
    int bw,bh,bpb=nvn_fmt_bpb(d->format,&bw,&bh);
    size_t cap=tx.L.size;
    if (cap>(1u<<22)) abort();
    if ((bits&2) && cap) cap--;
    *out++=wt_bl_check_or_write(NULL,cap,&tx,level,layer,r,src,1024,131072,bw,bh,bpb);
    NvPkg *pk=pkg_shared(&tx);
    pk->mem=(uintptr_t)dst; pk->size=tx.L.size; alias->mem=dst;
    *out++=mtl_tex_write_subregion(&tx,level,layer,r,src,1024,131072,bw,bh,bpb);
    if (bits&4) wt_flush_one_pkg(pk);
    if (bits&8) wt_flush_pending();
    *out++=g_nwt_patches; *out++=g_wt_pending; *out++=g_wt_bytes_total; *out++=g_wt_blits_total;
    *out++=patch_hash; *out++=tx.L.size; *out++=pk->wt_gen; *out++=pk->wt_own_gen;
    if (g_nwt_patches) {
        wt_patch_t *a=g_wt_patches+g_nwt_patches-1;
        NvWtSlab *slab=(__bridge NvWtSlab *)a->slab;
        *out++=a->off; *out++=a->row; *out++=a->img; *out++=a->d; *out++=a->slice; *out++=a->flight;
        uint8_t *v=(uint8_t *)slab->buf.contents+a->off;
        uint64_t h=0;
        for (size_t j=0;j<a->img*a->d;j++) h=h*31+v[j];
        *out++=h;
    }
}
void finish(void) {
    wt_flush_pending();
    for(int i=0;i<g_nwt_slabs;i++) CFRelease(g_wt_slabs[i]);
    for(int i=0;i<2;i++) free(pkgs[i]->wt_t);
    for(int i=0;i<4;i++) {cpu_tex_drop_pool(&pools[i]);movie_tex_drop_pool(&pools[i]);}
}

unsigned bench(const uint8_t *src,uint8_t *dst,unsigned count) {
    tex_t tx={.d={.target=1,.format=1,.width=256,.height=128,.depth=1,.levels=1}};
    NVNcopyRegion r={0,0,0,256,128,1};
    nvn_tex_layout(&tx.d,&tx.L);
    for(unsigned i=0;i<count;i++) {
        if(wt_bl_check_or_write(dst,tx.L.size,&tx,0,0,&r,src+i%31,256,0,1,1,1)) abort();
        clamps+=dst[i%32768];
    }
    return (unsigned)clamps;
}
OBJC
extract() {
    file=$1/nvn_mtl.m
    # Only package object resolution is external to the CPU fixture.
    awk '
        /^extern void (cpu_tex_drop_pool|gws_drop_pool|gws_drop_range|movie_tex_retire|movie_tex_reinit|movie_tex_drop_pool|movie_kept_flush)\(/ {print}
        emit && /if \(mt\) tex_put/ {next}
        /^static int fmt_(compressed|depth)\(/ {print}
        /^(static|extern) int gws_owned\(.*;$/ {emit=1}
        /^\/\/ Linear textures \(LINEAR\) in a CPU-visible/ {emit=0}
        /^\/\/ CPU-written block-linear textures|^typedef struct \{ nvn_hmap live, retired, unc;/ {emit=1}
        /^\/\/ A pool.s zero-copy buffer,/ {emit=0}
        /^static void gws_drop_range\(.*\{/ {emit=1}
        /^\/\/ The GPU owns the texture.s content:/ {emit=0}
        /^void mtl_tex_cpu_written\(.*\{|^extern int tex_cpu_written\(/ {emit=1}
        /^\/\/ in_storage \(may be NULL\)/ {emit=0}
        /^(static|extern) int pair_shape\(/ {emit=1}
        /^\/\/ Whether this GPU lays the pair out/ {emit=0}
        emit && /id<MTLTexture> mt = pkg_tex_for_fmt/ {next}
        emit {print}
    ' "$file" > "$work/storage.h"
    sed -n '
        /^enum { MOVIE_SLOTS = /,/^static id<MTLTexture> movie_upload_slot(/ { /^static id<MTLTexture> movie_upload_slot(/!p; }
        /^static int movie_read_texels(/,/^}/p
    ' "$file" > "$work/movie.h"
    sed -n '
        /^static int movie_tex_resolve(/,/^    pthread_mutex_unlock(\&g_movie_mu);/ {
          /^    pthread_mutex_lock(\&g_movie_mu);/,/^    pthread_mutex_unlock(\&g_movie_mu);/ {
            /pthread_mutex_/!p
          }
        }
    ' "$file" > "$work/snapshot.h"
    sed -n '
        /^    image_desc_del_locked(t->serial);$/,/^    os_unfair_lock_unlock(\&g_smu);/ {
            /image_desc_del_locked/!{ /g_smu/!p; }
        }
    ' "$file" > "$work/retire.h"
    awk '
        /^enum \{ WT_SLAB_SIZE =/ {print}
        /^@interface NvWtSlab / {emit=1}
        /^static int wt_pkg_eligible\(/ {emit=0}
        /^static void wt_patch_release\(/ {emit=1}
        /^static void wt_drop_pool\(/ {emit=0}
        /^static int wt_bl_check_or_write\(|^int mtl_tex_write_subregion\(/ {emit=1}
        /^static void wt_flush_list\(/ {emit=0}
        /^    typedef struct .*wt_box;/ {print}
        emit {print}
    ' "$file" > "$work/patches.h"
    sed -n '
        /^        \/\/ Serialize concurrent Metal 4 blits/,/^        pk->wt_flushed = p->gen;/ {
            /up_blit_add_at/!{ /pk->wt_flushed/!p; }
        }
    ' "$file" > "$work/wave.h"
    sed -n '/^static void wt_flush_pending(void) {$/,/^}/p; /^static void wt_flush_one_pkg(NvPkg \*target) {$/,/^}/p' "$file" > "$work/flush.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    if [ "$side" = reference ]; then
        extract "$nvn"
    else
        extract "$stage"
        grep -q 'feo_surface_collect' "$work/storage.h"
        grep -q 'feo_movie_snapshot' "$work/snapshot.h"
        grep -q 'feo_wt_wave' "$work/wave.h"
        set -- "$@" --cfg surfaces_port
    fi
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-variable \
        -Wno-unused-parameter -Wno-sign-compare -fobjc-arc -I"$nvn" -I"$nvn/include" \
        -c "$work/driver.m" -o "$work/driver.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation -lframework=CoreFoundation \
        native/checks/metal_surfaces.rs -o "$work/$side"
    "$work/$side" >"$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal texture ownership, movie frames, storage pairs and partial writes matched the pinned driver'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do "$work/$side" bench; done
fi
