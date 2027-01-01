#!/bin/sh
# Compare the two projections of the same CPU-side Metal 4 descriptors.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-late-export.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
src=engine/dm/gfx/nvn/nvn_mtl.m
stage="$work/dm/gfx/nvn/nvn_mtl.m"
mkdir -p "$(dirname "$stage")"
cp "$src" "$stage"
for part in formats metal_ops metal_driver_pr23; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
done

sed -n '/^static NSString \*mtl4_vfmt_str(/,/^@implementation Mtl4Export/p' "$src" >"$work/types.inc"
sed -n '/^static NSArray<NSDictionary \*> \*mtl4_export_colors(/,/^static int mtl4_export_add(/p
        /^static int mtl4_export_add(/,/^}/ { /^static int mtl4_export_add(/!p; }' "$src" >"$work/reference.inc"
sed -n '/^\/\/ Metal 4 descriptor projection/,/^static int mtl4_export_add(/p
        /^static int mtl4_export_add(/,/^}/ { /^static int mtl4_export_add(/!p; }' "$stage" >"$work/installed.inc"
grep -q '^extern void \*feo_late_export(' "$work/installed.inc"
cat native/metal_late_export.rs native/checks/metal_late_export.rs >"$work/lib.rs"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 --crate-type staticlib -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Dwarnings -O "$work/lib.rs" -o "$work/export.a"
"${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -mmacosx-version-min=26.0 -Wall -Wextra -Werror \
    -Wno-incompatible-pointer-types -I"$work" $san native/checks/metal_late_export.m \
    "$work/export.a" -framework Foundation -framework Metal -Wl,-dead_strip -o "$work/check"
"$work/check"
