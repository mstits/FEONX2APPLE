#!/bin/sh
# Check the installed GL adapter and the pinned Objective-C pixel transfer
# functions in one process. No GPU, window, profile or title is required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-state.XXXXXXXX")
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
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -Wno-unused-function -fobjc-arc \
    -Iengine/dm/host -I"$gl" "$staged"

# Share the Metal format table and enums. Extract both sets of transfer
# functions verbatim, isolating them from unrelated GL globals and dispatch.
sed -n '/^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^\/\/ ---------- Formats/,/^\/\/ internal format (+ format/p' "$original" >"$work/formats.inc"
sed -n '/^    int unpack_align,/,/^    uint32_t palette/p' "$original" >"$work/fields.inc"
sed -n '/^static int fmt_pick(/,/^\/\/ ---------- Textures/p
        /^GL(glPixelStorei,/,/^GL(glGetError,/p
        /^static int sub_cv(/,/^}/p
        /^\/\/ One scalar of pixel-transfer data/,/^\/\/ glClearTexImage (GL 4.4)/p' "$original" >"$work/original.inc"
sed -n '/^#define STFACE0/,/^#define NCLIP/p' "$staged" >"$work/store.inc"
sed -n '/^static size_t fmt_pitch(/,/^\/\/ ---------- Textures/p
        /^extern int feo_gl_store_param(/,/^GL(glGetError,/p' "$staged" >"$work/staged.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_state.rs -o "$work/gl_state.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_state.m "$work/gl_state.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
