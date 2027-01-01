#!/bin/sh
# Compare texture names, references and callbacks without a GPU.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-texture-bind.XXXXXXXX")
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
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -fobjc-arc \
    -isystem engine/dm/host -isystem "$gl" "$staged"

sed -n '/^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^enum { F_RGBA8,/,/F_N };/p' "$original" >"$work/enums.inc"
sed -n '/^static uint32_t name_new(/,/^}/p
        /^static void \*name_at(/,/^}/p
        /^static tex_t \*tex_of(/,/^static tex_t \*tex_at(/p
        /^static tex_bind_t \*unit_slot(/,/^static tex_t \*bound_tex(/p' "$original" >"$work/objects.inc"
bindings() {
    sed -n '/^GL(glGenTextures,/,/^GL(glTextureBuffer,/p
            /^GL(glTextureBuffer,/,/^}/ { /^GL(glTextureBuffer,/!p; }' "$1"
}
bindings "$original" >"$work/original.inc"
bindings "$staged" >"$work/adapter.inc"
grep -q "^    feo_gl_texture_bind_many(" "$work/adapter.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Use a CC matching Rust nightly, e.g. LLVM 22.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_sampler.rs -o "$work/gl_sampler.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" $san -I"$work" \
    native/checks/gl_texture_bind.c "$work/gl_sampler.a" -Wl,-dead_strip -o "$work/check"
"$work/check"
