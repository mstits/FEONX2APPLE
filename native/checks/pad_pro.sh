#!/bin/sh
# Compare passive motion, stick fallback and shared calibration through fake
# IOKit entry points. No HID manager, device or dispatch timer is opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-pro.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O -Ctarget-cpu="$cpu" \
    --crate-type=staticlib -Cpanic=abort -Ccodegen-units=1 native/checks/pad_pro.rs -o "$work/pad.a"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/pad.a"; fi
    "${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks -fno-autolink \
        -Iengine/dm/host native/checks/pad_pro.m "$@" -framework Foundation -framework CoreFoundation \
        -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (
        cd "$work/$side-home"
        run() { env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" "$@"; }
        run "$work/$side" 1
        run "$work/$side" 2
        run DM_MOTION=0 DM_PRO_STICKS=0 "$work/$side"
        run "$work/$side"
        run DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=50 "$work/$side"
        run DM_STICK_DEADZONE_L=17 DM_STICK_DEADZONE_R=invalid DM_MOTION_HID=0 "$work/$side"
        run DM_PRO_STICKS=0 "$work/$side"
    ) > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo "Passive HID transport matched 1,024 simulated sessions, including calibration, motion, stick fallback and teardown"
