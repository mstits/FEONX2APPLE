#!/bin/sh
# Run the pinned descriptor implementation and Rust on identical mock
# resources. Sharing the same objects also makes immutable sampler keys
# (which include pointers) directly comparable. No Metal device is created.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-desc.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
vk=engine/dm/gfx/vk
cpu=${FEO_CPU:-native}
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$vk/hle_vk.m" "$stage/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

sed -n '/^struct VkDeviceMemory_T /,/^struct VkBufferView_T /p
        /^struct VkImageView_T /,/^struct VkSampler_T /p
        /^#define MAXB /,/^struct VkPipelineLayout_T /p' "$vk/hle_vk.m" >"$work/types.inc"
sed -n '/^static uint64_t layout_hash(/,/^\/\/ ---------- Render passes, framebuffers/p' \
    "$vk/hle_vk.m" >"$work/original.inc"
sed -n '/^VK(/ { s/^VK(/ENTRY(/; s/ {.*$//p; }' "$work/original.inc" >"$work/entries.inc"
test "$(wc -l <"$work/entries.inc")" -eq 13
sed -n '/^\/\/ ---------- Descriptor sets/,/^\/\/ ---------- Render passes, framebuffers/p' \
    "$stage/hle_vk.m" >"$work/bridge.inc"
sed -n 's/^VK_RUST(\(.*\));$/ENTRY(\1)/p' "$work/bridge.inc" >"$work/adapted.inc"
cmp "$work/entries.inc" "$work/adapted.inc"
sed -n '/^static pthread_mutex_t g_vk_live_mu/,/^static void dtor_mem(/p' \
    "$vk/hle_vk_teardown.inc" | sed '$d' >"$work/registry.inc"
sed -n '/^static void vk_live_free_cb(/,/^}/p
        /^static void vk_set_free_cb(/,/^}/p' "$vk/hle_vk_teardown.inc" >"$work/release.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    # Use CC pointing to LLVM clang matching the nightly Rust sanitizer.
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/vk_desc.rs -o "$work/desc.a"
"${CC:-clang}" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -fobjc-arc $san \
    -Iengine/dm/third_party/vulkan-headers/include -I"$work" native/checks/vk_desc.m \
    "$work/desc.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
