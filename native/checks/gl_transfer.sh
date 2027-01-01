#!/bin/sh
# Compare the pinned image copy and readback path to the installed bridge.
# A recording Objective-C command buffer stands in for the Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-transfer.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
gl=$PWD/engine/dm/gfx/gl
original=$gl/hle_gl.m
staged=$work/dm/gfx/gl/hle_gl.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
install=${FEO_INSTALL:-target/release/feo-install}
"$install" adapt gl_state "$work"
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -Wno-unused-function -fobjc-arc \
    -Iengine/dm/host -I"$gl" "$staged"

sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^static uint32_t umin(/p
        /^static uint32_t umax(/p
        /^typedef struct { __strong id<MTLBuffer> mb; size_t size;/,/^typedef struct { GLuint name; buf_t \*obj; } buf_bind_t;/p
        /^typedef struct { GLint minf,/p
        /^#define MAXLV/,/^} tex_t;/p
        /^typedef struct { int fmt; GLint ifmt;.*rb_t;/p
        /^enum { K_COL,/,/^};/p
        /^static size_t fmt_pitch(/p
        /^static size_t fmt_rows(/p
        /^typedef struct { GLuint name; GLenum target; GLint level, x, y, z; } copy_image_t;/p
        /^typedef struct { copy_image_t src,/p
        /^typedef struct { GLenum target; GLint lv, xo, yo, zo,/p
        /^typedef struct { GLint x, y; GLsizei w, h; GLenum format, type;.*readpix_args;/p' "$original" >"$work/types.inc"
sed -n '/^static id<MTLTexture> copy_image_tex(/,/^}/p' "$original" >"$work/lookup.inc"
extract() {
    sed -n '/^static MTLSize copy_image_extent(/,/^}/p
            /^typedef struct { uint8_t bw, bh, bytes, kind; } feo_gl_block;/,/^}$/p
            /^static void copy_image_impl(.* {$/,/^}/p
            /^extern int feo_gl_transfer_clip(/p
            /^static void tex_copy(/,/^}/p
            /^static id<MTLComputePipelineState> g_read_bc_pso;/,/^GL(glReadPixels,/ {
                /^GL(glReadPixels,/!p
            }
            /^GL(glReadPixels,/,/^GLB(glGetTexImage,/ {
                /^GL(glReadPixels,/,/^}/d
                /^GLB(glGetTexImage,/!p
            }' "$1"
}
extract "$original" >"$work/original.inc"
extract "$staged" >"$work/staged.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_transfer.rs -o "$work/gl_transfer.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_transfer.m "$work/gl_transfer.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
