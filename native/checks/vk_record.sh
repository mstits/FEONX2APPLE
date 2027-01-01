#!/bin/sh
# Exercise the real recording and descriptor paths without creating a Metal device.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-record.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk
install=${FEO_INSTALL:-target/release/feo-install}
mkdir -p "$stage"
cp "$original" "$stage/"
"$install" adapt vk "$work"
if "$install" adapt vk "$work" 2>/dev/null; then
    echo 'Vulkan adapter accepted a modified host' >&2
    exit 1
fi

# Verify all names in registration order, including aliases and big-stack calls.
entries() {
    sed -En 's/^(VKB?|VK_ALIAS)(_RUST)?\((vk[A-Za-z0-9_]+),.*/\1 \3/p' "$1"
}
entries "$original" >"$work/original.names"
entries "$stage/hle_vk.m" >"$work/adapted.names"
cmp "$work/original.names" "$work/adapted.names"
if grep -Eq '^VKB?\(' "$stage/hle_vk.m"; then
    echo 'Unexpected Objective-C Vulkan handler' >&2
    exit 1
fi

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat >"$work/lib.rs" <<EOF2
#[path = "$PWD/native/vk_record.rs"] mod vk_record;
#[path = "$PWD/native/vk_desc.rs"] mod vk_desc;
EOF2
rustc "$@" --edition=2024 --crate-type=staticlib -Dwarnings -Cpanic=abort \
    -Ctarget-cpu="$cpu" -O "$work/lib.rs" -o "$work/record.a"

run() {
    name=$1; file=$2; shift 2
    sed -n '
        /^struct VkDeviceMemory_T /,/^struct VkSampler_T /p
        /^\/\/ VK_EXT_extended_dynamic_state: all twelve/,/^};/p
        /^#define MAXB /,/^struct VkFramebuffer_T /p
        /^struct VkCommandPool_T /,/^static void \*zalloc(/p
        /^\/\/ ---------- Descriptor sets/,/^\/\/ ---------- Shaders and pipelines/p
        /^\/\/ ---------- Command buffers: recording/,/^\/\/ Vulkan 1.3 \/ 1.4 core names/p
    ' "$file" >"$work/record.inc"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include $san \
        native/checks/vk_record.m "$@" -framework Foundation -o "$work/$name"
    "$work/$name" >"$work/$name.bin"
}
run original "$original"
run adapted "$stage/hle_vk.m" "$work/record.a"
cmp "$work/original.bin" "$work/adapted.bin"
echo 'Vulkan registration order, render passes, command pools, push descriptors and dynamic state matched in 320 synthetic rounds'
