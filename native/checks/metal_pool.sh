#!/bin/sh
# Exercise the pinned address index and its installed ABI without Metal.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_pool.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Compile the renderer's actual pool type, globals and call sites on both
# sides. Forward-declaring MTLBuffer is enough for its unretained field.
section() {
    awk '
        /^enum \{ REACH_WHOLE,/ { emit = 1 }
        /^static NSMutableArray \*g_keep/ { emit = 0 }
        /^\/\/ Address → pool index/ { emit = 1 }
        /^static int vseg_clear_skip_locked\(/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/pool.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -I"$work" native/checks/metal_pool.m "$@"
}
section "$nvn"
compile $san -o "$work/reference"
section "$stage"
compile -DFEO_HOST -c -o "$work/fixture.o"
# Link only one sanitizer runtime per executable.
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" -lobjc - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_pool.rs"] mod metal_pool;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal pool address ordering, prefix maxima and overlap probes matched 256 synthetic lifecycles'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
