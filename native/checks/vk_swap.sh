#!/bin/sh
# Compare the pinned and adapted swapchains with a synthetic display and clock.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-swap.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
install=${FEO_INSTALL:-target/release/feo-install}
original=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$original" "$stage/"
"$install" adapt vk "$work"
adapted=$stage/hle_vk.m
for entry in CreateSwapchainKHR DestroySwapchainKHR AcquireNextImageKHR QueuePresentKHR; do
    grep -q "^VKB_RUST(vk$entry," "$adapted"
done
grep -q '^VK_RUST(vkGetSwapchainImagesKHR,' "$adapted"

sed -n '
    /^static pthread_mutex_t g_vk_live_mu/,/^static void dtor_mem/ { /^static void dtor_mem/!p; }
    /^static void dtor_swap(/,/^}/p
    /^static void vk_wake_swap_cb(/,/^}/p
' engine/dm/gfx/vk/hle_vk_teardown.inc >"$work/lifetime.inc"

run() {
    name=$1; file=$2; shift 2
    sed -n '
        /^typedef struct { VkFormat vk; MTLPixelFormat pf;/p
        /^struct VkImage_T /,/^ *int swap; };/p
        /^struct VkFence_T /p
        /^struct VkSwapchainKHR_T /p
    ' "$file" >"$work/types.inc"
    sed -n '/^\/\/ ---------- Swapchain and present/,/^\/\/ ---------- Function lookup/p' "$file" >"$work/swap.inc"
    "$cc" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include \
        native/checks/vk_swap.m "$@" -framework Foundation -framework CoreFoundation -o "$work/$name"
    "$work/$name" >"$work/$name.bin"
}
build() {
    rustc "$@" --edition=2024 --crate-type=staticlib -Dwarnings -Cpanic=abort \
        -Coverflow-checks=yes -Ctarget-cpu="$cpu" -O native/vk_swap.rs -o "$work/swap.a"
}
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
run original "$original" $san
build
run adapted "$adapted" "$work/swap.a" $san
cmp "$work/original.bin" "$work/adapted.bin"
if [ -n "$san" ]; then
    # Avoid loading Clang's ASan alongside the Rust nightly runtime.
    build +nightly -Zsanitizer=address
    rt=$(rustc +nightly --print target-libdir)
    run rust_asan "$adapted" "$work/swap.a" "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    cmp "$work/original.bin" "$work/rust_asan.bin"
fi
echo 'Vulkan swapchain creation, pacing, acquisition, presentation and teardown matched in 320 synthetic rounds'
