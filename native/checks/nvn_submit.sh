#!/bin/sh
# Exercise the NVN submission entry without starting a queue or Metal.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_submit.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
sed -n '/^NVN(nvnQueueSubmitCommands,/,/^}/p' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c '^NVN(nvnQueueSubmitCommands,' "$work/reference.inc")" = 1

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/nvn_submit.rs -o "$work/submit.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_submit.c "$work/submit.a" -o "$work/check"
"$work/check"
