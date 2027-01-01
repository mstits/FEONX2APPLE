#!/bin/sh
# Exercise Rust Vulkan replay callbacks on Metal without a window or title.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-encode-metal.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
. native/checks/vk_encode_common.sh
cp native/vk_fan.rs native/vk_pass.rs native/vk_transfer.rs "$work"
echo 'mod vk_pass; mod vk_transfer;' >>"$work/modules.rs"
cp engine/dm/gfx/msl/clear.metal engine/dm/gfx/msl/vk_fan.metal "$work"
cp native/checks/vk_encode_metal.rs "$work/main.rs"
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings -O -Ctarget-cpu="$cpu" -Cpanic=abort "$work/main.rs" -o "$work/check"
"$work/check"
