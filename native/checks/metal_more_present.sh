#!/bin/sh
# Compare reference and Rust reset, memory-report and capture code on the
# same live ownership registry. --metal includes real textures and views.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-more-present.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
case ${1:-} in
    "") gpu=0 ;;
    --metal) gpu=1 ;;
    *) echo 'Usage: metal_more_present.sh [--metal]' >&2; exit 2 ;;
esac
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
nvn=engine/dm/gfx/nvn
src="$work/dm/gfx/nvn/nvn_mtl.m"
mkdir -p "$(dirname "$src")"
cp "$nvn/nvn_mtl.m" "$src"
for stage in formats metal_ops metal_driver_pr26; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$stage" "$work"
done
{
    cat <<'C'
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <assert.h>
#include <pthread.h>
#include "nvn_owner.h"
#include "nvn_hmap.h"
static os_unfair_lock g_rmu, g_res_mu, g_fc_lock, g_pbase_lock;
static pthread_mutex_t g_deferred_mu = PTHREAD_MUTEX_INITIALIZER;
static NSMutableArray *g_deferred;
static NSHashTable *g_res_objects, *g_tmp_res_objects;
static int g_ntreg;
static uint64_t frame;
char g_tex_meta_key;
@interface NvPkg : NSObject { @public id<MTLTexture> tex, spare; } @end
@implementation NvPkg @end
static NSMutableArray *retired;
void own_hook_drop(id o, int keep) { if (!keep) [retired addObject:o]; }
uint64_t own_hook_submission(void) { return frame; }
uint64_t own_hook_frame(void) { return frame; }
void own_hook_parts(id o, void (^visit)(id)) {
    if ([o isKindOfClass:NvPkg.class]) {
        NvPkg *p = o;
        if (p->tex) visit(p->tex);
        if (p->spare) visit(p->spare);
    }
}
static _Atomic uint64_t g_res_alloc_bytes;
static _Atomic int g_pre_warm_failed, g_present_cap_fps;
static int g_nrtmd, g_rtmd_flushing, g_ipool_rw_walk, g_pre_tool, g_dlss_no_native_out_mv;
static id g_ad_pd, g_gsb_st, g_fc_map, g_pre_out;
static nvn_hmap g_pbase_trimmed = {.klen=8};
static int *g_img_decomp_ids, g_img_decomp_cap;
typedef struct { unsigned char k[424]; } pso_key;
typedef struct { uint64_t bits; } sb_pair;
C
    sed -n '
        /^@interface NvDeferredRelease :/p
        /^@implementation NvDeferredRelease @end/p
        /^@interface NvTexMeta :/p
        /^@implementation NvTexMeta @end/p
        /^typedef struct { int ok, view_pkg;/,/} treg_t;/p
        /^static struct { void \*owner, \*tex; } g_ad\[/p
        /^static uint64_t g_ad_need,/p
        /^static uint64_t g_ad_pn,/p
        /^static uint64_t g_ad_seen_pass;/p
        /^enum { GP_MAX = /,/^static double g_gp_min_ms/p
        /^static struct { tex_t t; void \*tex; .*g_rtm\[/p
        /^enum { RTMD_MAX = /p
        /^typedef struct { tex_t t; .*} rtmd_ent;/p
        /^static rtmd_ent g_rtmd\[/p
        /^static uint64_t g_rtmd_env_lo/p
        /^#define PSO_PEND_MAX /p
        /^static struct { pso_key k; .*g_pp\[/p
        /^    uint64_t sgen, ver, ser\[9\]/,/^#define g_tso_sra /p
    ' "$src" | sed '/^    uint64_t sgen, ver, ser\[9\]/i\
typedef struct {
'
    cat <<'C'
static char message[512];
void dm_log(const char *fmt, ...) {
    va_list args; va_start(args,fmt); vsnprintf(message,sizeof message,fmt,args); va_end(args);
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
static treg_t entries[3], *g_treg = entries;
typedef struct { uint64_t data[256]; size_t count; } report;
static void put(report *r, uint64_t x) { assert(r->count < 256); r->data[r->count++] = x; }
void feo_m8_census_named(void *ctx, id o, unsigned kind, const void *key, uint64_t flags) {
    put(ctx, kind); put(ctx, (uintptr_t)(__bridge void *)o); put(ctx, (uintptr_t)key); put(ctx, flags);
}
void feo_m8_census_descriptor(void *ctx, int was_retired) { put(ctx, 10 + was_retired); }
void feo_m8_census_resident(void *ctx, id o, uint64_t n, int texture) {
    put(ctx, 20 + texture); put(ctx, (uintptr_t)(__bridge void *)o); put(ctx, n);
}
C
    sed -n '/^static int present_crop_rect(.* {$/,/^}/p' "$nvn/nvn_mtl.m" |
        sed 's/present_crop_rect/ref_crop/'
    sed -n '/^static uint64_t res_bytes(id/,/^}/p' "$nvn/nvn_mtl.m" | sed 's/^static //'
    sed -n '
        /^typedef struct .*} feo_m8_census_meta;$/,/^int feo_m8_census_gmem(/{ /^int feo_m8_census_gmem(/!p; }
        /^__attribute__.* id feo_capture_tex(/,/^}/p
        /^static void mtl_bump_teardown(void) {$/,/^}/p
    ' "$src" | sed -e 's/feo_m8_census_walk/ref_walk/' -e 's/feo_m8_census_meta_get/ref_meta/' \
        -e 's/feo_capture_tex/ref_tex/' -e 's/mtl_bump_teardown/ref_reset/'
    for name in CENSUS RESET; do
        sed -n "/^const $name: .*const struct {$/,/^\"#;/p" installer/src/metal_more_present.rs |
            sed '1s/.*const struct {$/const struct {/; $d'
    done
    cat <<'C'
extern void feo_m8_census_walk(void *);
extern int feo_m8_census_meta_get(id, feo_m8_census_meta *);
extern id feo_capture_tex(uint64_t) NS_RETURNS_RETAINED;
extern unsigned feo_capture_live(void);
extern int present_crop_rect(id, const int *, NSUInteger *);
static void compare_crop(id<MTLTexture> src, const int *crop) {
    NSUInteger a[4],b[4]; char expected[sizeof message];
    message[0] = 0; int ok = ref_crop(src,crop,a); strcpy(expected,message);
    message[0] = 0; assert(present_crop_rect(src,crop,b) == ok);
    assert(!strcmp(message,expected) && !memcmp(a,b,sizeof a));
}
static void compare(id<MTLTexture> texture, id<MTLTexture> view, id buffer) {
    compare_crop(texture,NULL);
    compare_crop(texture,(int[4]){1,2,3,4});
    compare_crop(texture,(int[4]){(int)frame-15,4,(int)frame,12});
    compare_crop(view,(int[4]){-1,0,1,1});
    NvPkg *pkg = [NvPkg new]; pkg->tex = view; pkg->spare = texture;
    id base = texture ?: [NSObject new];
    if (frame % 5) {
        NvTexMeta *m = [NvTexMeta new];
        m->mem = (uintptr_t)frame << 20; m->guest_bytes = frame * 4151;
        m->pool_flags = frame ^ 129; m->nvn_format = frame; m->kind = frame % 4;
        m->sparse_pool = frame % 2;
        objc_setAssociatedObject(base, &g_tex_meta_key, m, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    feo_m8_census_meta a = {0}, b = {0};
    assert(ref_meta(base,&a) == feo_m8_census_meta_get(base,&b));
    assert(a.mem == b.mem && a.bytes == b.bytes && a.format == b.format &&
           a.flags == b.flags && a.kind == b.kind && a.sparse == b.sparse);
    serial_put(frame, frame & 1 ? pkg : base);
    alias_key alias = {.pool = 42, .off = frame * 128};
    os_unfair_lock_lock(&g_smu);
    own_alias_put_locked(&alias, pkg, frame);
    assert(feo_capture_live() == own_stats_locked().live);
    os_unfair_lock_unlock(&g_smu);
    assert(feo_capture_tex(frame) == ref_tex(frame) && !feo_capture_tex(frame+1));
    NvDeferredRelease *d = [NvDeferredRelease new]; d->object = pkg;
    g_deferred = [NSMutableArray arrayWithObject:d];
    g_res_objects = [NSHashTable weakObjectsHashTable];
    g_tmp_res_objects = [NSHashTable weakObjectsHashTable];
    if (texture) [g_res_objects addObject:texture];
    if (buffer) [g_tmp_res_objects addObject:buffer];
    pool_t pool = {.flags=frame, .magic=frame%7 ? MAGIC('P','O','O','L') : 0};
    g_ntreg = 3;
    for (int i=0;i<3;i++) {
        treg_t *r = entries+i;
        *r = (treg_t){.ok = i != frame % 4, .retired = (frame+i)&1, .gone = (frame+i)%5==0};
        r->t.pool = i == 1 ? NULL : &pool; r->t.mem = i == 2 ? NULL : (void *)&entries[i];
        r->t.d.flags = (int)(frame * 0x845a17u);
        r->view = (__bridge void *)pkg; r->alt = (__bridge void *)view; r->im = (__bridge void *)texture;
        for(int j=0;j<5;j++) if (frame & (1u<<j)) r->palt[j] = r->alt;
    }
    report ref = {0}, rust = {0};
    ref_walk(&ref); feo_m8_census_walk(&rust);
    assert(ref.count && !memcmp(&ref,&rust,sizeof ref));
    if (texture) assert(rust.count > 32);
    os_unfair_lock_lock(&g_smu); own_alias_del_locked(&alias); os_unfair_lock_unlock(&g_smu);
    serial_del(frame); [retired removeAllObjects];
    g_deferred = nil; g_tmp_res_objects = g_res_objects = nil;
}
C
} >"$work/check.m"
cat >>"$work/check.m" <<'C'
static __weak id probe;
static void seed(void) {
    id marker = [NSObject new];
    probe = marker;
    g_res_alloc_bytes = frame; g_ipool_rw_walk = 1;
    memset(g_ad, 1, sizeof g_ad); g_ad_n = 31; g_ad_all = 0;
    for (int j=0;j<11;j++) *feo_more_reset.pass[j] = *feo_more_reset.previous[j] = frame+j;
    g_ad_pd = marker; g_ad_seen_pass = frame; memset(g_ad_seen, 2, sizeof g_ad_seen); g_ad_nseen = 2;
    int slot = frame % GP_SLOTS;
    g_gp_slots[slot].busy = 1; g_gp_slots[slot].heaps_used = 8;
    g_gp_slots[slot].heaps[frame%8] = marker;
    g_gp_slot = g_gp_last_slot = slot; g_gp_lab_cap = 1; g_gp_lab = malloc(sizeof(gp_lab));
    g_gp_n = g_gp_dropped = g_gp_state = g_gp_cur = frame;
    g_gp_e = &g_gp_lab; g_gp_f0 = g_gp_f1 = g_gp_every = frame;
    g_gp_frame = g_gp_skip_frame = g_gp_quiet = g_gp_reported = frame; g_gp_min_ms = 3.1;
    g_gsb_st = marker;
    g_nrtmd = frame; g_rtmd_flushing = 1; g_rtmd_env_lo = 5; g_rtmd_env_hi = 7;
    g_rtmd[frame-1].tex = (__bridge_retained void *)marker;
    g_nrtm = 1+frame%8; g_rtm[g_nrtm-1].tex = (__bridge_retained void *)marker;
    g_fc_map = marker;
    nvn_hm_put(&g_pbase_trimmed, &frame, (void *)1);
    typeof(*g_pp) *pending = g_pp + (frame * 37 % PSO_PEND_MAX);
    pending->ps = marker; pending->d = marker;
    pending->used = pending->done = pending->run = pending->demand = pending->taking = 1;
    pending->archived = frame; pending->off = pending->gen = pending->order = frame;
    g_img_decomp_cap = 10; g_img_decomp_ids = calloc(10, sizeof(int));
    memset(&g_dsr_ranges, (int)frame, sizeof g_dsr_ranges);
    g_dlss_no_native_out_mv = 1; g_present_cap_fps = 120;
    g_pre_tool = 1; g_pre_out = marker; g_pre_warm_failed = 1;
}
static int empty(const void *p, size_t n) {
    const unsigned char *bytes = p;
    for (size_t i=0;i<n;i++) if (bytes[i]) return 0;
    return 1;
}
static report reset(void (*fn)(void)) {
    @autoreleasepool { seed(); assert(probe); fn(); }
    assert(!probe);
    report out = {0};
#define STORE(x) put(&out,(uint64_t)(x))
#define EMPTY(x) STORE(empty(x,sizeof(x)))
    STORE(g_res_alloc_bytes); STORE(g_ipool_rw_walk); EMPTY(g_ad); STORE(g_ad_n); STORE(g_ad_all);
    for (int j=0;j<11;j++) { STORE(*feo_more_reset.pass[j]); STORE(*feo_more_reset.previous[j]); }
    STORE(g_ad_seen_pass); EMPTY(g_ad_seen); STORE(g_ad_nseen);
    for(int i=0;i<GP_SLOTS;i++) { STORE(g_gp_slots[i].heaps_used); STORE(g_gp_slots[i].busy); }
    STORE(g_gp_slot); STORE(g_gp_last_slot); STORE(g_gp_lab); STORE(g_gp_lab_cap);
    STORE(g_gp_n); STORE(g_gp_dropped); STORE(g_gp_state); STORE(g_gp_cur); STORE(g_gp_e);
    STORE(g_gp_f0); STORE(g_gp_f1); STORE(g_gp_every); STORE(g_gp_frame); STORE(g_gp_skip_frame);
    STORE((int)g_gp_min_ms); STORE(g_gp_quiet); STORE(g_gp_reported);
    EMPTY(g_rtmd); STORE(g_nrtmd); STORE(g_rtmd_flushing); STORE(g_rtmd_env_lo); STORE(g_rtmd_env_hi);
    EMPTY(g_rtm); STORE(g_nrtm); STORE(g_pbase_trimmed.n);
    typeof(*g_pp) *p = g_pp + (frame * 37 % PSO_PEND_MAX);
    STORE(p->used); STORE(p->done); STORE(p->run); STORE(p->demand); STORE(p->taking);
    STORE(p->archived); STORE(p->off); STORE(p->gen); STORE(p->order);
    STORE(g_img_decomp_ids); STORE(g_img_decomp_cap);
    STORE(g_tso_sgen); EMPTY(g_tso_ser); EMPTY(g_tso_mem); EMPTY(g_tso_sz);
    STORE(g_tso_n); STORE(g_tso_sa); STORE(g_tso_sra); STORE(g_dsr_ranges.ver);
    STORE(g_dlss_no_native_out_mv); STORE(g_present_cap_fps); STORE(g_pre_tool); STORE(g_pre_warm_failed);
    return out;
}
int main(int argc, char **argv) { @autoreleasepool {
    assert(argc==2);
    retired = [NSMutableArray new];
    int gpu = atoi(argv[1]);
    id<MTLDevice> dev = gpu ? MTLCreateSystemDefaultDevice() : nil;
    for (frame=1;frame<=256;frame++) @autoreleasepool {
        report baseline = reset(ref_reset), port = reset(mtl_bump_teardown);
        assert(!memcmp(&baseline,&port,sizeof port));
        id<MTLTexture> tex=nil, view=nil;
        id<MTLBuffer> buf=nil;
        if (gpu) {
            MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                width:16+frame height:16+frame%31 mipmapped:NO];
            tex = [dev newTextureWithDescriptor:td];
            view = [tex newTextureViewWithPixelFormat:td.pixelFormat];
            buf = [dev newBufferWithLength:256+frame options:MTLResourceStorageModeShared];
            assert(tex && view && buf);
        }
        compare(tex,view,buf);
    }
    printf("256 matched renderer resets, captures and memory census walks, 1024 crop checks%s\n",gpu?" with Metal textures and views":"");
    return 0;
} }
C
"${CC:-clang}" -mcpu="$cpu" -O2 -std=gnu11 -Wall -Werror -Wno-unused-function -fobjc-arc $san \
    -Iengine/dm/host -I"$nvn" -I"$nvn/include" -c "$work/check.m" -o "$work/check.o"
cat >"$work/check.rs" <<RS
#![no_main]
#[allow(dead_code)]
#[path="$PWD/native/layout.rs"] mod layout;
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/nvn_owner.rs"] mod nvn_owner;
#[path="$PWD/native/metal_late_hdr.rs"] mod metal_late_hdr;
#[path="$PWD/native/metal_more_present.rs"] mod metal_more_present;
RS
rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Coverflow-checks=yes -Dwarnings \
    -Clink-arg="$work/check.o" -lframework=Metal -lframework=Foundation "$work/check.rs" -o "$work/check"
MTL_DEBUG_LAYER=1 "$work/check" "$gpu"
