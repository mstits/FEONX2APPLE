#!/bin/sh
# Compare replay policy against the same CPU paths in the pinned renderer.
# No device, queue, shader library or game input is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m7-clear.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
nvn=engine/dm/gfx/nvn
pin=$nvn/nvn_mtl.m
cpu=${FEO_CPU:-native}
{
    cat <<'OBJC'
#import <Metal/Metal.h>
#include <sys/param.h>
#include "nvn_obj.h"
#define MLOG(...)
static struct { int supports32BitFloatFiltering; } g_dev;
static struct { NSUInteger tw, th; uint64_t att_bytes; } g_pass;
static struct { p_scissor sc; int has_sc; p_set_rt rt; } R;
static struct { int rt_sub; p_set_rt rt_super; } g_rp;
static const uint8_t *g_exec_next, *g_ret[16];
static int g_ret_n, g_nrest;
static const uint64_t *g_rest;
static int gsb_target(const tex_t *t) { return t->d.flags == 1; }
static int bcp_find(const tex_t *t, tex_t *other) { return t->d.flags == 2; }
static int rtsub_on(void) { return 1; }
static int rt_sub_depth_on(void) { return 0; }
static int rt_same(const p_set_rt *a, const p_set_rt *b) { return b->n == 1; }
static int rt_prefix(const p_set_rt *a, const p_set_rt *b) { return b->n == 2; }
typedef struct { NSUInteger width, height; } Box;
OBJC
    sed -n '
        /^enum { DLSS_F_MV_LOWRES/p
        /^static int fmt_depth(int f) {/p
        /^static int nvn_fmt_bc(uint32_t f) {/p
        /^static unsigned mtl_pf_chmask(.*) {$/,/^}/p
        /^static int mip_batch_pf_ok(.*) {$/,/^}/p
        /^static int clr_scissor(.*) {/,/^}/p
        /^typedef struct .*} op_cursor;/,/^}/p
        /^static int pass_split_enough_left(.*) {$/,/^}/p
        /^static int dlss_motion_is_output_res(.*) {$/,/^}/p
        /^static void dlss_output_size(.*) {$/,/^}/p
    ' "$pin" | sed 's/id<MTLTexture>/Box/g'
    cat <<'OBJC'
unsigned pin_format(NSUInteger pf, int filter) {
    g_dev.supports32BitFloatFiltering = filter;
    return mtl_pf_chmask(pf) | (unsigned)mip_batch_pf_ok(pf) << 8;
}
int pin_clip(p_scissor sc, NSUInteger w, NSUInteger h, MTLScissorRect *out) {
    R.has_sc = 1; R.sc = sc; g_pass.tw = w; g_pass.th = h;
    return clr_scissor(out);
}
int pin_scale(const p_dlss *c, Box mot, Box out, NSUInteger iw, NSUInteger ih, Box *size) {
    dlss_output_size(c, out, &size->width, &size->height);
    return dlss_motion_is_output_res(c, mot, iw, ih, size->width, size->height);
}
int pin_split(const uint8_t *next, int depth, const uint8_t *ret, const uint64_t *rest, int n, int min) {
    g_exec_next = next; g_ret_n = depth;
    for (int i=0; i<depth; ++i) g_ret[i]=ret;
    g_rest=rest; g_nrest=n; return pass_split_enough_left(min);
}
int pin_threshold(int n, uint64_t bytes) {
    g_pass.att_bytes=bytes;
OBJC
    sed -n '/^static void pass_split_try(void) {$/,/^}/p' "$pin" | sed -n '/uint64_t mult =/,/int eff_n =/p'
    cat <<'OBJC'
    return eff_n;
}
void pin_triangle(const p_clear_tex *c, int kind, uint32_t v[4]) {
OBJC
    sed -n '/^static void clear_tex_tri(.*) {$/,/^}/p' "$pin" | sed -n '/^    for (int i = 0; i < 4; i++) {$/,/^    }$/p'
    echo '}'
    sed -n '/^static const uint8_t \*copy_t2t_mip_batch(.*) {$/,/if (n < 2) return p;/p' "$pin"
    cat <<'OBJC'
    return next;
}
const uint8_t *pin_chain(const uint8_t *p) { return copy_t2t_mip_batch(p); }
int pin_candidate(const p_clear_tex *c) {
    do {
OBJC
    sed -n '/^static const uint8_t \*clear_tex_batch(.*) {$/,/^}/p' "$pin" | sed -n '/^        const tex_t \*t = c->tex;/,/gsb_target(t)) break;/p'
    cat <<'OBJC'
        return 1;
    } while (0);
    return 0;
}
int pin_alpha(const p_dlss *c, Box col, Box out, NSUInteger iw, NSUInteger ih, NSUInteger ow, NSUInteger oh, float *p) {
    p_dlss a = *c;
    int keep_alpha = 1;
OBJC
    sed -n '/^        int sx = a.base\[DLSS_COLOR\]/,/^            p\[8\] = sx/p' "$pin" |
        sed '/alpha_po = arena_alloc/d; /float \*p = (float \*)/d'
    cat <<'OBJC'
        }
    return keep_alpha;
}
OBJC
} >"$work/pin.m"
"${CC:-clang}" -O2 -mcpu="$cpu" -I"$nvn" -I"$nvn/include" -c "$work/pin.m" -o "$work/pin.o"

# Place this comparison inside the module to exercise private helpers without
# publishing test-only host entry points.
cp native/metal_m7_clear.rs "$work/port.rs"
printf '\n#[path="%s/native/checks/metal_m7_clear.rs"] pub mod checks;\n' "$PWD" >>"$work/port.rs"
for part in metal_library pipeline layout formats metal_commands; do
    printf '#[path="%s/native/%s.rs"] mod %s;\n' "$PWD" "$part" "$part"
done >"$work/main.rs"
printf 'mod port; fn main(){ port::checks::run(); }\n' >>"$work/main.rs"
printf 'const COMPILER:&str=""; static SHADERS:&[Shader]=&[];\n' >"$work/table.rs"
FEO_MSL_TABLE="$work/table.rs" "${RUSTC:-rustc}" --edition=2024 --cfg feo_host_msl -Dwarnings -Adead-code \
    -C target-cpu="$cpu" -C opt-level=2 -C link-arg="$work/pin.o" "$work/main.rs" -o "$work/compare"
"$work/compare"
