#!/bin/sh
# Build the pinned lookup functions only for this comparison. Their VM
# globals and the installed binding table are shared by both implementations.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_sparse.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
source="$pkg/hle_nvn.c"
cpu=${FEO_CPU:-native}

sed -n '
    /^enum { VPT_LEAF =/,/^static _Atomic uint64_t g_vp_overlap_gen/p
    /^static inline int vpool_outside_bbox(/,/^static int g_vp_backing_n/p
    /^enum { VNOTE_N =/,/^static struct .* g_vsh_note\[/p
    /^static const vpte \*vpt_get(/p
    /^static const uint8_t \*vpte_mem(/p
    /^static size_t vmap_first(/,/^}/p
    /^static size_t vshadow_first(/,/^}/p
' "$source" | sed 's/g_nvp, g_cvp, /g_nvp, /; s/g_vp_backing_n, g_vp_backing_cap/g_vp_backing_n/' > "$work/layout.inc"
sed -n '/^int nvn_host_readable(/,/^NVN(nvnCommandBufferDrawElementsIndirect,/ {
    /^NVN(/!p
}' "$source" > "$work/reference.inc"
sed -En 's/^(int |uint64_t |const uint8_t \*\*?|void )(nvn_[a-z_]+)\(.*/#define \2 ref_\2/p' \
    "$work/reference.inc" > "$work/names.inc"
test "$(wc -l < "$work/names.inc")" -eq 28
sed -n '/^const struct feo_nvn_sparse_bindings {/,/^void feo_nvn_sparse_written(/p' \
    installer/src/nvn_runtime.rs > "$work/accessors.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host -x c -c - -o "$work/ref.o" <<'C'
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/param.h>
#include "names.inc"
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_obj.h"
#include "nvn_dirty.h"
#include "layout.inc"

_Static_assert(offsetof(pool_t, vp) == 24 && VPT_LEAF == 512, "guest");
_Static_assert(sizeof(struct vpool) == 144 && offsetof(struct vpool, pt) == 72, "pool");
_Static_assert(offsetof(struct vpool, log) == 104 && offsetof(struct vpool, sh) == 120, "log");
_Static_assert(sizeof(struct vshadow) == 120 && sizeof(vpte) == 32, "page");
_Static_assert(VLOG_N == 4096 && VNOTE_N == 8192, "rings");

#define vshadow_arm_entry feo_nvn_sparse_arm
void vshadow_arm_entry(const struct vpool *, struct vshadow *, uint64_t, uint64_t);
void vshadow_written(struct vpool *, uint64_t, uint64_t);
#include "accessors.inc"
#include "reference.inc"
C
cat native/nvn_sparse.rs > "$work/check.rs"
cat >> "$work/check.rs" <<RS
#[path = "$PWD/native/checks/nvn_sparse.rs"]
mod fixture;
#[unsafe(export_name = "main")]
extern "C" fn check_main() -> i32 { fixture::run(); 0 }
RS
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib "$work/check.rs" -o "$work/check.a"
"${CC:-clang}" -mcpu="$cpu" $san "$work/ref.o" "$work/check.a" -o "$work/check"
"$work/check"
