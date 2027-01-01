#!/bin/sh
# Run the same Rust harness against both implementations without linking IOKit.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-pro.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
host=$PWD/engine/dm/host
cc=${CC:-clang}
case ${FEO_SANITIZER:-} in
    ""|address) ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
# Expose the pinned implementations and link the weak logger on both sides.
sed -E '/^static inline .* pad_pro_(spi_read|spi_reply|decode)\(/s/^static inline //' \
    "$host/pad_pro.h" > "$work/pad_pro.h"
sed -E '/^static .* (dm_motion_pro_start|dm_motion_pro_active|dm_motion_pro_players|dm_pro_sticks|pro_model_of_controller)\(/s/^static //
    /^static int g_pro_active =/s/^static //' "$host/motion_pro_mac.h" > "$work/reference.h"
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

check() {
    san=$1
    shift
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks -fno-autolink \
        -I"$host" -include Foundation/Foundation.h -include dm.h -include "$work/reference.h" \
        -x objective-c -c /dev/null -o "$work/reference.o"
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -I"$host" -include dm.h \
        -x c -c /dev/null -o "$work/rust.o"
    for side in reference rust; do
        rustc "$@" --edition 2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -O -Ctarget-cpu="$cpu" \
            -Cpanic=abort -Ccodegen-units=1 -Clink-arg="$work/$side.o" native/checks/pad_pro.rs -o "$work/$side"
        if nm -u "$work/$side" | grep -E ' _(IOHID|dispatch_after)'; then
            echo 'Found a live HID or timer entry point' >&2
            exit 1
        fi
        mkdir -p "$work/$side-home"
        (
            cd "$work/$side-home"
            run() { env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" "$@" || exit 1; }
            run "$work/$side" 1
            run "$work/$side" 2
            run DM_MOTION=0 DM_PRO_STICKS=0 "$work/$side"
            run "$work/$side"
            run DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=50 "$work/$side"
            run DM_STICK_DEADZONE_L=17 DM_STICK_DEADZONE_R=invalid DM_MOTION_HID=0 "$work/$side"
            run DM_PRO_STICKS=0 "$work/$side"
        ) > "$work/$side.out" 2>&1 || { tail -20 "$work/$side.out" >&2; exit 1; }
        test "$(grep -c '^session ' "$work/$side.out")" -eq 1024
        test "$(grep -c '^cal ' "$work/$side.out")" -eq 1024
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
echo "Passive HID transport matched 1,024 simulated sessions, including calibration, motion, stick fallback and teardown"
