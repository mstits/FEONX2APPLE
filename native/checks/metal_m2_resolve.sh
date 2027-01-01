#!/bin/sh
# Compare the pre-port and Rust-backed resolver on the same Metal device.
# Only page mappings, ownership events and the command stream are synthetic.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m2_resolve.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
case ${FEO_SANITIZER:-} in
    "") set -- ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# The probe compiles its pinned kernel directly on this host.
export FEO_MSL_TABLE="$work/table.rs"
echo 'static SHADERS: &[Shader] = &[]; const COMPILER:&str="resolver check";' > "$work/table.rs"

cat > "$work/driver.m" <<'OBJC'
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <stdatomic.h>
#include <os/lock.h>
#include <assert.h>
#include "nvn_obj.h"
#include "nvn_fmt_mtl.h"
extern int rgb3_comp_bytes(int);
extern int tex_need_pfv(MTLPixelFormat, MTLPixelFormat);
extern size_t mtl_pf_bytes(MTLPixelFormat);
static id<MTLDevice> g_dev;
static id<MTLBuffer> backing, zero;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> g_pair_cmp_ps[1];
static _Atomic unsigned g_pair_probes;
static _Atomic int g_red_once[210];
static _Atomic uint64_t g_cur_frame;
static unsigned trial, phase, mode;
static uint64_t offset, mapped, trace;
static void note(uint64_t v) { trace = (trace ^ v) * 1099511628211ull; }
void dm_log(const char *fmt, ...) { (void)fmt; }
#define MLOG(...) dm_log(__VA_ARGS__)
#define RED_ONCE(k, ...) do { atomic_fetch_add(&g_red_once[k], 1); } while (0)
uint64_t own_hook_frame(void) { return atomic_load(&g_cur_frame); }
static int pf_atomic(MTLPixelFormat f) { return f == 53 || f == 54 || f == 103; }
static int tex_atomic_capable(id<MTLTexture> t) { return pf_atomic(t.pixelFormat) && (t.usage & MTLTextureUsageShaderWrite); }
static NSUInteger tbuf_align(NSUInteger n) { return MAX(n, (NSUInteger)16 << (trial % 3)); }
static void res_add(id obj) { note(obj ? 101 : 100); }
static void defer_obj_release(id obj) { note(obj ? 103 : 102); }
static void defer_obj_unref(id obj) { note(obj ? 105 : 104); }
void own_drop_object(id obj) { note(obj ? 107 : 106); }
int own_upgrade(id a, id b, uint64_t s, id v) { note(s); note(b == v); return a != b; }
int nvn_sparse_pool(const void *pool) { return pool && mode >= 2; }
int nvn_vpool_unmapped(uint64_t addr) { return addr && mode == 5; }
void nvn_vpool_note(uint64_t a, char *s, size_t n) { (void)a; if (n) *s=0; }
uint64_t nvn_sparse_gen(void) { return 1 + phase; }
uint64_t nvn_sparse_shadow_gen(void) { return 2 + (phase && (trial & 32)); }
uint64_t nvn_dirty_now(void) { return 3 + trial; }
uint64_t nvn_dirty_own_writes(void) { return 4 + trial; }
uint64_t nvn_dirty_sparse_writes(void) { return 5 + phase; }
uint64_t nvn_dirty_sparse_phys_writes(void) { return 6 + (phase && (trial & 16)); }
uint64_t nvn_sparse_log_seq(const void *p) { return 7 + (p && phase && (trial & 64)); }
int nvn_sparse_protect(const void *p, uint64_t a, uint64_t n) { return p && a && n && (trial & 1); }
int nvn_sparse_shadow_since(const void *p, uint64_t a, uint64_t n, uint64_t s) { return p && a && n && s && (trial & 2); }
int nvn_sparse_since(const void *p, uint64_t a, uint64_t n, uint64_t g, uint64_t s) { return p && a && n && g && s && (trial & 4); }
int nvn_sparse_mapped(const void *p, uint64_t a, uint64_t n) {
    note(a); note(n);
    return p && a >= 4096 + mapped;
}
int nvn_sparse_copy_tbuf(const void *p, uint64_t a, uint64_t n, uint8_t *dst, uint64_t *end) {
    if (!p || !a || mode == 5) return 0;
    if (dst) memset(dst, trial, n);
    if (end) *end = MIN(n, mapped);
    return 1;
}
int mtl_addr(uint64_t a, uint64_t n, void **buf, uint64_t *off) {
    uint64_t limit = mode == 0 ? backing.length - offset : mode <= 2 ? mapped : mode == 3 ? 1 : 0;
    if (!a || !n || n > limit || n > backing.length - offset) return 0;
    *buf = (__bridge void *)backing; *off = offset;
    return 1;
}
int mtl_pool_span(uint64_t a, uint64_t *lo, uint64_t *hi) { *lo=a; *hi=a+mapped; return 1; }
@interface NvPkg : NSObject { @public id<MTLTexture> tex, view; void *sample_views; int vbase; } @end
@implementation NvPkg @end
static void vc_set_free(void *set) { note(set != NULL); }
typedef struct { uint64_t pool; int64_t off; nvn_texdesc d; } alias_key;
typedef struct { uint64_t pool; int64_t off; } image_desc_loc;
typedef struct image_desc_ent { tex_t t; struct image_desc_ent *pool_prev, *pool_next, *loc_prev, *loc_next; } image_desc_ent;
static image_desc_ent guest[3];
static id<MTLTexture> siblings[3];
static char g_image_heap_owner_key, g_rh_owner_key, g_pair_key, g_tex_meta_key;
static int g_ipool_rw_walk;
static _Atomic unsigned g_image_heap_n, g_image_heap_comp_n;
static _Atomic uint64_t g_ds_cc_rel_gen, g_col_cc_rel_gen;
os_unfair_lock g_smu = OS_UNFAIR_LOCK_INIT;
extern int family_shape(const tex_t *);
extern int mem_any(const uint8_t *, uint64_t);
extern alias_key tex_alias_key(const tex_t *);
static int fmt_depth(int f) { return f>=0x31 && f<=0x36; }
int nvn_flushed(const void *mem, uint64_t n) { return mem && n && (trial&8); }
static int fam_nocomp(void) { return trial&1; }
static void comp_fam_add(void *o, const void *pool, int64_t off, int fmt) { if (o && pool) note(off + fmt); }
static void comp_fam_del(void *o) { note(o != NULL); }
static void tex_zero_fill(id<MTLTexture> mt) { note(mt.width); note(mt.height); }
static id zp_take(id<MTLTexture> mt) { return trial&32 ? mt : nil; }
static void ua_upgrade(id a, id b) { note(a != b); }
static void tu_upgrade(id a, id b) { note(a != b); }
static void args_dirty_all(void) { note(131); }
static int fam_is_valid(id<MTLTexture> mt) { return mt.width != guest[1].t.d.width; }
static const image_desc_ent *find_head(const image_desc_loc *loc) {
    return loc->pool && loc->off == 0 ? guest : NULL;
}
#define nvn_hm_get(tab, key) find_head(key)
static void own_alias_at_locked(const void *pool, int64_t offset, void (^visit)(const alias_key *, id)) {
    assert(pool && offset==0);
    for (int j=0;j<3;j++) if (siblings[j]) {
        alias_key k=tex_alias_key(&guest[j].t);
        visit(&k,siblings[j]);
    }
}
int own_rename_locked(id src, id dst, uint64_t serial) {
    for (int i=0;i<3;i++) if (siblings[i]==src) siblings[i]=dst;
    note(serial); return 0;
}
void own_epoch(void) { note(132); }
static void enc_b_copy_texture(id enc, id src, NSUInteger sl, NSUInteger lv, MTLOrigin from,
         MTLSize size, id dst, NSUInteger dl, NSUInteger dv, MTLOrigin to) {
    (void)enc; (void)from; (void)to;
    assert(src != dst && sl == dl && lv == dv);
    note(lv); note(size.width); note(size.height); note(size.depth);
}
static id<MTLHeap> rh_heap(size_t n, MTLStorageMode storage, MTLCPUCacheMode cache, MTLHazardTrackingMode hazard, int *reused) {
    *reused=0;
    MTLHeapDescriptor *d=[MTLHeapDescriptor new];
    d.type=MTLHeapTypePlacement; d.size=n; d.storageMode=storage; d.cpuCacheMode=cache; d.hazardTrackingMode=hazard;
    return [g_dev newHeapWithDescriptor:d];
}
static MTLTextureDescriptor *tex_desc(const tex_t *t, int packaged) {
    assert(!packaged);
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:t->d.width height:t->d.height mipmapped:NO];
    d.mipmapLevelCount=t->d.levels; d.storageMode=MTLStorageModePrivate;
    d.usage=MTLTextureUsageRenderTarget|MTLTextureUsageShaderRead;
    return d;
}
@interface NvImageHeap : NSObject { @public id<MTLHeap> heap; _Atomic uint64_t valid_wh; uint8_t compressed; } @end
@implementation NvImageHeap @end
static NvImageHeap *fam_owner(id<MTLTexture> mt, uint64_t *wh) {
    if (wh) *wh=mt.width;
    return objc_getAssociatedObject(mt,&g_image_heap_owner_key);
}
int own_tex_end_locked(tex_t *t) { note(t->serial); return (int)(trial%3)-1; }
int own_alias_touch_serial_locked(uint64_t s, const alias_key *k, const uint8_t *twins) {
    note(s); note(k->d.format); note(twins[0]); return 0;
}
void image_desc_del_locked(uint64_t s) { note(s+1); }
void feo_surface_retire(const tex_t *t) { note(t->serial+2); }
void vtex_del(uint64_t s) { note(s+3); }
void serial_del(uint64_t s) { note(s+4); }
void movie_tex_retire(const tex_t *t) { note(t->serial+5); }
void treg_retire_serial(uint64_t s) { note(s+6); }
extern int mtl_tex_release(tex_t *);
static void fam_set_valid(NvImageHeap *o, uint64_t wh) { if (o) note(wh); }
static void rp_end_at(const char *fn, int line) { (void)fn; (void)line; note(111); }
#define rp_end() rp_end_at(__func__, __LINE__)
static void enc_close_blit(void) { note(112); }
static void tex_wf_note_tex(id t) { note(t ? 113 : 114); }
static void tex_wf_note_id(id t) { note(t ? 115 : 116); }
static id enc_r_begin(MTL4RenderPassDescriptor *d) {
    MTLRenderPassAttachmentDescriptor *a = d.colorAttachments[0];
    if (!a.texture) a = d.depthAttachment.texture ? d.depthAttachment : d.stencilAttachment;
    note(a.texture.pixelFormat); note(a.level); note(a.loadAction); note(a.storeAction);
    note(d.stencilAttachment.texture != nil); note(d.depthAttachment.texture != nil);
    return d;
}
static void enc_r_end(id d) { note(d != nil); }
static id blit(void) { return nil; }
static id<MTLBuffer> zero_buf(size_t row) { assert(row <= zero.length); return zero; }
static void enc_b_copy_buffer_texture(id enc, id b, size_t off, size_t row, size_t img,
        MTLSize size, id mt, NSUInteger slice, NSUInteger level, MTLOrigin origin) {
    (void)enc; (void)b; (void)mt; (void)slice; (void)off;
    note(level); note(row); note(img); note(size.width); note(size.height); note(origin.y);
}
static int pf_int_kind(MTLPixelFormat pf) { (void)pf; return 0; }
static size_t mtl_pf_block_bytes(MTLPixelFormat pf) { return mtl_pf_bytes(pf); }
static void pair_cmp_init(void) {}
static id<MTLCommandBuffer> cl_cb(void) { return [queue commandBuffer]; }
#include "resolver.h"
uint64_t trace_format(uint32_t format) {
    trace = tbuf_usage(format);
    const uint8_t *twins = srgb_twins(format);
    for (int j = 0; j < 5; j++) note(twins[j]);
    return trace;
}
int trace_device(void) { @autoreleasepool {
    g_dev = MTLCreateSystemDefaultDevice();
    if (!g_dev) return 0;
    queue = [g_dev newCommandQueue];
    backing = [g_dev newBufferWithLength:16384 options:MTLResourceStorageModeShared];
    zero = [g_dev newBufferWithLength:2048 options:MTLResourceStorageModeShared];
    NSString *src = [NSString stringWithContentsOfFile:@"engine/dm/gfx/msl/pair.metal" encoding:NSUTF8StringEncoding error:nil];
    id<MTLLibrary> lib = [g_dev newLibraryWithSource:src options:nil error:nil];
    g_pair_cmp_ps[0] = [g_dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"pair_cmp_f"] error:nil];
    assert(g_pair_cmp_ps[0] && queue && backing && zero);
    return 1;
} }
static void texture_result(id<MTLTexture> mt) {
    note(mt.width); note(mt.pixelFormat); note(mt.buffer == backing); note(mt.bufferOffset); note(mt.bufferBytesPerRow);
    note(mt.usage); note(mt.textureType); note(mt.mipmapLevelCount);
    NvSparseTbuf *s = objc_getAssociatedObject(mt, &g_tbuf_sparse_key);
    if (s) {
        note(s->stamp); note(s->seq); note(s->vgen); note(s->wseen); note(s->wphys_seen);
        note(s->wsh_seen); note(s->wown); note(s->wframe); note(s->mapped_end); note(s->sp_untracked);
        note(((uint8_t *)s->buf.contents)[0]);
    }
}
uint64_t trace_texture(unsigned seed, unsigned round) { @autoreleasepool {
    trial=seed; phase=0; mode=round%6; trace=round+1; g_cur_frame=round;
    offset=(seed>>9)%16384; mapped=1+(seed>>2)%2048;
    pool_t pool={0}; tex_t t={0}; t.serial=round+1; t.pool=&pool; t.mem=(void *)4096;
    int fmts[]={1,0x0a,0x0b,0x0c,0x25,0x19,0x99,0,0x29,0x16};
    t.d.format=fmts[(seed>>18)%10]; t.d.target=NVN_TEXTURE_TARGET_BUFFER; t.d.width=1+seed%2100;
    id<MTLTexture> mt=tex_buffer(&t);
    texture_result(mt);
    if (mt) {
        phase=1;
        if (seed&128) mode=(mode+1)%6;
        if (seed&256) mapped+=64;
        texture_result(sparse_buf_tex_refresh(&t,mt,mt));
    }
    for (int key=0;key<210;key++) note(atomic_load(&g_red_once[key]));
    t.d.target=NVN_TEXTURE_TARGET_2D; t.d.format=0x25;
    t.d.width=32+(seed%128); t.d.height=16+((seed>>16)%128); t.d.depth=1; t.d.levels=1+round%6;
    nvn_tex_layout(&t.d,&t.L);
    mapped=seed%(1+t.L.size);
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:t.d.width height:t.d.height mipmapped:NO];
    d.mipmapLevelCount=t.d.levels; d.storageMode=MTLStorageModePrivate;
    d.usage=MTLTextureUsageShaderRead | ((round&1)?MTLTextureUsageRenderTarget:0);
    NvPkg *pk=[NvPkg new]; pk->tex=[g_dev newTextureWithDescriptor:d]; assert(pk->tex);
    sparse_view(pk,&t); note(pk->vbase); note(pk->view.mipmapLevelCount);
    fam_clear_whole(pk->view ?: pk->tex);
    return trace;
} }
uint64_t trace_family(unsigned seed, unsigned index) { @autoreleasepool {
    trial=seed; trace=index;
    uint8_t data[4096] = {0};
    data[0]=seed&16;
    pool_t p={.mem=data, .size=sizeof data, .flags=1u<<(index%3)};
    for (unsigned i=0;i<3;i++) {
        tex_t *t=&guest[i].t;
        t->serial=1+index*3+i; t->pool=&p; t->mem=data;
        t->d=(nvn_texdesc){.target=1,.format=0x25,.flags=8,.width=48+(seed%17)+i*16,.height=32+index%23,
                           .depth=1,.levels=1+((seed>>(i+1))&1)};
        nvn_tex_layout(&t->d,&t->L);
        guest[i].loc_next=i<2?&guest[i+1]:NULL;
    }
    for (int i=0;i<3;i++) {
        tex_t *t=&guest[i].t;
        siblings[i]=image_texture(t,tex_desc(t,0));
        note(siblings[i].width); note(siblings[i].heap.size);
        note(siblings[i].heap == siblings[0].heap);
    }
    id<MTLTexture> migrated=fam_decompress(&guest[0].t,siblings[0],MTLTextureUsageShaderWrite);
    note(migrated.width); note(migrated.usage);
    for (int i=0;i<3;i++){
        note(siblings[i].heap==migrated.heap);
        note(siblings[i].allowGPUOptimizedContents);
        siblings[i]=nil;
        tex_t *t=&guest[i].t;
        if (i==0) t->d.format=0x31;
        if (i==2 && index%4==0) t->serial=0;
        note(mtl_tex_release(t)); note(g_ds_cc_rel_gen); note(g_col_cc_rel_gen);
    }
    return trace;
} }
uint64_t trace_pair(unsigned i) { @autoreleasepool {
    NSUInteger w=16+2*(i%13), h=8+2*((i/13)%11);
    MTLTextureDescriptor *a=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:w*2 height:h*2 mipmapped:NO];
    MTLTextureDescriptor *b=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:a.pixelFormat width:w height:h mipmapped:NO];
    b.textureType=MTLTextureType2DMultisample; b.sampleCount=4;
    a.storageMode=b.storageMode=MTLStorageModePrivate;
    a.usage=b.usage=MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget;
    a.allowGPUOptimizedContents=b.allowGPUOptimizedContents=!!(i&1);
    uint32_t bad=0;
    trace=i;
    int ok=pair_layout_ok(a,b,&bad);
    assert(bad != UINT32_MAX);
    note(ok); note(bad); note(g_pair_probes);
    note(pair_layout_ok(b,a,&bad)); note(bad); note(g_pair_probes);
    return trace;
} }
OBJC

for side in reference port; do
    stage="$work/$side/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    driver=metal_driver_pr23
    if [ "$side" = port ]; then
        driver=metal_driver
        set -- "$@" --cfg resolve_port
    fi
    for part in formats metal_ops "$driver"; do
        "$install" adapt "$part" "$work/$side"
    done
    # Keep the pin's alignment rule in both runners. The device and mapping
    # callbacks are identical. The port gets the actual final ARC bridges.
    sed -n '/^static NSUInteger tbuf_view_align(MTLPixelFormat pf) {/,/^}/p' "$nvn/nvn_mtl.m" > "$work/resolver.h"
    awk '
        /^static (int pair_layout_ok|void sparse_view|void fam_clear_whole|const uint8_t \*srgb_twins|MTLTextureUsage tbuf_usage|id<MTLTexture> (tex_buffer|sparse_buf_tex_refresh))\(.*\) \{/ { emit=1 }
        /^@interface NvSparseTbuf/ { emit=2 }
        /^static id<MTLTexture> (fam_decompress|image_texture)\(.*\) \{/ || /^int mtl_tex_release\(tex_t \*t\) \{/ { emit=1 }
        /^extern id<MTLTexture> feo_resolve_(image|migrate)\(/ {print}
        /^typedef struct .*feo_resolution_keys;/ {print}
        /^.*feo_resolve_(desc|is_texture|compressed|heap|init|nocomp|skip|is_valid|blit|dirty|remove)\(.*\) .*\{.*\}$/ {print}
        /^.*feo_resolve_(each|keys|new_family|head|copy|end_compression|upgrade|released)\(.*\) .*\{$/ {emit=1}
        /^typedef struct \{$/ { prior=NR }
        /^    uint64_t seq, vgen, stamp, wseen, wphys_seen, wsh_seen, wown, wframe, mapped_end;/ && NR == prior+1 { print "typedef struct {"; emit=3 }
        /^extern .* (feo_resolve_sparse_level|pair_layout_ok|tbuf_usage|fam_clear_whole|sparse_buf_tex_refresh|tex_buffer)\(/ || /^extern const uint8_t \*srgb_twins\(/ { print }
        /^.*feo_resolve_(device|pf_atomic|add|defer|red|cb|probe_note|family|valid|stop|close_blit|render_clear|written|zeros|clear_buffer)\(.*\) .*\{.*\}$/ {print}
        /^.*feo_resolve_(pipeline|zero_copy)\(.*\) \{$/ {emit=1}
        emit {print}
        emit==1 && /^}/ || emit==2 && /^static char g_tbuf_sparse_key;/ || emit==3 && /^NvSparseTbuf \*feo_resolve_read_stamp\(/ {if(emit==3)emit=1;else emit=0}
    ' "$stage/nvn_mtl.m" >> "$work/resolver.h"
    if [ "$side" = port ]; then echo '#define image_texture feo_resolve_image' >> "$work/resolver.h"; fi
    "$cc" -mcpu="$cpu" -O2 -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
        -I"$nvn" -I"$nvn/include" -I"$nvn/../tex" -c "$work/driver.m" -o "$work/driver.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg feo_host_msl \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation -lframework=Metal \
        native/checks/metal_m2_resolve.rs -o "$work/$side-test"
    "$work/$side-test" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal texture resolution matched the staged reference'
