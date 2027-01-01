#!/bin/sh
# Compare per-frame rows, CPU/GPU correlation and profiling against the pin.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_present_stats.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# The reference's static history survives calls. Reset only shared counters
# and timing rings between sides in the synthetic driver.
sed -n '
    /^#define TWIN /p
    /^static double g_tw\[/p
    /^#define LFN /,/^static lf_rec g_lf\[/p
    /^static void tpush(/p
    /^#define HRN /p
    /^static double g_hr\[/p
    /^    static uint64_t prev_in, prev_out, prev_pass, prev_draw;/p
' "$pkg/hle_nvn.c" > "$work/timing.inc"
sed -n '
    /^    atomic_fetch_add(\&g_nvn_ns, now_ns() - t0);/,/^    prev_in = t0; prev_pass = ps; prev_draw = dr;/p
' "$pkg/hle_nvn.c" > "$work/collect.inc"
sed -n '/^    prev_out = now_ns();/p' "$pkg/hle_nvn.c" > "$work/complete.inc"
test "$(grep -c '^    prev_in = t0;' "$work/collect.inc")" = 1
test "$(grep -c '^    prev_out = now_ns();' "$work/complete.inc")" = 1
# Exercise the installer's real C storage layout and sampling bridges.
sed -n '
    /^int feo_nvn_present_interval(/p
    /^void feo_nvn_present_row(/p
    /^int feo_nvn_present_record(/p
    /^_Static_assert(.*"NVN present stats ABI"/,/^void feo_nvn_ps_usage(/p
    /^void feo_nvn_ps_usage(/,/^}/ { /^void feo_nvn_ps_usage(/!p; }
' installer/src/nvn_objects.rs > "$work/accessors.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/checks/nvn_present_stats.rs -o "$work/stats.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_present_stats.c "$work/stats.a" -o "$work/check"

# DM_LONGFRAME is cached on the first delayed sample. Use independent
# processes to cover default behavior, explicit disable and exact matching.
(unset DM_LONGFRAME; "$work/check" 37)
DM_LONGFRAME=0 "$work/check" 0
DM_LONGFRAME=00 "$work/check" -1
echo 'NVN present stats matched 6,144 frames, profiling, GPU delays and long-frame diagnostics'
