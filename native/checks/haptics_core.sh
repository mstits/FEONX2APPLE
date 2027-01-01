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
cp native/haptics_core.rs native/haptics.rs native/metal_library.rs native/checks/haptics_mocks.rs "$work/"
cp native/checks/haptics_core.rs "$work/fixture.rs"
case ${1:-routes} in
    routes) units="haptics_guard checks/haptics_core" ;;
    faults)
        # hapt.m includes the same guard with throwing value constructors.
        units=checks/hapt
        cp native/checks/hapt.rs "$work/"
        ;;
    *) echo 'Use routes or faults' >&2; exit 2 ;;
esac

check() {
    san=$1
    shift
    for unit in $units; do
        obj="$work/${unit##*/}.o"
        clang -mcpu="$cpu" -O2 $san -fobjc-arc -fobjc-arc-exceptions -Wall -Wextra -Werror \
            -Iengine/dm/host -c native/"$unit".m -o "$obj"
        set -- "$@" "-Clink-arg=$obj"
    done
    if [ "$units" = checks/hapt ]; then set -- "$@" --cfg hapt_faults; fi
    rustc "$@" --edition=2024 --cfg feo_host_msl -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
        "$work/fixture.rs" -lframework=GameController -lframework=CoreHaptics \
        -lframework=CoreFoundation -lframework=Cocoa -o "$work/check"
    nm -u "$work/check" > "$work/imports"
    if grep -E '(^|[[:space:]])_(IOHID|IOService|IORegistry|IOIterator|IOObject)' "$work/imports"; then
        echo 'Found a live IOKit entry point' >&2
        exit 1
    fi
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
