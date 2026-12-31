#!/bin/sh
# Compare pool and buffer ABI behavior using synthetic storage only.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_buffer.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn

# Use the original bodies, their object layouts and the same signature
# typedefs as the driver's registration table.
sed -n '
    /^#define OLOG(/p
    /^#define ONCE_LOG(/p
    /^NVN(nvnMemoryPoolBuilderSetDefaults,/,/^NVN(nvnMemoryPoolBuilderGetFlags,/p
    /^static uint8_t \*pool_cpu_map(/,/^}/p
    /^static void pool_mark_addressed(/,/^}/p
    /^NVN(nvnMemoryPoolGetBufferAddress,/,/^}/p
    /^typedef struct .* buf_builder_t;/,/^NVN(nvnMemoryPoolSetDebugLabel,/p
    /^NVN(nvnBufferBuilderGetMemory/p
    /^NVN(nvnBufferBuilderGetSize,/p
' "$nvn/hle_nvn.c" > "$work/reference.inc"
sed -n 's/^NVN(\([^,]*\),.*/ENTRY(\1)/p' "$work/reference.inc" > "$work/names.inc"
test "$(wc -l < "$work/names.inc")" -eq 31

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_buffer.rs -o "$work/buffer.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$nvn" -I"$nvn/include" -Iengine/dm/host \
    native/checks/nvn_buffer.c "$work/buffer.a" -o "$work/check"
"$work/check"
