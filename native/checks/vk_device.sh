#!/bin/sh
# Compare complete Rust pipeline construction with the pinned Metal host.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-device.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
sed -n '/^typedef struct { char kind;/,/^enum { ST_VERT/p
        /^struct VkShaderModule_T /p
        /^struct VkPipelineCache_T /p
        /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
        /^static void ab_free(/,/^}/p
        /^static void \*zalloc(/p' "$original" >"$work/types.inc"
sed -n '/^static void dtor_pipe(/,/^}/p' engine/dm/gfx/vk/hle_vk_teardown.inc >"$work/release.inc"

case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

for file in vk_device vk_metal.rs vk_pipeline.rs vk_format.rs vk_image.rs vk_memory.rs \
            vk_swap.rs vk_shader.rs vk_table.rs vk_view.rs msl_mount.rs romfs.rs; do
    ln -s "$PWD/native/$file" "$work/$file"
done
cat native/vk_device.rs native/checks/vk_device_cache.rs >"$work/vk_device.rs"
cp native/checks/vk_device.rs "$work/lib.rs"
compile_rust() {
    rustc "$@" --edition=2024 --crate-type=staticlib -Dwarnings -Cpanic=abort \
        -Ctarget-cpu="$cpu" -O "$work/lib.rs" -o "$work/device.a"
}
compile_rust

export DM_MSL_DIR="$work"
mkdir "$work/vk"
: >"$work/vk/vk_shaders.tsv"
: >"$work/vk/vk_shaders.metallib"
run() {
    name=$1; shift
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror \
        -Wno-unused-function -Wno-unused-variable -Wno-missing-field-initializers \
        -I"$work" -Iengine/dm/third_party/vulkan-headers/include -Iengine/dm/gfx/nvn $san \
        -DFEO_VK_DEVICE native/checks/vk_pipeline.m "$@" -framework Foundation -framework Metal \
        -Wl,-dead_strip -o "$work/$name"
    "$work/$name" >"$work/$name.bin"
}
sed -n '/^\/\/ ---------- Formats /,/^\/\/ ---------- Device-wide state/p
        /^\/\/ Pipeline caches hold nothing/,/^\/\/ ---------- Command buffers: recording/p' \
        "$original" >"$work/pipeline.inc"
run original
# Keep the engine's PFN type checks on all seven Rust declarations.
sed -n '/^\/\/ Pipeline caches hold nothing/,/^\/\/ ---------- Command buffers: recording/{
        /^VKB\{0,1\}(/s/^VKB\{0,1\}(\(.*\)) {.*/VK_RUST(\1);/p
}' "$original" >"$work/pipeline.inc"
test "$(wc -l <"$work/pipeline.inc")" -eq 7
run adapted -DADAPTED "$work/device.a"
test -s "$work/original.bin"
cmp "$work/original.bin" "$work/adapted.bin"
if [ -n "$san" ]; then
    # Use each compiler's own ASan runtime in a separate comparison.
    san=
    compile_rust +nightly -Zsanitizer=address -Coverflow-checks=yes
    rt=$(rustc +nightly --print target-libdir)
    run adapted -DADAPTED "$work/device.a" "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
    cmp "$work/original.bin" "$work/adapted.bin"
fi
echo 'Vulkan Rust device pipeline, geometry, specialization, depth/stencil and release traces matched 640 rounds'
