#!/bin/sh
# Compare virtual-pool transitions, page checks, batches and Metal notifications.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_map.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
source="$pkg/hle_nvn.c"
sed -n '
    /^typedef struct .*NVNmemoryPool \*phys;.*} map_req;/p
    /^enum { VPT_LEAF =/,/^struct vpool {/p
    /^static struct vpool \*vpool_of(/p
    /^static const vpte \*vpt_get(/p
' "$source" > "$work/layout.inc"
sed -n '/^static int vpool_map(/,/^}/p' "$source" > "$work/mapper.inc"
sed -n '
    /^static int vpool_overwrites(/,/^static int vpool_map(/ {
        /^static int vpool_map(/!p
    }
    /^NVN(nvnMemoryPoolMapVirtual,/,/^}/p
' "$source" > "$work/reference.inc"
sed -n '/^const struct feo_nvn_map_bindings {/,/^int feo_nvn_map_apply(/p' \
    installer/src/nvn_objects.rs > "$work/accessors.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/nvn_map.rs -o "$work/map.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_map.c "$work/map.a" -o "$work/check"
"$work/check"
