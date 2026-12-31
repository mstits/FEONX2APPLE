#!/bin/sh
# Exercise the actual Rust HLE table against the pinned C decoder with
# deterministic buffers, mock codec surfaces and a guest event thread.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-movie.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
vendor=engine/dm/third_party
cc=${CC:-clang}
set --
san=
case ${FEO_SANITIZER:-} in
    "") ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Build only the vendor decoder separately for the Rust executable.
"$cc" -O2 -mcpu="$cpu" $san -DSTB_VORBIS_NO_PULLDATA_API \
    -Wno-tautological-compare -Wno-unused-function \
    -c "$vendor/stb_vorbis/stb_vorbis.c" -o "$work/vorbis.o"
awk '/^HLE_FORCE\("_ZN5movie7Decoder/ {
    decl=$0
    while (decl !~ /\) *\{/) { if (getline <= 0) exit 1; decl=decl " " $0 }
    split(decl,fields,"\"")
    sub(/^HLE_FORCE\("[^"]+", *"[^"]+", */, "", decl)
    sub(/\) *\{.*/, "", decl)
    split(decl, parts, /, */)
    sub(/^[^,]+, *[^,]+, */, "", decl)
    printf "#define %s ((%s (*)(%s))lookup(\"%s\",\"%s\"))\n", parts[2], parts[1], decl, fields[2], fields[4]
}' "$host/hle_movie.c" > "$work/calls.h"
test "$(wc -l < "$work/calls.h")" -eq 26
sed '/^static void mc_open/,$d' "$host/tests/movie_client.h" > "$work/client.h"
{
    if [ -n "$san" ]; then
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/movie.rs > "$work/movie.rs"
        printf '#[path = "%s/movie.rs"] mod movie;\n' "$work"
    else
        echo '#[path = "native/movie.rs"] mod movie;'
    fi
    for unit in force video movie_parts movie_audio; do
        printf '#[path = "native/%s.rs"] mod %s;\n' "$unit" "$unit"
    done
} | rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/movie.a"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fsanitize=address -fno-sanitize-link-runtime \
        "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
for side in reference rust; do
    if [ "$side" = rust ]; then
        set -- "$@" -DRUST "$work/movie.a" "$work/vorbis.o" -Wl,-u,_feo_movie_services
    fi
    "$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -I"$work" -I"$host" \
        -I"$vendor/libvpx" -I"$vendor/libvpx/config" -I"$vendor/stb_vorbis" \
        native/checks/movie.c "$@" -framework AudioToolbox -Wl,-dead_strip -o "$work/$side"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/$side" > "$work/$side.out"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/$side" arm32 >> "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out" || { diff -u "$work/reference.out" "$work/rust.out" | head -65; exit 1; }
echo 'Movie matched all 26 registrations across 256 ARM64 and 32 ARM32 decoder lifecycles plus 256 AVC flushes'
