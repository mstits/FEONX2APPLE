#!/bin/sh
# Run the pinned and the adapted encoder with the same synthetic context,
# recording complete cache keys, descriptor fields and ordered Metal calls.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-encoder.XXXXXXXX")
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

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_encoder.rs -o "$work/gl_encoder.a"

build() {
    sed -n '/^typedef uint32_t GLenum/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^#define NUBO/p
        /^typedef struct { GLuint name; .*_bind_t;/p
        /^typedef struct { char name\[48\]; uint8_t slot, type; } shattr;/p
        /^typedef struct { uint8_t on, size, norm, bind;/,/^typedef struct .* } vao_t;/p
        /^typedef struct { GLenum func, fail,/,/^static void state_release_objects/ {
            /^static void state_release_objects/!p
        }
        /^static struct { GLuint fb; .* } P;/p
        /^static struct { void \*pso; void \*dss;/p
        /^static struct { int bits; .* } g_pend_clear;/p
        /^static void enc_reset(/p' "$1" >"$work/layout.inc"
    printf 'typedef struct {\n' >>"$work/layout.inc"
    sed -n '/^    uint32_t vf\[16\];/,/^typedef struct { pkey_t k; void \*pso; } pent_t;/p' "$1" >>"$work/layout.inc"

    sed -n '/^\/\/ ---------- Pipelines/,/^\/\/ ---------- Fixed function/ {
            /^static int vtype_bytes(/d
            p
        }
        /^enum { FEO_VIEWPORT/,/^static void enc_state(/ {
            /^static void enc_state(/!p
        }
        /^static void enc_state(/,/^}/p' "$1" >"$work/entries.inc"

    # Keep the key and scissor calculations from clear_quad, recording
    # them instead of compiling shaders or submitting a draw.
    sed -n '/^static void clear_quad(/,/^}/p' "$1" >"$work/quad-source.inc"
    sed -n '/^        MTLPixelFormat pf = P.cpf/,/^        id<MTLRenderPipelineState> pso = nil;/ {
            /^        id<MTLRenderPipelineState> pso = nil;/!p
        }
        /^        int d_clr =/,/^        uint32_t dkey =/p
        /^        id<MTLRenderCommandEncoder> e = g_enc;/p
        /^        int sc\[4\] =/,/^        \[e setScissorRect:/p
        /^        \[e setScissorRect:quad.scissor\];/p' "$work/quad-source.inc" >"$work/quad.inc"
    sed -n '/^typedef struct { unsigned bits; uint8_t colors, action; } feo_gl_clear;/,/^extern void feo_gl_encoder_merge(/p
        /^static void clear_buffers(/,/^}/p' "$1" >"$work/clear.inc"

    # Separate the key path from the vertex-upload side effects in draw_setup.
    sed -n '/^    pkey_t k;/,/^    id<MTLRenderPipelineState> pso = pso_get/p' "$1" >"$work/setup.inc"
    sed -n '/^    pkey_t k;/,/^    id<MTLBuffer> cbuf/ {
        /^    id<MTLBuffer> cbuf/!p
    }' "$work/setup.inc" >"$work/key.inc"
    if [ "$2" = original ]; then
        sed -n '/^static vbind_t \*vb_of(/p' "$1" >>"$work/layout.inc"
        sed -n '/^    for (int i = 0; i < vs->na;/,/^            k.stride\[s\] =/p' "$work/setup.inc" >>"$work/key.inc"
        printf '    }\n' >>"$work/key.inc"
        sed -n '/^    for (int i = 0; i < NGL_COLORS; i++) if (P.cpf/,/^    if (k.blend)/p' "$work/setup.inc" >>"$work/key.inc"
    else
        grep -q 'feo_gl_encoder_key' "$work/key.inc"
        grep -q 'feo_gl_encoder_changes' "$work/entries.inc"
        grep -q 'feo_gl_encoder_quad' "$work/quad.inc"
        grep -q 'feo_gl_encoder_merge(&g_pend_clear' "$work/clear.inc"
    fi
    label=$2
    shift 2
    "$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
        native/checks/gl_encoder.m "$@" -Wl,-dead_strip -framework Foundation -o "$work/$label"
    "$work/$label" >"$work/$label.bin"
}
build "$original" original
build "$staged" adapted "$work/gl_encoder.a"
cmp "$work/original.bin" "$work/adapted.bin"
echo 'GL encoder: 512 pipeline and depth cases, 2048 encoder updates, 2048 clears, cache hits and overflow'
