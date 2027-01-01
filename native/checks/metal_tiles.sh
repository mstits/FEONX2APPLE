#!/bin/sh
# Exercise the actual descriptor and placement code with synthetic page
# tables, fences and heap handles. No MTLDevice or guest data required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_tiles.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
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

cat > "$work/driver.m" <<'OBJC'
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <pthread.h>
#include <assert.h>
#include "nvn_obj.h"
#include "nvn_hmap.h"
#include "nvn_deswizzle.h"
typedef struct { uint64_t pool; int64_t off; nvn_texdesc d; } alias_key;
int nvn_fmt_to_mtl(int, uint32_t *, uint8_t *);
void dm_log(const char *msg, ...) { (void)msg; }
static uint64_t log_hash, waited;
static unsigned note, mode;
static _Atomic uint64_t g_done, g_fence;
static void record(uint64_t v) { log_hash = log_hash * 65537 + v; }
#define RED_ONCE(key,...) do { note = (key); } while (0)
#define MDIE(...) abort()
#define MLOG(...) dm_log(__VA_ARGS__)
#define res_add(h) ((void)(h))
static void *realloc_or_die(void *p, size_t bytes, const char *what) {
    (void)what; void *out = realloc(p,bytes); assert(out); return out;
}
@interface Device : NSObject @end
@implementation Device
- (BOOL)supportsFamily:(MTLGPUFamily)family { (void)family; return mode & 1; }
- (BOOL)supportsTextureSampleCount:(NSUInteger)n { return n == 2 || n == 4; }
- (id<MTLHeap>)newHeapWithDescriptor:(MTLHeapDescriptor *)d {
    assert(d.size == (64u << 20) && d.type == MTLHeapTypePlacement && d.storageMode == MTLStorageModePrivate);
    record(d.maxCompatiblePlacementSparsePageSize);
    return mode == 99 ? nil : (id<MTLHeap>)[NSObject new];
}
@end
static Device *g_dev;
static MTLTextureUsage img_usage(const tex_t *t, MTLPixelFormat pf) {
    (void)pf; return (t->d.flags & 4) ? MTLTextureUsageShaderWrite : 0;
}
int nvn_dirty_since_span(const void *span, const void *addr, size_t len, uint64_t stamp) {
    assert(span); record((uintptr_t)addr); record(len);
    return ((uintptr_t)addr >> 9 ^ (len >> 10) ^ stamp) % 7 < 4;
}
int nvn_sparse_pages(const void *pool, uint64_t addr, uint64_t n, const uint8_t **out) {
    record(addr); record(n);
    if (!pool) return 0;
    memcpy(out, pool, (n >> 12) * sizeof *out);
    return 1;
}
static int sp_src_gpu(uint64_t a, uint64_t n, uint64_t *g) {
    record(a); record(n);
    if ((mode & 1) && n > 65536) return 0;
    if ((mode & 2) && n > 4096) return 0;
    if ((mode & 4) && (a & 0x3000) == 0x1000) return 0;
    *g = a + 0x100000000ull; return 1;
}
#define mtl_gpu_addr(a,n,b,o,g) ((void)(b), (void)(o), sp_src_gpu(a,n,g))
#define sbw_note(a,n,kind) do { record(a); record(n); } while (0)
#define on_sub_thread() 0
#define rec_publish() ((void)0)
#define mtl_wait_at(f,n,site) (waited = (f))
#include "driver.h"

void test_init(void) { g_dev = [Device new]; }
uint64_t test_format(unsigned a, unsigned b) {
    return pf_srgb_linear(a) | ((uint64_t)tex_need_pfv(a,b) << 16) | ((uint64_t)mtl_pf_bytes(a) << 24);
}
void test_desc(nvn_texdesc spec, unsigned seed, uint64_t *out) { @autoreleasepool {
    tex_t t = {.d=spec, .pool=(pool_t *)(uintptr_t)(seed % 37), .off=seed & 255, .has_layout=seed%13==0};
    mode = seed; note = 0;
    MTLTextureDescriptor *d = tex_desc(&t, seed & 2);
    *out++ = note; *out++ = d.textureType; *out++ = d.width; *out++ = d.height;
    *out++ = d.depth; *out++ = d.arrayLength; *out++ = d.mipmapLevelCount;
    *out++ = d.sampleCount; *out++ = d.pixelFormat; *out++ = d.usage;
    if (d && (seed & 4)) pfv_latch_add(d.pixelFormat, d.textureType);
    *out++ = g_pfv_latch_n;
    *out++ = image_shape(&t); *out++ = family_shape(&t);
    uint32_t w,h,z; tex_lsize(&t,seed%35,&w,&h,&z);
    *out++ = w; *out++ = h; *out++ = z;
    alias_key k=tex_alias_key(&t), a=pkg_share_key_from(&k);
    memcpy(out,&k,sizeof k); memcpy(out+7,&a,sizeof a);
} }
void test_images(uint64_t serial, uint64_t pool, int64_t off, int op, uint64_t *out) {
    image_desc_loc key={pool,off};
    if (op==1) image_desc_del_locked(serial);
    else if (op==2) image_desc_drop_pool((void *)pool);
    else {
        image_desc_ent *e=calloc(1,sizeof *e); e->t.serial=serial; e->t.pool=(pool_t *)pool; e->t.off=off;
        image_desc_put_locked(e);
    }
    *out++=g_image_desc.n; *out++=g_image_desc_pool.n; *out++=g_image_desc_loc.n;
    log_hash=0;
    image_desc_ent *prev=NULL;
    for (image_desc_ent *e=nvn_hm_get(&g_image_desc_pool,&pool);e;e=e->pool_next) {
        assert(e->pool_prev==prev && nvn_hm_get(&g_image_desc,&e->t.serial)==e);
        record(e->t.serial); prev=e;
    }
    *out++=log_hash; prev=NULL;
    for (image_desc_ent *e=nvn_hm_get(&g_image_desc_loc,&key);e;e=e->loc_next) {
        assert(e->loc_prev==prev); record(e->t.serial); prev=e;
    }
    *out++=log_hash;
}
void test_storage(nvn_texdesc d, unsigned seed, const uint8_t *p, size_t size, uint64_t *out, uint8_t *row) { @autoreleasepool {
    tex_t t={.d=d,.mem=(uint8_t *)0x1000000};
    nvn_tex_layout(&d,&t.L);
    assert(t.L.size<=size);
    MTLTextureDescriptor *mt=tex_desc(&t,1);
    *out++=mem_any(p,size);
    *out++=storage_has_nonfinite(&t,(id<MTLTexture>)mt,p);
    unsigned nup=0, levels=d.levels, layers=t.L.layers;
    if (seed%17==0) t.L.layer_size++;
    if (seed%19==0) levels++;
    log_hash=0;
    uint8_t *need=pkg_written(&t,seed%23==0?NULL:&t,seed,levels,layers,&nup);
    *out++=need!=NULL; *out++=nup;
    if (need) for (size_t i=0;i<levels*layers;i++) record(need[i]);
    *out++=log_hash; free(need);
    linear_copy_row(row,p,seed%116,seed%85,64);
} }
void test_pages(uint64_t *pages, unsigned count, unsigned flags, uint64_t *pt, uint64_t *out) {
    mode=flags; note=0; log_hash=0; waited=0;
    g_fence++; g_done=g_fence>3?g_fence-3:0;
    tex_t t={.mem=(uint8_t *)(uintptr_t)(0x100000+(flags&127)), .pool=(flags&16)?(pool_t *)pages:NULL};
    t.L.size=count*4096-(flags&127);
    *out++=sp_pages_gpu(t.pool,(uintptr_t)t.mem,t.L.size,pt,flags&8);
    *out++=note; *out++=g_nsps; *out++=g_sps_lost;
    sp_store_wait(&t);
    *out++=waited; *out++=note; *out++=log_hash;
}
void test_slots(unsigned op, unsigned slot, uint64_t addr, int fmt, uint64_t fence, uint64_t done, uint64_t *out) { @autoreleasepool {
    mode=op==0?99:0; g_fence=fence; g_done=done; note=0; log_hash=0;
    unsigned ok=1, found=sp_ph_find(addr,fmt);
    if (op<=1) {
        if (addr && found!=~0u) { slot=found; sp_tl_of(slot)->rc++; }
        else if ((ok=sp_slot(&slot)) && addr) {
            sp_tl *e=sp_tl_of(slot); e->p=addr; e->fmt=fmt; e->stamp=fence; sp_ph_put(slot);
        }
    } else if (op==2) sp_release(slot);
    else if (op==3) sp_tl_of(slot)->drawn=1;
    else if (op==4) mtl_sp_phys_gone((void *)addr,(uint64_t)fmt<<16);
    else if (op==5) ok=sp16_slot(&slot);
    else if (op==6) sp16_slot_free(slot);
    *out++=slot; *out++=ok; *out++=note; *out++=found; *out++=sp_ph_find(addr,fmt);
    *out++=g_sp_live; *out++=g_sp_peak; *out++=g_sp_shared; *out++=g_sp_nfree; *out++=g_sp_nlate;
    *out++=g_sp16_live; *out++=g_sp16_peak; *out++=g_sp16_nfree; *out++=g_sp16_nlate;
    *out++=log_hash;
    if (slot<g_sp_ntl) { sp_tl *e=sp_tl_of(slot); *out++=e->p; *out++=e->stamp; *out++=e->rc; *out++=e->drawn; }
} }
#include "geometry.h"
OBJC

# Extract the same kernels on both sides. Only the Metal device and GPU
# command recording are replaced with deterministic callbacks.
extract() {
    awk '
        /^enum { SP_GAP =|^static int sp_cmp\(/ {print}
        /^static int fmt_compressed\(/ { emit=1 }
        /^\/\/ Cache tables on the replay hot path/ { emit=0 }
        /^typedef struct .* image_desc_loc;/ { emit=1 }
        /^\/\/ On memory pool Finalize,/ { emit=0 }
        /^static alias_key tex_alias_key\(|^_Static_assert\(sizeof\(alias_key\)/ { emit=1 }
        /^static NvPkg \*pkg_shared_locked\(/ { emit=0 }
        /^static int tex_2d_size_exceeds_limit\(/ { emit=1 }
        /^\/\/ In-place upgrade:/ { emit=0 }
        /^static uint64_t sp_pages_n\(/ { emit=1 }
        /^static id<MTLBuffer> up_big_src\(/ { emit=0 }
        /^typedef struct .* sp_pg;|^typedef int \(\*feo_resolve_gpu\)/ { emit=1 }
        /^int nvn_sparse_since\(/ { emit=0 }
        /^static int g_partial_upload_on =/ { emit=1 }
        /^\/\/ CPU snapshots of whole textures/ { emit=0 }
        /^(extern|static) void linear_copy_row\(/ { emit=1 }
        /^static id<MTLTexture> pkg_upload_\(/ { emit=0 }
        /^#define SP_TILE / { emit=1 }
        /^\/\/ Per-NvSparse 64 KB physical-block/ { emit=0 }
        /^(extern|static) size_t mtl_pf_bytes\(/ { emit=1 }
        /^\/\/ Shared all-zero buffer/ { emit=0 }
        /^(extern|static) int mem_any\(/ { emit=1 }
        /^static int tex_init_fill\(/ { emit=0 }
        emit {print}
    ' "$1" > "$work/driver.h"
    awk '
        /^@interface NvSparse/ {emit=1}
        /^    uint64_t \*nmap;/ {print "    int gpu, is3d; } @end\n@implementation NvSparse @end"; exit}
        emit {print}
    ' "$1" > "$work/geometry.h"
    sed -n '/^    uint32_t \*x, \*y, \*z, \*tile;/,/^extern int feo_tile_grid(/p' "$1" > "$work/grid.h"
    if [ -s "$work/grid.h" ]; then
        echo 'typedef struct {' >> "$work/geometry.h"
        cat "$work/grid.h" >> "$work/geometry.h"
    fi
    cat >> "$work/geometry.h" <<'OBJC'
typedef struct { NvSparse *s; const tex_t *t; int need_bar; } sp_look;
static void sp_tile(sp_look *c,uint32_t y,uint32_t i) {
    assert(y<c->s->layers && i<c->s->per_layer); record(((uint64_t)y<<32)|i); record(1);
}
static void sp_tile_3d(sp_look *c,uint32_t i) { sp_tile(c,0,i); }
static void sp_zero_3d(sp_look *c,uint32_t l,uint32_t x,uint32_t y,uint32_t z,uint32_t w,uint32_t h,uint32_t d) {
    (void)c; record(l); record(x); record(y); record(z); record(w); record(h); record(d);
}
OBJC
    awk '/^\/\/ The tiles of the guest range|^    sp_look \*ctx; const tex_t/ {
             if ($1=="sp_look") print "typedef struct {"
             emit=1
         }
         /^\/\/ The game.s mappings into the texture/ {exit}
         emit {print}
    ' "$1" >> "$work/geometry.h"
    cat >> "$work/geometry.h" <<'OBJC'
static NvSparse *make_grid(tex_t *t,int gpu) {
    int is3d=t->d.target==2;
    uint32_t tw,th,td;
    int n=nvn_tex_sparse_tiles(&t->d,&tw,&th,&td);
    if (n<=0 || n>15) return nil;
    MTLTextureDescriptor *d=tex_desc(t,1);
    MTLSize ms=MTLSizeMake(tw*2,th*2,1);
    NvSparse *s=[NvSparse new];
OBJC
    sed -n '/^    s->gpu = gpu; s->is3d =/,/^    \/\/ Every usage a later view/p' "$1" >> "$work/geometry.h"
    cat >> "$work/geometry.h" <<'OBJC'
    return s;
}
void test_grid(nvn_texdesc spec,unsigned seed,uint64_t *out) { @autoreleasepool {
    tex_t state={.d=spec,.mem=(uint8_t *)0x4000000}; tex_t *t=&state;
    nvn_tex_layout(&t->d,&t->L);
    NvSparse *s=make_grid(t,seed&1);
    *out++=s!=nil;
    if (!s) return;
    *out++=s->tail_at; *out++=s->tail_off; *out++=s->per_layer; *out++=s->ncols; *out++=s->ntiled;
    log_hash=0;
    for (uint32_t l=0;l<s->ntiled;l++) {
        record(s->tiles_x[l]); record(s->tiles_y[l]); record(s->tiles_z[l]); record(s->loff[l]);
        record(s->loff_t[l]); record(s->mtiles_x[l]); record(s->mtiles_y[l]); record(s->mloff[l]);
    }
    *out++=log_hash;
    uint32_t n=s->layers*s->per_layer;
    if (s->is3d) {
        s->mapped3d=calloc(n,1); s->col_rc=calloc(s->ncols,sizeof(uint16_t));
        for (unsigned i=0;i<n;i++) s->mapped3d[i]=(seed+i)%3!=0;
        for (unsigned i=0;i<s->ncols;i++) s->col_rc[i]=(seed+i)%4;
    } else {
        s->slot=calloc(n,sizeof(uint32_t));
        for (unsigned i=0;i<n;i++) s->slot[i]=(seed+i)%3;
    }
    sp_look c={.s=s,.t=t}; uint32_t ids[57]; size_t ntiles=57; uint64_t ranges[57][2];
    for (int pass=0;pass<5;pass++) {
        int whole=pass<4?pass:0, nr=pass==0?57:-1;
        const uint32_t *tiles=pass==4?ids:NULL;
        for (unsigned i=0;i<57;i++) {
            ids[i]=(seed+i*179)%(n+5);
            ranges[i][0]=(uintptr_t)t->mem+ids[i]*65536ull-((seed*i)%1048576);
            ranges[i][1]=ranges[i][0]+i*8731;
        }
        log_hash=0;
OBJC
    awk '/^    if \(s->is3d && whole == 3\) |^    feo_grid grid = feo_grid_of\(s\);/ && seen {emit=1}
         /^static void sparse_sync_ex\(.* \{$/ {seen=1}
         emit && /pthread_mutex_unlock/ {exit}
         emit {print}' "$1" >> "$work/geometry.h"
    cat >> "$work/geometry.h" <<'OBJC'
        *out++=log_hash; *out++=c.need_bar;
    }
    free(s->mapped3d); free(s->col_rc); free(s->slot);
} }
OBJC
}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in reference port; do
    if [ "$side" = reference ]; then
        extract "$nvn/nvn_mtl.m"
    else
        extract "$stage/nvn_mtl.m"
        grep -q 'feo_tile_walk(&grid' "$work/geometry.h"
        set -- "$@" --cfg tiles_port
    fi
    "${CC:-clang}" -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function -Wno-sign-compare -O2 \
        -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" -fobjc-arc -c "$work/driver.m" -o "$work/driver.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation -lframework=Metal \
        native/checks/metal_tiles.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal descriptor, storage, image lifetime, page resolution, placement slot and sparse grid checks matched'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" --bench "$side"
    done
fi
