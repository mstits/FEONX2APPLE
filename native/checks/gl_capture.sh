#!/bin/sh
# Compare the pinned capture and GL lifetime callbacks against the staged
# renderer. Mock the compiler process, the active contexts and Metal objects.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-capture.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
gl=$PWD/engine/dm/gfx/gl
original=$gl/hle_gl.m
staged=$work/dm/gfx/gl/hle_gl.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
install=${FEO_INSTALL:-target/release/feo-install}
"$install" adapt gl_state "$work"
if "$install" adapt gl_state "$work" 2>/dev/null; then
    echo 'Unexpected GL revision accepted' >&2
    exit 1
fi
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -fobjc-arc \
    -isystem engine/dm/host -isystem "$gl" "$staged"

sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^enum { T_FLOAT/,/^static id<MTLLibrary> sh_library(/ { /^static id<MTLLibrary> sh_library(/!p; }
        /^#define NAMES(/,/^}/p
        /^typedef struct { GLenum type; char \*src;/,/^#define SP_CHECK/p' "$original" >"$work/types.inc"
extract() {
    sed -n '/^static int g_compiles;/,/^GL(glIsProgram,/ { /^static int g_compiles;/!p; }
            /^static void shader_free(/,/^static void prog_clear(/ { /^static void prog_clear(/!p; }
            /^static void prog_clear(/,/^}/p
            /^static void prog_free(GLuint pr) {/,/^GL(glGetAttribLocation,/ { /^GL(glGetAttribLocation,/!p; }' "$1"
}
extract "$original" >"$work/reference.inc"
extract "$staged" >"$work/adapted.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for variant in reference adapted; do
    "$cc" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-variable \
        -fobjc-arc $san -I"$work" -D"FIXTURE=\"$variant.inc\"" -c native/checks/gl_capture.m -o "$work/$variant.o"
    rustc "$@" --edition 2024 --cfg test --cfg "$variant" -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        native/checks/gl_capture.rs -Clink-arg="$work/$variant.o" -l framework=Foundation -o "$work/$variant"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/$variant" >"$work/$variant.out"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin DM_TEMP="$work" \
        DM_GL_CAPTURE_PYTHON="custom python" "$work/$variant" >>"$work/$variant.out"
done
diff -u "$work/reference.out" "$work/adapted.out"
tail -1 "$work/adapted.out"
