#!/bin/sh
# Synthetic movie output and level bounds with pinned NVN layout arithmetic.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_movie.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn
cat > "$work/reference.c" <<'REFERENCE'
#include <mach/mach.h>
#include "nvn_obj.h"
_Static_assert(offsetof(tex_t, L) == 48 && offsetof(tex_t, d) == 4 && sizeof(tex_t) == 128, "texture prefix");
_Static_assert(sizeof(sync_t) == 16 && offsetof(sync_t, fence) == 8, "sync ABI");
_Static_assert(sizeof(NVNcopyRegion) == 24, "region ABI");
void write_texels(const tex_t *, const view_t *, const NVNcopyRegion *, const uint8_t *, size_t, size_t);
void verify_movie(void);
int main(void) { verify_movie(); }
REFERENCE
sed -n '/^int nvn_tex_level_range(/,/^}/p
        /^int nvn_host_write_texture(/,/^}/p
        /^int nvn_host_signal_sync(/,/^}/p' "$pkg/hle_nvn.c" >> "$work/reference.c"
test "$(grep -c '^int nvn_' "$work/reference.c")" = 3

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/checks/nvn_movie.rs -o "$work/movie.a"
set --
for name in g_nvn_fmt_lut nvn_tex_layout nvn_tex_data_size nvn_tex_storage_class \
            nvn_tex_level_gobs nvn_tex_level_offset nvn_tex_level_tiles nvn_tex_sparse_tiles nvn_tbuf_rows \
            nvn_tex_level_range nvn_host_write_texture nvn_host_signal_sync; do
    set -- "$@" "-D$name=ref_$name"
done
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wl,-dead_strip \
    -I"$pkg" -I"$pkg/include" -Iengine/dm/host "$@" -Dwrite_texels=feo_nvn_write_texels \
    "$work/reference.c" "$pkg/nvn_tex.c" "$work/movie.a" -o "$work/check"
"$work/check"
