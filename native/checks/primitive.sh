#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
nvn="$work/dm/gfx/nvn"
mkdir -p "$nvn"
cp engine/dm/gfx/nvn/nvn_primitive.h engine/dm/gfx/nvn/nvn_geometry.h "$nvn/"
target/release/feo-install adapt primitive "$work"
clang -x c -Wall -Werror -Wno-pragma-once-outside-header -fsyntax-only "$nvn/nvn_geometry.h"
set --
for symbol in nvn_expand_primitive nvn_quad_strip_emit nvn_quad_strip_triangles nvn_geo_topology \
              nvn_geo_width nvn_geo_assemble nvn_geo_compact_map nvn_geo_capture_runs; do
    set -- "$@" "-D$symbol=ref_$symbol"
done
# Export the original inline functions from the two pinned headers directly.
clang -O2 -Wall -Wextra -Werror -mcpu="$cpu" -x c -Dstatic= -Dinline= "$@" \
    -include engine/dm/gfx/nvn/nvn_geometry.h -c /dev/null -o "$work/ref.o"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib \
    native/primitive.rs -o "$work/primitive.a"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings native/checks/primitive.rs \
    -Clink-arg="$work/ref.o" -Clink-arg="$work/primitive.a" -o "$work/check"
"$work/check"
