#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
gfx=engine/dm/gfx
nvn="$work/dm/gfx/nvn"
tests="$work/dm/gfx/tests"
mkdir -p "$nvn" "$tests"
for header in pso_ds depth_clear border gpu_keep gmem_map; do
    cp "$gfx/nvn/nvn_$header.h" "$nvn/"
done
target/release/feo-install adapt metal_state "$work"
cp "$gfx/tests/t_gpu_keep.c" "$tests/"

# AddressSanitizer needs a Clang matching nightly Rust (e.g. LLVM 22).
san=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/gpu_keep.rs -o "$work/gpu_keep.a"
"$cc" $san -mcpu="$cpu" -O2 -Wall -Werror -c "$tests/t_gpu_keep.c" -o "$work/test.o"
nm -u "$work/test.o" | grep -q '_nvn_gpu_keep_step$'
"$cc" $san "$work/test.o" "$work/gpu_keep.a" -o "$work/upstream"
"$work/upstream"

# Compile all ten inline definitions from the original header as the oracle.
build_reference() {
    set --
    for name in min longer scripted spin sustain_start sustain_end cap try_clear period step; do
        set -- "$@" "-Dnvn_gpu_keep_$name=ref_nvn_gpu_keep_$name"
    done
    "$cc" $san -mcpu="$cpu" -O2 -Wall -Werror -x c -Dstatic= -Dinline= "$@" \
        -I"$gfx/nvn" -c - -o "$work/ref.o" <<'C'
#include <stddef.h>
#include "nvn_gpu_keep.h"
_Static_assert(sizeof(nvn_gpu_keep) == 176 && _Alignof(nvn_gpu_keep) == 8, "keeper layout");
_Static_assert(offsetof(nvn_gpu_keep, state) == 52 && offsetof(nvn_gpu_keep, sustain) == 92, "state");
_Static_assert(offsetof(nvn_gpu_keep, t_block) == 136 && offsetof(nvn_gpu_keep, rearms) == 172, "sustain");
C
}
build_reference
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    native/checks/gpu_keep.rs -Clink-arg="$work/ref.o" -Clink-arg="$work/gpu_keep.a" -o "$work/check"
"$work/check"
