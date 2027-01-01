#!/bin/sh
# Compare synchronization against the pinned callbacks using synthetic
# completions and relative clock steps. No Metal or display is required.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-sync.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
src=engine/dm/gfx/vk/hle_vk.m
dest="$work/dm/gfx/vk"
mkdir -p "$dest"
cp "$src" "$dest/"
"$install" adapt vk "$work"
if "$install" adapt vk "$work" 2>/dev/null; then
    echo 'Accepted an unexpected Vulkan sync revision' >&2
    exit 1
fi
sed -n '/^struct VkQueryPool_T {/,/^struct VkFence_T {/p' "$src" > "$work/types.inc"
sed -n '/^static void write_query_result(/,/^}/p
        /^static int fence_done(/p
        /^static void wait_done(uint64_t v) {/,/^VK(vkDestroySemaphore,/p' \
    "$src" > "$work/reference.inc"
sed -n '/^#define VK_RUST(/,/^\/\/ VKB:/p
        /^extern void feo_vk_write_query_result(/,/^#define write_query_result /p
        /^static void wait_done(uint64_t v) {/,/^VK_RUST(vkDestroySemaphore,/p' \
    "$dest/hle_vk.m" > "$work/installed.inc"
test "$(grep -c '^VK_RUST(' "$work/installed.inc")" = 8
test "$(grep -c '^VKB_RUST(' "$work/installed.inc")" = 4

cc=${CC:-clang}
check() {
    san=$1
    shift
    rustc "$@" --edition 2024 --crate-type staticlib -O -Ctarget-cpu="$cpu" -Cpanic=abort \
        -Dwarnings native/vk_sync.rs -o "$work/sync.a"
    set --
    if [ "$san" = rust ]; then
        san=
        rt=$(rustc +nightly --print target-libdir)
        set -- "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    fi
    "$cc" -std=c11 -mcpu="$cpu" $san -O2 -Wall -Wextra -Werror \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include \
        native/checks/vk_sync.c "$work/sync.a" "$@" -o "$work/check"
    "$work/check"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        # Apple clang and Rust nightly ship different ASan runtimes.
        if "$cc" --version | grep -q 'Apple clang'; then
            check -fsanitize=address,undefined
            check rust +nightly -Zsanitizer=address -Coverflow-checks=yes
        else
            check -fsanitize=address,undefined +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
