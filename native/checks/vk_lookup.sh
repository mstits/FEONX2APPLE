#!/bin/sh
# Compare lookups through the real Mach-O import table, including duplicate
# and promoted names and a full 512-name diagnostic cache.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-lookup.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
src=engine/dm/gfx/vk/hle_vk.m
dest="$work/dm/gfx/vk"
mkdir -p "$dest"
cp "$src" "$dest/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"
sed -n '/^static void \*vk_lookup(/,/^VK(vkGetDeviceProcAddr,/p' "$src" >"$work/lookup.inc"
sed -n '/^VK_RUST(vkGetInstanceProcAddr,/,/^VK_RUST(vkGetDeviceProcAddr,/p' "$dest/hle_vk.m" >>"$work/lookup.inc"
test "$(grep -c '^VK_RUST(' "$work/lookup.inc")" = 2
awk 'BEGIN { print "DM_REGISTER(\"swhle\", hle_ent, names[], {"; for (i = 0; i < 300; ++i) {
    printf "{\"vkFixture%d\", first},\n", i
    if (i % 3 == 0) printf "{\"vkFixture%dKHR\", second},\n", i
} print "});"; }' >"$work/names.inc"
cat >"$work/port.rs" <<EOF2
#[path="$PWD/native/dispatch.rs"] mod dispatch;
#[path="$PWD/native/vk_lookup.rs"] mod vk_lookup;
EOF2
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 --crate-type staticlib -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Dwarnings -O "$work/port.rs" -o "$work/port.a"
"${CC:-clang}" -mcpu="$cpu" -O2 -Wall -Wextra -Werror -Wno-unused-function $san \
    -Iengine/dm/host -Iengine/dm/third_party/vulkan-headers/include -I"$work" \
    native/checks/vk_lookup.c "$work/port.a" -Wl,-dead_strip -o "$work/check"
"$work/check"
