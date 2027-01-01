#!/bin/sh
# Drive the original and adapted texture lifecycle with recording Metal
# descriptors and encoders. No device, shader libraries or title required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-texture.XXXXXXXX")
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

sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^static uint32_t umin(/p
        /^static uint32_t umax(/p
        /^typedef struct { GLint minf,/p
        /^#define MAXLV/,/^} tex_t;/p
        /^enum { CV_COPY,/,/^};/p
        /^static size_t fmt_pitch(/p
        /^static size_t fmt_rows(/p
        /^static int tex_faces(/p
        /^static int tex_image_cube_face(/p' "$original" >"$work/types.inc"
sed -n '/^static void lv_free(/,/^static void tex_drop(/p
        /^static int tex_make(.* {$/,/^}/p
        /^static void tex_image(.* {$/,/^}/p
        /^static void tex_storage_set(.* {$/,/^}/p
        /^static void tex_generate_mipmap(.* {$/,/^}/p' "$original" >"$work/original.inc"
sed -n '/^\/\/ GL texture lifetime/,/^static void texture_buffer_attach(/{ /^static void texture_buffer_attach(/!p; }
        /^static void tex_write(.*);$/,/^void \*dm_gl_retain_texture_2d(/{ /^void \*dm_gl_retain_texture_2d(/!p; }
        /^static void tex_clear_flush(.*);$/,/^\/\/ ---------- Render passes/p
        /^extern void feo_gl_texture_storage_set(/,/^}/p
        /^extern int feo_gl_texture_mipmap(/,/^}/p' "$staged" >"$work/adapter.inc"

cat > "$work/port.rs" <<EOF2
#[path="$PWD/native/gl_upload.rs"] mod gl_upload;
#[path="$PWD/native/gl_texture.rs"] mod gl_texture;
EOF2
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Use LLVM clang matching the nightly Rust sanitizer ABI.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib "$work/port.rs" -o "$work/gl_texture.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_texture.m "$work/gl_texture.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
