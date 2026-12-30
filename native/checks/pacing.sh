#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cpu=${FEO_CPU:-native}
repo=$PWD
nvn="$tmp/dm/gfx/nvn"
tests="$tmp/dm/gfx/tests"
mkdir -p "$nvn" "$tests"
for name in nvn_pace.h nvn_link_latch.h nvn_link_drain.h; do
    cp "engine/dm/gfx/nvn/$name" "$nvn/"
done
"$repo/target/release/feo-install" adapt pacing "$tmp"
if "$repo/target/release/feo-install" adapt pacing "$tmp" 2>/dev/null; then
    echo 'Modified header accepted' >&2
    exit 1
fi
for name in t_pace.c t_link_latch.c t_link_drain.c; do
    cp "engine/dm/gfx/tests/$name" "$tests/"
done
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib native/pacing.rs -o "$tmp/pacing.a"
for test in "$tmp"/dm/gfx/tests/*.c; do
    clang -mcpu="$cpu" -O2 -Wall -Werror "$test" "$tmp/pacing.a" -o "$tmp/check"
    "$tmp/check"
done
set --
for symbol in nvn_link_tick_period nvn_period_hz nvn_screen_too_slow nvn_pace nvn_pace_follow \
              nvn_link_latch_reach nvn_link_latch_wait nvn_link_latch_check nvn_link_drain_spare \
              nvn_link_latch_spare nvn_link_drain_next; do
    set -- "$@" "-D$symbol=ref_$symbol"
done
clang -mcpu="$cpu" -O2 -Wall -Werror -x c -Dstatic= -Dinline= "$@" \
    -include engine/dm/gfx/nvn/nvn_pace.h -include engine/dm/gfx/nvn/nvn_link_drain.h \
    -c /dev/null -o "$tmp/reference.o"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings native/checks/pacing.rs \
    -Clink-arg="$tmp/reference.o" -Clink-arg="$tmp/pacing.a" -o "$tmp/check"
"$tmp/check"
