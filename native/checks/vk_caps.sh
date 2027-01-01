#!/bin/sh
# Compare the pinned Vulkan reports with the installed C ABI and Rust port.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-caps.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
src=engine/dm/gfx/vk/hle_vk.m
dest="$work/dm/gfx/vk"
mkdir -p "$dest"
cp "$src" "$dest/"
"$install" adapt vk "$work"
if "$install" adapt vk "$work" 2>/dev/null; then
    echo 'Accepted a previously adapted Vulkan implementation' >&2
    exit 1
fi
caps() {
    sed -n '/^\/\/ ---------- Instance and physical device/,/^\/\/ Apple Metal.s read-write texture/p
        /^\/\/ ---------- Surface ----------/,/^\/\/ ---------- Memory and buffers/p' "$1"
}
caps "$src" > "$work/reference.inc"
sed -n '/^#define VK_RUST(/,/^\/\/ VKB:/p' "$dest/hle_vk.m" > "$work/installed.inc"
caps "$dest/hle_vk.m" >> "$work/installed.inc"
test "$(grep -c '^VK_RUST(' "$work/installed.inc")" = 29
test "$(grep -c '^VKB_RUST(vkCreateDevice,' "$work/installed.inc")" = 1

cc=${CC:-clang}
check() {
    san=$1
    shift
    rustc "$@" --edition 2024 --crate-type staticlib -O -Ctarget-cpu="$cpu" -Cpanic=abort \
        -Dwarnings native/vk_caps.rs -o "$work/caps.a"
    set --
    if [ "$san" = rust ]; then
        san=
        rt=$(rustc +nightly --print target-libdir)
        set -- "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    fi
    "$cc" -std=c11 -mcpu="$cpu" $san -O2 -Wall -Wextra -Werror \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include \
        native/checks/vk_caps.c "$work/caps.a" "$@" -o "$work/check"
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
