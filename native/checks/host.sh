#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
repo=$PWD
runtime=${1:-"$HOME/Library/Application Support/NX2AppleRust/runtime"}
tree=$(cd "$runtime" && pwd -P)
host="$tree/dm/host"
gfx="$tree/dm/gfx"
lib="$host/$(cat "$tree/.feo-library")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME="$work"
cpu=$(cat "$tree/.feo-cpu")
run() {
    testname=$1
    shift
    clang -mcpu="$cpu" -O2 -DFEO_HOST -Wno-unused-function "$@" "$lib" -o "$work/$testname"
    "$work/$testname" >"$work/log" 2>&1 || { tail -35 "$work/log"; exit 1; }
    tail -2 "$work/log"
}
cd "$host/tests"
run motion t_motion.c
run stick t_stick_deadzone.c -fsanitize=address,undefined
run presentation t_front_present.c
run profile -I.. t_game_profile.c ../game_profile.c
run fs -I.. t_fs.c t_fs_stub.c ../hle_bigstack.c ../save_sync.c ../hle_account_users.c
run fs_case -I.. t_fs_case.c ../hle_bigstack.c ../save_sync.c ../hle_account_users.c
run audio -I.. t_audio.c ../hle_bigstack.c ../audio_input.c audio_input_platform_stub.c -framework AudioToolbox -framework CoreAudio -framework CoreFoundation
cd "$gfx/tests"
run tex ../tex/tests/t_tex.c
run sparse t_sparse_layout.c
run metal -I. -I../nvn -I"$host/gen/msl-macosx" -fobjc-arc "$repo/native/checks/metal.m" ../tex/nvn_deswizzle_gpu.m ../nvn/host_msl.m -framework Metal -framework Foundation
i=0
while [ "$i" -lt 200 ]; do
    "$host/gen/dmhost" --check-tables >"$work/tables" 2>&1
    "$work/motion" >/dev/null
    "$work/presentation" >/dev/null
    i=$((i+1))
done
tail -1 "$work/tables"
echo '200 linked host startup-table, controller fusion and presentation rounds passed'
