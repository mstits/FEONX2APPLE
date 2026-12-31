#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_pools.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
sed -n '
    /^#define OLOG(/p
    /^static void \*grow_pool_table(/,/^}/p
    /^typedef struct .* dpool_range;$/,/^NVN(nvnSamplerPoolGetSize,/p
    /^NVN(nvnTexturePoolSetDebugLabel,/p
    /^NVN(nvnSamplerPoolSetDebugLabel,/p
' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c '^NVN(' "$work/reference.inc")" = 16
sed -n '/pthread_mutex_lock(&g_dpool_mu);/,/pthread_mutex_unlock(&g_dpool_mu);/p' \
    "$pkg/hle_nvn_teardown.inc" > "$work/reset.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_pools.rs -o "$work/pools.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_pools.c "$work/pools.a" -o "$work/check"
"$work/check"
