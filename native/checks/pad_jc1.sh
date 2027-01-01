#!/bin/sh
# HID devices and dispatch timers are supplied by the Rust test executable.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-jc1.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
case ${FEO_SANITIZER:-} in
    ""|address) ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"

# Expose only the file-local callbacks, pad list and entry points the test
# needs. Compile the pinned implementation as-is apart from linkage.
sed -E '
    /^static (int|void) jc1pad_(player|read|attach|detach|blocked)\(/s/^static //
    /^static void (jc1_models_changed|dm_jc1_(rumble|active|start)|jc1_rumble_clear_all)\(/s/^static //
    /^static (int|void) (jc1_gc_unread|jc1_pad_(state|home|ab|sync))\(/s/^static //
    /^static (IOHIDManagerRef g_jc1_manager|jc1_pad \*g_jc1_pads);/s/^static //
' "$host/pad_jc1_mac.h" > "$work/reference.h"

check() {
    san=$1
    shift
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks -fno-autolink \
        -I"$host" -include Foundation/Foundation.h -include dm.h -include hle_haptics.h \
        -include "$work/reference.h" -x objective-c -c /dev/null -o "$work/reference.o"
    # The candidate needs just dm.h's weak variadic logger.
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -I"$host" \
        -include dm.h -x c -c /dev/null -o "$work/rust.o"

    for side in reference rust; do
        rustc "$@" --edition=2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -O \
            -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/pad_jc1.rs \
            -Clink-arg="$work/$side.o" -lframework=Foundation -lframework=CoreFoundation \
            -o "$work/$side"
        nm -u "$work/$side" > "$work/imports"
        if grep ' _IOHID' "$work/imports"; then
            echo 'Found a live HID entry point' >&2
            exit 1
        fi
        mkdir -p "$work/$side-home"
        (
            cd "$work/$side-home"
            : > "$work/$side.out"
            run_trial() {
                mode=$1
                shift
                env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" "$@" "$work/$side" "$mode" \
                    >> "$work/$side.out" 2>&1 || {
                    echo "Joy-Con $side failed in mode $mode" >&2
                    tail -n 64 "$work/$side.out" >&2
                    exit 1
                }
            }
            run_trial 0 DM_JC1=0
            run_trial -1
            run_trial 1
            run_trial 2 DM_JC1_SIDE=l DM_JC1_LOG=2 DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=50
            run_trial 3 DM_JC1_LOG=3 DM_STICK_DEADZONE_L=17
            run_trial 4 DM_JC1_SIDE=R DM_JC1_LOG=1 DM_STICK_DEADZONE_R=invalid
        )
    done
    cmp "$work/reference.out" "$work/rust.out"
}
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Apple Clang and nightly Rust use incompatible sanitizer runtimes.
    # Instrument each language in turn, covering the same sessions twice.
    runtime=$("$cc" --print-resource-dir)/lib/darwin
    check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
    check "" +nightly -Zsanitizer=address
else
    check ""
fi
echo 'Joy-Con HID matched 256 simulated sessions plus disabled and failed manager startup'
