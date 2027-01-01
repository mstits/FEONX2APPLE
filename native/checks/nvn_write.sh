#!/bin/sh
# Exercise both NVN texture writes and the movie fallback without a Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_write.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# The fixture uses the host's object definitions. Enable just the nested
# write module in this standalone CPU build.
cp native/layout.rs native/texture.rs native/metal.rs native/nvn_texture.rs native/nvn_write.rs "$work"
printf '\n#[path = "nvn_write.rs"] mod write_fixture;\n' >> "$work/nvn_texture.rs"
cat > "$work/write.rs" <<'RS'
mod layout;
mod nvn_texture;
mod texture;
RS

sed -n '
    /^#define CTX(t)/p
    /^#define ONCE_LOG(/p
    /^static int write_region_bl(/,/^int nvn_tex_level_range(/p
    /^int nvn_tex_level_range(/,/^}/ { /^int nvn_tex_level_range(/!p; }
' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c '^NVN(nvnTextureWriteTexels' "$work/reference.inc")" = 2

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib "$work/write.rs" -o "$work/write.a"

# Keep the reference geometry, offset and transfer code independent.
set --
for fn in g_nvn_fmt_lut nvn_tex_layout nvn_tex_data_size nvn_tex_storage_class \
          nvn_tex_level_gobs nvn_tex_level_offset nvn_tex_level_tiles nvn_tex_sparse_tiles nvn_tbuf_rows \
          nvn_bl_offset nvn_swizzle nvn_deswizzle nvn_deswizzle_from nvn_deswizzle_geom nvn_deswizzle_region \
          nvn_deswizzle_pick nvn_deswizzle_tile nvn_deswizzle_tile_3d nvn_deswizzle_visit; do
    set -- "$@" "-D$fn=ref_$fn"
done
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wl,-dead_strip \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    "$@" "$pkg/nvn_tex.c" "$pkg/../tex/nvn_deswizzle.c" \
    native/checks/nvn_write.c "$work/write.a" -o "$work/check"
"$work/check"
