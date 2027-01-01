#!/bin/sh
# Exercise the pinned functions and installed Vulkan declarations together.
# The test supplies the read-write texture tier without creating a Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-format.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
install=${FEO_INSTALL:-target/release/feo-install}
headers=engine/dm/third_party/vulkan-headers/include
original=engine/dm/gfx/vk/hle_vk.m
staged=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"$install" adapt vk "$work"

sed -n '/^\/\/ ---------- Formats /,/^\/\/ ---------- Device-wide state/p' \
    "$original" > "$work/formats.inc"
sed -n '/^static int storage_image_supported(/,/^VK(vkGetImageSparseMemoryRequirements,/p
        /^static VkDeviceSize img_bytes(/,/^}/p
        /^static uint32_t x4(/,/^\/\/ Before a submit: every converted/p' \
    "$original" > "$work/original.inc"
sed -n '/^_Static_assert(sizeof(fmt_t)/,/^extern void feo_vk_conv_unpack(/p
        /^NSUInteger feo_vk_texture_tier(/,/^VK_RUST(vkGetImageSparseMemoryRequirements,/p' \
    "$staged" > "$work/staged.inc"
sed -n '/^        feo_vk_conv_unpack(im->/p' "$staged" > "$work/unpack.inc"
test "$(wc -l < "$work/unpack.inc")" -eq 1
test "$(grep -c '^VK_RUST(' "$work/staged.inc")" = 4

# AddressSanitizer requires CC to use the same runtime ABI as nightly rustc.
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/checks/vk_format.rs -o "$work/vk_format.a"
"$cc" -O2 -Wall -Wextra -Werror -Wno-missing-field-initializers -mcpu="$cpu" -fobjc-arc \
    $san -I"$work" -I"$headers" native/checks/vk_format.m "$work/vk_format.a" \
    -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
