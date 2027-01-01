#!/bin/sh
# Compile the actual draw-cache paths on either side of the renderer adapter.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_indices.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

awk '/^typedef struct .* } p_draw(_idx)?;/ {print}' "$nvn/nvn_obj.h" > "$work/draws.h"
sed -n '/^    ir_clear();/,/^    g_ir_cand =/p' "$nvn/nvn_teardown.inc" > "$work/release.h"
extract() {
    awk '
        /^enum { IR_MAX =/ { emit = 1 }
        /^\/\/ Kept conversions:/ { emit = 0 }
        /^(static inline|extern) int ix_has_index\(/ { emit = 1 }
        /^static const trst_ent \*trst_run\(/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/cache.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -I"$work" -I"$nvn" \
        native/checks/metal_indices.c "$@"
}
extract "$nvn"
compile $san -o "$work/reference"
extract "$stage"
grep -q 'extern int feo_ir_range' "$work/cache.h"
compile -c -o "$work/fixture.o"
# Use separate processes for the Apple Clang and Rust sanitizer runtimes.
rustc "$@" --edition 2024 -Dwarnings -O -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_indices.rs"] mod metal_indices;
RS
unset DM_NVN_VCONV_RANGE
for side in reference port; do
    DM_NVN_VCONV_CHECK=1 "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal direct index bounds, restart markers and GPU invalidation matched 256 synthetic lifetimes and cache rollover'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    # Alternate which implementation runs first and compare each pair's
    # answers. Timings exclude process startup and input generation.
    export DM_NVN_VCONV_CHECK=0
    i=0
    while [ "$i" -lt 200 ]; do
        if [ $((i % 2)) = 0 ]; then set -- reference port; else set -- port reference; fi
        for side in "$@"; do
            "$work/$side" "$side" "$i"
        done
        i=$((i + 1))
    done > "$work/times"
    awk '
        function record(k, v, i) {
            i = ++n[k]
            while (i > 1 && time[k, i-1] > v) { time[k, i] = time[k, i-1]; --i }
            time[k, i] = v
        }
        function median(k) { return (time[k,100] + time[k,101]) / 2 }
        {
            record($1 "scan", $2)
            record($1 "cache", $3)
            if (NR % 2 && NF == 4) answer = $4
            else if (NF != 4 || answer != $4) exit 1
        }
        END {
            if (n["referencescan"] != 200 || n["portscan"] != 200) exit 1
            printf "Index medians over 200 CPU pairs in ms, pinned / Rust. Scans %.3f / %.3f, cache %.3f / %.3f\n", \
                median("referencescan"), median("portscan"), median("referencecache"), median("portcache")
        }
    ' "$work/times"
fi
