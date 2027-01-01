#!/bin/sh
# Exercise actual Objective-C dispatch and ARC with CPU-only object doubles.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-bind.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
src=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$src" "$stage/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"
sed -n '/^typedef struct { char kind;/,/^static int is_arg(/p
        /^typedef struct { VkFormat vk; MTLPixelFormat pf;/p
        /^enum { MAX_VIEWPORTS = /p
        /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
        /^typedef struct { uint32_t op, size; } chdr;/p
        /^enum { QW_OCC/,/^typedef __typeof__.*replay_set;/p
        /^static VkDescriptorSet shader_set(/,/^}/p' "$src" >"$work/types.inc"
sed -n '/^static int ab_init(/,/^struct VkCommandPool_T /{ /^struct VkCommandPool_T /!p; }
        /^static void put_buf(/,/^static MTLScissorRect metal_scissor(/{ /^static MTLScissorRect metal_scissor(/!p; }' \
    "$src" >"$work/original.inc"
sed -n '/^_Static_assert(ST_COUNT == /,/^static int argbuf_ok(/p
        /^_Static_assert(sizeof(replay_set) == 80 \&\& __builtin_offsetof(rs_t, re)/,/^#define bind_args /p' \
    "$stage/hle_vk.m" >"$work/installed.inc"

# Attach the test as a child module so the ABI mirrors stay private.
cp native/vk_bind.rs "$work/check.rs"
cat >>"$work/check.rs" <<RS
#[path="$PWD/native/vk_table.rs"] mod vk_table;
#[path="$PWD/native/checks/vk_bind.rs"] mod trials;
fn main() { trials::run(); }
RS
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-variable -fobjc-arc $san \
    -I"$work" -Iengine/dm/third_party/vulkan-headers/include -c native/checks/vk_bind.m -o "$work/doubles.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    "$work/check.rs" -Clink-arg="$work/doubles.o" -lframework=Foundation -o "$work/check"
"$work/check"
