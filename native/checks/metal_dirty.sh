#!/bin/sh
# Exercise the pinned and adapted deferred write indexes with a synthetic
# sparse mapper. No device, Metal framework or buffer objects are needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_dirty.XXXXXXXX")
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
if "$install" adapt metal_driver "$work" 2>/dev/null; then
    echo 'Accepted an unexpected Metal driver revision' >&2
    exit 1
fi

# Compile the original declarations, including the unretained buffer
# field. Include the real teardown writes on each side of the comparison.
extract() {
    awk '
        /^extern _Atomic uint64_t g_nvn_vp_gen;/ { emit = 1 }
        /^static uint64_t g_ubd_deferred,/ { emit = 0 }
        /^static int ubd_lazy\(void\) {/ { emit = 1; next }
        /^static uint64_t ubd_shadow_\(/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/dirty.h"
}
sed -n '/^    g_ubd_has_copy = g_ubd_pf_n = /,/^    g_vbuf_ubd_sgen = 0; g_ubd_phys_alias_only = 0;/p' \
    "$nvn/nvn_teardown.inc" > "$work/reset.h"
test -s "$work/reset.h"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -fobjc-arc -I"$work" native/checks/metal_dirty.m "$@"
}
extract "$nvn"
compile $san -o "$work/reference"
extract "$stage"
compile -DFEO_HOST -c -o "$work/fixture.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" -lobjc - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_dirty.rs"] mod metal_dirty;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal deferred uniform index matched 256 synthetic sessions plus filter, coverage and sparse overflow'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
