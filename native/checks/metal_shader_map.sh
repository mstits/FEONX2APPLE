#!/bin/sh
# Compare the staged shader table and its real Foundation fallback without a GPU.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_shader_map.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
cpu=${FEO_CPU:-native}
install=${FEO_INSTALL:-target/release/feo-install}
cc=${CC:-clang}
nvn=engine/dm/gfx/nvn
stage="$work/dm/gfx/nvn"
mkdir -p "$stage"
cp "$nvn/nvn_mtl.m" "$stage/"
for part in formats metal_ops metal_driver_pr23; do
    "$install" adapt "$part" "$work"
done
extract() {
    awk '
        /^#define C1_BANK_SIZE/ { emit = 1 }
        /^static NSDictionary.*g_cb_ext;/ { next }
        /^static os_unfair_lock g_c1_lock/ { print; emit = 0 }
        /^static NSMutableDictionary.*\*g_shmap;/ { emit = 1 }
        /^@interface MslSibLib/ { emit = 0 }
        /^static NSMutableDictionary.*\*g_shlib;/ { emit = 1 }
        /^static NSString \*msl_dir_at\(/ { emit = 0 }
        /^static NSUInteger shmap_parse_bytes\(/ { emit = 1 }
        /^static void shmap_load_tables\(/ { emit = 0 }
        /^static id<MTLBuffer> c1_bank\(/ { emit = 1 }
        /^static NSMutableArray<WarmItem/ { exit }
        emit { print }
    ' "$1/nvn_mtl.m" > "$work/entries.h"
}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
compile() {
    "$cc" -mcpu="$cpu" -Wall -Wextra -Werror -fobjc-arc -O2 -I"$work" -I"$nvn" native/checks/metal_shader_map.m "$@"
}
extract "$nvn"
compile $san -framework Foundation -o "$work/reference"
extract "$stage"
compile -c -o "$work/fixture.o"
# Verify the fixture calls Rust even if the installer binary is stale.
nm -uj "$work/fixture.o" > "$work/imports"
for name in feo_shmap_find feo_shmap_insert feo_shmap_parse feo_c1_zero feo_c1_find feo_c1_put; do
    grep -qx "_$name" "$work/imports"
done
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    -Clink-arg="$work/fixture.o" -lobjc -lframework=Foundation - -o "$work/port" <<RS
#![no_main]
#[path="$PWD/native/metal_shader_map.rs"] mod metal_shader_map;
RS
for side in reference port; do
    "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/port.out"
echo 'Metal shader index and constant-bank deduplication matched 256 synthetic library lifetimes plus table and arena growth'
if [ -z "$san" ] && [ "${FEO_BENCH:-0}" = 1 ]; then
    for side in reference port port reference; do
        "$work/$side" "$side"
    done
fi
