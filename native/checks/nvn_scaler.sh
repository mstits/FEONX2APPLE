#!/bin/sh
# NVN2 extension recording against the pinned host with synthetic GPU objects.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_scaler.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
sed -n '
    /^#define CB(c)/p
    /^#define SNAP_OFF(T)/p
    /^#define REC_SNAP(/p
    /^#define ONCE_LOG(/p
    /^static void \*rec(NVNcommandBuffer /,/^#define REC(/p
    /^NVN_NOPROTO(nvnCommandBufferBuildAccelerationStructures,/,/^NVN_NOPROTO(nvnCommandBufferBindAccelerationStructures,/p
    /^NVN_NOPROTO(nvnCommandBufferBindAccelerationStructures,/,/^}/ { /^NVN_NOPROTO/!p; }
    /^NVN_NOPROTO(nvnCommandBufferSetZCullZF32CompressionEnable,/p
    /^typedef struct .* dlss_params_t;$/,/^NVN_NOPROTO(nvnCommandBufferEvaluateDlss,/p
    /^NVN_NOPROTO(nvnCommandBufferEvaluateDlss,/,/^}/ { /^NVN_NOPROTO/!p; }
    /^\/\/ ---------- NVN2.*DirtyTileMap ----------/,/^NVN_NOPROTO(nvnCommandBufferComputeDirtyTileMap,/p
    /^NVN_NOPROTO(nvnCommandBufferComputeDirtyTileMap,/,/^}/ { /^NVN_NOPROTO/!p; }
' "$pkg/hle_nvn.c" | sed 's/h_nvn/ref_nvn/g' > "$work/reference.inc"
test "$(grep -c '^NVN_NOPROTO(' "$work/reference.inc")" = 60
sed -n '/^static const tex_t \*tex_snap(/,/^}/p' "$pkg/hle_nvn.c" > "$work/snap.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/checks/nvn_scaler.rs -o "$work/scaler.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_scaler.c "$work/scaler.a" -o "$work/check"
"$work/check"

# Each invalid array must reach the same fatal diagnostic and SIGABRT.
for case_id in 0 1 2 3 4 5 6; do
    for side in reference port; do
        code=0
        "$work/check" "$case_id" "$side" > "$work/$side.out" || code=$?
        test "$code" = 80
        grep -q '^\[dm\] FATAL \[RED\] invalid acceleration-structure binding array$' "$work/$side.out"
    done
    cmp "$work/reference.out" "$work/port.out"
done
echo 'NVN2 scaler, dirty tiles and acceleration structures matched 60 entries in 512 rounds and 7 fatal cases'
