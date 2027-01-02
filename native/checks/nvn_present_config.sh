#!/bin/sh
# Synthetic frame-step and diagnostic checks. The test executable captures
# the requested delays and queue waits without sleeping or opening a window.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_present_config.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# Select the two configuration sections from the pinned present handler.
# The intervening graphics operation belongs to the queue and ticket tests.
awk '
    /^NVN\(nvnQueuePresentTexture,/ { in_present = 1 }
    in_present && /^    dm_ue_cvar_tick\(\);/ {
        print "static void ref_begin(win_t *o) {"; capture = 1
    }
    in_present && /^    gfx_enter\(\);/ { print "}"; capture = 0 }
    in_present && /^    \/\/ Diagnostic DM_NVN_PRESENT_FINISH=/ {
        print "static void ref_finish(queue_t *q) {"; capture = 1
    }
    in_present && /^    atomic_fetch_add\(&g_nvn_ns,/ {
        print "}"; done = 1; exit
    }
    capture && !/^    static uint64_t prev_in,/ { print }
    END { if (!done) exit 1 }
' "$pkg/hle_nvn.c" > "$work/reference.inc"

# Compile the same thin accessors used in the installed translation unit.
awk '/^(uint64_t|int|void) feo_nvn_pc_/ {print; ++n} END {if (n != 9) exit 1}' \
    installer/src/nvn_objects.rs > "$work/accessors.inc"
sed -n '/^_Atomic int \*feo_nvn_restart_step(/,/^}/p' \
    installer/src/nvn_runtime.rs >> "$work/accessors.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/checks/nvn_present_config.rs -o "$work/config.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_present_config.c "$work/config.a" -o "$work/check"

# The diagnostics are cached for the process lifetime, even across teardown.
round=0
while [ "$round" -lt 256 ]; do
    "$work/check" "$round"
    round=$((round + 1))
done
echo 'NVN present configuration matched 256 diagnostic settings and 16,384 synthetic presents. Verified 1,024 live cap switches.'
