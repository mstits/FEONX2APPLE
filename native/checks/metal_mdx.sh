#!/bin/sh
# Exercise the pinned renderer and the actual adapted call sites, CPU only.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_mdx.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done

# Do not link a GPU or submit work. Keep the tag guard and update logic
# around the adapted calls. The fixture provides a synthetic sparse map.
sections() {
    awk '
        /^static mdx_ent g_mdx\[|^#define MDX_SLOTS |^#define MDXR_SLOTS |^typedef struct .* } mdx(r|_c0)?_ent;/ { print }
        /^typedef struct .* } mdx_rng;|^static inline int mdx_live\(/ { emit = 1 }
        /^static int pv_hw\(void\);|^static int mdx_wanted\(/ { emit = 0 }
        /^(static|extern) int mdx_multi_span\(|^static int mdxr_find_icb\(/ { emit = 1 }
        /^static int mdx_wanted_multi\(/ { emit = 0 }
        /^static int mdx_find_c0\(/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/mdx.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -I"$work" native/checks/metal_mdx.c "$@"
}
sections "$nvn"
compile $san -o "$work/reference"
sections "$stage"
grep -q 'extern int feo_mdx_rng_finish' "$work/mdx.h"
compile -c -o "$work/fixture.o"
# Use the respective clang and rustc sanitizer runtimes in separate processes.
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_mdx.rs"] mod metal_mdx;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal indirect draw spans, invalidation and lookups matched 256 synthetic tag lifetimes'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    rustc --edition 2024 -Dwarnings native/checks/metal_mdx_bench.rs -o "$work/pairs"
    "$work/pairs" "$work"
fi
