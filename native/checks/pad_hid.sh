#!/bin/sh
# Synthetic IOHID manager, GameController profiles, devices and clock.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-hid.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
case ${FEO_SANITIZER:-} in
    ""|address) ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Both processes use the pin's devices, device operations, clock and assertions.
# Export the doubles and their counters. Leave the mock's timer helpers in place.
mock="$host/tests/t_pad_hid_mac.m"
sed -E -e '/^#define LOG/d' -e '/^#define HIDPAD_NIN_/,$d' \
    -e '/^static .*( test_[a-z_]+| advance_timers|\*elem)\(/s/^static //' \
    -e '/^static .* (opens|timer_now|nouts|ngets|nfeats|ntimers|g_supports)[,; =]/s/static //g' \
    -e 's@#include "../@#include "@' "$mock" > "$work/fakes.m"
cat >> "$work/fakes.m" <<'EOF'
NSString *const GCProductCategoryDualSense = @"Synthetic DualSense";
NSString *const GCProductCategoryDualShock4 = @"Synthetic DualShock";
NSString *const GCProductCategoryXboxOne = @"Synthetic Xbox";
EOF

# Expose the pin's static functions to Rust, including the two readers shared
# by pad_steam.h and pad_ds3.h. Both headers must see the same pad_hid.h.
cp "$host/pad_steam.h" "$host/pad_ds3.h" "$work"
sed -E '/^static .* pad_hid_(buttons|sticks)\(/s/^static //' "$host/pad_hid.h" > "$work/pad_hid.h"
sed -E -e '/^static .* (hidpad_|dm_hidpad_)[a-z_]+\(/s/^static //' \
    -e '/^static dispatch_queue_t g_hidpad_out;/s/^static //' -e '/^#pragma once/d' \
    "$host/pad_hid_mac.h" > "$work/reference.m"

# Route Rust's imports to exactly the same fixtures. The serial output queues
# are real. Neither process links GameController or IOKit.
export FEO_HID_SOURCE="$work/pad.rs" FEO_MSL_TABLE="$work/table.rs"
awk '/^#define IO.* test_/ {print "s/"$2"/"$3"/g"}' "$mock" > "$work/mock.sed"
sed -f "$work/mock.sed" -e 's,^//!,//,' -e 's/c"GCController"/c"TestGC"/g' \
    -e 's/dispatch_time(/test_dispatch_time(/g' \
    -e 's/dispatch_after_f/test_after_f/g' \
    -e 's/dispatch_async_f/test_async_f/g' native/pad_hid.rs > "$FEO_HID_SOURCE"
grep -q 'c"TestGC"' "$FEO_HID_SOURCE"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

compile() {
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function \
        -Wno-missing-field-initializers -fobjc-arc -fblocks -fno-autolink -I"$host" -include dm.h -c "$@"
}
# Bind just the fields the pinned caller reads. A missing or retyped member
# leaves its Rust constant undefined, failing the build.
export FEO_HID_FIELDS="$work/fields.rs"
fields() {
    awk '
        /[|] struct hid_pad$/ { pad=1; next }
        /[|] \[sizeof=/ { pad=0 }
        pad && NF == 4 && (($3 == "pad_hid" && $4 == "st") ||
            ($3 == "char[64]" && $4 == "name") ||
            ($3 == "int" && ($4 == "twin" || $4 == "virtual_hid")) ||
            ($3 == "uint64_t" && $4 == "pro_m") || ($3 == "int32_t[4]" && $4 == "pro_s")) {
            print "const " toupper($4) ": usize = " $1 ";"
        }' "$work/layout" > "$FEO_HID_FIELDS"
}

run() {
    env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" "$@" "$work/$side" 2>"$work/$side.log" || {
        tail -20 "$work/$side.log" >&2
        exit 1
    }
}
check() {
    san=$1
    shift
    compile "$work/fakes.m" -o "$work/rust.o"
    compile -Ddispatch_async=test_dispatch_async -include "$work/fakes.m" \
        -Xclang -fdump-record-layouts "$work/reference.m" -o "$work/reference.o" > "$work/layout"
    fields
    for side in reference rust; do
        rustc "$@" --edition=2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -O \
            -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -Clink-arg="$work/$side.o" \
            -lframework=Foundation -lframework=CoreFoundation native/checks/pad_hid.rs -o "$work/$side"
        if nm -u "$work/$side" | grep -E ' _(IOHID|IOService|IORegistryEntry|IOIterator|IOObjectRelease)'; then
            echo 'Found a live IOKit entry point' >&2
            exit 1
        fi
        mkdir -p "$work/$side-home"
        (
            cd "$work/$side-home"
            run DM_HID_PADS=0
            run DM_STEAM_PAD=0 DM_DS3=0
            run
            run DM_PAD_LETTERS=1 DM_HID_LOG=1 DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=17
        ) > "$work/$side.out"
        test "$(grep -c '^session ' "$work/$side.out")" -eq 512
        if [ "$side" = rust ]; then
            (cd "$work/$side-home" && run FEO_HID_PHYSICAL=1 SDL_GAMECONTROLLER_IGNORE_DEVICES=0x054c/0x05c4) > "$work/physical.out"
            test "$(grep -c '^physical ' "$work/physical.out")" -eq 240
        fi
    done
    cmp "$work/reference.out" "$work/rust.out"
}
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Apple Clang and rustc ship incompatible ASan runtimes. Instrument
    # each language separately and compare the complete traces both times.
    runtime=$("$cc" --print-resource-dir)/lib/darwin
    check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
    check "" +nightly -Zsanitizer=address
else
    check ""
fi
echo 'Raw HID matched 512 synthetic sessions with generic, Nintendo, Steam and DualShock devices, fallback, twin arbitration, motion, vibration and teardown'
echo 'Rust passed 240 synthetic physical controller fallback cases'
