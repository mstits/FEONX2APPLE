#!/bin/sh
# Synthetic IOHID manager, GameController profiles, devices and clock.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-hid.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Export the very same test doubles used by nxnative. Redirect the Rust
# framework imports to them. Both sides still use real serial output queues.
mock="$host/tests/t_pad_hid_mac.m"
sed -e '/^#define LOG/d' -e '/^#define HIDPAD_NIN_/,$d' \
    -e 's/^static \(.* test_[a-z_]*(.*\)/\1/' \
    -e 's@#include "../@#include "@' "$mock" > "$work/fakes.h"
awk '/^#define IO.* test_/ {print "s/"$2"/"$3"/g"}' "$mock" > "$work/mock.sed"
sed -f "$work/mock.sed" -e 's/c"GCController"/c"TestGC"/g' \
    -e 's/dispatch_time(/test_dispatch_time(/g' \
    -e 's/dispatch_after_f/test_after_f/g' \
    -e 's/dispatch_async_f/test_async_f/g' native/pad_hid.rs > "$work/pad.rs"
cat >> "$work/pad.rs" <<'END'
#[unsafe(no_mangle)]
extern "C" fn test_tick(){unsafe{tick(NIL)}}
#[unsafe(no_mangle)]
extern "C" fn test_drain(){drain()}
#[unsafe(no_mangle)]
extern "C" fn test_exit(){restore()}
END
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/input.rs"] mod input;'
    echo '#[path="native/switch2_proto.rs"] pub mod switch2_proto;'
    echo '#[path="native/pad_pro_proto.rs"] pub mod pad_pro_proto;'
    echo '#[path="native/pad_jc1_proto.rs"] #[allow(dead_code)] mod pad_jc1_proto;'
    echo "#[path=\"$work/pad.rs\"] mod pad_hid;"
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/pad.a"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/pad.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function -Wno-missing-field-initializers -fobjc-arc -fblocks -fno-autolink \
        -I"$host" -I"$work" native/checks/pad_hid.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E ' _(IOHID|IOService|IORegistryEntry|IOIterator|IOObjectRelease)'; then
        echo 'Found a live IOKit entry point' >&2
        exit 1
    fi
    mkdir "$work/$side-home"
    (
        cd "$work/$side-home"
        env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" DM_HID_PADS=0 "$work/$side"
        env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" DM_STEAM_PAD=0 DM_DS3=0 "$work/$side"
        env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" "$work/$side"
        env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" DM_PAD_LETTERS=1 DM_HID_LOG=1 \
            DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=17 "$work/$side"
    ) > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Raw HID matched 512 synthetic sessions with generic, Nintendo, Steam and DualShock devices, fallback, twin arbitration, motion, vibration and teardown'
