#!/bin/sh
# Differential test of the installed OpenGL table and capture readers.
# Extract the original loops and C ABI directly. No Metal device needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-shader.XXXXXXXX")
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
if "$install" adapt gl_state "$work" 2>/dev/null; then
    echo 'Unexpected GL revision accepted' >&2
    exit 1
fi
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -fobjc-arc \
    -isystem engine/dm/host -isystem "$gl" "$staged"

sed -n '/^#define NUNITS /p
        /^enum { T_FLOAT,/,/^ *"sampler2D",/p
        /^static int tcode(/p
        /^typedef struct { char name\[48\]; uint8_t slot,/,/^static id<MTLLibrary> sh_library(/p' \
    "$original" | sed '$d' >"$work/reference.inc"
sed -n '/^_Static_assert(sizeof(shattr)/,/^extern int feo_gl_shader_capture(/p' "$staged" >"$work/imports.inc"
sed -n '/^    static char line\[65536\]; int cap = g_nsh;/,/^    qsort(g_sh,/p' "$original" >"$work/original.inc"
sed -n '/^    if (!feo_gl_shader_table(/,/^    qsort(g_sh,/p' "$staged" >"$work/staged.inc"
capture() {
    sed -n '/^        FILE \*f = fopen(table, "r");/,/^        if (f && /p' "$1" | sed '1d'
}
capture "$original" >"$work/original_capture.inc"
capture "$staged" >"$work/staged_capture.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Use CC pointing at LLVM clang matching nightly Rust for ASan.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_shader.rs -o "$work/gl_shader.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" $san -I"$work" \
    native/checks/gl_shader.c "$work/gl_shader.a" -Wl,-dead_strip -o "$work/check"
"$work/check"
