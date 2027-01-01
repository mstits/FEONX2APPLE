#!/bin/sh
# Compare real guarded-handler bodies with identical Rust-driven state changes.
# No window, graphics device, framework allocation or guest is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-framebuffer.XXXXXXXX")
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

# Reuse pinned allocation and ownership helpers on both sides. The raster
# comparison independently checks completeness and draw/read buffer selection.
sed -n '/^typedef uint32_t GLenum/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^#define NAMES(T,/,/^\/\/ use: serial of the last command buffer/ {
            /^\/\/ use: serial of the last command buffer/!p
        }
        /^typedef struct { GLint minf,.*} samp_p;/,/^} tex_t;/p
        /^typedef struct { int fmt; GLint ifmt;/,/^static fb_t \*fb_of(/ {
            /^static GLuint rb_new(/d
            /^static rb_t \*rb_at(/d
            p
        }
        /^enum { WIN_COLOR_BITS =/p
        /^enum { K_COL,/,/^};/p
        /^static void tex_init_params(/,/^}/p
        /^static void rb_free(/,/^static NSUInteger texture_buffer_limit(/ {
            /^static NSUInteger texture_buffer_limit(/!p
        }' "$original" >"$work/layout.inc"

build() {
    src=$1
    label=$2
    shift 2
    sed -n '/^static GLuint rb_new(/p
            /^static rb_t \*rb_at(/p
            /^static void fb_detach_obj(/,/^}/p
            /^static uint8_t draw_colors(/,/^static __strong id<MTLRenderPipelineState> g_clr_cache/ {
                /^static __strong id<MTLRenderPipelineState> g_clr_cache/!p
            }
            /^static const uint8_t g_format_bits/,/^static GLint framebuffer_component_bits(/ {
                /^static GLint framebuffer_component_bits(/!p
            }
            /^static GLint framebuffer_component_bits(/,/^}/p
            /^\/\/ ---------- Framebuffers and renderbuffers/,/^GL(glIsFramebuffer,/p
            /^GL(glGenRenderbuffers,/,/^GL(glIsRenderbuffer,/p
            /^GL(glGetRenderbufferParameteriv,/,/^}/p
            /^static void fb_attach_obj(/,/^\/\/ glBlitFramebuffer of colour/p' "$src" >"$work/functions.inc"
    if [ "$label" = reference ]; then
        sed -n '/^static int color_is_uint(/p
            /^static int color_index(/,/^}/p
            /^static int att_same(.* { return /p' "$src" >"$work/host.inc"
    else
        sed -n '/^typedef struct feo_gl_fb_host {/,/^extern const att_t \*feo_gl_fb_color(/p
                /^enum { FB_LAYER,/p' "$src" >"$work/host.inc"
        grep -q feo_gl_fb_attach "$work/functions.inc"
    fi
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --crate-type=staticlib native/checks/gl_framebuffer.rs -o "$work/cases.a"
    "$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
        native/checks/gl_framebuffer_bridge.m "$work/cases.a" -Wl,-dead_strip -framework Foundation -o "$work/$label"
    DM_GL_FBLOG=1 "$work/$label" >"$work/$label.bin"
}

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
build "$original" reference "$@"
build "$staged" adapted "$@" --cfg adapted
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL framebuffer: 512 object lifetime, attachment, detach and component query sequences matched'
