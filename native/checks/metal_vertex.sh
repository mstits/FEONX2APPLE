#!/bin/sh
# Compare the two implementations using synthetic buffers and CPU-only Metal
# enum declarations. No devices or shader libraries are opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_vertex.XXXXXXXX")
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

# The CPU fixture lends the same state, reflection and draw records to
# both sets of driver sections. GPU residency is simulated by address bit 3.
cat > "$work/driver.m" <<'OBJC'
#import <Metal/Metal.h>
#include <math.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
static struct {
    va_st attr[32]; vs_st stream[16]; NVNbufferRange vbuf[16];
    p_prim_restart restart; int nattr;
} S;
static nvn_refl shader;
static uint64_t g_vbuf_need[16], g_vattr_gen = 1, g_vstream_gen = 1;
static int replay, g_pc_rep_tp = 1, note;
#define pc_tp() replay
static void RED_ONCE(int key, const char *text, ...) { (void)text; note = key; }
typedef struct { va_st attr[32]; } pso_key;
#define pso_key_attr(k, i) ((k)->attr[i])
static const uint8_t *index_cpu_view(const p_draw_idx *d) {
    if (!d || d->ind || d->mdi_cnt || d->count <= 0 || (unsigned)d->itype > 2) return NULL;
    return (const uint8_t *)(uintptr_t)d->ibuf;
}
static int mtl_gpu_addr(uint64_t addr, uint64_t size, void **mb, uint64_t *mo, uint64_t *gpu) {
    *mb = NULL; *mo = 0; *gpu = addr;
    return !(addr & 8) && size && size <= UINT64_MAX - addr;
}
typedef struct { uint64_t lo, hi, base, gpu; __unsafe_unretained id<MTLBuffer> buf; } pc_ent;
static struct { uint64_t addr, size, gen, gpu; pc_ent pc; } g_vbm[16];
#define pool_gen_cur() g_vattr_gen
#define pc_holds(...) 0
#define vbp_lookup(...) 0
#define vbp_insert_addr(...) ((void)0)
#define pc_get(...) NULL
#define vbuf_unaligned(...) 0
#define vbuf_pool_prefix(...) 0
#include "nvn_hmap.h"
static uint64_t g_sub_serial;
static int flags;
#define getpagesize() 256
#define nvn_sparse_gen() (flags & 1)
#define pend_hits(...) 0
#define g_sbw_over 0
#define sbw_hits(...) 0
#define gw_live(...) 0
#define nvn_dirty_span(addr, len) ((flags & 2) ? NULL : addr)
#define nvn_dirty_protect(...) ((void)0)
uint64_t nvn_dirty_now(void) { return g_sub_serial; }
int nvn_dirty_since_span(const void *span, const void *addr, size_t len, uint64_t stamp) {
    return span && addr && len && stamp != g_sub_serial && (flags & 4);
}
#include "vertex.h"
void test_keep(uint8_t *data, unsigned slot, unsigned serial, int mode, uint64_t *out) {
    g_sub_serial = serial;
    flags = mode;
    vk_sweep();
    uint64_t base = (uintptr_t)data;
    if (mode & 8) vk_gpu_write(base + 1024 * slot + 4, 2);
    if (mode & 16) vk_gpu_write(UINT64_MAX - 1, 4);
    if (mode & 32) vk_gpu_write(base, 0);
    if (mode & 64) {
        uint64_t lo[11], hi[11];
        for (int i = 0; i < 11; i++) {
            lo[i] = base + ((slot % 25) + 25 * i) * 1024 + 16;
            hi[i] = lo[i] + 15 + i;
        }
        vk_gpu_write_ranges(lo, hi, 11);
    }
    unsigned n = slot % 3 ? 200 : 27;
    vk_key key = {slot, 1024, 0, n, n + 2, NVN_FORMAT_RGBA8UI, 0, 4, 0};
    *out++ = vk_get(&key, base + 1024 * slot + 4, 4);
    vk_ent *e = nvn_hm_get(&g_vk, &key);
    *out++ = e->retry; *out++ = e->sig; *out++ = e->strikes; *out++ = e->seen;
    *out++ = g_vk.n; *out++ = g_vk_n; *out++ = g_vk_bytes; *out++ = g_vk_reused;
    *out++ = g_vk_made; *out++ = g_vk_dropped;
    for (int i = 0; i < 4; i++) *out++ = g_vk_why[i];
    uint64_t order = 0;
    for (int i = 0; i < g_vk_n; i++) order = order * 193 + g_vk_list[i]->k.addr;
    *out++ = order;
}
void test_release(void) {
    nvn_hm_clear(&g_vk, vk_free);
    free(g_vk.keys); free(g_vk.vals);
}
void *test_state(void) { return &S; }
void test_inputs(const void *inputs, int n, int rep) {
    memcpy(shader.v, inputs, sizeof shader.v); shader.nv = n;
    ++g_vattr_gen; ++g_vstream_gen; replay = rep;
}
int test_note(void) { int n = note; note = 0; return n; }
int test_route(int f, int flags, int key) {
    S.attr[0].fmt = f; S.nattr = 1;
    pso_key k = {0}; k.attr[0].fmt = f;
    return vin_ct(&shader, 0, f, flags) | (vconv_wanted(&shader, 0, key ? &k : NULL, flags) << 8);
}
void test_draw(const p_draw *dw, const p_draw_idx *di, int absent, uint64_t *out, pull_layout *layout) {
    const nvn_refl *rf = absent ? NULL : &shader;
    *out++ = vs_streams(rf);
    *out++ = vstream_cd_mask();
    *out++ = vbuf_need(rf, dw, di);
    *out++ = g_vbuf_need_mask;
    for (int st = -1; st <= 16; ++st) {
        uint64_t last = 313;
        *out++ = vstream_last(st, dw, di, &last);
        *out++ = last;
        if (st < 0 || st >= 16) continue;
        *out++ = g_vbuf_need[st];
        *out++ = vbuf_draw_bytes(st, rf, dw, di);
        *out++ = rf ? vbuf_can_bias(rf, st) : 0;
    }
    pull_layout_fill(layout, rf, dw, di);
}
OBJC
# Expose only the pure kernels to the Rust fixture. Both sides use the
# pinned index scan as the callback for lists without restart markers.
extract() {
    sed -n '/^static void ix_minmax(.* {$/,/^}/p' "$nvn/nvn_mtl.m" > "$work/vertex.h"
    awk '
        /^static uint64_t vbuf_unaligned\(/ { unaligned = 1 }
        unaligned && /^}/ { unaligned = 0; emit = 1; next }
        /^static __attribute__\(\(noinline\)\) uint32_t vbuf_prepare_slow\(/ { emit = 0 }
        /^\/\/ A failed full-stream lookup|^extern uint64_t feo_vertex_draw_bytes\(/ { emit = 1 }
        /^\/\/ A vertex stream can bind from an offset/ { emit = 0 }
        /^enum { PULL_SLOT =/ { emit = 1 }
        /^static void pull_bind\(/ { emit = 0 }
        /^\/\/ \*_UI2F \/ \*_I2F formats/ { emit = 1 }
        /^\/\/ Shadow inputs instead/ { emit = 0 }
        /^static inline int vin_fmt\(/ { emit = 1 }
        /^\/\/ Shared descriptor \/ draw routing:/ { emit = 0 }
        /^static int vconv_wanted\(/ { emit = 1 }
        /^\/\/ Whether the pipeline for key/ { emit = 0 }
        /^static void vconv_fill\(.* {$/ { emit = 1 }
        /^\/\/ Draw-range CPU vertex conversion/ { emit = 0 }
        /^enum { VK_MAX = / { emit = 1 }
        /^static void vc_stat\(/ { emit = 0 }
        # Exercise the real keep, drop, sweep and GPU write paths. A heap
        # allocation stands in for the retained Metal object.
        emit && /^static int vk_min\(/ { print "static int vk_min(void) { return 1; }"; next }
        emit && /__bridge_transfer id<MTLBuffer>.*e->buf/ { print "free(e->buf); e->buf = NULL;"; next }
        emit && /id<MTLBuffer> b = \[g_dev newBufferWithLength:/ { print "void *b = malloc(bytes);"; next }
        emit && /b.contents;/ { print "float *d = b;"; next }
        emit && /res_add\(b\); e->gpu/ { print "e->gpu = k->addr + 1; e->bytes = bytes; e->buf = b; e->ok = e->kept = g_sub_serial;"; next }
        /^static MTLVertexFormat vfmt\(/ { emit = 1 }
        /^static MTLBlendFactor bfac\(/ { emit = 0 }
        emit {
            if (/^static (inline )?(int vconv_|void vconv_|int vattr_bytes|MTLVertexFormat vfmt|uint64_t vk_sig)/)
                sub(/^static (inline )?/, "")
            print
        }
    ' "$1/nvn_mtl.m" >> "$work/vertex.h"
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
        grep -q 'extern void vconv_fill' "$work/vertex.h"
        set -- "$@" --cfg vertex_port
    fi
    "${CC:-clang}" -mcpu="$cpu" -Wall -Wextra -Werror -Wno-unused-function -Wno-sign-compare -O2 \
        -I"$nvn" -I"$nvn/include" -fobjc-arc -c "$work/driver.m" -o "$work/driver.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation \
        native/checks/metal_vertex.rs -o "$work/$side"
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal vertex fetch matched every half encoding, 256 format sweeps, 512 synthetic stream layouts and 2,947 cache operations'
if [ -z "${FEO_SANITIZER:-}" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    "$work/reference" --bench "$work"
fi
