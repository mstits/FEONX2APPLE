#!/bin/sh
# Compare pending mip-level updates, storage and texture clears.
# Mock the renderer and keep the original format geometry.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-upload.XXXXXXXX")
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

sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^static uint32_t umax(/p
        /^typedef struct { GLint minf,/p
        /^#define MAXLV/,/^} tex_t;/p
        /^enum { CV_COPY,/,/^};/p
        /^static size_t fmt_pitch(/p
        /^static size_t fmt_rows(/p
        /^static int tex_faces(/p
        /^typedef struct .*} teximg_args;/p
        /^typedef struct .*} tex3d_args;/p
        /^typedef struct .*} compressed_args;/p
        /^static uint32_t tex_max_levels(/,/^}/p
        /^static int tex_unsized_ifmt(/,/^}/p' "$original" >"$work/types.inc"
extract() {
    sed -n '/^static void teximg_impl(.* {$/,/^}$/p
            /^static void tex3d_impl(.* {$/,/^}$/p
            /^GLB(glTextureStorage2D,/,/^}$/p
            /^GLB(glClearTexImage,/,/^}$/p
            /^static void compressed_impl(.* {$/,/^}$/p' "$1"
}
extract "$original" >"$work/original.inc"
sed -n '/^typedef struct .*} teximg_args;/,/^static void teximg_impl(/ {
        /^typedef struct .*} teximg_args;/d
        /^static void teximg_impl(/!p
        }
        /^extern GLenum feo_gl_upload_storage(/p
        /^extern GLenum feo_gl_texture_clear(/,/^GLB(glClearTexImage,/ { /^GLB(glClearTexImage,/!p; }
        /^extern GLenum feo_gl_texture_upload3(/p
        /^extern GLenum feo_gl_texture_compressed(/p' "$staged" >"$work/staged.inc"
extract "$staged" >>"$work/staged.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat > "$work/port.rs" <<EOF
#[path="$PWD/native/gl_upload.rs"] mod gl_upload;
#[path="$PWD/native/gl_texture.rs"] mod gl_texture;
EOF
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib "$work/port.rs" -o "$work/gl_upload.a"
"$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
    native/checks/gl_upload.m "$work/gl_upload.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
