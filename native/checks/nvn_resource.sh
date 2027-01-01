#!/bin/sh
# Compare the lifecycle and read handlers without mapping guest or GPU memory.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_resource.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
pkg=engine/dm/gfx/nvn
cpu=${FEO_CPU:-native}
sed -n '
    /^#define OLOG(/p
    /^#define TX(t)/p
    /^#define CTX(t)/p
    /^static void \*grow_pool_table(/,/^}/p
    /^typedef struct .* reback_t;$/,/^static _Atomic uint64_t g_unaddr_gen/ {
        /^static _Atomic uint64_t g_unaddr_gen/!p
    }
    /^static uint64_t g_tex_reinit_warned;/,/^NVN(nvnTextureFinalize,/p
    /^static void read_texels(/,/^NVN(nvnTextureInvalidateTexels,/p
    /^NVN(nvnTextureFlushTexels,/p
' "$pkg/hle_nvn.c" > "$work/reference.inc"
test "$(grep -c '^NVN(' "$work/reference.inc")" = 9
# Only enable the resource module in this fixture. Its parent supplies the
# object layout and the real Rust geometry functions.
cp native/layout.rs native/nvn_texture.rs native/nvn_resource.rs "$work/"
echo '#[path = "nvn_resource.rs"] mod resource_fixture;' >> "$work/nvn_texture.rs"
printf '%s\n' '#[allow(dead_code)] mod layout;' 'mod nvn_texture;' > "$work/resource.rs"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    --crate-type=staticlib "$work/resource.rs" -o "$work/resource.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wl,-dead_strip \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_resource.c "$work/resource.a" -o "$work/check"
unset DM_NVN_VLOG
DM_NVN_TEXINFO=4x4 "$work/check"
