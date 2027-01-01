#!/bin/sh
# Compare the actual replay switch and binding state. Sparse translation
# uses deterministic callbacks so the fixture needs no Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_bindings.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
if "$install" adapt metal_driver "$work" 2>/dev/null; then
    echo 'Accepted an unexpected Metal driver revision' >&2
    exit 1
fi

extract() {
    awk '
        /^#define NTEX / { print }
        /^static inline .*uint64_t nvn_sparse_gen_fast\(/ { print }
        /^static inline int ubd_sparse_fast_ok\(/ { print }
        /^static inline void bh_fresh\(/, /^}/ { print }
        /^\/\/ ---------- Draw state ----------/, /^} S;/ { print }
        /^static inline int resource_range_fits\(/, /^}/ { print }
        /^static uint64_t g_args_seq = / { emit = 1 }
        /^static uint64_t g_vattr_gen = / { emit = 0 }
        /^static uint32_t g_vbuf_unaligned_mask = / { emit = 1 }
        /^static inline void args_dirty_(ubo|as|cprog)\(/ { next }
        /^\/\/ NVN permits byte-aligned vertex streams/ { emit = 0 }
        /^static inline void state_vbuf_range\(/ { emit = 1 }
        /^static inline void state_bind_program\(/ { emit = 0 }
        /^        case OP_BIND_VBUF1: state_bind_vbuf1/ {
            print "static void replay(uint32_t op, const void *a) { switch (op) {"
            emit = 1
        }
        /^        case OP_BIND_IMG: / && emit {
            print "default: abort(); } }"
            exit
        }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/bindings.h"
}

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror \
        -I"$work" -I"$nvn" -I"$nvn/include" -Iengine/dm/host \
        native/checks/metal_bindings.c "$@"
}
extract "$nvn"
compile $san -o "$work/reference"
extract "$stage"
compile -c -o "$work/fixture.o"
# Fail if a stale installer would compare the pinned C routines to themselves.
nm -uj "$work/fixture.o" > "$work/imports"
for name in dirty dirty_ranges handles ssbo ubo vertex; do
    grep -qx "_feo_bind_$name" "$work/imports"
done
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_bindings.rs"] mod metal_bindings;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal binding values, generations and sparse callback traces matched 256 synthetic replay sessions'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
