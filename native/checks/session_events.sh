#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
for f in init start end_quit end_crash_sig end_crash_exit end_gpu_lost end_boot_failed teardown; do
    set -- "$@" "-Ddm_session_events_$f=ref_dm_session_events_$f"
done
clang -O2 -Wall -Wextra -Werror -mcpu="$cpu" "$@" -c engine/dm/host/session_events.c -o "$work/reference.o"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings --crate-type staticlib \
    native/session_events.rs -o "$work/events.a"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings native/checks/session_events.rs \
    -Clink-arg="$work/reference.o" -Clink-arg="$work/events.a" -lframework=CoreFoundation -o "$work/check"
"$work/check" "$work"
