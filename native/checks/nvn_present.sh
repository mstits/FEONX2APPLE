#!/bin/sh
# Compare the present path against the pinned enqueue and scheduling logic.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_present.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
# The three adjacent stages have separate differentials. Record calls to
# them here, including the clock samples and state on both sides of each.
awk '
    /^static const int \*present_crop\(/ { crop=1 }
    crop { print; if (/^}/) crop=0; next }
    /^NVN\(nvnQueuePresentTexture,/ { present=1 }
    present && /^    dm_ue_cvar_tick/ {
        print "    test_begin(o, o->presents);"; skip=1
    }
    present && /^    gfx_enter/ { skip=0 }
    present && /^    \/\/ Diagnostic DM_NVN_PRESENT_FINISH/ {
        print "    test_finish(q); uint64_t f = test_collect(o, t0);"; skip=1
    }
    present && /^    dump_frame/ { skip=0 }
    present && /^    static uint64_t prev_slot;/ {
        print "    test_observe(f, slot, period);"; skip=1
    }
    present && /^    prev_out = now_ns/ {
        print "    test_complete(now_ns());"; skip=0; next
    }
    present && !skip { print; if (/^}/) present=0 }
' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c 'test_' "$work/reference.inc")" = 4
sed -n '/^_Static_assert(sizeof g_hold_ring/,/^int feo_nvn_present_native_120(/p' \
    installer/src/nvn_objects.rs > "$work/accessors.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings -O --cfg feo_host_msl -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/checks/nvn_present.rs -o "$work/present.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wl,-dead_strip \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_present.c "$work/present.a" -o "$work/check"
"$work/check"
