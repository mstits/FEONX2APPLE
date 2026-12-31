#!/bin/sh
# Compare complete command streams against the pinned host, without a GPU.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_commands.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# Pull the original functions, recording helpers and range checks. The
# reference calls its own single-command handlers for plural commands.
sed -n '
    /^#define B(x)/p
    /^#define CB(c)/p
    /^static void \*rec(NVNcommandBuffer /,/^#define REC(/p
    /^static int g_rec_compact = /,/^}/p
    /^NVN(nvnCommandBufferClearColor,/,/^static inline int slots_fit(/p
    /^NVN(nvnCommandBufferSetViewports,/,/^NVN(nvnCommandBufferSetDepthRange,/p
    /^static inline void rec_stencil(/,/^NVN(nvnCommandBufferSetPolygonOffsetClamp,/p
    /^NVN(nvnCommandBufferSetPolygonOffsetClamp,/,/^}/ { /^NVN(/!p; }
    /^NVN(nvnCommandBufferDispatchCompute,/,/^NVN(nvnCommandBufferSetSamplerPool,/p
    /^NVN(nvnCommandBufferSetBlendColor,/p
    /^#define ONCE_LOG(/p
    /^NVN(nvnCommandBufferBindTransformFeedbackBuffer,/,/^NVN(nvnCommandBufferDrawTransformFeedback,/p
    /^NVN(nvnCommandBufferDrawTransformFeedback,/,/^}/ { /^NVN(/!p; }
    /^NVN(nvnCommandBufferSetViewport,/,/^NVN(nvnCommandBufferClearBuffer,/p
    /^NVN_NOPROTO(nvnCommandBufferSetComputeEnable,/,/^NVN_NOPROTO(nvnCommandBufferSetColorReductionThresholds,/p
' "$pkg/hle_nvn.c" | sed 's/h_nvnCommandBuffer/ref_nvnCommandBuffer/g' > "$work/reference.inc"
test "$(grep -c '^NVN.*(nvnCommandBuffer' "$work/reference.inc")" = 54

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/nvn_commands.rs -o "$work/commands.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_commands.c "$work/commands.a" -o "$work/check"
"$work/check"

# A SIGABRT handler converts only the expected aborts into status 80.
for kind in dimensions product bits miss hit callable indirect; do
    for side in reference port; do
        code=0
        "$work/check" "$kind" "$side" > "$work/$side.out" || code=$?
        test "$code" = 80
        grep -q '^\[dm\] FATAL \[RED\] ' "$work/$side.out"
    done
    cmp "$work/reference.out" "$work/port.out"
done
echo 'NVN command recording matched 54 handlers in 512 streams and 7 fatal cases'
