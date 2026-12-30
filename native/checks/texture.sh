#!/bin/sh
# Run from a checkout after syncing the pinned engine.
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gfx=engine/dm/gfx
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
cat > "$tmp/entry.rs" <<RUST
#[path = "$PWD/native/layout.rs"] mod layout;
#[path = "$PWD/native/texture.rs"] mod texture;
RUST
# Optional memory checks require a local nightly Rust toolchain.
if [ "${FEO_SANITIZE:-0}" = 1 ]; then
    set -- +nightly -Zsanitizer=address -Coverflow-checks=yes -Cdebug-assertions=yes
    san="-fsanitize=address,undefined"
else
    set --
    san=""
fi
rustc "$@" --edition 2024 --crate-type staticlib -C panic=abort -C target-cpu="$cpu" -C opt-level=3 "$tmp/entry.rs" -o "$tmp/libtex.a"
for test in "$gfx/tex/tests/t_tex.c" "$gfx/tests/t_sparse_layout.c"; do
    "$cc" $san -O2 -Wall "$test" "$tmp/libtex.a" -o "$tmp/test"
    "$tmp/test" > "$tmp/log" || { cat "$tmp/log"; exit 1; }
    tail -1 "$tmp/log"
done
# Compile the unmodified C transfer and layout together under distinct names.
# This measures the full call on each side, including geometry setup.
set --
for fn in g_nvn_fmt_lut nvn_tex_layout nvn_tex_data_size nvn_tex_storage_class \
          nvn_tex_level_gobs nvn_tex_level_offset nvn_tex_level_tiles nvn_tex_sparse_tiles nvn_tbuf_rows \
          nvn_bl_offset nvn_swizzle nvn_deswizzle nvn_deswizzle_from nvn_deswizzle_geom nvn_deswizzle_region nvn_deswizzle_pick nvn_deswizzle_tile nvn_deswizzle_tile_3d nvn_deswizzle_visit; do
    set -- "$@" "-D$fn=ref_$fn"
done
"$cc" $san -O2 -mcpu="$cpu" "$@" -c "$gfx/nvn/nvn_tex.c" -o "$tmp/ref-layout.o"
"$cc" $san -O2 -mcpu="$cpu" "$@" -c "$gfx/tex/nvn_deswizzle.c" -o "$tmp/reference.o"
"$cc" $san -O2 -Wall -Wextra -Werror -I"$gfx/tex" native/checks/texture.c "$tmp/reference.o" "$tmp/ref-layout.o" "$tmp/libtex.a" -o "$tmp/bench"
"$tmp/bench"
