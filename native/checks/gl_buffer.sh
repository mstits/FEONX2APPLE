#!/bin/sh
# Compare GL buffer object transitions, memory, errors and wait order. The
# Metal and queue receivers are synthetic, no device or window is opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-buffer.XXXXXXXX")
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
grep -q '^extern GLenum feo_gl_buffer_run(' "$staged"
grep -q '^extern void [*]feo_gl_names_io(' "$staged"
grep -q '^extern feo_wait_plan feo_gl_buffer_sync_plan(' "$staged"
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -Wno-unused-function -fobjc-arc \
    -Iengine/dm/host -I"$gl" "$staged"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_buffer.rs -o "$work/gl_buffer.a"

sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^#define NUBO/p
        /^#define NAMES(/p
        /^typedef struct { __strong id<MTLBuffer> mb; size_t size;/,/^}/p
        /^typedef struct { uint8_t on, size, norm, bind;/,/^typedef struct .* } vao_t;/p' "$original" >"$work/types.inc"
build() {
    # Only the pinned handlers still allocate names in C.
    if [ "$1" = "$original" ]; then
        sed -n '/^static uint32_t name_new(/,/^}/p' "$original" >"$work/calls.inc"
    else
        : >"$work/calls.inc"
    fi
    sed -n '/^\/\/ ---------- Buffers and vertex arrays/,/^GL(glFlushMappedNamedBufferRange,/p
        /^GL(glFlushMappedNamedBufferRange,/,/^}/ {
            /^GL(glFlushMappedNamedBufferRange,/!p
        }' "$1" >>"$work/calls.inc"
    sed -n '/^\/\/ ---------- Sync objects/,/^GL(glGenVertexArrays,/ {
            /^GL(glGenVertexArrays,/!p
        }' "$1" >"$work/sync.inc"
    out=$2
    shift 2
    "$cc" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san -I"$work" \
        native/checks/gl_buffer.m "$@" -Wl,-dead_strip -framework Foundation -framework CoreFoundation -o "$work/$out"
    "$work/$out" >"$work/$out.bin"
}
build "$original" reference
build "$staged" adapted -DADAPTED "$work/gl_buffer.a"
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL buffers matched 2,048 storage and mapping sequences and 1,024 fence sequences'
