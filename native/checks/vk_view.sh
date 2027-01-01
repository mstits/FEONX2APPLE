#!/bin/sh
# Compare ARC lifetime and Metal descriptor arguments without a GPU.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-view.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
vk=engine/dm/gfx/vk
src="$vk/hle_vk.m"
dest="$work/dm/gfx/vk"
mkdir -p "$dest"
cp "$src" "$dest/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"
sed -n '/^\/\/ ---------- Formats /,/^\/\/ ---------- Device-wide state/p
        /^struct VkImage_T /,/^struct VkSampler_T /p
        /^static void \*zalloc(/p' "$src" >"$work/types.inc"
sed -n '/^static pthread_mutex_t g_vk_live_mu/,/^static void dtor_mem(/p' \
    "$vk/hle_vk_teardown.inc" | sed '$d' >"$work/registry.inc"
sed -n '/^static void dtor_iview(/p
        /^static void dtor_samp(/p' "$vk/hle_vk_teardown.inc" >>"$work/registry.inc"
sed -n '/^static MTLTextureSwizzle swz(/,/^VKB(vkDestroySampler,/p' "$src" >"$work/reference.inc"
sed -n '/^\/\/ Metal image-view and sampler attachments/,/^VKB_RUST(vkDestroySampler,/p
        /^void \*feo_vk_record_alloc(size_t/p
        /^int feo_vk_memory_untrack(/p' "$dest/hle_vk.m" >"$work/adapted.inc"
test "$(grep -c '^VKB_RUST(' "$work/adapted.inc")" -eq 4

cat >"$work/port.rs" <<EOF2
#[path="$PWD/native/vk_format.rs"] mod vk_format;
#[path="$PWD/native/vk_view.rs"] mod vk_view;
EOF2
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 --crate-type staticlib -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Dwarnings -O "$work/port.rs" -o "$work/port.a"
"${CC:-clang}" -mcpu="$cpu" -fobjc-arc -O2 -Wall -Wextra -Werror -Wno-unused-function -Wno-missing-field-initializers \
    $san -fno-sanitize-recover=all -I"$work" -Iengine/dm/third_party/vulkan-headers/include \
    native/checks/vk_view.m "$work/port.a" -Wl,-dead_strip -framework Foundation -o "$work/check"
"$work/check"
