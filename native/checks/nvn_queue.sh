#!/bin/sh
# Exercise the pinned handlers and Rust through identical NVN call tables.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_queue.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}

# Only reference tests pull implementations from the engine. Keep static
# helpers alongside their callers and use the original pacing readback.
sed -n '
    /^#define OLOG(/p
    /^#define CTX(/p
    /^NVN(nvnEventBuilderSetDefaults,/,/^NVN(nvnQueueFinish,/p
    /^#define WB(/,/^static int window_active(/p
    /^NVN(nvnWindowInitialize,/,/^static void trow(/ {
        /^static void trow(/!p
    }
    /^static int window_interval(.*) {/p
    /^NVN(nvnQueueSetDebugLabel,/p
    /^NVN(nvnWindowSetDebugLabel,/p
    /^NVN_NOPROTO(nvnEventBuilderGetMemory/p
    /^NVN_NOPROTO(nvnQueueBuilderSetQueuePriority,/p
    /^NVN_NOPROTO(nvnQueueBuilderSetPrimaryQueue,/p
    /^static int active_count(/,/^NVN_NOPROTO(nvnWindowGetNumActiveTextures,/p
' "$pkg/hle_nvn.c" > "$work/reference.inc"
sed -n '/^NVN/ s/) {.*/)/p' "$work/reference.inc" > "$work/abi.inc"
test "$(wc -l < "$work/abi.inc")" -eq 55

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_queue.rs -o "$work/queue.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_queue.c "$work/queue.a" -o "$work/check"
"$work/check"
