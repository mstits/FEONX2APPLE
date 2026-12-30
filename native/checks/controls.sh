#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
host=engine/dm/host
tmp=$(mktemp -d)
trap 'rm -r "$tmp"' EXIT
cpu=${FEO_CPU:-native}
mkdir -p "$tmp/dm/host"
cp "$host/pad_slots.h" "$host/hle_touch.c" "$tmp/dm/host/"
sed -e '/^#pragma once/d' -e 's/^static //' "$host/pad_slots.h" > "$tmp/refslots.c"
target/release/feo-install adapt controls "$tmp"
rustc --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort --crate-type staticlib \
    native/controls.rs -o "$tmp/libcontrols.a"
set --
for fn in pad_slot_take pad_slot_take_lowest pad_slot_of pad_slot_free pad_slot_hold_until_release \
          pad_slot_ready pad_slots_reset pad_slot_mask dm_touch_observer dm_touch_set dm_touch_script \
          touch_fill touch_fill_n gesture_fill dm_touch_mode_change; do
    set -- "$@" "-D$fn=ref_$fn"
done
clang -O2 -I"$host" "$@" -c "$host/hle_touch.c" -o "$tmp/reftouch.o"
clang -O2 -I"$host" "$@" -c "$tmp/refslots.c" -o "$tmp/refslots.o"
clang -O2 -Wall -I"$host" -c "$tmp/dm/host/hle_touch.c" -o "$tmp/touch.o"
for unit in t_touch t_gesture; do
    clang -O2 -I"$host" "$host/tests/$unit.c" "$tmp/touch.o" "$tmp/libcontrols.a" -o "$tmp/test"
    "$tmp/test" > "$tmp/log" || { cat "$tmp/log"; exit 1; }
    tail -1 "$tmp/log"
done
rustc --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" native/checks/controls.rs \
    -C link-arg="$tmp/touch.o" -C link-arg="$tmp/refslots.o" -C link-arg="$tmp/reftouch.o" \
    -C link-arg="$tmp/libcontrols.a" -o "$tmp/check"
"$tmp/check"
# The fixture calls the HID API through stubs and never opens any physical
# device. Preserve relative includes, selecting the staged Rust slot ABI.
stage="$tmp/dm/host"
mkdir -p "$stage/tests" "$tmp/home"
cp "$host/tests/t_hid.c" "$stage/tests/"
for f in hle_hid.c input_map.h front.h account_users.h; do
    cp "$host/$f" "$stage/"
done
clang -O1 -Wall -Werror -Wno-unused-function -I"$stage" -I"$host" -o "$tmp/hid" \
    "$stage/tests/t_hid.c" "$host/hle_haptics.c" "$host/hle_swkbd.c" \
    "$host/hle_err.c" "$host/hle_account.c" "$host/hle_bigstack.c" "$tmp/libcontrols.a"
(cd "$tmp" && env -i HOME="$tmp/home" TMPDIR="$tmp" PATH=/usr/bin:/bin "$tmp/hid") \
    > "$tmp/log" 2>&1 || { tail -40 "$tmp/log"; exit 1; }
tail -2 "$tmp/log"
