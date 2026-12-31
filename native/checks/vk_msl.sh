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
if "$install" adapt vk_msl "$work" 2>/dev/null; then
    echo 'Accepted Vulkan MSL before SPIR-V preparation' >&2
    exit 1
fi
"$install" adapt vk_prepare "$work"
"$install" adapt vk_msl "$work"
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

cat >"$work/port.rs" <<EOF2
#[path = "$PWD/native/vk_prepare.rs"]
mod vk_prepare;
#[path = "$PWD/native/vk_msl.rs"]
mod vk_msl;
EOF2
rustc "$@" --edition 2024 --crate-type staticlib -O -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Dwarnings "$work/port.rs" -o "$work/port.a"
cxx() {
    "${CXX:-clang++}" -std=c++17 -mcpu="$cpu" $san -O2 -Wall -Wextra -Werror \
        -I"$work" -I"$vk" "$@"
}
cxx -Dvk_spirv_translate=ref_translate -Dvk_spirv_free=ref_free \
    -c "$vk/vk_spirv.cpp" -o "$work/reference.o"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fno-sanitize-link-runtime "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
cxx "$dest/vk_spirv.cpp" native/checks/vk_msl.cpp "$work/reference.o" "$work/port.a" "$@" -o "$work/check"
"$work/check"
