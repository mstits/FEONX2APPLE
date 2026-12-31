#!/bin/sh
# Compare both draw paths using host memory and a recording encoder.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-draw.XXXXXXXX")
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

# Extract only the pinned declarations and paths exercised by this fixture.
sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^typedef struct { __strong id<MTLBuffer> mb; size_t size;/,/^typedef struct { GLuint name; buf_t \*obj; } buf_bind_t;/p
        /^typedef struct { uint8_t on, size, norm, bind;/,/^typedef struct .* } vao_t;/p
        /^static void buf_bind_set(/,/^}/p' "$original" >"$work/types.inc"
sed -n '/^static int vtype_bytes(/p
        /^static int g_dl_mode,/,/^\/\/ Everything a draw needs/p' "$original" >"$work/original.inc"
sed -n '/^        {   draw_span();/,/^        }$/p' "$original" >"$work/client.inc"
sed -n '/^static MTLPrimitiveType prim_of(/,/^GLB(glDrawElementsInstancedBaseVertex,/p
        /^static void va_format(/,/^GL(glVertexAttrib4fv,/p' "$original" >"$work/calls.inc"
sed -n '/^typedef struct feo_gl_request {/,/^extern void feo_gl_draw_copy(/p
        /^static uint8_t \*gl_draw_destination(/,/^}/p
        /^extern int feo_gl_draw_bytes(/p' "$staged" >"$work/staged.inc"
sed -n '/^        feo_gl_copy copy;/,/^        feo_gl_draw_copy(/p' "$staged" >"$work/transfer.inc"
sed -n '/^static void gl_encode_span(/,/^GLB(glDrawElementsInstancedBaseVertex,/p
        /^extern void feo_gl_draw_format(/,/^GL(glVertexAttrib4fv,/p' "$staged" >"$work/adapted.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_draw.rs -o "$work/gl_draw.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_draw.m "$work/gl_draw.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
