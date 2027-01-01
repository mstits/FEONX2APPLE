#!/bin/sh
# Exercise the pinned registry against its staged Rust replacement. Only
# synthetic descriptors and NSObject stand-ins, no Metal device or runtime.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_registry.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
extract() {
    awk '
        /^typedef struct \{ int ok, view_pkg;/ { emit=1 }
        /^static int border_need\(/ { emit=0 }
        /^static void treg_unlink\(/ { emit=1 }
        /^static void pool_snap_res_check\(void\);/ { emit=0 }
        /^static void treg_drop_transient_all\(int force\) \{/ { emit=1 }
        /^\/\/ Texture views by the Metal texture/ { emit=0 }
        /^typedef struct .* imshape_key;/ { emit=1 }
        /^\/\/ Which texture IDs shaders read through a pool/ { emit=0 }
        /^static int tex_reg_target_of\(/ { emit=1 }
        /^\/\/ Handles of deferred binds/ { exit }
        /^static (int|void) (reg_tex_locked|ser_sync|treg_retire_serial|treg_sampled_pkg_add|treg_sampled_pkg_del|treg_sampled_pkg_notes|treg_sparse_notes|treg_ghost_touch_sub|treg_finish_submission|treg_drop_serial_views)\(/ { sub(/^static /,"") }
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/registry.h"
    sed '/^static uint64_t g_fbc_gen/,$d; /^static _Atomic uint64_t g_fbc_gen/,$d' "$work/registry.h" > "$work/types.h"
    sed -n '/^static _Atomic uint64_t g_fbc_gen/,$p' "$work/registry.h" > "$work/body.h"
}
cat > "$work/objects.m" <<'M'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <unistd.h>
#include "nvn_obj.h"
#include "nvn_hmap.h"
#include "nvn_border.h"
#include "nvn_dirty.h"
#define MDIE(...) abort()
#define MLOG(...) ((void)0)
static void *realloc_or_die(void *p, size_t n, const char *name) {
    void *q=realloc(p,n); if (!q) abort(); return q;
}
enum { PRUN_N=1024, SER_LOG=32768, OWN_NOTE_GHOST_EVICT=1 };
static os_unfair_lock g_rmu=OS_UNFAIR_LOCK_INIT, g_treg_ser_lk=OS_UNFAIR_LOCK_INIT;
_Atomic uint64_t g_ser_gen=1, g_prun_gen, g_cur_frame, g_sub_open, g_fence;
uint64_t g_sub_serial, trace;
static void record(uint64_t word) { trace = (trace ^ word) * 1000003; }
void own_note(uint64_t serial) { record(serial); }
int own_tex_live(uint64_t serial) { return serial%3!=0; }
int own_ghost_any(void) { return 1; }
void own_ghost_touch_batch(const uint64_t *s,size_t n) { record(n); for(size_t i=0;i<n;i++) record(s[i]); }
int own_note_info_at(uint64_t g,uint64_t *s,uint8_t *f) {
    *s=g%157; *f=g&1; return g%163!=0;
}
static void reg_bump(int id,int sampler) { record(2*id+sampler+811); }
static void pool_seen_clear(int id) { record(128+id); }
static void pool_seen_retype(int id) { record(256+id); }
static void bcp_idx(int id,const tex_t *t,int add) { record(id*17+t->serial*11+add); }
static void ua_reg_idx(int id,const tex_t *t,int add) { record(id*3+t->serial*7+add); }
static int alias_shared(const tex_t *t) { return t->serial%5==0; }
static int image_shape(const tex_t *t) { return t->serial%3!=2; }
static int fmt_compressed(int f) { return f==3; }
static int fmt_depth(int f) { return f==4; }
static void vc_drop_pool(const void *p) { record((uintptr_t)p); }
static void tb2_gone_drop_bufs(const void *const *p,int n) { record(n); }
static char g_tbuf_sparse_key;
@interface MockTexture : NSObject
@end
@implementation MockTexture
-(id)parentTexture { return nil; }
@end
@interface NvSparseTbuf : NSObject { @public int sp_untracked; uint64_t mapped_end,stamp; }
@end
@interface NvSparse : NSObject { @public int gpu; uint64_t stamp; }
@end
@interface NvPkg : NSObject { @public id ps; int sp_untracked,sparse;
    const void *pool; uint64_t mem,size,vgen,stamp,wseen,vseen; }
@end
@implementation NvSparseTbuf
@end
@implementation NvSparse
@end
@implementation NvPkg
@end
static MockTexture *mock;
const void *own_peek_ref(uint64_t serial) { return serial%4 ? NULL : (__bridge const void *)mock; }
int nvn_sparse_pool(const void *pool) { return (uintptr_t)pool%4==2; }
int nvn_sparse_notes(uint64_t *,uint64_t (*)[2],int);
int nvn_sparse_shadow_notes(uint64_t *,uint64_t (*)[2],int);
uint64_t nvn_sparse_gen(void), nvn_sparse_shadow_gen(void);
int prun_notes_take(uint64_t *,uint64_t (*)[2],const void **,int *,int);
int sp_dedup_blks(const uintptr_t *,int,uint64_t *);
static int sp_pidx_has_any(NvSparse *ps,const uint64_t *p,int n) { return 0; }
static int nvn_sparse_since(const void *pool,uint64_t a,uint64_t n,uint64_t gen,uint64_t stamp) { return 0; }
static int sp_cmp(const void *a,const void *b) {
    uint64_t x=*(const uint64_t *)a,y=*(const uint64_t *)b; return (x>y)-(x<y);
}
#define defer_obj_at(obj,res,fence) record(fence)
#define defer_objs_at(obj,n,res,fence) record((n)*11+(fence))
#define CFRelease(p) record((uintptr_t)(p))
M
# Split at the record definition so fixture callbacks have the exact type.
cat >> "$work/objects.m" <<'M'
#include "types.h"
extern void treg_sampled_pkg_del(int);
static void treg_drop_stand(treg_t *r) { r->stand_no=0; }
static void treg_drop_views(treg_t *r) {
    if (r->sampled_pkg) treg_sampled_pkg_del((int)(r-g_treg));
    record(r->t.serial*13); r->view=NULL; r->view_ser=0;
}
#include "body.h"
int fixture_texture(int id,uint64_t serial,uintptr_t pool,uintptr_t mem,size_t bytes,
                    int target,int flags,int view) {
    tex_t t={0}; t.d.target=target; t.d.flags=flags; t.d.format=serial%7;
    t.L.size=bytes; t.mem=(void *)mem; t.off=serial%11; t.pool=(pool_t *)pool; t.serial=serial;
    view_t v={0}; v.set_target=1; v.target=view;
    return reg_tex_locked(id,&t,view<0 ? NULL : &v);
}
void fixture_sample(int id,int span,int transient,int stale) {
    if (!mock) mock=[MockTexture new];
    treg_t *r=&g_treg[id];
    r->view=(__bridge void *)mock; r->view_pkg=1; r->view_span=span?(void *)1:NULL;
    r->view_stamp=id; r->view_ser=33; r->stand_no=STAND_WAIT;
    if (transient) {
        r->retired=1; r->transient_sub=(id&1)?g_sub_serial:0;
        r->used_sub=g_retired_used_sub=g_sub_serial;
        g_treg_sub_transient_any=1;
        if (!r->in_transient) {
            if (g_ntreg_transient==g_treg_transient_cap) {
                g_treg_transient_cap+=128;
                g_treg_transient=realloc(g_treg_transient,g_treg_transient_cap*sizeof(int));
            }
            g_treg_transient[g_ntreg_transient++]=id; r->in_transient=1;
        }
    }
    treg_sampled_pkg_add(id);
    if (stale) r->view_pkg=0;
}
void fixture_finalize(uintptr_t pool) {
    treg_finalize_pool((void *)pool, ^(const uint64_t *s,size_t n) {
        record(n); for(size_t i=0;i<n;i++) record(s[i]);
    });
}
void fixture_sampler(int id,unsigned mask) {
    void **views[]={g_sview,g_sview_w,g_sview_g,g_sview_wg,g_sview_u,g_sview_wu};
    uint64_t *ids[]={g_srid,g_srid_w,g_srid_g,g_srid_wg,g_srid_u,g_srid_wu};
    for(unsigned i=0;i<6;i++) if (mask>>i&1) {
        ids[i][id]=17*id+i+1; views[i][id]=(void *)(uintptr_t)ids[i][id];
    }
}
uint64_t fixture_digest(void) {
    record(g_sampled_pkg_n); record(g_sampled_pkg_nospan_n); record(g_sampled_pkg_large_n);
    record(g_sampled_pkg_live); record(g_sampled_pkg_nospan_live); record(g_sampled_pkg_cells.n);
    record(g_treg_serial.n); record(g_treg_pool.n); record(g_imshape_treg.n);
    record(g_sp_notes_over); record(g_sp_notes_sw); record(g_ntreg_sp); record(g_treg_trans_gen);
    record(g_ntreg_transient); record(g_ser_synced); record(g_treg_ep); record(g_fbc_gen);
    record(g_border_any); record(g_has_rect_tex); record(g_ntreg); record(g_nsreg);
    for(size_t i=0;i<g_sampled_pkg_n;i++) record(g_sampled_pkg_ids[i]);
    for(int i=0;i<g_ntreg_occ;i++) record(g_treg_occ[i]);
    for(int i=0;i<g_nsreg_occ;i++) record(g_sreg_occ[i]);
    for(int i=0;i<g_ntreg;i++) {
        treg_t *r=g_treg+i;
        if (!r->ok) continue;
        record(i); record(r->retired); record(r->gone); record(r->evicted); record(r->sp);
        record(r->sampled_pkg); record(r->sampled_pkg_pos); record(r->sampled_pkg_aux_pos);
        record(r->sampled_pkg_lo); record(r->sampled_pkg_hi); record(r->view_ser);
        record(r->stand_no); record(r->transient_sub); record(r->in_transient);
        record(r->pool_prev); record(r->pool_next); record(r->prev); record(r->next);
        record(tid_ser(i)); record(tid_loc(i));
    }
    for(int i=0;i<g_nsreg;i++) {
        record(g_sreg_ok[i]); record(g_srid[i]); record(g_srid_w[i]); record(g_srid_g[i]);
        record(g_srid_wg[i]); record(g_srid_u[i]); record(g_srid_wu[i]);
        if (g_sreg_ok[i]) record(nvn_hm_hash(&g_sreg[i],sizeof(samp_par)));
    }
    return trace;
}
M
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -I"$nvn" -I"$nvn/include" -Wno-unused-variable -Wno-unused-parameter -c "$work/objects.m" -o "$work/objects.o" $san "$@"
}
build() {
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/objects.o" -lframework=Foundation -lobjc native/checks/metal_registry.rs
}
extract "$nvn"
compile
# Clang and nightly Rust use different versions of the sanitizer runtime.
if [ -n "$san" ]; then
    runtime=$("$cc" -print-resource-dir)/lib/darwin
    build -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime" -o "$work/reference"
else
    build -o "$work/reference"
fi
san=
extract "$stage"
compile -DFEO_PORT
nm -uj "$work/objects.o" > "$work/imports"
for fn in feo_treg_unreg_range feo_treg_finalize_locked reg_tex_locked treg_sampled_pkg_del treg_sampled_pkg_add; do
    grep -qx "_$fn" "$work/imports"
done
build "$@" --cfg feo_port -o "$work/port"
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Descriptor registrations, sparse and sampled notes, retirement and sampler fences matched 256 synthetic lifecycles'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$side"
    done
fi
