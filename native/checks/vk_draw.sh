#!/bin/sh
# Exercise the pinned and staged draw layers against the same CPU-only encoder.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-draw.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk/hle_vk.m
mkdir -p "$(dirname "$stage")"
cp "$original" "$stage"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

sed -n '/^typedef struct { char kind;/,/^enum { ST_VERT/p
        /^struct VkDeviceMemory_T /p
        /^struct VkBuffer_T /p
        /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
        /^typedef struct { uint32_t op, size; } chdr;/p
        /^enum { QW_OCC /,/^} rs_t;/p
        /^static inline void re_state_reset(/,/^}/p
        /^static MTLViewport vp_of(/p
        /^static MTLCullMode cull_mtl(/,/^}/p' "$original" >"$work/types.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Keep fixture access to the Rust ABI mirrors private to this test.
cat native/vk_draw.rs native/checks/vk_draw.rs >"$work/lib.rs"
rustc "$@" --edition=2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
    --crate-type=staticlib "$work/lib.rs" -o "$work/draw.a"

run() {
    sed -n '/^static MTLScissorRect metal_scissor(/,/^\/\/ ---------- Triangle fans/p
            /^\/\/ Vulkan draw replay$/,/^\/\/ End Vulkan draw replay$/p' "$2" >"$work/draw.inc"
    test -s "$work/draw.inc"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include -Iengine/dm/gfx/nvn $san \
        native/checks/vk_draw.m "$work/draw.a" -framework Foundation -Wl,-dead_strip -o "$work/$1"
    "$work/$1" >"$work/$1.bin"
}
run original "$original"
run staged "$stage"
test -s "$work/original.bin"
cmp "$work/original.bin" "$work/staged.bin"
echo 'Vulkan draw state, tessellation and geometry encoder traces matched in 640 synthetic rounds each'
