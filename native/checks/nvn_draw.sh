#!/bin/sh
# Compare the pinned record writers with Rust using the same command memory.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_draw.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
sed -n '
    /^#define CB(c)/p
    /^#define SNAP_OFF(T)/p
    /^static void \*rec(NVNcommandBuffer /,/^#define REC(/p
    /^static int g_rec_compact = /,/^\/\/ A compact record/p
    /^static void copy_view(/,/^NVN(nvnCommandBufferClearColor,/ { /^NVN(nvnCommandBufferClearColor,/!p; }
    /^NVN(nvnCommandBufferDrawArrays,/,/^NVN(nvnCommandBufferDispatchCompute,/ { /^NVN(nvnCommandBufferDispatchCompute,/!p; }
    /^static p_copy_b2t \*rec_copy(/,/^NVN(nvnCommandBufferGetCopyImageStride,/p
    /^NVN(nvnMultisampleStateSetSampleLocations,/p
    /^NVN_NOPROTO(nvnSetExternalDebuggerEnabledNVX,/p
    /^NVN(nvnCommandBufferDrawElements,/,/^\/\/ Whether the host can read/p
    /^NVN(nvnCommandBufferDrawElementsIndirect,/,/^}/p
    /^static void rec_downsample(/,/^\/\/ CPU texture write/p
' "$pkg/hle_nvn.c" | sed 's/h_nvnCommandBuffer/ref_nvnCommandBuffer/g' > "$work/reference.inc"
test "$(grep -c '^NVN.*(nvn' "$work/reference.inc")" = 35

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/nvn_draw.rs -o "$work/draw.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_draw.c "$work/draw.a" -o "$work/check"
"$work/check"
