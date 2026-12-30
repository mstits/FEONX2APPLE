#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
gfx=engine/dm/gfx
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Export the pinned inlines under reference names for the paired Rust test.
set --
for fn in nvn_hm_init nvn_hm_hash nvn_hm_grow nvn_hm_get nvn_hm_put nvn_hm_del nvn_hm_clear nvn_ft_hash; do
    set -- "$@" "-D$fn=ref_$fn"
done
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -x c -I"$gfx/nvn" "$@" \
    -c -o "$work/reference.o" - <<'C'
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#define static
#define inline
#include "nvn_hmap.h"
#include "nvn_ft_hash.h"
C
set --
if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address -Coverflow-checks=yes; fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/metal_helpers.rs -o "$work/metal_helpers.a"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    native/checks/metal_helpers.rs -Clink-arg="$work/reference.o" \
    -Clink-arg="$work/metal_helpers.a" -o "$work/check"
"$work/check"
if [ -n "$san" ]; then exit 0; fi

# Compile both upstream tests and the real texture poller in a disposable
# tree. No generated artifacts or game profile are needed from the engine.
tests="$work/dm/gfx/tests"
host="$work/dm/host"
mkdir -p "$tests" "$host/gen/msl-macosx"
cp -R "$gfx/nvn" "$gfx/tex" "$gfx/msl_mount.h" "$work/dm/gfx/"
target/release/feo-install adapt metal_helpers "$work"
if target/release/feo-install adapt metal_helpers "$work" 2>/dev/null; then
    echo 'Unexpected replay header revision accepted' >&2
    exit 1
fi
for test in t_hmap t_ft_hash; do
    cp "$gfx/tests/$test.c" "$tests/"
    clang -mcpu="$cpu" -Wall -Wextra -Werror -O2 "$tests/$test.c" "$work/metal_helpers.a" -o "$work/$test"
    "$work/$test"
done
cp engine/dm/host/*.h engine/dm/host/game_profile.c engine/dm/host/crash.c engine/dm/host/hle_bigstack.c "$host/"
cp "$gfx/tests/Makefile" "$gfx/tests/t_cpu_tex.m" "$gfx/tests/t_host_stubs.c" "$tests/"
target/release/feo-compile metal --sdk macosx --min 26.6 \
    "$host/gen/msl-macosx/host_msl_gen.h" "$gfx"/msl/*.metal
cd "$tests"
if ! make -s -j4 -f Makefile -f - -o ../../host/gen/msl-macosx/host_msl_gen.h \
    GAME= OPT=-O0 DEBUG="-mcpu=$cpu" OBJ_DIR=build/obj t_cpu_tex \
    >"$work/build.log" 2>&1 <<'MAKE'
FW += ../../../metal_helpers.a
MAKE
then
    tail -60 "$work/build.log" >&2
    exit 1
fi
nm -u build/obj/t/t_cpu_tex.m.o >"$work/imports"
for fn in nvn_ft_hash nvn_hm_get nvn_hm_put nvn_hm_del nvn_hm_clear; do
    grep -q "_${fn}$" "$work/imports"
done
HOME="$work" MTL_DEBUG_LAYER=1 ./t_cpu_tex --metal >"$work/metal.log" 2>&1 \
    || { tail -40 "$work/metal.log" >&2; exit 1; }
grep -E 'Metal device |lookups of serials|t_cpu_tex:' "$work/metal.log"
