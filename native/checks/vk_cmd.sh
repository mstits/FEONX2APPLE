#!/bin/sh
# Pair the pinned command handlers with the installed Rust registrations.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-cmd.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
staged=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

# These records do not use Metal objects. Keep the exact layout, representing
# the two Objective-C references in VkImage_T with opaque pointers.
sed -n '/^static _Atomic uint64_t g_done;/p
    /^struct VkBuffer_T {/p
    /^struct VkImage_T {/,/int swap; };/p
    /^struct VkQueryPool_T {/p
    /^#define FENCE_NONE /p
    /^struct VkEvent_T {/p
    /^typedef struct { uint64_t compat; VkDescriptorSet pushed; } recorded_set;/p
    /^struct VkCommandBuffer_T {/,/^};/p
    /^static void \*zalloc(/p
    /^enum { C_BRP = 1,/,/^}$/p
    /^VK(vkCmdDrawIndexed,/,/^\/\/ ---------- Command buffers: replay/p' "$original" |
    sed -E 's/__strong id<MTL(Texture|Buffer)>/void */g; s/h_vkCmd/ref_vkCmd/g' >"$work/reference.inc"
sed -n '/^_Static_assert(C_DRAWI == 10/,/^VK_RUST(vkCmdResolveImage2,/p' "$staged" >"$work/adapted.inc"
test "$(grep -c '^VK_RUST(' "$work/adapted.inc")" -eq 54

set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/vk_cmd.rs -o "$work/vk_cmd.a"
set --
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Set CC to Clang matching Rust nightly's LLVM (e.g. llvm@22).
    set -- -fsanitize=address,undefined -fno-sanitize-recover=all
fi
"${CC:-clang}" -std=c11 -O2 -Wall -Wextra -Werror -mcpu="$cpu" "$@" -I"$work" \
    -Iengine/dm/third_party/vulkan-headers/include native/checks/vk_cmd.c \
    "$work/vk_cmd.a" -Wl,-dead_strip -o "$work/check"
"$work/check"
