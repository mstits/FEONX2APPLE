#!/bin/sh
# Drive the pinned and staged presentation paths with the same Rust inputs.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-late-hdr.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage=$work/dm/gfx/nvn
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
done
sed -n '/^#define MTL_HDR_PAPER_WHITE/p
    /^int mtl_hdr_/p
    /^void mtl_hdr_/p
    /^void mtl_present_edr(/p
    /^void mtl_present_layer(/p' "$nvn/nvn_mtl.h" >"$work/exports.h"
extract() {
    sed -n '
        /^enum { PRESENT_UNIFORMS =/p
        /^static int present_fmt_8bit(/,/^}/p
        /^enum { ROUTE_COPY,/,/^\/\/ The present.s pipelines, by drawable format/p
        /^static MTLPixelFormat present_raw_pf(/,/^}/p
        /^extern MTLPixelFormat feo_present_raw_pf(/,/^#define present_raw_pf/p
        /^static MTLViewport present_viewport(/,/^static int present_encode(/{ /^static int present_encode(/!p; }
        /^extern MTLViewport feo_present_viewport(/,/^static int present_encode(/{ /^static int present_encode(/!p; }
        /^static int g_fx_mode =/,/^\/\/ A texture of the scaler.s own/p
        /^static int g_up_mfx_mode;/,/^\/\/ The colour a variant of the network takes/p
        /^enum { UP_COLOR_UNREAD,/,/^\/\/ Whether cs is one of the game.s upscaler shaders (compile-time/p
        /^\/\/ Whether cs binds exactly one texture/,/^static void up_mfx_read_color(/{ /^static void up_mfx_read_color(/!p; }
        /^static int pf_unorm_color(/,/^\/\/ The dispatch of upscaler cs/p
        /^_Static_assert(sizeof(NVNcopyRegion) == 24 && __builtin_offsetof(NVNcopyRegion, width)/,/^\/\/ The dispatch of upscaler cs/p
    ' "$1/nvn_mtl.m" >"$work/routes.inc"
}
check() {
    san=$1; shift
    for side in reference adapted; do
        if [ "$side" = reference ]; then
            extract "$nvn"; cfg=reference
        else
            extract "$stage"; cfg=adapted
            grep -q 'feo_metal_hdr =' "$work/routes.inc"
        fi
        "$cc" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function -fobjc-arc $san \
            -I"$work" -I"$nvn" -I"$nvn/include" -c native/checks/metal_late_hdr.m -o "$work/host.o"
        rustc "$@" --cfg "$cfg" --edition=2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Coverflow-checks=yes \
            -Dwarnings native/checks/metal_late_hdr.rs -Clink-arg="$work/host.o" -lframework=Foundation -o "$work/$side"
        "$work/$side" >"$work/$side.log"
    done
    test -s "$work/reference.log"
    cmp "$work/reference.log" "$work/adapted.log"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        rt=$("$cc" --print-resource-dir)/lib/darwin
        check -fsanitize=address,undefined -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
        check "" +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
echo 'HDR modes, EDR transitions, viewport, uniforms and MetalFX matched in 2048 synthetic rounds'
