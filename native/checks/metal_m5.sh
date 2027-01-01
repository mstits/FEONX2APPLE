#!/bin/sh
# Compare the Rust writer and depth cache with the same pinned CPU-side
# Metal descriptors. The fixture never opens a GPU or writes an archive.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal-m5.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
src=engine/dm/gfx/nvn/nvn_mtl.m
mkdir -p "$work/dm/gfx/nvn"
stage="$work/dm/gfx/nvn/nvn_mtl.m"
cp "$src" "$stage"
for part in formats metal_ops metal_driver; do
    "${FEO_INSTALL:-target/release/feo-install}" adapt "$part" "$work"
done
sed -n '/^static NSString \*lib_digest(/,/^}/p
        /^static NSString \*mtl4_vfmt_str(/,/^static NSArray<MTL4PipelineDescriptor \*> \*pre_export_task(/ { /pre_export_task(/!p; }
        /^static id<MTLDepthStencilState> dss_get(/,/^}/p' "$src" >"$work/pinned.inc"
sed -n '/^id feo_m5_library(/,/^\/\/ Metal 4 descriptor projection/p
        /^extern id feo_m5_depth(/p
        /^extern int feo_m5_export(/p' "$stage" >"$work/installed.inc"
grep -q 'feo_m5_archive_key' "$work/installed.inc"
cat >"$work/lib.rs" <<RS
#[path="$PWD/native/metal_helpers.rs"] mod metal_helpers;
#[path="$PWD/native/metal_late_export.rs"] mod metal_late_export;
#[path="$PWD/native/metal_m5.rs"] mod metal_m5;
RS
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cpu=${FEO_CPU:-native}
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Dwarnings -O --test "$work/lib.rs" -o "$work/unit"
"$work/unit"
rustc "$@" --edition 2024 --crate-type staticlib -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Dwarnings -O "$work/lib.rs" -o "$work/m5.a"
"${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -mmacosx-version-min=26.0 -Wall -Wextra -Werror \
    -Wno-incompatible-pointer-types -I"$work" -Iengine/dm/gfx/nvn -Iengine/dm/gfx/nvn/include \
    $san native/checks/metal_m5.m "$work/m5.a" -framework Foundation -framework Metal -Wl,-dead_strip -o "$work/check"
"$work/check"
