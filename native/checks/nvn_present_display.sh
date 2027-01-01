#!/bin/sh
# Drive the pinned display observer and Rust with synthetic Metal callbacks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_present_display.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
sed -n '
    /^#define TWIN /p
    /^static double pres_expect_ms(/,/^}/p
' "$pkg/hle_nvn.c" > "$work/expected.inc"
sed -n '/^NVN(nvnQueuePresentTexture,/,/^}/ {
    /static uint64_t prev_slot;/,/if (f >= 8 && slow_on()) slow_emit(f - 8);/p
}' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c 'mtl_link_tick(' "$work/reference.inc")" = 1
test "$(grep -c 'slow_emit(f - 8);' "$work/reference.inc")" = 1

# Exercise the installed accessors rather than duplicating their layouts.
sed -n '
    /^void feo_nvn_present_row(/p
    /^int feo_nvn_present_record(/p
    /^_Static_assert(TWIN == 300, "NVN presentation history length");/,/^void feo_nvn_pd_emit(/p
' installer/src/nvn_objects.rs > "$work/accessors.inc"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/checks/nvn_present_display.rs -o "$work/display.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_present_display.c "$work/display.a" -o "$work/check"
"$work/check"
