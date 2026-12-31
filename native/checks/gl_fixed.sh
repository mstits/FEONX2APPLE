#!/bin/sh
# Compare both GL entry paths, including draw uniforms on a recording encoder.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-fixed.XXXXXXXX")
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

# Share pinned enums, context layout and the vertex array helper. Keep both
# implementations' diagnostics and draw calls, mocking only their receivers.
sed -n '/^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^static uint32_t umax(/p
        /^#define MAXLV /p
        /^enum { F_RGBA8,/,/F_N };/p
        /^typedef struct { uint8_t on, size, norm, bind;/,/} vao_t;/p
        /^static int vtype_bytes(/p
        /^enum { GL_MODELVIEW =/,/^} F;/p
        /^typedef struct { float mvp\[/p
        /^typedef struct { int32_t tex, env,/p' "$original" >"$work/layout.inc"
sed -n '/^static void va_format(/p
        /^static void va_pointer(/,/^}/p
        /^static void m_ident(/,/^\/\/ The layer.s program:/p
        /^static int ff_texture_complete(/,/^}/p
        /^static void ff_bind(/,/^}/p
        /^static void ff_pointer(/,/^\/\/ ---------- Textures/p' "$original" >"$work/reference.inc"
sed -n '/^typedef __typeof__(F) feo_fixed;/,/^\/\/ The layer.s program:/p
        /^static const float \*ff_current(/,/^static int g_ff_failed;/ {
            /^static const float \*ff_current(/d
            /^static int g_ff_failed;/d
            p
        }
        /^typedef struct { int index; uint32_t norm;/,/^\/\/ ---------- Textures/p' "$staged" >"$work/adapter.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_fixed.rs -o "$work/gl_fixed.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_fixed.m "$work/gl_fixed.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
