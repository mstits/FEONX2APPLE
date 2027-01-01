#!/bin/sh
# Compare host pipeline construction and destruction on a CPU-only device double.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-pipeline.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$original" "$stage/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"

sed -n '/^typedef struct { char kind;/,/^enum { ST_VERT/p
        /^struct VkShaderModule_T /p
        /^struct VkPipelineCache_T /p
        /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
        /^static void ab_free(/,/^}/p
        /^static void \*zalloc(/p' "$original" >"$work/types.inc"
sed -n '/^static void dtor_pipe(/,/^}/p' engine/dm/gfx/vk/hle_vk_teardown.inc >"$work/release.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
cat >"$work/lib.rs" <<RUST
#[path="$PWD/native/vk_format.rs"] mod vk_format;
#[path="$PWD/native/vk_pipeline.rs"] mod vk_pipeline;
RUST
rustc "$@" --edition=2024 --crate-type=staticlib -Dwarnings -Cpanic=abort \
    -Ctarget-cpu="$cpu" -O "$work/lib.rs" -o "$work/pipeline.a"

run() {
    name=$1; file=$2; shift 2
    sed -n '/^\/\/ ---------- Formats /,/^\/\/ ---------- Device-wide state/p
            /^\/\/ Pipeline caches hold nothing/,/^\/\/ ---------- Command buffers: recording/p' \
            "$file" >"$work/pipeline.inc"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror \
        -Wno-unused-function -Wno-unused-variable -Wno-missing-field-initializers \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include -Iengine/dm/gfx/nvn $san \
        native/checks/vk_pipeline.m "$@" -framework Foundation -framework Metal \
        -Wl,-dead_strip -o "$work/$name"
    "$work/$name" >"$work/$name.bin"
}
run original "$original"
run adapted "$stage/hle_vk.m" -DADAPTED "$work/pipeline.a"
cmp "$work/original.bin" "$work/adapted.bin"
echo 'Vulkan pipeline caches, descriptor plans, graphics and compute lifetimes matched in 640 synthetic rounds'
