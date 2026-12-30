#!/bin/sh
# Compare synthetic controller and keyboard sequences without physical devices.
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cpu=${FEO_CPU:-native}
host="$tmp/dm/host"
mkdir -p "$host/tests" "$tmp/dm/sanitizers"
cp engine/dm/host/*.h "$host/"
cp engine/dm/sanitizers/*.mk "$tmp/dm/sanitizers/"
for file in Makefile t_input_map.c t_pad_apple.m t_kbd_hid_mac.m; do
    cp "engine/dm/host/tests/$file" "$host/tests/"
done
lib="$tmp/libmapping.a"
rustc --edition=2024 --crate-type=staticlib -Dwarnings -O -Cpanic=abort \
    -Ctarget-cpu="$cpu" native/mapping.rs -o "$lib"

trials() {
    clang -Wall -Werror -O2 -mcpu="$cpu" -I"$host" native/checks/mapping_trials.c \
        "$@" -o "$tmp/run"
    "$tmp/run" 2>"$tmp/log" || { tail -30 "$tmp/log" >&2; exit 1; }
}
trials >"$tmp/ref"
test -s "$tmp/ref"
target/release/feo-install adapt mapping "$tmp"
# Check both the standalone app wrapper and the Rust-integrated host.
trials >"$tmp/standalone"
cmp "$tmp/ref" "$tmp/standalone"
trials -DFEO_HOST "$lib" >"$tmp/native"
cmp "$tmp/ref" "$tmp/native"
echo "200 map sequences, 51200 key transitions and gamepad masks matched the C host"

set -- check/t_input_map check/t_pad_apple check/t_kbd_hid_mac
make -C "$host/tests" -sj3 B=check "CLANG=clang -DFEO_HOST ../../../libmapping.a" "$@"
for test_case in "$@"; do
    "$host/tests/$test_case" >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    echo "$test_case passed"
done
