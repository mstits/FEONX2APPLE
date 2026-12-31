#!/bin/sh
# Both sides link the same mock IOHID entry points. No keyboard or Input
# Monitoring access is used. Run the upstream assertions before each trace.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/keyboard.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
stage=$work/dm/host
mkdir -p "$stage/tests"
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Select a CC with the same ASan ABI as nightly (e.g. LLVM 22).
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
{
    echo '#[path="native/controls.rs"] mod controls;'
    echo '#[path="native/mapping.rs"] mod mapping;'
    echo '#[path="native/kbd_mac.rs"] mod kbd_mac;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/keyboard.a"
for f in kbd_hid_mac.h input_map.h pad_slots.h ctrl_prompt.h dm_input.h; do
    cp "$host/$f" "$stage/"
done
# A changed upstream header must fail before replacing any declarations.
printf '\n' >> "$stage/kbd_hid_mac.h"
cp "$stage/kbd_hid_mac.h" "$work/drifted"
if target/release/feo-install adapt kbd_mac "$work" 2>"$work/rejection"; then
    echo 'Accepted a changed keyboard header' >&2
    exit 1
fi
grep -q 'Unexpected revision' "$work/rejection"
cmp "$work/drifted" "$stage/kbd_hid_mac.h"
cp "$host/kbd_hid_mac.h" "$stage/"
# Route both implementations through the SDK-typed wrappers in kbd_mac.m.
sed -e '/^#define IOHID/d' -e 's/^#define LOG.*/#define LOG(...) dm_log("[dm] " __VA_ARGS__)/' \
    "$host/tests/t_kbd_hid_mac.m" > "$stage/tests/t_kbd_hid_mac.m"
for side in reference rust; do
    set --
    if [ "$side" = rust ]; then
        for part in mapping controls kbd_mac; do
            target/release/feo-install adapt "$part" "$work"
        done
        set -- -DFEO_HOST "$work/keyboard.a"
    fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function -fobjc-arc \
        -I"$stage" -I"$host" native/checks/kbd_mac.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    nm -u "$work/$side" > "$work/undefined"
    if grep -q '_IOHID' "$work/undefined"; then
        echo "Unexpected live IOHID dependency in $side" >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side") > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Keyboard HID matched the upstream assertions and 256 simulated multi-keyboard sessions'
