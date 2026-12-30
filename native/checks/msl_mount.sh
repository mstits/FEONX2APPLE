#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
for api in info has read map teardown; do
    set -- "$@" "-Ddm_msl_trailer_$api=ref_$api"
done
clang -mcpu="$cpu" -Wall -Werror -Wno-unused-function -O2 "$@" \
    -c engine/dm/gfx/nvn/msl_mount.c -o "$work/reference.o"
rustc --edition 2024 -O -Dwarnings -Ccodegen-units=1 -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/reference.o" --emit="obj=$work/check.o,link=$work/check" \
    native/checks/msl_mount.rs
nm -m "$work/check.o" > "$work/symbols"
for api in info has read map teardown; do
    grep -q "private external _dm_msl_trailer_$api\$" "$work/symbols"
done
env -i HOME="$work" TMPDIR="$work" "$work/check" "$work"
