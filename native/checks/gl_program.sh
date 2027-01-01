#!/bin/sh
# Differential checks of linked programs, shader source and reflection. The
# mock Metal functions can reject either stage without loading any shaders.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-program.XXXXXXXX")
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
        /^static uint32_t umin(/p
        /^static uint32_t umax(/p
        /^enum { T_FLOAT/,/T_OTHER };/p
        /^static const GLenum g_tenums/,/GL_FLOAT};/p
        /^static int is_samp(/p
        /^typedef struct { char name\[48\]; uint8_t slot,/,/} shinfo;/p
        /^typedef struct { GLenum type; char \*src;/,/^} prog_t;/p
        /^static void prog_clear(/,/^}/p' "$original" >"$work/types.inc"
extract() {
    sed -n '/^GL(glGetShaderiv,/,/^static void shader_free(/ { /^static void shader_free(/!p; }
            /^GLB(glLinkProgram,/,/^static void prog_free(/ { /^static void prog_free(/!p; }
            /^GL(glGetAttribLocation,/,/^GL(glGetProgramInfoLog,/p
            /^GL(glGetProgramInfoLog,/,/^}/ { /^GL(glGetProgramInfoLog,/!p; }' "$1"
}
sed -n '/^GL(glShaderSource,/,/^}/p' "$original" >"$work/original.inc"
sed -n '/^\/\/ GL program bridge/,/^\/\/ OpenGL ES 2.0/p' "$staged" >"$work/staged.inc"
extract "$original" >>"$work/original.inc"
extract "$staged" >>"$work/staged.inc"

cat >"$work/driver.rs" <<RS
#[path="$PWD/native/gl_shader.rs"] mod gl_shader;
#[path="$PWD/native/gl_uniform.rs"] mod gl_uniform;
#[path="$PWD/native/gl_program.rs"] mod gl_program;
RS
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Use the LLVM clang matching nightly Rust for the mixed C/Rust runtime.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib "$work/driver.rs" -o "$work/gl_program.a"
"$cc" -O2 -fobjc-arc -Wall -Wextra -Werror -mcpu="$cpu" $san -I"$work" \
    native/checks/gl_program.m "$work/gl_program.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
