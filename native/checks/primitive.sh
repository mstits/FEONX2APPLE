#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
repo=$PWD
nvn="$work/dm/gfx/nvn"
mkdir -p "$nvn"
for name in nvn_primitive.h nvn_geometry.h; do
    src=engine/dm/gfx/nvn/$name
    cp "$src" "$nvn/"
    # Give the original functions external linkage for the C oracle.
    sed -E 's/^static (inline )?//' "$src" > "$work/$name"
done
"$repo/target/release/feo-install" adapt primitive "$work"
printf '%s\n' '#include "nvn_geometry.h"' > "$work/reference.c"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib \
    native/primitive.rs -o "$work/primitive.a"
set --
for symbol in nvn_expand_primitive nvn_quad_strip_emit nvn_quad_strip_triangles nvn_geo_topology \
              nvn_geo_width nvn_geo_assemble nvn_geo_compact_map nvn_geo_capture_runs; do
    set -- "$@" "-D$symbol=ref_$symbol"
done
clang -O2 -Wall -Wextra -Werror -mcpu="$cpu" "$@" -c "$work/reference.c" -o "$work/ref.o"
clang -O2 -Wall -Wextra -Werror -mcpu="$cpu" -I"$work/dm/gfx/nvn" \
      native/checks/primitive.c "$work/ref.o" "$work/primitive.a" -o "$work/check"
"$work/check"
