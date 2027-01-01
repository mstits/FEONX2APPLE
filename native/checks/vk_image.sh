#!/bin/sh
# Exercise Vulkan images against the pin with an in-memory Metal test double.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-image.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
original=engine/dm/gfx/vk/hle_vk.m
staged=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

sed -n '/^\/\/ ---------- Formats /,/^static int fmt_has_stencil(/p
        /^struct VkImage_T {/,/int swap; };/p' "$original" >"$work/types.inc"
sed -n '1,/^static void dtor_mem(/ { /^static void dtor_mem(/!p; }
        /^static void dtor_img(/p' \
    engine/dm/gfx/vk/hle_vk_teardown.inc >"$work/lifetime.inc"
sed -n '/^static void dedicated_req(/,/^}/p
        /^static int image_view_formats_supported(/,/^}/p
        /^static VkDeviceSize img_bytes(/,/^VKB(vkBindImageMemory2,/p
        /^VKB(vkBindImageMemory2,/,/^}/ { /^VKB(vkBindImageMemory2,/!p; }' \
    "$original" >"$work/original.inc"
sed -n '/^extern uint32_t feo_vk_conv_ob(/p
        /^extern void feo_vk_conv_unpack(/p
        /^static VkImage \*g_conv;/,/^VKB_RUST(vkBindImageMemory2,/p' "$staged" >"$work/staged.inc"
test "$(grep -c '^VK_RUST(' "$work/staged.inc")" -eq 3
test "$(grep -c '^VKB_RUST(' "$work/staged.inc")" -eq 4

# Link the production format and dedicated-memory queries used by the image API.
check() {
    san=$1
    shift
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --crate-type=staticlib - -o "$work/image.a" <<RS
#[path="$PWD/native/vk_format.rs"] mod vk_format;
#[path="$PWD/native/vk_caps.rs"] mod vk_caps;
#[path="$PWD/native/vk_image.rs"] mod vk_image;
RS
    set --
    if [ "$san" = rust ]; then
        san=
        rt=$(rustc +nightly --print target-libdir)
        set -- "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    fi
    "$cc" -O2 -Wall -Wextra -Werror -Wno-missing-field-initializers -mcpu="$cpu" -fobjc-arc \
        $san -I"$work" -Iengine/dm/third_party/vulkan-headers/include native/checks/vk_image.m \
        "$work/image.a" "$@" -Wl,-dead_strip -framework Foundation -framework CoreFoundation -o "$work/check"
    "$work/check"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        # Apple and nightly Rust use different ASan runtimes.
        if "$cc" --version | grep -q 'Apple clang'; then
            check "-fsanitize=address,undefined -fno-sanitize-recover=all"
            check rust +nightly -Zsanitizer=address -Coverflow-checks=yes
        else
            check "-fsanitize=address,undefined -fno-sanitize-recover=all" +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
