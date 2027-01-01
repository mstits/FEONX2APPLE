#!/bin/sh
# Compare the real pinned and staged submit paths with an in-memory queue.
# The synthetic Objective-C fixture links Foundation only.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-submit.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$stage")"
cp "$original" "$stage"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

sed -n '/^struct VkBuffer_T {/p
    /^struct VkQueryPool_T {/p
    /^struct VkFence_T {/p
    /^typedef struct { uint64_t compat; VkDescriptorSet pushed; } recorded_set;/p
    /^struct VkCommandBuffer_T {/,/^};/p
    /^enum { C_BRP = 1,/,/} chdr;/p
    /} c_copyb;/p
    /} c_fill;/p
    /} c_update;/p
    /} c_exec;/p
    /^enum { QW_OCC = 0,/,/^} subq_t;/p' "$original" >"$work/records.inc"

set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib native/vk_submit.rs -o "$work/submit.a"

run() {
    name=$1
    file=$2
    shift 2
    sed -n '/^static void count_ops(/,/^}$/p
        /^_Static_assert(sizeof(query_write).*__builtin_offsetof(query_write, kind)/,/^    const MTLCounterResultTimestamp .*);$/p
        /^\/\/ Empty submissions and small buffer-only transfers/,/^VK(vkQueueBindSparse,/p
        /^VK(vkQueueBindSparse,/,/^}$/ { /^VK(vkQueueBindSparse,/!p; }
        /^\/\/ Vulkan queue submission$/,/^VK_RUST(vkQueueBindSparse,/p' "$file" >"$work/queue.inc"
    sed -n '/^        for (uint32_t i = 0; i < q->nwrites; i++) {/,/^        }$/p
        /^        feo_vk_submit_complete(q->writes,/p' "$file" >"$work/complete.inc"
    if [ "${FEO_SANITIZER:-}" = address ]; then
        # Set CC to Clang matching Rust nightly's LLVM (e.g. llvm@22).
        set -- "$@" -fsanitize=address,undefined -fno-sanitize-recover=all
    fi
    "${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc -Wall -Wextra -Werror -I"$work" \
        -Iengine/dm/third_party/vulkan-headers/include native/checks/vk_submit.m \
        "$@" -framework Foundation -Wl,-dead_strip -o "$work/$name"
    "$work/$name" >"$work/$name.bin"
}
run original "$original"
run staged "$stage" "$work/submit.a"
test -s "$work/original.bin"
cmp "$work/original.bin" "$work/staged.bin"
echo 'Vulkan queue submissions, transfers, query completion and sparse binds matched in 256 synthetic rounds'
