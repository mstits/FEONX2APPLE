#!/bin/sh
# Compare the pinned context setters and query results to the installed bridge.
# No Metal objects, window or SDK guest are needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-raster.XXXXXXXX")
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
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_raster.rs -o "$work/gl_raster.a"

# Only the scalar GL handlers run here. The two independent builds use their
# own upstream state declarations, enum values and default initializers.
build() {
    sed -n '/^typedef uint32_t GLenum/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^#define NUBO/p
        /^typedef struct { GLuint name; .*_bind_t;/p
        /^typedef struct { GLenum func, fail,/,/^static void state_release_objects/ {
            /^static void state_release_objects/!p
        }
        /^enum { GL_MODELVIEW =/,/GL_DOUBLE =/p' "$1" >"$work/layout.inc"
    sed -n '/^GLB(glClear,/,/^GLB(glClearBufferfv,/ {
            /^GLB(glClear/d
            p
        }
        /^\/\/ ---------- State ----------/,/^GL(glPixelStorei,/ {
            /^GL(glPixelStorei,/!p
        }
        /^GL(glMaxShaderCompilerThreadsARB,/,/^static const uint8_t g_format_bits/ {
            /^static const uint8_t g_format_bits/!p
        }
        /^static GLint framebuffer_component_bits(/,/^\/\/ ---------- Buffers and vertex arrays/ {
            /^static GLint framebuffer_component_bits(/,/^}/d
            p
        }' "$1" >"$work/entries.inc"
    out=$2
    shift 2
    "$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" $san -I"$work" \
        native/checks/gl_raster.c "$@" -Wl,-dead_strip -o "$work/$out"
    "$work/$out" >"$work/$out.bin"
}
build "$original" reference
build "$staged" adapted -DADAPTED "$work/gl_raster.a"
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL raster: 512 context sequences, all 65536 scalar selectors and indexed query edges matched'

# The framebuffer API only needs a sampleCount getter from a Metal texture.
# Use the actual object declarations, with a synthetic Objective-C receiver.
sed -n '/^typedef uint32_t GLenum/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^typedef struct { GLint minf,/p
        /^#define MAXLV/,/^} tex_t;/p
        /^typedef struct { int fmt; GLint ifmt;.*rb_t;/p
        /^typedef struct { int kind; GLuint name;.*att_t;/p
        /^typedef struct { att_t col\[NGL_COLORS\].*fb_t;/p
        /^enum { K_COL,/,/^};/p
        /^static int att_same(.* { return /p' "$original" >"$work/frame.inc"
frame() {
    sed -n '/^static int fb_target_valid(/,/^GL(glInvalidateFramebuffer,/ {
                /^GL(glInvalidateFramebuffer,/!p
            }' "$1" >"$work/handlers.inc"
    out=$2
    shift 2
    "$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
        native/checks/gl_framebuffer.m "$@" -Wl,-dead_strip -framework Foundation -o "$work/$out"
    "$work/$out" >"$work/$out.bin"
}
frame "$original" reference
frame "$staged" adapted "$work/gl_raster.a"
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL framebuffer: 8192 attachment, draw table and read buffer sequences matched'
