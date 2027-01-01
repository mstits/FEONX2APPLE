#!/bin/sh
# Reuse the pin comparisons with the Rust queue and sparse-alias entry points.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_snap.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver; do
    "$install" adapt "$part" "$work"
done
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# The same Foundation buffer and probe driver as metal_pack.sh, this time
# comparing through the full queue ABI, including waits and ARC releases.
sed -n '/^cat >.*bridge.m.*OBJC/,/^OBJC$/p' native/checks/metal_pack.sh | sed '1d;$d' > "$work/bridge.m"
sed -n '/^extract() {/,/^}/p' native/checks/metal_pack.sh > "$work/extract.sh"
. "$work/extract.sh"
for side in pin port; do
    if [ "$side" = pin ]; then
        extract "$nvn"
        main=native/checks/metal_pack.rs
    else
        extract "$stage"
        main="$work/port.rs"
        {
            echo "#[path=\"$PWD/native/metal_m1_snap.rs\"] mod metal_m1_snap;"
            sed -e '/^\/\/!/d' -e '/^#\[cfg(port)\]/d' -e "s|\.\./metal_pack.rs|$PWD/native/metal_pack.rs|" native/checks/metal_pack.rs
        } > "$main"
    fi
    "$cc" -fobjc-arc -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$nvn" -I"$nvn/include" -c "$work/bridge.m" -o "$work/bridge.o"
    rustc "$@" --edition 2024 -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -O \
        -Clink-arg="$work/bridge.o" -lobjc -lframework=Foundation "$main" -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/pin.out" "$work/port.out"
echo 'Rust Metal snapshot queues matched 256 synthetic lifetimes through allocation, pressure and teardown'

# Use the same generation, sparse map and teardown probes on the new path.
extract() {
    awk '
        /^extern _Atomic uint64_t g_nvn_vp_gen;/ {emit=1}
        /^static uint64_t g_ubd_deferred,/ {emit=0}
        /^(static |extern )int ubd_lazy\(void\)/ {emit=1;next}
        /^static uint64_t ubd_shadow_\(|^extern uint64_t ubd_shadow\(/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/dirty.h"
}
sed -n '/^    g_ubd_has_copy = g_ubd_pf_n = /,/^    g_vbuf_ubd_sgen = 0; g_ubd_phys_alias_only = 0;/p' \
    "$nvn/nvn_teardown.inc" > "$work/reset.h"
extract "$nvn"
"$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -fobjc-arc -I"$work" native/checks/metal_dirty.m -o "$work/reference"
extract "$stage"
"$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -fobjc-arc -I"$work" native/checks/metal_dirty.m -DFEO_HOST -c -o "$work/dirty.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/dirty.o" -lobjc - -o "$work/dirty" <<RS
#![no_main]
#[path="$PWD/native/metal_dirty.rs"] mod metal_dirty;
#[path="$PWD/native/metal_m1_snap.rs"] mod metal_m1_snap;
RS
"$work/reference" > "$work/reference.out"
"$work/dirty" > "$work/dirty.out"
cmp "$work/reference.out" "$work/dirty.out"
echo 'Rust Metal sparse aliases matched 256 synthetic sessions, overflow and generation changes'

# Drive full commits from Rust. The bridge binds the same immutable batch
# into the pin's individual globals and the adapted host's descriptors.
cat > "$work/replay.m" <<'OBJC'
#import <Foundation/Foundation.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdatomic.h>
#include <limits.h>
#include <stddef.h>
#include <os/lock.h>
#include <sys/param.h>
@protocol MTLBuffer
@property void *contents;
@end
static _Atomic uint64_t g_done, g_fence;
static unsigned flags;
static uint64_t ubwp_watermark(void) { return g_done > 1 ? g_done - 1 : 0; }
static int mtl_ub_snap_mode(void) { return flags & 1 ? 2 : 0; }
static int mtl_b2t_snap_on(void) { return flags & 2; }
static int mtl_sb_snap_on(void) { return flags & 4; }
int nvn_sparse_alias(uint64_t lo, uint64_t hi) { return lo < hi && (lo & 7) == 3; }
#include "replay.h"
@protocol MTL4ComputeCommandEncoder
@end
static uint64_t g_sub_serial, notes, dirtied;
static uint32_t g_gp_copies;
static int g_blit_alias;
static void trst_note_write(uint64_t lo, uint64_t len, int advance) { notes += lo + len + advance; }
static void args_dirty_all(void) { ++dirtied; }
int nvn_sparse_backing_address_hits(uint64_t lo, uint64_t len, int (*hits)(uint64_t, uint64_t)) {
    return hits(lo ^ 0x40000, len) || hits(lo >> 1, len);
}
static id<MTL4ComputeCommandEncoder> blit_raw(void) { g_blit_alias = 0; return (id)0; }
static void blit_barrier(void);
#include "blit.h"

// ARC objects are dropped immediately after submission. Queued copies must
// keep them alive until an explicit pass flush releases both references.
#include "nvn_obj.h"
#include "copy_types.h"
#define MLOG(...) dm_log(__VA_ARGS__)
#define MDIE(...) abort()
static uint64_t live, encoded, sequence, pool_epoch, g_cbgen;
static int g_nvs, g_vis_cur, g_ndraw_copy, addresses;
static vis_slot slots[7], *g_vs = slots;
static id g_cb, g_blit;
static unsigned control;
@interface TrackedBuffer : NSObject <MTLBuffer>
@end
@implementation TrackedBuffer
@synthesize contents;
- (void)dealloc { --live; }
@end
static TrackedBuffer *held[2];
void dm_log(const char *fmt, ...) { (void)fmt; }
void nvn_vpool_note(uint64_t addr, char *out, size_t len) { abort(); }
static void *realloc_or_die(void *p, size_t bytes, const char *why) {
    void *out = realloc(p, bytes); assert(out); return out;
}
static void post(post_op o) { assert(g_npost < 2048); g_post[g_npost++] = o; }
static void pend_backing(uint64_t dst, uint64_t n) { sequence += dst ^ n; }
int nvn_shadow_arm(uint64_t a, uint64_t n) { return (a & 3) != 0; }
int nvn_sparse_pool(const void *p) { return control & 16; }
int nvn_sparse_backing_hits(const void *p, uint64_t a, uint64_t n, int (*test)(uint64_t, uint64_t)) {
    return nvn_sparse_backing_address_hits(a, n, test);
}
void nvn_buffer_write_ranges(uint64_t dst, uint64_t n, void (*note)(uint64_t, uint64_t)) {
    note(dst,n);
    if (control & 32) note(dst ^ 0x40000,n);
}
static void enc_b_copy_buffer(id e, id<MTLBuffer> from, uint64_t so, id<MTLBuffer> to, uint64_t dof, uint64_t n) {
    encoded = (encoded * 31 + (uintptr_t)from.contents + so) ^ ((uintptr_t)to.contents + dof + n);
}
static void enc_b_end(id e) { encoded += 9; }
enum { SUB_HAZ_STORAGE = 3 };
static void sub_haz_span(uint64_t a, uint64_t n, unsigned mask) { sequence = sequence * 31 + a + n + mask; }
static int enc_open(void) { return control & 1; }
static int draw_copy_defer(uint64_t src, uint64_t dst, uint64_t n) { return (control & 2) && g_ndraw_copy < 32; }
static int sub_copy_defer_ub(uint64_t src, uint64_t dst, uint64_t n) { return control & 4; }
static void rc_copy(uint64_t src, uint64_t dst, uint64_t n) { sequence ^= src + dst + n; }
static int pend_add(uint64_t dst, uint64_t n, int kind) { sequence += dst + n + kind; return 0; }
static uint64_t pool_gen_cur(void) { return pool_epoch; }
int mtl_addr(uint64_t addr, uint64_t n, void **out, uint64_t *off) {
    TrackedBuffer *b = [TrackedBuffer new];
    ++live; b.contents = (void *)(addr & ~4095ull);
    held[addresses++] = b; *out = (__bridge void *)b; *off = addr & 4095;
    if (control & 8) ++pool_epoch;
    return 1;
}
#include "transfer.h"
void transfer(unsigned mode, uint64_t src, uint64_t dst, uint64_t n, uint64_t *out) {
    static post_op records[2048];
    g_post = records; g_cb = [NSObject class]; control = mode;
    @autoreleasepool {
        addresses = 0;
        if (mode & 64) draw_copy_flush();
        else sub_copy(src, dst, n, mode & 128);
        held[0] = held[1] = nil;
    }
    assert(live == 2u * g_ndraw_copy);
    for (int i = 0; i < 4; ++i) post_shadow_wb(src + 17 * i, n / (i + 1));
    g_nvs = mode % 8;
    for (int i = 0; i < g_nvs; ++i) slots[i] = (vis_slot){(void *)(src + i), (uint32_t)(dst + i)};
    vis_post(mode, dst);
    assert(!g_nvs && g_vis_cur == -1);
    post_shadow_coalesce();
    uint64_t h = 0;
    for (size_t i = 0; i < g_npost; ++i) {
        const post_op *op = records + i;
        h = (h * 31 + op->kind + op->mode + op->addr + op->type) ^ op->copy_end;
        if (op->v) h ^= (uintptr_t)op->vis;
        else if (op->vis) {
            vis_list *list = op->vis;
            for (int j = 0; j < list->n; ++j) h = h * 31 + (uintptr_t)list->s[j].buf + list->s[j].slot;
            free(list);
        }
    }
    tex_t t = {.mem = (void *)dst, .L.size = n};
    out[0] = h; out[1] = encoded; out[2] = sequence; out[3] = live;
    out[4] = g_mdx_epoch; out[5] = g_wr_epoch; out[6] = g_b2b_n; out[7] = b2b_texture_dep(&t);
    g_npost = 0;
    if (mode & 256) { ++g_cbgen; g_b2b_n = 0; }
}
static void blit_barrier(void) {
    ++g_blit_barriers;
    g_bw_n = g_br_n = g_dw_n = g_dr_n = g_blit_ops = 0;
}
void copy_step(unsigned kind, uint64_t lo, uint64_t hi, uint64_t dst, uint64_t end, uint64_t *out) {
    switch (kind) {
    case 0: drw_drained(); break;
    case 1: ++g_sub_serial; break;
    case 2: ++g_wr_epoch; break;
    case 3: drw_note(lo, hi - lo); break;
    case 4: blit(); break;
    case 5:
        if (g_dw_n == DW_MAX || g_dr_n == DW_MAX) blit_barrier();
        g_dw_lo[g_dw_n] = lo; g_dw_hi[g_dw_n++] = hi;
        g_dr_lo[g_dr_n] = dst; g_dr_hi[g_dr_n++] = end;
        ++g_blit_ops;
        break;
    default: blit_buf(lo, hi, dst, end);
    }
    out[0] = g_blit_barriers; out[1] = g_gp_copies; out[2] = g_blit_ops;
    out[3] = g_wr_epoch; out[4] = g_wr_tracked; out[5] = notes ^ dirtied;
    out[6] = (uint64_t)g_ndrw << 32 | g_drain_gen;
    out[7] = drw_valid() | drw_hits(lo, hi - lo) << 1 | drw_hits_backing(dst, end - dst) << 2 |
        br_hit(dst, end) << 3 | bw_hit(lo, hi) << 4 | g_blit_alias << 5 | g_drw_over << 6;
}
typedef struct {
    uint64_t lo[64], hi[64];
    uint8_t kind[64];
    uint32_t indices[64];
    upd_ent updates[64];
    sbw_ent pages[32];
    uint32_t list[32];
    gwi_ent wide[4];
    uint64_t reports[4100];
} batch;
void submit(batch *b, int n, int reports, unsigned mode, uint64_t fence, uint64_t done) {
    g_done = done; flags = mode;
    g_pend_lo = b->lo; g_pend_hi = b->hi; g_pend_kind = b->kind;
    g_pend_upd = b->indices; g_upd = b->updates; g_npend = n; g_pend_over = mode & 8;
    g_sbw_over = mode & 16; g_sbwp = b->pages; g_sbw_list = b->list; g_nsbw = 32;
    g_sbw_w = (gwi_set){b->wide, n % 5, 4, 1};
    g_nhw_sub = 0;
    for (int i = 0; i < reports; ++i) hw_note(b->reports[i]);
    g_fence = fence;
    gw_commit(fence);
}
void query(uint64_t lo, uint64_t hi, uint64_t since, uint64_t *values) {
    values[0] = gw_live(lo, hi) | gw_live_exact(lo, hi) << 1 | hw_sub_hits(lo, hi) << 2 |
        hw_live(lo, hi) << 3 | ubwp_since(lo, hi, since) << 4 | ubwp_since_exact(lo, hi, since) << 5;
    values[1] = gw_fence_since(lo, hi, since);
    values[2] = g_hw_overflow_fence; values[3] = g_hw_virtual_fence;
    values[4] = g_nhwr; values[5] = g_gw_evict_fence;
}
void finish(void) {
    free(g_gwi_tmp); free(g_gww.v); free(g_ubwp_wide.v); free(g_gw_span);
    free(g_hw_sub); free(g_ubwp); free(g_um);
}
OBJC
for side in pin port; do
    if [ "$side" = pin ]; then
        root=$nvn
        cfg=pin
    else
        root=$stage
        cfg=port
    fi
    awk '
        /^enum { PEND_HB_BITS/ { emit=1 }
        /^static int pend_grow\(/ { emit=0 }
        /^typedef struct .*lo, hi, fence; } gwi_ent;/ { emit=1 }
        /^static int sbw_grow\(|^extern int (feo_)?sbw_slot\(/ {emit=0}
        /^enum { SBW_GPU/ && !emit {print}
        /^static uint64_t \*g_hw_sub;|^static uint64_t g_hw_sub_lo,/ {print}
        /^enum { GW_BITS/ {emit=1}
        /^\/\/ ---------- Submit-time uniform snapshots/ {emit=0}
        /^\/\/ For submit-time uniform copies/ {emit=1}
        /^static int um_hits\(|^extern int feo_hz_since\(/ {exit}
        emit {print}
    ' "$root/nvn_mtl.m" > "$work/replay.h"
    awk '
        /^enum \{ BW_MAX/ {emit=1}
        /^uint64_t mtl_blit_splits/ {emit=0}
        /^uint64_t mtl_blit_barriers/ {emit=1}
        /^static void post\(post_op o\);/ {exit}
        emit {print}
    ' "$root/nvn_mtl.m" > "$work/blit.h"
    awk '
        /^typedef struct .*} (post_op|vis_slot|vis_list);/ {print}
        /^static post_op \*g_post;/ {emit=1}
        /^static void sub_cut_\(/ {exit}
        emit {print}
    ' "$root/nvn_mtl.m" > "$work/copy_types.h"
    awk '
        /^static void post\(post_op o\);/ {emit=1}
        /^static void b2b_before_texture_upload\(/ {emit=0}
        /^\/\/ Geometry uploads in an open pass/ {emit=1}
        /^static int g_nlc;/ {emit=0}
        /^static inline void sub_haz_tex\(/ {done=1}
        done && /^}/ {emit=1; done=0; next}
        /^\/\/ Inline uniform update \(UpdateUniformBuffer\)/ {exit}
        emit {print}
    ' "$root/nvn_mtl.m" > "$work/transfer.h"
    "$cc" -mcpu="$cpu" -O2 -fobjc-arc -Wall -Wextra -Werror -Wno-unused-function \
        -Wno-unused-variable -Wno-unused-parameter -I"$nvn" -I"$nvn/include" -c "$work/replay.m" -o "$work/replay.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" --cfg "$cfg" \
        -Clink-arg="$work/replay.o" -lobjc -lframework=Foundation native/checks/metal_m1_snap.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/pin.out" "$work/port.out"
echo 'Rust Metal writes matched 512 submissions, 131072 fence and report probes, 256 copy sessions and 40960 ARC transfer steps'
