#!/bin/sh
# Hardware-only Vulkan resource test. The small synthetic shader is compiled
# with the same Xcode Metal toolchain required to build the game host.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-device-metal.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
for file in vk_device vk_device.rs vk_metal.rs vk_pipeline.rs vk_format.rs vk_image.rs vk_memory.rs \
            vk_bind.rs vk_desc.rs vk_swap.rs vk_shader.rs vk_table.rs vk_view.rs msl_mount.rs romfs.rs; do
    ln -s "$PWD/native/$file" "$work/$file"
done
cp native/checks/vk_device_metal.rs "$work/main.rs"
mkdir "$work/vk"
cat >"$work/example.metal" <<'MSL'
#include <metal_stdlib>
using namespace metal;
kernel void vk_a123456789abcdef(device uint *data [[buffer(0)]], uint id [[thread_position_in_grid]]) {
    data[id] = data[id] * 3 + id;
}
MSL
printf 'a123456789abcdef\tcomp:4,1,1\t\n' >"$work/vk/vk_shaders.tsv"
xcrun -sdk macosx metal -c "$work/example.metal" -o "$work/example.air"
xcrun -sdk macosx metallib "$work/example.air" -o "$work/vk/vk_shaders.metallib"
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition=2024 -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" -O "$work/main.rs" -o "$work/check"
unset DM_ROMFS DM_MSL_DIR DM_VK_CAPTURE
DM_MSL_DIR="$work" "$work/check"
DM_ROMFS="$work/image" "$work/check"
