#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
case ${FEO_SANITIZER:-} in
    ""|address) ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

printf '%s\n' 'static SHADERS: &[Shader] = &[];' 'const COMPILER: &str = "";' >"$work/table.rs"
export FEO_MSL_TABLE="$work/table.rs"
cp native/haptics_core.rs native/haptics.rs native/metal_library.rs "$work/"
cp native/checks/haptics_core.rs "$work/fixture.rs"

check() {
    san=$1
    shift
    for unit in haptics_guard checks/haptics_core; do
        clang -mcpu="$cpu" -O2 $san -fobjc-arc -fobjc-arc-exceptions -Wall -Werror \
            -Iengine/dm/host -c native/"$unit".m -o "$work"/"${unit##*/}".o
    done
    rustc "$@" --edition=2024 --cfg feo_host_msl -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
        "$work/fixture.rs" -Clink-arg="$work/haptics_guard.o" -Clink-arg="$work/haptics_core.o" \
        -lframework=GameController -lframework=CoreHaptics -lframework=IOKit -lframework=Cocoa -o "$work/check"
    if ! "$work/check" 2>"$work/output"; then tail -50 "$work/output" >&2; exit 1; fi
}
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Apple's ASan and rustc's runtime use different ABIs. Exercise each in turn.
    runtime=$(clang --print-resource-dir)/lib/darwin
    check -fsanitize=address -Clink-arg="$runtime/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$runtime"
    check "" +nightly -Zsanitizer=address
else
    check ""
fi
