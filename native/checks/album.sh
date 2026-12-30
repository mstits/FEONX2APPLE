#!/bin/sh
# All image data is generated in memory. Only a disposable test directory
# can be selected as an album, including by the upstream fallback checks.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        # Match nightly Rust's LLVM version, e.g. CC=clang-22.
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
for unit in hle_album hle_bigstack; do
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$host/$unit.c" -o "$work/$unit.o"
done
export FEO_ALBUM_NAMES="$work/names"
awk '/^HLE_FORCE/ {split($0, a, "\""); name=a[2]}
     match($0,/h_album_[A-Za-z0-9_]+,/) {
         print substr($0,RSTART+8,RLENGTH-9), name
     }' "$host/hle_album.c" >"$FEO_ALBUM_NAMES"
test "$(wc -l <"$FEO_ALBUM_NAMES")" -eq 10
# Keep the pinned framework imports and error constants for the upstream
# assertions without including any C service handlers in the Rust binary.
sed -n '/^#include /p; /^#define ALBUM_RES_/p' "$host/hle_album.c" >"$work/header.h"
sed '/^#include "..\/hle_album.c"/d' "$host/tests/t_album.c" >"$work/upstream.c"
sed -n '/^static int read_png_rgba(/,/^}/p' "$host/tests/t_album.c" | \
    sed 's/^static int /int /' >"$work/reader.c"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -include "$work/header.h" -c "$work/reader.c" -o "$work/reader.o"
{
    if [ -n "$san" ]; then
        # Keep only the registration table packed, as in registration.h.
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/album.rs > "$work/album.rs"
        printf '#[path = "%s/album.rs"] mod album;\n' "$work"
    else
        echo '#[path = "native/album.rs"] mod album;'
    fi
    echo '#[path = "native/force.rs"] mod force;'
} | rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/album.a"
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -include "$work/header.h" "$work/upstream.c" "$work/album.a" \
    -Wl,-u,_feo_album_services -framework CoreFoundation -framework CoreGraphics -framework ImageIO \
    -o "$work/upstream"
isolated() {
    (cd "$work" && env -i HOME="$work" CFFIXED_USER_HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$@")
}
isolated "$work/upstream" >"$work/upstream.log" 2>&1 || { tail -40 "$work/upstream.log"; exit 1; }
tail -1 "$work/upstream.log"
for side in reference rust; do
    input=$work/hle_album.o
    if [ "$side" = rust ]; then
        input=$work/album.a
        set -- "$@" -Clink-arg=-Wl,-u,_feo_album_services
    fi
    for mode in normal failure; do
        exe="$work/$side-$mode"
        rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
            --cfg "album_$mode" native/checks/album.rs -Clink-arg="$work/hle_bigstack.o" \
            -Clink-arg="$work/reader.o" -Clink-arg=-Wl,-dead_strip -Clink-arg="$input" \
            -lframework=CoreFoundation -lframework=CoreGraphics -lframework=ImageIO -o "$exe"
        isolated DM_ALBUM_DIR="$exe.dir/nested///" "$exe" >"$exe.out" 2>"$exe.log" || {
            tail -15 "$exe.log" >&2
            exit 1
        }
    done
done
for mode in normal failure; do
    cmp "$work/reference-$mode.out" "$work/rust-$mode.out"
done
echo 'Album: 10 handlers, 512 guarded and ordinary trials, concurrent PNG saves and storage failures matched'
