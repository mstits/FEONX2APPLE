#!/bin/sh
# Compare NVN binding records against the exact pinned implementation.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_bind.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# The pinned single vertex buffer function must call the pinned plural form.
sed -n '
    /^#define CB(c)/p
    /^static void \*rec(NVNcommandBuffer /,/^static inline .* void put64(/p
    /^static inline int slots_fit(/,/^}/p
    /^NVN(nvnCommandBufferBindProgram,/,/^\/\/ which: 0 value mask/p
    /^#define ONCE_LOG(/p
    /^static void push_const(/,/^NVN_NOPROTO(nvnCommandBufferSetRepresentativeFragmentTest,/p
    /^NVN(nvnCommandBufferBindTexture,/,/^NVN(nvnCommandBufferBindVertexBuffer,/p
' "$pkg/hle_nvn.c" | sed 's/h_nvnCommandBuffer/ref_nvnCommandBuffer/g' > "$work/reference.inc"
test "$(grep -c '^NVN.*(nvnCommandBuffer' "$work/reference.inc")" = 33

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/nvn_bind.rs -o "$work/bind.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_bind.c "$work/bind.a" -o "$work/check"
"$work/check"
