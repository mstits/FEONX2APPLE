#!/bin/sh
# CPU comparison against the pinned renderer. The sampler descriptor is the
# actual Metal class. No Metal device, shader library or game is required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m3-textures.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
nvn=engine/dm/gfx/nvn
pin="$nvn/nvn_mtl.m"
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    '') ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

cat > "$work/reference.m" <<'M'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdatomic.h>
#include "nvn_obj.h"
#include "nvn_refl.h"
#include "nvn_aniso.h"
#include "nvn_border.h"
extern int nvn_fmt_to_mtl(int, uint32_t *, uint8_t *);
#define MLOG(...) ((void)0)
#define RED_ONCE(...) ((void)0)
static _Atomic uint64_t g_cur_frame;
M
sed -n '
    /^typedef struct { int ok, view_pkg;/,/} treg_t;/p
    /^static int tex_reg_target_of(/p
    /^static int tex_reg_target(/p
    /^static MTLTextureType ttype(int target, int fallback) {/,/^}/p
    /^static int treg_swizzle(/,/^}/p
    /^static int mtl_pf_dpf(MTLPixelFormat pf) {/,/^}/p
    /^static MTLSamplerAddressMode wrapm(/,/^}/p
    /^static MTLSamplerAddressMode rect_wrapm(/,/^}/p
    /^static inline void samp_lod_clamp(/,/^}/p
    /^static _Atomic uint64_t g_pm_on_until =/p
    /^static uint64_t g_pm_warm_streak/p
    /^static void pool_mark_warm(uint64_t frames) {/,/^}/p
' "$pin" >> "$work/reference.m"

cat >> "$work/reference.m" <<'M'
int ref_class(MTLPixelFormat pixel) { return mtl_pf_dpf(pixel); }
int ref_channels(const treg_t *r, MTLPixelFormat pixel, int linear, uint8_t *sw, uint32_t *format) {
    return treg_swizzle(r, pixel, linear, sw, format);
}
void ref_warm(uint64_t frame, uint64_t frames, uint64_t result[4]) {
    g_cur_frame = frame; pool_mark_warm(frames);
    result[0] = g_pm_on_until; result[1] = g_pm_warm_streak;
    result[2] = g_pm_warm_last; result[3] = g_pm_warm_cool_until;
}
typedef struct { MTLTextureType textureType; NSUInteger arrayLength, mipmapLevelCount; } Shape;
#define tex_level_shift(t,b) shift
void *ref_range(const treg_t *rp, Shape base, NSUInteger shift, NSUInteger result[5]) {
    treg_t r = *rp;
M
# Lift the exact mip and layer clipping section, preserving the pin's
# early exits. The shape above supplies its three texture properties.
sed -n '/NSUInteger lb = tex_level_shift(\&rp->t, base)/,/^        vc_key k; memset/ {
    /^        vc_key k; memset/!p
}' "$pin" >> "$work/reference.m"
cat >> "$work/reference.m" <<'M'
    result[0]=l0; result[1]=nl; result[2]=s0; result[3]=ns; result[4]=tt;
    return result;
}
static int g_aniso_floor = 0;
int ref_sampler(const samp_par *input, int rectangle, MTLSamplerDescriptor *candidate) {
    samp_par p=*input;
    MTLSamplerDescriptor *expected;
    if (rectangle) {
M
for method in samp_rect samp_by_id; do
    if [ "$method" = samp_by_id ]; then echo '    } else {' >> "$work/reference.m"; fi
    sed -n "/^static id<MTLSamplerState> $method(/,/^}/p" "$pin" |
      sed -n '/MTLSamplerDescriptor \*d = /,/d.supportArgumentBuffers = YES;/p' >> "$work/reference.m"
    echo '        expected=d;' >> "$work/reference.m"
done
cat >> "$work/reference.m" <<'M'
    }
#define SAME(x) (candidate.x == expected.x)
    return SAME(normalizedCoordinates) && SAME(minFilter) && SAME(magFilter) && SAME(mipFilter)
        && SAME(sAddressMode) && SAME(tAddressMode) && SAME(rAddressMode) && SAME(maxAnisotropy)
        && SAME(lodMinClamp) && SAME(lodMaxClamp) && SAME(lodBias) && SAME(compareFunction)
        && SAME(reductionMode) && SAME(borderColor) && SAME(supportArgumentBuffers);
}
M
"${CC:-clang}" -O2 -mcpu="$cpu" -fobjc-arc -I"$nvn" -I"$nvn/include" -Werror -Wno-unused-variable \
    -c "$work/reference.m" -o "$work/reference.o"
cp native/metal_m3_textures.rs "$work/check.rs"
cp native/formats.rs native/border.rs native/checks/metal_m3_textures.rs "$work/"
printf '\nmod formats; mod border; mod metal_m3_textures;\n' >> "$work/check.rs"
rustc "$@" --edition=2024 --test "$work/check.rs" -O -Dwarnings -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/reference.o" -lframework=Metal -lframework=Foundation -lobjc -o "$work/check"
"$work/check"
