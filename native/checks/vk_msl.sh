#!/bin/sh
# The companion vk_prepare test runs both public translators with real
# SPIRV-Cross. Here inject reflection, compiler errors and MSL source bytes.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-msl.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
vk=$PWD/engine/dm/gfx/vk
dest="$work/dm/gfx/vk"
install=${FEO_INSTALL:-target/release/feo-install}
mkdir -p "$dest"
cp "$vk/vk_spirv.cpp" "$vk/vk_spirv.h" "$dest/"
# Both original files are pinned. Check each guard independently, then
# confirm that staging copies the exact reviewed exception boundary.
for file in vk_spirv.cpp vk_spirv.h; do
    echo '// altered' >>"$dest/$file"
    if "$install" adapt vk_msl "$work" 2>/dev/null; then
        echo "Accepted an unexpected revision of $file" >&2
        exit 1
    fi
    cp "$vk/$file" "$dest/"
done
"$install" adapt vk_msl "$work"
cmp native/vk_spirv.cpp "$dest/vk_spirv.cpp"
if "$install" adapt vk_msl "$work" 2>/dev/null; then
    echo 'Accepted an unexpected Vulkan MSL revision' >&2
    exit 1
fi
cp native/checks/vk_msl.hpp "$work/spirv_msl.hpp"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

cxx() {
    "${CXX:-clang++}" -std=c++17 -mcpu="$cpu" $san -O2 -Wall -Wextra -Werror \
        -I"$work" -I"$vk" "$@"
}
cxx -Dvk_spirv_translate=ref_translate -Dvk_spirv_free=ref_free \
    -c "$vk/vk_spirv.cpp" -o "$work/reference.o"
cxx -c "$dest/vk_spirv.cpp" -o "$work/staged.o"
rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
    native/checks/vk_msl.rs -Clink-arg="$work/reference.o" -Clink-arg="$work/staged.o" \
    -lc++ -o "$work/check"
"$work/check"
