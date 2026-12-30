#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
gfx=engine/dm/gfx
# For the differential ASan run use a clang matching nightly Rust.
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
set --
for symbol in pso_ds_pair pso_ds_valid pso_color_valid pso_color_int_kind \
              pso_formats_valid nvn_depth16_clear_value; do
    set -- "$@" "-D$symbol=ref_$symbol"
done
# Include system headers before exporting the pinned inline definitions.
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -x c -I"$gfx/nvn" "$@" \
    -c -o "$work/ref.o" - <<'C'
#include <stdint.h>
#include <math.h>
#define static
#define inline
#include "nvn_pso_ds.h"
#include "nvn_depth_clear.h"
C
set --
if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address -Coverflow-checks=yes; fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib native/pipeline.rs -o "$work/pipeline.a"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/pipeline.rs -Clink-arg="$work/ref.o" -Clink-arg="$work/pipeline.a" \
    -o "$work/check"
"$work/check"
if [ -n "$san" ]; then exit 0; fi

# Exercise just these two adapted headers in the original renderer. Keep all
# Makefile outputs, generated shaders and runtime files in the temporary tree.
stage="$work/stage/dm/gfx/nvn"
tests="$work/dm/gfx/tests"
host="$work/dm/host"
mkdir -p "$stage" "$tests" "$host/gen/msl-macosx"
for name in pso_ds depth_clear border gpu_keep gmem_map; do
    cp "$gfx/nvn/nvn_$name.h" "$stage/"
done
target/release/feo-install adapt metal_state "$work/stage"
cp -R "$gfx/nvn" "$gfx/tex" "$gfx/msl_mount.h" "$work/dm/gfx/"
cp "$stage/nvn_pso_ds.h" "$stage/nvn_depth_clear.h" "$work/dm/gfx/nvn/"
clang -std=c11 -O2 -shared -fPIC -I"$work/dm/gfx/nvn" -I"$work/dm/gfx/nvn/include" \
    engine/dm/tools/prewarm_skey.c -o "$work/prewarm_skey.dylib"
cp engine/dm/host/*.h engine/dm/host/game_profile.c engine/dm/host/crash.c \
    engine/dm/host/hle_bigstack.c "$host/"
for name in Makefile t_host_stubs.c t_pso_skey.m t_pso_depth_stencil.m t_depth16_clear.m; do
    cp "$gfx/tests/$name" "$tests/"
done
clang -mcpu="$cpu" -O2 -Wall -Wno-unused-function -fobjc-arc -I"$host" \
    -I"$work/dm/gfx/nvn/include" "$tests/t_pso_skey.m" "$work/pipeline.a" \
    -framework Foundation -o "$work/skey"
"$work/skey"
target/release/feo-compile metal --sdk macosx --min 26.6 \
    "$host/gen/msl-macosx/host_msl_gen.h" "$gfx"/msl/*.metal
cd "$tests"
if ! make -s -j4 -f Makefile -f - -o ../../host/gen/msl-macosx/host_msl_gen.h \
    OPT=-O0 DEBUG="-mcpu=$cpu" OBJ_DIR=build/obj t_depth16_clear t_pso_depth_stencil \
    >"$work/build.log" 2>&1 <<'MAKE'
FW += ../../../pipeline.a
MAKE
then
    tail -60 "$work/build.log" >&2
    exit 1
fi
nm -u build/obj/t/t_depth16_clear.m.o | grep -q '_nvn_depth16_clear_value$'
nm -u build/obj/t/t_pso_depth_stencil.m.o >"$work/imports"
for symbol in pso_ds_pair pso_ds_valid pso_color_valid pso_color_int_kind pso_formats_valid; do
    grep -q "_${symbol}$" "$work/imports"
done
run_metal() {
    "$@" >"$work/metal.log" 2>&1 || { tail -40 "$work/metal.log" >&2; exit 1; }
    tail -1 "$work/metal.log"
}
export HOME="$work" MTL_DEBUG_LAYER=1
run_metal ./t_depth16_clear
for threaded in 0 1; do
    for compiler in 0 1; do
        DM_NVN_ENC_THREAD="$threaded" DM_PSO_MTL4="$compiler" run_metal ./t_pso_depth_stencil
    done
done
