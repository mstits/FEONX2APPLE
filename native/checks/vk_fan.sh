#!/bin/sh
# Run the actual Vulkan fan and query code against CPU-backed Metal buffers.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-fan.XXXXXXXX")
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
        /^struct VkQueryPool_T /p
        /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
        /^enum { C_BRP = 1/,/^typedef struct .* chdr;/p
        /^typedef struct .* c_pipe;/p
        /^typedef struct .* c_ib;/p
        /^typedef struct .* c_eds;/p
        /^typedef struct .* c_drawi*;/p
        /^typedef struct .* c_drawind;/p
        /^typedef struct .* c_qcopy;/p
        /^enum { QW_OCC /,/^} rs_t;/p' "$original" >"$work/types.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat >"$work/lib.rs" <<RS
#[path="$PWD/native/vk_fan.rs"] mod vk_fan;
#[path="$PWD/native/vk_sync.rs"] mod vk_sync;
RS
rustc "$@" --edition=2024 -O -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings \
    --crate-type=staticlib "$work/lib.rs" -o "$work/fan.a"

run() {
    file=$1; shift
    sed -En '/^\/\/ ---------- Triangle fans/,/^static (uint32_t mip_dim|void split_for_transfer)\(/{ /^static (uint32_t mip_dim|void split_for_transfer)\(/!p; }' "$1" >"$work/fan.inc"
    shift
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include -Iengine/dm/gfx/nvn $san \
        native/checks/vk_fan.m "$@" -framework Foundation -Wl,-dead_strip -o "$work/$file"
    "$work/$file" >"$work/$file.bin"
}
run pinned "$original"
run installed "$stage" "$work/fan.a"
test -s "$work/pinned.bin"
cmp "$work/pinned.bin" "$work/installed.bin"
echo 'Vulkan fan scans, direct and indirect draws, conversion records and query copies matched in 512 rounds each'
