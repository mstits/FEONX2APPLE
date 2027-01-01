#!/bin/sh
# Compare movie publication, readback, slab reuse and write-through patch
# queues with PR23 using its existing CPU/ARC fixture and seeded input stream.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m2_movie.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
nvn=engine/dm/gfx/nvn
for part in metal_driver_pr23 metal_driver; do
    root="$work/$part"
    stage="$root/dm/gfx/nvn"
    mkdir -p "$stage"
    cp "$nvn/nvn_mtl.m" "$stage/"
    for step in formats metal_ops "$part"; do
        "$install" adapt "$step" "$root"
    done
done
pre="$work/metal_driver_pr23/dm/gfx/nvn"
post="$work/metal_driver/dm/gfx/nvn/nvn_mtl.m"

# Reuse the original fixture's mock objects and its extraction boundaries.
# PR23's CPU ownership callbacks and wave counter are identical on both
# sides. Substitute just the movie and patch implementations under test.
fixture=native/checks/metal_surfaces.sh
sed -n '/^#import <Foundation\/Foundation.h>/,/^OBJC$/p' "$fixture" |
    sed '$d;s/^static int tex_need_pfv(/int tex_need_pfv(/' >"$work/driver.m"
sed -n '/^extract() {$/,/^}$/p' "$fixture" >"$work/extract.sh"
. "$work/extract.sh"
extract "$pre"
sed 's|#\[path = "../|#[path = "'"$PWD"'/native/|' native/checks/metal_surfaces.rs >"$work/test.rs"

set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for side in before after; do
    if [ "$side" = after ]; then
        # The fixture replaces the weak alias mapping with a CPU pointer
        # and the actual Metal blits with its reference wave hash.
        {
            echo '@protocol MTLTexture; typedef uint32_t MTLTextureSwizzleChannels;'
            echo 'extern void movie_kept_add(uint64_t); extern int feo_movie_snapshot(const tex_t *, uint64_t *, uint64_t *, uint64_t *);'
            sed -n '/^enum { MOVIE_SLOTS = /,/^int feo_m2_submit(/p' "$post"
            echo 'extern movie_tex_t *movie_lookup_locked(const tex_t *);'
        } >"$work/movie.h"
        {
            sed -n '/^enum { WT_SLAB_SIZE =/p; /^@interface NvWtSlab /,/^static int wt_pkg_eligible(/ { /^static int wt_pkg_eligible(/!p; }
                /^static void wt_patch_release(/p
                /^static void wt_flush_pending(void) {/,/^id feo_m2_alias(/ { /^id feo_m2_alias(/!p; }' "$post"
            sed -n '/^typedef struct .* wt_box;$/p; /^extern int feo_wt_wave(/p; /^extern int wt_bl_check_or_write(/p' "$pre/nvn_mtl.m"
            echo 'id feo_m2_alias(NvPkg *p, uint64_t time) NS_RETURNS_RETAINED { return wt_alias_get(p, time); }'
        } >"$work/patches.h"
        echo 'void feo_m2_emit_patches(wt_patch_t *list, size_t n) { wt_flush_list(list, n); }' >"$work/flush.h"
        echo "#[path = \"$PWD/native/metal_m2_movie.rs\"] mod metal_m2_movie;" >>"$work/test.rs"
        grep -q feo_m2_movie_write "$work/movie.h"
        grep -q feo_m2_write "$work/patches.h"
    fi
    "${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-variable \
        -Wno-unused-parameter -Wno-sign-compare -fobjc-arc -I"$nvn" -I"$nvn/include" \
        -c "$work/driver.m" -o "$work/driver.o"
    rustc "$@" --edition 2024 -O -Dwarnings --cfg surfaces_port -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg="$work/driver.o" -lobjc -lframework=Foundation -lframework=CoreFoundation \
        "$work/test.rs" -o "$work/$side"
    "$work/$side" >"$work/$side.out"
done
cmp "$work/before.out" "$work/after.out"
echo 'Metal movie staging and partial writes matched PR23 across 3072 movie steps and 1024 patches'

cat >"$work/units.rs" <<RS
#[path="$PWD/native/layout.rs"] mod layout;
#[path="$PWD/native/formats.rs"] mod formats;
#[path="$PWD/native/metal_m2_movie.rs"] mod metal_m2_movie;
RS
rustc "$@" --edition 2024 -O -Dwarnings --test -Ctarget-cpu="$cpu" "$work/units.rs" -o "$work/units"
"$work/units"
