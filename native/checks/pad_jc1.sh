#!/bin/sh
# HID devices and dispatch timers are supplied by the test executable.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-jc1.XXXXXXXX")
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
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
{
    echo '#[path="native/metal_library.rs"] mod metal_library;'
    echo '#[path="native/input.rs"] mod input;'
    echo '#[path="native/switch2_proto.rs"] pub mod switch2_proto;'
    echo '#[path="native/pad_pro_proto.rs"] pub mod pad_pro_proto;'
    echo '#[path="native/pad_jc1_proto.rs"] mod pad_jc1_proto;'
    echo '#[path="native/pad_jc1.rs"] mod pad_jc1;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/pad.a"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/pad.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" native/checks/pad_jc1.m "$@" -framework Foundation -framework CoreFoundation \
        -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (
        cd "$work/$side-home"
        run_trial() {
            mode=$1
            shift
            env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" "$@" "$work/$side" "$mode"
        }
        run_trial 0 DM_JC1=0
        run_trial -1
        run_trial 1
        run_trial 2 DM_JC1_SIDE=l DM_JC1_LOG=2 DM_STICK_DEADZONE_L=0 DM_STICK_DEADZONE_R=50
        run_trial 3 DM_JC1_LOG=3 DM_STICK_DEADZONE_L=17
        run_trial 4 DM_JC1_SIDE=R DM_JC1_LOG=1 DM_STICK_DEADZONE_R=invalid
    ) > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Joy-Con HID matched 256 simulated sessions plus disabled and failed manager startup'
