#!/bin/sh
# A mock GC source emits live-input blocks. All physical transports are doubles.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/controllers-mac.XXXXXXXX")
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
# Avoid querying the system controller list or changing background monitoring.
sed -e 's/c"controllers"/c"testControllers"/g' \
    -e 's/setShouldMonitorBackgroundEvents:/setTestMonitor:/g' \
    -e 's/supportsHIDDevice:/testSupportsHIDDevice:/g' \
    native/controllers_mac.rs > "$work/controllers_mac.rs"
{
    for module in metal_library mapping controls input switch2_proto profile pad_panel; do
        echo "#[path=\"native/$module.rs\"] pub mod $module;"
    done
    echo "#[path=\"$work/controllers_mac.rs\"] mod controllers_mac;"
} | rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/controllers.a"
# Retain the complete routing implementation, replacing only the hardware
# transport headers. All callbacks into the registry use real transport ABIs.
sed -e '/^#include "pad_.*_mac.h"/d' -e '/^#include "motion_pro_mac.h"/d' \
    -e 's/GCController.controllers/GCController.testControllers/g' \
    -e 's/GCController.shouldMonitorBackgroundEvents/GCController.testMonitor/g' \
    -e 's/supportsHIDDevice:/testSupportsHIDDevice:/g' \
    "$host/controllers_mac.m" > "$work/reference.h"
for side in reference rust; do
    if [ "$side" = reference ]; then set -- -DREFERENCE; else set -- "$work/controllers.a"; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function -fobjc-arc -fblocks \
        -I"$host" -I"$work" native/checks/controllers_mac.m "$@" \
        -framework Cocoa -framework GameController -Wl,-dead_strip -o "$work/$side"
    if nm -u "$work/$side" | grep -E ' _(IOHID|IORegistry|IOService|CFPreferences)'; then
        echo 'Unexpected live hardware or preferences import' >&2; exit 1
    fi
    mkdir "$work/$side-home"
    for mode in 0 1 2 3; do
        (cd "$work/$side-home" && env -i PATH=/usr/bin:/bin HOME="$PWD" TMPDIR="$PWD" DM_ROOT="$PWD" \
            DM_SAVED_CHOICES=0 "$work/$side" "$mode") >> "$work/$side.out" 2>> "$work/$side.log" || {
            tail -25 "$work/$side.log" >&2; exit 1;
        }
    done
done
cmp "$work/reference.out" "$work/rust.out"
cmp "$work/reference.log" "$work/rust.log"
echo 'Controller routing matched 256 synthetic sessions across five transports, focus, prompts, haptics and keyboard slots'
