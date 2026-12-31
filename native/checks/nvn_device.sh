#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_device.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# Retain the exact pinned handlers and property tables. Supply synthetic
# loader, Metal and clock interfaces to both sides in the same executable.
sed -n '
    /^#define OLOG(/p
    /^#define B(x)/p
    /^\/\/ ---------- Device ----------/,/^\/\/ ---------- Memory pools ----------/ {
        /^__attribute__((weak))/!p
    }
    /^NVN(nvnDeviceSetDebugLabel,/p
    /^NVN(nvnDeviceGetTextureHandle,/,/^NVN(nvnDeviceSetIntermediateShaderCache,/p
    /^\/\/ NVN2 program builders retain/,/^NVN(nvnProgramBuilderGetProgramRayTracingFlags,/p
    /^NVN_NOPROTO(nvnDeviceCalculateAccelerationStructureMemoryRequirements,/,/^}/p
' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -Ec '^NVN(_NOPROTO)?\(' "$work/reference.inc")" = 51

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/checks/nvn_device.rs -o "$work/device.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_device.c "$work/device.a" -o "$work/check"

# Each process starts with a fresh API version cache.
round=0
while [ "$round" -lt 256 ]; do
    "$work/check" "$round"
    round=$((round + 1))
done
echo "NVN device and program builder passed 256 profiles, 512 device lifecycles and 51 handlers"
