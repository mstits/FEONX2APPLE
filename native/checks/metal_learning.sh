#!/bin/sh
# Exercise completion logs, snapshots and writeback with memory-backed
# Objective-C buffers. Neither side links Metal or opens a device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_learning.XXXXXXXX")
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

# Stop gml_take after it releases the lock, before cache notifications
# and device allocation. Record the private diagnostic counts before the
# renderer rate limits log messages. Use the renderer's real teardown.
extract() {
    awk '
        /^typedef struct .*volatile uint32_t .*} post_op;/ { print }
        /^enum \{ GSR_N =/ { emit = 1 }
        /^static pthread_mutex_t g_gsr_mu/ { print; emit = 0 }
        /^static int post_shadow_order\(/ { emit = 1 }
        /^\/\/ A draw can name the same writable buffer/ { emit = 0 }
        /^@interface NvGmlLog :|^@implementation NvGmlLog @end/ { print }
        /^enum \{ GML_WORDS =/ { emit = 1 }
        /^    uint64_t logs = g_gml_logs,/ { print "    observe(added, shadowed, nr, unchecked);" }
        /^static uint64_t gml_take\(/ { print "static int snapshot(void) {"; taking = 1; next }
        taking && /^    int shadow = 0;/ { print "    return predict ? n : -1; }"; exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/learn.h"
    awk '
        /^    memset\(g_gml_last_sub,/ { print "static void retire(void) {"; emit = 1 }
        emit { print }
        /^    g_gml_drw_sub =/ && emit { print "}"; exit }
    ' "$nvn/nvn_teardown.inc" >> "$work/learn.h"
}

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -fobjc-arc -I"$work" -I"$nvn" \
        native/checks/metal_learning.m "$@"
}
extract "$nvn"
compile $san -framework Foundation -o "$work/reference"
extract "$stage"
compile -c -o "$work/fixture.o"
# Verify the fixture calls Rust even if the installer binary is stale.
nm -uj "$work/fixture.o" > "$work/imports"
for name in feo_gml_insert feo_gml_collect feo_gml_snapshot feo_gml_learn; do
    grep -qx "_$name" "$work/imports"
done
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" -lobjc -lframework=Foundation - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_learning.rs"] mod metal_learning;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal store learning matched 256 synthetic sessions, snapshot reuse, ring wrap and writeback after overflow'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$side"
    done
fi
