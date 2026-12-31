#!/bin/sh
# Foundation only. Both executables use the same fake CoreBluetooth devices.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-switch2.XXXXXXXX")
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
    echo '#[path="native/mapping.rs"] mod mapping;'
    echo '#[path="native/input.rs"] mod input;'
    echo '#[path="native/switch2_proto.rs"] mod switch2_proto;'
    echo '#[path="native/pad_switch2_apple.rs"] mod pad_switch2_apple;'
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/pad.a"
sed '/^#import <CoreBluetooth\//d; /^#import <IOBluetooth\//d' "$host/pad_switch2_apple.m" > "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/pad.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/pad_switch2_apple.m "$@" \
        -framework Foundation -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side-home"
    (cd "$work/$side-home" && env -i HOME="$PWD" TMPDIR="$PWD" "$work/$side") > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Switch 2 transport matched 256 simulated Bluetooth sessions, including pairing, calibration, reports, rumble and teardown'
