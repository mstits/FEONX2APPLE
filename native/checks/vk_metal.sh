#!/bin/sh
# Hardware test. No installed runtime, title, prebuilt library or window.
# FEO_BENCH=1 adds a separate paired CPU texture expansion benchmark.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-metal.XXXXXXXX")
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
src=engine/dm/gfx/vk/hle_vk.m
digest=$(shasum -a 256 "$src" | cut -d' ' -f1)
grep -Fq "\"$digest\"" installer/src/vk.rs || {
    echo "Unexpected Vulkan driver revision" >&2
    exit 1
}

# Reuse the CPU comparison's minimal image declaration. Clang decodes
# the original embedded MSL and compiles the complete pinned CPU loop.
{
    echo '#import <Metal/Metal.h>'
    echo '#include <vulkan/vulkan_core.h>'
    sed -n '/^typedef struct { VkFormat vk; MTLPixelFormat pf;/p
            /^enum { CV_NONE,/p' "$src"
    sed -n '/^struct VkImage_T {$/,/^};$/p' native/checks/vk_format.m
    echo '_Static_assert(sizeof(fmt_t) == 32 && offsetof(fmt_t, conv) == 28, "format ABI");'
    echo '_Static_assert(sizeof(struct VkImage_T) == 32 && offsetof(struct VkImage_T, pitch) == 16, "image ABI");'
    sed -n '/^static uint32_t x4(/,/^\/\/ Before a submit: every converted/p
            /^static const char conv_msl\[\] =$/,/^    ".*";$/p' "$src" |
        sed 's/^static void conv_unpack(/void conv_unpack(/;s/^static const char conv_msl/const char conv_msl/'
} > "$work/reference.m"
"${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror \
    -Iengine/dm/third_party/vulkan-headers/include -c "$work/reference.m" -o "$work/reference.o"

# Use the host's Objective-C bridge. Vulkan compiles its inline kernels
# directly on the device, independently of the host's named MSL table.
export FEO_MSL_TABLE="$work/table.rs"
printf '%s\n' 'static SHADERS: &[Shader] = &[];' 'const COMPILER: &str = "";' > "$FEO_MSL_TABLE"
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" --cfg feo_host_msl \
    native/checks/vk_metal.rs -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check"
