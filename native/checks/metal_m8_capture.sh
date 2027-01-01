#!/bin/sh
# Compare the pinned capture functions with Rust using only generated pixels.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-capture.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
{
    cat <<'PREAMBLE'
#import <Metal/Metal.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <stdatomic.h>
#include <pthread.h>
#define MLOG(...) ((void)0)
void dm_log(const char *fmt, ...) { (void)fmt; }
uint64_t g_present_n;
id<MTLDevice> g_dev;
id<MTLCommandBuffer> q_cb(void);
extern void mtl_grab_next_present(void (^)(CGImageRef));
void check_window(void (*done)(void *, void *), void *ctx) {
    mtl_grab_next_present(^(CGImageRef image) { done((void *)image, ctx); });
}
#define g_q4 nil
#define present_offscreen_wait(...) (abort(), 0)
#define present_encode(...) (abort(), 0)
PREAMBLE
    sed -n '/^void feo_window_image(/,/^}/p
        /^void feo_capture_commit(/,/^}/p
        /^__attribute__.* id feo_capture_cb(/p' installer/src/metal_m8_capture.rs
    sed -n '
        /^static int present_fmt_8bit(/,/^}/p
        /^#define SHOTQ_MAX/,/^static __thread int t_present_origin_ll;/p
        /^static _Atomic uint64_t g_layer_shape;/,/^}/p
        /^static int present_crop_rect(.*;$/p
        /^static void present_shape(.*;$/p
        /^static int present_crop_rect(.* {$/,/^}/p
        /^static int present_capture_size(/,/^}/p
        /^static void (\*g_cap_cb)/,/^}/p
        /^void dm_gfx_capture_cancel(/,/^}/p
        /^void dm_gfx_shot_at(/,/^}/p
        /^static void shot(/,/^}/p
    ' engine/dm/gfx/nvn/nvn_mtl.m | sed -e 's/static //g' -e 's/^__thread //g' \
        -e 's/mtl_present_layer/ref_layer/g' -e 's/present_capture_size/ref_size/g' \
        -e 's/dm_gfx_/ref_/g' -e 's/void shot(/void ref_png(/'
} >"$work/reference.m"
check() {
    flags=$1
    shift
    "${CC:-clang}" -O2 -mcpu="$cpu" $flags -Wall -Werror -Wno-unused-variable -Wno-unused-but-set-variable \
        -fobjc-arc -c "$work/reference.m" -o "$work/reference.o"
    export FEO_MSL_TABLE="$work/table.rs"
    echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"placeholder", c"", b"")];' >"$FEO_MSL_TABLE"
    {
        cat native/metal_m8_capture.rs
        echo 'mod format_size { #[unsafe(no_mangle)]'
        sed -n '/^extern "C" fn mtl_pf_bytes(/,/^}/p' native/metal_tiles.rs
        echo '}'
        echo '#[path="native/metal_library.rs"] mod metal_library;'
        echo '#[path="native/metal_late_hdr.rs"] mod hdr;'
        echo '#[path="native/checks/metal_m8_capture.rs"] mod check;'
        echo 'fn main() { check::run() }'
    } | rustc "$@" --edition 2024 --cfg feo_host_msl -O -Ctarget-cpu="$cpu" -Cpanic=abort \
        -Coverflow-checks=yes -Dwarnings -Clink-arg="$work/reference.o" \
        -lframework=Metal -lframework=Foundation -lframework=CoreGraphics \
        -lframework=UniformTypeIdentifiers -lframework=ImageIO - -o "$work/check"
    (cd "$work" && env -u DM_NVN_SHOT_OUT -u DM_NVN_TEXDUMP -u DM_NVN_TEXRAW \
        DM_NVN_TEXSNAP=0 DM_NVN_SNAPRAW=1 MTL_DEBUG_LAYER=1 ./check)
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        rt=$("${CC:-clang}" --print-resource-dir)/lib/darwin
        check -fsanitize=address,undefined -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
        check "" +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
