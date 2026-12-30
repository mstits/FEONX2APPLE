#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
repo=$PWD
cpu=${FEO_CPU:-native}
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)

# For the differential ASan run use a clang matching nightly Rust.
case ${FEO_SANITIZER:-} in
    "") flags=; set -- ;;
    address) flags=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -mcpu="$cpu" -O2 $flags -Wall -Werror -x c -c - -o "$work/reference.o" <<'C'
#include "engine/dm/gfx/nvn/nvn_border.h"
int ref_nvn_border(const float *color, const uint8_t *wrap, int reduction,
                   int *nearest, int *twin, float *weights) {
    return nvn_border(color, wrap, reduction, nearest, twin, weights);
}
C
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib native/border.rs -o "$work/border.a"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/border.rs -Clink-arg="$work/reference.o" -Clink-arg="$work/border.a" -o "$work/check"
"$work/check"
if [ -n "$flags" ]; then exit 0; fi

# Run the upstream sampler registry and specialization fixture with only the
# border selector replaced. All generated headers and objects stay in work.
gfx="$work/dm/gfx"
staged="$work/staged/dm/gfx/nvn"
mkdir -p "$staged" "$gfx/tests" "$work/dm/host"
for name in pso_ds depth_clear border gpu_keep gmem_map; do
    cp "engine/dm/gfx/nvn/nvn_$name.h" "$staged/"
done
target/release/feo-install adapt metal_state "$work/staged"
cp -R engine/dm/gfx/nvn engine/dm/gfx/tex engine/dm/gfx/msl_mount.h "$gfx/"
cp "$staged/nvn_border.h" "$gfx/nvn/"
cp engine/dm/host/*.h engine/dm/host/game_profile.c engine/dm/host/crash.c \
    engine/dm/host/hle_bigstack.c "$work/dm/host/"
cp engine/dm/gfx/tests/Makefile engine/dm/gfx/tests/t_border.m engine/dm/gfx/tests/t_host_stubs.c "$gfx/tests/"
(
    cd engine/dm/host
    "$repo/target/release/feo-compile" metal --sdk macosx --min 26.6 \
        "$work/host_msl_gen.h" ../gfx/msl/*.metal
)
printf '\nt_border: ../../../border.a\n' >>"$gfx/tests/Makefile"
make -s -j4 -C "$gfx/tests" GAME= MSL_H=../../../host_msl_gen.h -o ../../../host_msl_gen.h \
    OBJ_DIR=build/obj OPT=-O0 DEBUG="-mcpu=$cpu" t_border >"$work/build.log" 2>&1 \
    || { cat "$work/build.log" >&2; exit 1; }
nm -u "$gfx/tests/build/obj/t/t_border.m.o" | grep -q '_nvn_border$'
"$gfx/tests/t_border" --cpu
(
    cd engine/dm/gfx/tests
    python3 -B -c 'from test_dmsh_border import KERNEL, border_emu; print(border_emu(KERNEL))' >"$work/kernel.metal"
)
MTL_DEBUG_LAYER=1 "$gfx/tests/t_border" "$work/kernel.metal"
