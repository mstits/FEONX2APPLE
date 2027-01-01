#!/bin/sh
# Compare only CPU-side write tracking. No framework or Metal device is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_pending.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
src=engine/dm/gfx/nvn/nvn_mtl.m
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$src" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Keep the real reset and inline update code. Skip notifications to the
# shader, counter, shadow and vertex caches, which live outside these tables.
extract() {
    awk '
        /^enum \{ PEND_HB_BITS/ { emit = 1 }
        /^static void drw_note\(/ { emit = 0 }
        /^static int gwi_covers\(/ { emit = 1 }
        /^static int ubd_dirty\(/ { emit = 0 }
        /^static int sbw_record_range\(|^extern int feo_sbw_record\(/ { emit = 1 }
        /^typedef struct .*lo, n, sub, fence,/ { emit = 0 }
        /^static int sbw_hits\(|^extern int feo_sbw_hits\(/ { emit = 1 }
        /^\/\/ The bytes a writable storage binding/ { emit = 0 }
        /^static inline unsigned pend_bucket\(/ { emit = 1 }
        /^static void vc_gpu_write\(/ { emit = 0 }
        /^static int pend_put\(|^extern int feo_pend_put\(/ { emit = 1 }
        /^static int pend_add\(/ { emit = 0 }
        /^static int pend_chains\(/ { emit = 1 }
        emit && /^static id g_cb;/ { exit }
        emit { print }
    ' "$1" > "$work/pending.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -fobjc-arc -I"$work" native/checks/metal_pending.m "$@"
}
pair() {
    extract "$src"
    compile $san $flags -o "$work/reference"
    extract "$stage/nvn_mtl.m"
    compile $flags -c -o "$work/fixture.o"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/fixture.o" -lobjc - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_pending.rs"] mod metal_pending;
RS
    for side in reference port; do
        "$work/$side" > "$work/$side.out"
    done
    cmp "$work/reference.out" "$work/port.out"
}
flags=
pair "$@"
echo 'Metal intervals, page writes and pending queries matched 256 synthetic submissions'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    # Recheck and time the production path without per-probe callbacks.
    flags=-DFEO_TIMING
    pair
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
