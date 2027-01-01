#!/bin/sh
# Exercise the renderer's exact conditional-report interface without Metal.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_reports.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage=$work/dm/gfx/nvn
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
if "$install" adapt metal_driver "$work" 2>/dev/null; then
    echo 'Accepted a repeated Metal driver adaptation' >&2
    exit 1
fi

extract() {
    awk '
        /^static int g_rc_skip;/ { emit = 1; next }
        /^\/\/ ---------- Occlusion queries/ { emit = 0 }
        /^\/\/ Only read copy sources/ { emit = 1 }
        /^\/\/ Shadows made from memory/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/reports.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -I"$work" -I"$nvn" native/checks/metal_reports.c "$@"
}
extract "$nvn"
compile $san -o "$work/reference"
extract "$stage"
compile -c -o "$work/fixture.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_reports.rs"] mod metal_reports;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal conditional counters matched 256 synthetic replay lifecycles'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$side"
    done
fi
