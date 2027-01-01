#!/bin/sh
# Foundation only. Both executables use the same fake CoreBluetooth devices.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/pad-switch2.XXXXXXXX")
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
# Compile the pinned transport unchanged. SDK declarations provide its ABI,
# while -fno-autolink keeps the Bluetooth implementations out of this test.
pin_src=$host/pad_switch2_apple.m
compile() {
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fno-autolink -I"$host" -c "$@"
}

# The SDK uses static class references. Reuse the pin's empty S2Command
# implementation without its properties for those link symbols. The Rust
# fixture installs all methods dynamically before starting either transport.
awk '
    /^@interface S2Command : NSObject$/ { copy=1 }
    copy && /^(@interface |@implementation |@end$)/ { print }
    copy && /^@end$/ && ++ends == 2 { exit }
    END { if (ends != 2) exit 1 }
' "$pin_src" > "$work/class.m"

# Read both pad lists with the same pinned inline helper. dm.h supplies the
# variadic logging function, separate from the trace on standard output.
sed 's/^static inline int s2_pad_input(/int test_pad_input(/' "$host/switch2_proto.h" > "$work/input.h"
check() {
    san=$1
    shift
    compile -fobjc-arc -fblocks -DDM_LOG_IMPL "$pin_src" -o "$work/pin.o"
    compile -include dm.h -include "$work/input.h" -x c /dev/null -o "$work/input.o"
    for name in CBCentralManager CBUUID IOBluetoothHostController; do
        compile -fobjc-arc -include Foundation/Foundation.h -DS2Command="$name" \
            "$work/class.m" -o "$work/$name.o"
    done
    for side in reference rust; do
        if [ "$side" = reference ]; then pin=$work/pin.o; else pin=; fi
        rustc "$@" --edition=2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -O \
            -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 native/checks/pad_switch2_apple.rs \
            -Clink-arg="$work/CBCentralManager.o" -Clink-arg="$work/CBUUID.o" \
            -Clink-arg="$work/IOBluetoothHostController.o" -Clink-arg="$work/input.o" \
            ${pin:+-Clink-arg="$pin"} -lframework=Foundation -lframework=CoreFoundation \
            -Clink-arg=-Wl,-dead_strip -o "$work/$side"
        otool -L "$work/$side" > "$work/$side.libs"
        if grep -Eq '/(CoreBluetooth|IOBluetooth)\.framework/' "$work/$side.libs"; then
            echo 'Unexpected Bluetooth framework in synthetic test' >&2
            exit 1
        fi
        mkdir -p "$work/$side-home"
        (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" "$work/$side") \
            > "$work/$side.out" 2> "$work/$side.err" || { cat "$work/$side.err" >&2; exit 1; }
    done
    cmp "$work/reference.out" "$work/rust.out"
}
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Apple's and rustc's sanitizer runtimes require different ABIs.
    runtime=$("$cc" --print-resource-dir)/lib/darwin
    check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
    check "" +nightly -Zsanitizer=address
else
    check ""
fi
echo 'Switch 2 transport matched 256 simulated Bluetooth sessions, including pairing, calibration, reports, rumble and teardown'
