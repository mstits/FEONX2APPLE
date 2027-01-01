#!/bin/sh
# Use the pinned CPU decisions as the oracle. The host owns encoder creation
# and command buffers, neither of which is needed for these comparisons.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m7_exec.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
nvn=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
{
    cat <<'C'
#include "nvn_obj.h"
typedef struct { uint64_t src, dst, size, metal[4]; } draw_copy;
static const draw_copy *g_draw_copy;
static int g_ndraw_copy;
C
    sed -n '
        /^static int draw_copy_overlap(/,/^}/p
        /^static const draw_copy \*draw_copy_hit(/,/^}/p
        /^static int draw_binding_op(/,/^}/p
        /^static int unb_keeps(/,/^}/p
    ' "$nvn/nvn_mtl.m"
    cat <<'C'
int pin_copy(const draw_copy *copies, int n, uint64_t a, uint64_t len, int write) {
    g_draw_copy = copies;
    g_ndraw_copy = n;
    const draw_copy *p = draw_copy_hit(a, len, write);
    return p ? (int)(p - copies) : -1;
}
int pin_binding(uint32_t op) {
    return draw_binding_op(op) | (unb_keeps(op) << 1);
}
int pin_barrier(uint32_t bits, int g_enc, int g_pass_swrite, int g_pass_swst, int flags) {
    struct { int late_res, sm_pass, fsp_pass, vdraws; } g_rp = {
        flags & 1, flags & 2, flags & 4, (flags >> 3) & 3
    };
#define vbar_pass_on() (flags & 32)
C
    awk '
        /case OP_BARRIER: .*ordered at the next draw pass/ { barrier=1; next }
        barrier && /PD\("I / { exit }
        barrier { print }
    ' "$nvn/nvn_mtl.m"
    cat <<'C'
    return vbar_keep ? 5 : split ? 4 : order ?
        (!!(bits & NVN_BARRIER_ORDER_PRIMITIVES_BIT) |
         (!!(bits & (NVN_BARRIER_ORDER_FRAGMENTS_BIT | NVN_BARRIER_ORDER_FRAGMENTS_TILED_BIT)) << 1)) : 0;
}
C
} | "${CC:-clang}" -x c -O2 -mcpu="$cpu" $san -I"$nvn" -I"$nvn/include" -c - -o "$work/pin.o"
{
    cat native/metal_m7_exec.rs
    printf '\n#[path="%s/native/checks/metal_m7_exec.rs"] mod parity;\n' "$PWD"
} | rustc "$@" --test --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/pin.o" -o "$work/replay" -
"$work/replay"
