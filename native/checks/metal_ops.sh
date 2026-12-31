#!/bin/sh
# Compare both address unions and the virtual pool index without a device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_ops.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$nvn/nvn_hmap.h" "$nvn/nvn_ft_hash.h" "$stage/"
for part in formats metal_helpers metal_ops; do
    "$install" adapt "$part" "$work"
done
if "$install" adapt metal_ops "$work" 2>/dev/null; then
    echo 'Accepted an unexpected Metal pool revision' >&2
    exit 1
fi

# Compile the exact driver sections on each side, including lock and
# generation updates. Skip the render-state functions between sections.
ranges() {
    awk '
        /^static struct .*\*g_addr;|^typedef struct .* feo_pool_span;/ { emit = 1 }
        /^static int g_gmem_active;/ { emit = 0 }
        /^void mtl_pool_addressed\(/ { emit = 1 }
        /^static vrange_tab g_vbuf/ { emit = 0 }
        /^static struct .*\*g_vtouch;|^_Static_assert\(VRANGE_SHIFT/ { emit = 1 }
        /^static int big_of\(/ { emit = 0 }
        /^static int vtouch_add_locked\(/ { emit = 1 }
        /^static int pidx_cmp\(/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/ranges.h"
}

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -O2 -I"$work" native/checks/metal_ops.c "$@"
}
ranges "$nvn"
compile $san -I"$nvn" -o "$work/reference"
ranges "$stage"
# Apple Clang and rustc ship different ASan runtimes. Instrument the C
# reference and the Rust implementation in their respective binaries.
compile -I"$stage" -DFEO_HOST -c -o "$work/fixture.o"
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_ops.rs"] mod metal_ops;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal pool unions and virtual indexes matched 256 synthetic lifecycles'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
