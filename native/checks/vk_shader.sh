#!/bin/sh
# Replay module creation against the real pinned and installed handlers.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-shader.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
vk=engine/dm/gfx/vk
src=$vk/hle_vk.m
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$src" "$stage/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"
sed -n '/^typedef struct { char kind;/,/^enum { ST_VERT/p
        /^static shinfo \*g_sh;/,/^static int sh_cmp(/p
        /^static const shinfo \*sh_find(/p
        /^static void \*zalloc(/p' "$src" >"$work/types.inc"
sed -n '/^static pthread_mutex_t g_vk_live_mu/,/^static void dtor_mem(/{ /^static void dtor_mem(/!p; }
        /^static void dtor_shmod(/p' "$vk/hle_vk_teardown.inc" >"$work/registry.inc"
cat >"$work/lib.rs" <<RS
#[path="$PWD/native/vk_table.rs"] mod vk_table;
#[path="$PWD/native/vk_shader.rs"] mod vk_shader;
RS
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition=2024 --crate-type=staticlib -Dwarnings -Cpanic=abort \
    -Ctarget-cpu="$cpu" -O "$work/lib.rs" -o "$work/shader.a"
run() {
    name=$1; file=$2; shift 2
    sed -n '/^struct VkSampler_T /,/^struct VkPipelineCache_T /{ /^struct VkSampler_T /!p; }' "$file" >"$work/module.inc"
    sed -n '/^\/\/ ---------- Shaders and pipelines/,/^\/\/ Pipeline caches hold nothing/p' "$file" >"$work/handlers.inc"
    "${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function \
        -I"$vk" -I"$work" -Iengine/dm/third_party/vulkan-headers/include $san \
        native/checks/vk_shader.m "$@" -framework Foundation -framework Metal -Wl,-dead_strip -o "$work/$name"
    mkdir "$work/$name.files"
    DM_VK_CAPTURE="$work/$name.files" "$work/$name" >"$work/$name.bin"
    env -u DM_VK_CAPTURE "$work/$name" >>"$work/$name.bin"
}
run pinned "$src"
run installed "$stage/hle_vk.m" "$work/shader.a"
cmp "$work/pinned.bin" "$work/installed.bin"
diff -qr "$work/pinned.files" "$work/installed.files"
echo 'Vulkan module selection, compile cache, dual libraries, ARC and capture matched in 512 rounds and 256 concurrent publications'
