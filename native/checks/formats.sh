#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tex=engine/dm/gfx/tex
cpu=${FEO_CPU:-native}
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib \
    native/formats.rs -o "$work/formats.a"
clang -O2 -Dnvn_fmt_to_mtl=ref_nvn_fmt_to_mtl -c "$tex/nvn_fmt_mtl.c" -o "$work/ref.o"
for test in "$tex/tests/t_fmt_mtl.m" native/checks/formats.m; do
    clang -O2 -Wall -fobjc-arc -I"$tex" "$test" "$work/ref.o" "$work/formats.a" \
        -framework Metal -framework Foundation -o "$work/test"
    "$work/test"
done
repo=$PWD
nvn="$work/dm/gfx/nvn"
mkdir -p "$nvn"
src=engine/dm/gfx/nvn/nvn_mtl.m
cp "$src" "$nvn/"
"$repo/target/release/feo-install" adapt formats "$work"
# Keep the underlying C functions as an independent reference.
awk '/^static int rb_packed_shift/ {copy=1} /^\/\/ A zero-copy buffer over/ {exit} copy' \
    "$src" > "$work/original.h"
awk '/^extern int rb_packed_shift/ {copy=1} /^\/\/ A zero-copy buffer over/ {exit} copy' \
    "$nvn/nvn_mtl.m" > "$work/replacement.h"
clang -mcpu="$cpu" -O2 -Wall -fobjc-arc -I"$tex" -I"$work" -I"$tex/../nvn/include" \
    native/checks/formats_rgb.m "$work/formats.a" -framework Metal -framework Foundation -o "$work/test"
"$work/test"
