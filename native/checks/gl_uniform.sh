#!/bin/sh
# Exercise the installed GL adapter and the pinned renderer's callbacks on
# synthetic linked tables, without a GPU, window, profile or shader files.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-uniform.XXXXXXXX")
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
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -Wno-unused-function -fobjc-arc \
    -Iengine/dm/host -I"$gl" "$staged"

# Use the original record declarations for both sides. The GL guard and
# program lookup are the only host context needed by the extracted calls.
sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^static uint32_t umin(/p
        /^enum { T_FLOAT/,/} shinfo;/p
        /^    char name\[48\]; uint8_t type;/,/^} puni_t;/p
        /} pblk_t;/p
        /} pbm_t;/p' "$original" |
    sed '/^    char name\[48\]; uint8_t type;/s/^/typedef struct {/' >"$work/types.inc"
sed -n '/^static int active_uniform(/,/^\/\/ ARB assembly programs/p
        /^static void uni_write(/,/^GL(glGetUniformuiv,/p' "$original" >"$work/original.inc"
sed -n '/^\/\/ GL uniform bridge/,/^\/\/ ARB assembly programs/p
        /^extern GLenum feo_gl_uniform_write(/,/^GL(glGetUniformuiv,/p' "$staged" >"$work/staged.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_uniform.rs -o "$work/gl_uniform.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" $san -I"$work" \
    native/checks/gl_uniform.c "$work/gl_uniform.a" -Wl,-dead_strip -o "$work/check"
"$work/check"
