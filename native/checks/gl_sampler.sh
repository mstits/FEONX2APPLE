#!/bin/sh
# Compare both GL implementations under ARC with a recording sampler device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-sampler.XXXXXXXX")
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
        /^static uint32_t umin(/p
        /^typedef struct { GLint minf, magf, ws, wt, wr, cmode,/,/^ *\.aniso =/p
        /^typedef struct { samp_p sp; unsigned refs;/,/} so_bind_t;/p' "$original" >"$work/layout.inc"
sed -n '/^static uint32_t name_new(/,/^}/p
        /^static so_t \*so_of(/,/^static GLuint so_new(/p' "$original" >"$work/objects.inc"
sed -n '/^static MTLSamplerAddressMode wrap_of(/,/^}/p
        /^static MTLTextureSwizzleChannels tex_swz(/,/^static void lv_free(/{ /^static void lv_free(/!p; }
        /^static int samp_param(/,/^GL(glSamplerParameteriv,/p
        /^GL(glSamplerParameteriv,/,/^}/ { /^GL(glSamplerParameteriv,/!p; }' "$original" >"$work/original.inc"
sed -n '/^\/\/ GL sampler selection/,/^\/\/ GL texture lifetime/{ /^\/\/ GL texture lifetime/!p; }
        /^\/\/ GL sampler parameters and binding/,/^GL(glSamplerParameteriv,/p' "$staged" >"$work/adapter.inc"
sed -n '/^    for (int i = 0; i < g_nsamp_cache;/,/^    g_nsamp_cache = 0;/p' \
    "$gl/hle_gl_teardown.inc" >"$work/release.inc"
grep -q "^    if (!feo_gl_sampler_select(" "$work/adapter.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Use a CC matching Rust nightly, e.g. LLVM 22.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_sampler.rs -o "$work/gl_sampler.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_sampler.m "$work/gl_sampler.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
