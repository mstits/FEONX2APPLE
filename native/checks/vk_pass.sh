#!/bin/sh
# Link both render paths into one Rust test driver. No Metal device is opened.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-pass.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
stage=$work/dm/gfx/vk
mkdir -p "$stage"
cp "$original" "$stage/"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk "$work"
sed -n '
    /^typedef struct { char kind;/,/^enum { ST_VERT/p
    /^struct VkImage_T /,/^struct VkImageView_T /p
    /^#define MAXB /,/^static int ab_init(/{ /^static int ab_init(/!p; }
    /^enum { C_BRP =/,/^} c_brend;/p
    /^enum { QW_OCC =/,/^typedef .*replay_set;/p
    /^static inline void re_state_reset(/,/^}/p
' "$original" >"$work/types.inc"
sed -n '/^static MTLStoreAction keep(/,/^\/\/ Bind the resources a shader/p' "$original" >"$work/original.inc"
sed -n '/^\/\/ Vulkan pass planning\./,/^\/\/ Bind the resources a shader/p' "$stage/hle_vk.m" >"$work/adapted.inc"

# The fixture uses the production layouts privately within this compilation.
cp native/vk_pass.rs "$work/driver.rs"
cat >>"$work/driver.rs" <<RUST
#[path="$PWD/native/vk_format.rs"] mod vk_format;
include!("$PWD/native/checks/vk_pass.rs");
RUST

check() {
    san=$1; shift
    for pass in original adapted; do
        "${CC:-clang}" -mcpu="$cpu" -O2 -fobjc-arc $san -Wall -Wextra -Werror -Wno-unused-function \
            -Iengine/dm/third_party/vulkan-headers/include -I"$work" -D"PASS_$pass"=1 \
            -c native/checks/vk_pass.m -o "$work/$pass.o"
    done
    rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Coverflow-checks=yes -Dwarnings -O \
        "$work/driver.rs" -Clink-arg="$work/original.o" -Clink-arg="$work/adapted.o" \
        -lframework=Foundation -lframework=Metal -o "$work/check"
    DM_VK_PASS_JOIN=1 "$work/check"
    DM_VK_PASS_JOIN=0 "$work/check"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        # Apple clang and nightly Rust use different sanitizer runtimes.
        rt=$("${CC:-clang}" --print-resource-dir)/lib/darwin
        check -fsanitize=address,undefined -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
        check "" +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
