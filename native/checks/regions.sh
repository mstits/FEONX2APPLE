#!/bin/sh
# Exercise the pinned SDK observers and Rust callbacks with synthetic frames,
# profiles, page maps and files. Both runs see the same trial sequence.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-regions.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -O2 -mcpu="$cpu" $san -Wall -Werror -Wno-unused-function \
    -Iengine/dm/host -c native/checks/regions.c -o "$work/fixture.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/checks/regions.rs -Clink-arg="$work/fixture.o" -Clink-arg=-Wl,-dead_strip \
    -lframework=CoreFoundation -o "$work/check"
cd "$work"
for fault in 0 1 2 3 4; do
    for native in 0 1; do
        status=0
        env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" ./check "$native" "$fault" >"$native.out" || status=$?
        if [ "$fault" = 0 ]; then
            test "$status" = 0
        else
            test "$status" = 91
        fi
    done
    cmp 0.out 1.out
done
echo 'regions: 256 profile and bitmap trials, all 9 gates, lifecycle and fatal diagnostics matched'
