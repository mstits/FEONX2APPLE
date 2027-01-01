#!/bin/sh
# Sparse texture reverse maps, including the actual NvSparse destructor.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_sparse.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
src=engine/dm/gfx/nvn/nvn_mtl.m
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$src" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Compile the CPU-only class, index functions and allocation statements
# from sparse_make. The page resolver uses synthetic backing addresses.
extract() {
    awk '
        /^#define SP_TILE / { print }
        /^\/\/ Per-NvSparse 64 KB physical-block/ { emit = 1 }
        emit && /^static id<MTLBuffer> zero_buf\(/ { emit = 0 }
        emit { print }
        /^    s->pfree = -1;|^    if \(!gpu\) s->pidx = feo_sp_pidx_new/ {
            print "static void init_index(NvSparse *s, int gpu) {"
            init = 1
        }
        init && /^    s->gen = 0; s->stamp = 0;/ { print "}"; exit }
        init { print }
    ' "$1" > "$work/sparse.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -I"$work" native/checks/metal_sparse.m "$@"
}
extract "$src"
compile $san -framework Foundation -o "$work/reference"
extract "$stage/nvn_mtl.m"
compile -DFEO_HOST -c -o "$work/fixture.o"
# Verify the fixture calls Rust even if the installer binary is stale.
nm -uj "$work/fixture.o" > "$work/imports"
for name in feo_sp_pidx_drop feo_sp_pidx_new feo_sp_pidx_clear feo_sp_pidx_set_contig feo_sp_pidx_set_vrange feo_sp_pidx_has_any feo_sp_pidx_collect sp_dedup_blks; do
    grep -qx "_$name" "$work/imports"
done
# Use the respective ASan runtimes in separate executables.
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" -lframework=Foundation -lobjc - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_sparse.rs"] mod metal_sparse;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal sparse tile reverse maps, dirty blocks, hit lists and teardown matched 256 synthetic lifecycles'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port; do
        "$work/$side" "$side"
    done
fi
