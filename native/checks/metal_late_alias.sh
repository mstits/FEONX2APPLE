#!/bin/sh
# Drive the pinned CPU paths and installed bridges with the same Rust trace.
# Neither side creates Metal objects. All storage addresses are synthetic.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_late_alias.XXXXXXXX")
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

extract() {
    awk '
        /^static int fmt_depth\(|^static int nvn_fmt_bc\(/ {print "#ifdef PIN"; print; print "#endif"}
        /^static _Atomic uint64_t g_bcp_pair_gen;/ {print}
        /^\/\/ A texture.s side of a pair:/ {emit = 1}
        /^\/\/ The host texture a side already has/ {emit = 0}
        /^static char g_ua_stamp_key;/ {emit = 1; next}
        /^static void ua_upgrade\(.*\{/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/alias.h"
    awk '
        /^static void bcp_img_seen_scan\(void\) \{/ {found = 1}
        found && /^    tex_t hits\[16\];/ {emit = 1}
        emit && /^    for \(int i = 0; i < nh;/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/seen.h"
    # Extract the writer publication after resolving the parent texture. Skip
    # only the ARC stamp on that texture, which is outside the CPU index.
    awk '
        /^static void ua_note_write_ex\(/ {found = 1}
        found && /^    id<MTLTexture> mt = mt0;/ {emit = 1; next}
        emit && /^}/ {exit}
        emit && /NvUaStamp|if \(st\) \{ st->mem/ {next}
        emit {sub(/\(__bridge void \*\)/, ""); print}
    ' "$1/nvn_mtl.m" > "$work/write.h"
    awk '
        /^static void ua_prepare_bindless\(/ {found = 1}
        found && /^        (if \(in_draw && ua_active_rt_mem|int cids\[32\])/ {emit = 1}
        emit && /^        int keep = 0;/ {exit}
        emit {print}
    ' "$1/nvn_mtl.m" > "$work/candidates.h"
    awk '
        /^typedef struct \{ MTLOrigin fo,/ {emit = 1}
        emit && /^\/\/ The copy in the replay/ {exit}
        emit {gsub(/id<MTLTexture>/, "Mock"); print}
    ' "$1/nvn_mtl.m" > "$work/geometry.h"
    awk '
        /^extern int feo_ua_source\(|^static void ua_before_read\(.*\) \{/ {emit = 1}
        emit && /^static void ua_note_write_ex\(/ {exit}
        emit {gsub(/id<MTLTexture>/, "void *"); print}
    ' "$1/nvn_mtl.m" > "$work/source.h"
}
sed -n '/os_unfair_lock_lock(&g_bcp_lk)/,/os_unfair_lock_unlock(&g_bcp_lk)/p
        /os_unfair_lock_lock(&g_ua_reg_lk)/,/g_ua_drop_n = 0;/p' "$nvn/nvn_teardown.inc" > "$work/reset.h"
cat > "$work/fixture.c" <<'C'
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/param.h>
#include <stdlib.h>
#ifdef PIN
#define STEP pin_alias
#define GEOM pin_geometry
#define g_nvn_fmt_lut pin_fmt_lut
#define nvn_tex_layout pin_layout
#define nvn_tex_data_size pin_size
#define nvn_tex_level_offset pin_offset
#define nvn_tex_level_gobs pin_gobs
#define nvn_tex_sparse_tiles pin_sparse
#define nvn_tex_level_tiles pin_tiles
#define nvn_tbuf_rows pin_rows
#define nvn_tex_storage_class pin_storage
#include "nvn_tex.c"
#define MDIE(...) abort()
static void *realloc_or_die(void *p, size_t size, const char *label) {
    (void)label;
    void *q = realloc(p, size);
    if (!q) abort();
    return q;
}
#else
#define STEP port_alias
#define GEOM port_geometry
#endif
#include "nvn_obj.h"
#include "nvn_hmap.h"
#include "../tex/nvn_deswizzle.h"
static int bcp_on(void) { return 1; }
#include "alias.h"
enum { POOL_SEEN_WORDS = 4096 };
static _Atomic uint32_t seen[POOL_SEEN_WORDS];

static void publish(const tex_t *t, int id) {
    ua_drain_drops();
    int bpp = ua_kind(t);
    if (!bpp) return;
    uint64_t g_sub_serial = t->serial + 1, bar = id & 4 ? UINT64_MAX : t->serial;
    int is_clear = id & 1, zero_clear = id & 2;
    void *mt = t->mem;
    #include "write.h"
#ifndef PIN
    if (gen != g_ua_gen) abort();
#endif
}
static int ua_active_rt_mem(const void *mem) { return mem != NULL; }
static int candidates(const ua_entry *w, int in_draw, uint8_t bmask, uint64_t g_fb_bar,
                      uint64_t g_sub_serial, uint64_t *out) {
    const void *g_ua_bdirty[1];
    unsigned g_nua_bdirty = 0;
    for (int once = 1; once; once = 0) {
        #include "candidates.h"
        for (int i = 0; i < ncids; i++) out[i] = cids[i];
        return ncids;
    }
    if (g_nua_bdirty != 1 || g_ua_bdirty[0] != w->mem) abort();
    return -1;
}
static uint64_t sources[2];
static void *tex_mtl_replay(const tex_t *t) { return t->mem; }
static void ua_sync_tex(const tex_t *t, void *mt, const ua_entry *w, int reason) {
    if (t->mem != mt || mt != w->mem || reason < 0 || reason > 1) abort();
    sources[reason] = w->gen;
}
#include "source.h"

// Expose the same pixel class and byte counts to both geometry functions.
typedef size_t NSUInteger;
typedef int MTLPixelFormat;
typedef struct { size_t width, height, mipmapLevelCount; int pixelFormat; } Mock;
typedef struct { size_t x,y,z; } MTLOrigin;
typedef struct { size_t width,height,depth; } MTLSize;
#define MTLOriginMake(a,b,c) ((MTLOrigin){a,b,c})
#define MTLSizeMake(a,b,c) ((MTLSize){a,b,c})
static int mtl_fmt_block(int pf) { return pf >= 100 && pf < 200; }
static int mtl_fmt_depth(int pf) { return pf == 254; }
static int bc_block_bytes(int pf) { return pf - 100; }
static size_t mtl_pf_bytes(int pf) { return pf == 254 ? 4 : (size_t)pf; }
#include "geometry.h"
void GEOM(const size_t *a, size_t *out) {
    Mock from = {a[0], a[1], a[2], (int)a[3]}, to = {a[4], a[5], a[6], (int)a[7]};
    bcp_geo g;
    memset(&g, 0xcc, sizeof g);
    out[0] = bcp_geom(from, a[8], a[9], a[10], a[11], a[12], to, a[13], a[14], a[15], &g);
    memcpy(out + 1, &g, sizeof g);
}
void STEP(unsigned op, int id, const nvn_texdesc *d, uintptr_t mem, uintptr_t pool, uint64_t serial, uint64_t *out) {
    tex_t t = {.d = *d, .mem = (uint8_t *)mem, .pool = (pool_t *)pool, .serial = serial};
    nvn_tex_layout(d, &t.L);
    switch (op) {
        case 1: case 2:
            bcp_idx(id, &t, op == 1);
            ua_reg_idx(id, &t, op == 1);
            break;
        case 3: publish(&t, id); break;
        case 4: ua_hot_refresh(); break;
        case 5: ua_drop_pool(t.pool); break;
        case 6: ua_drain_drops(); break;
        case 7: if ((unsigned)id < POOL_SEEN_WORDS * 32u) seen[id >> 5] |= 1u << (id & 31); break;
        case 8: {
            _Atomic uint32_t *w = seen;
            #include "seen.h"
            out[40] = nh;
            for (int i = 0; i < nh; i++) out[41+i] = hits[i].serial;
            break;
        }
        case 9:
            for (uint32_t i = 0; i < g_nua_bdirty; i++) {
                ua_entry *entry = nvn_hm_get(&g_ua_wr, &g_ua_bdirty[i]);
                if (entry) { entry->bsynced = 0xff; entry->bdirty = 0; }
            }
            g_nua_bdirty = 0;
            break;
        case 11:
            sources[0] = sources[1] = 0;
            ua_before_read(&t, NULL);
            ua_before_write_only(&t, t.mem);
            out[31] = sources[0]; out[32] = sources[1];
            break;
        case 10: {
            #include "reset.h"
            memset(seen, 0, sizeof seen);
            break;
        }
    }
    tex_t other = {0};
    out[0] = bcp_kind(&t); out[1] = ua_kind(&t);
    out[2] = bcp_find(&t, &other); out[3] = other.serial;
    out[4] = g_bcp_idx.n; out[5] = g_nbcp_uncomp; out[6] = g_bcp_pair_gen;
    out[7] = g_ua_reg.n; out[8] = g_ua_wr.n; out[9] = ua_hot_test(id);
    out[10] = g_ua_hot_n; out[11] = ua_bit_test(t.mem);
    out[12] = g_ua_reg_gen; out[13] = g_ua_reg_seen;
    out[14] = g_nua_reg_ev; out[15] = g_ua_reg_ev_over;
    out[16] = g_ua_drop_n; out[17] = g_nua_bdirty;
    if (g_nua_bdirty) {
        out[18] = (uintptr_t)g_ua_bdirty[0]; out[19] = (uintptr_t)g_ua_bdirty[g_nua_bdirty - 1];
    }
    ua_entry *w = nvn_hm_get(&g_ua_wr, &t.mem);
    if (w) {
        out[20] = w->t.serial; out[21] = w->bpp; out[22] = w->gen;
        out[23] = w->bar; out[24] = w->sub; out[25] = w->is_clear; out[26] = w->zero_clear;
        out[27] = w->bdirty; out[28] = w->bsynced; out[29] = (uintptr_t)w->pool;
        out[30] = ua_compat_desc(&w->t.d, w->bpp, &t.d, ua_kind(&t));
        out[60] = candidates(w, 0, 1, 0, 0, out + 61);
        if (op == 11) {
            out[33] = candidates(w, id & 1, (uint8_t)(id >> 3), id & 2 ? w->bar : 0,
                                 id & 4 ? w->sub : 0, out + 61);
        }
    }
}
C
set --
san=
case ${FEO_SANITIZER:-} in
    "") ;;
    address) san="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -Wall -Wextra -Werror -O2 -mcpu="$cpu" -I"$nvn" -I"$nvn/include" -I"$work" \
        $san -c "$work/fixture.c" "$@"
}
extract "$nvn"
compile -DPIN -o "$work/reference.o"
extract "$stage"
grep -q 'feo_bcp_idx' "$work/alias.h"
grep -q 'feo_ua_record' "$work/write.h"
grep -q 'feo_bcp_geom' "$work/geometry.h"
grep -q 'feo_ua_source' "$work/source.h"
grep -q 'feo_ua_candidates(w, cids, in_draw' "$work/candidates.h"
compile -o "$work/port.o"
rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
    native/checks/metal_late_alias.rs -Clink-arg="$work/reference.o" -Clink-arg="$work/port.o" -o "$work/check"
"$work/check"
