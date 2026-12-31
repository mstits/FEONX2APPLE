#!/bin/sh
# Link both swforce tables with the same pinned vendor codecs. Use only
# synthetic key frames from the host's test suite, with mock SDK events.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-codec-video.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
dm="$PWD/engine/dm"
host="$dm/host"
cpu=${FEO_CPU:-native}
src="$PWD/native/codec_video.rs"
cc=${CC:-clang}
mkdir "$work/host"
ln -s "$dm/mac" "$work/mac"
ln -s "$dm/third_party" "$work/third_party"
make -sj4 -C "$work/host" -f "$host/Makefile" GAME= gen/vpx/libvpx.a gen/dav1d/libdav1d.a
gen="$work/host/gen"

# Expand only the SDK declarations, including macro-generated overloads.
# This yields typed pointers so the calls exercise actual stack arguments.
sed '/^#include /d' "$host/hle_codec_video.c" |
    "$cc" -x c -E -P '-DHLE_FORCE(name,why,ret,cb,...)=FEO(cb,name,why,ret,(__VA_ARGS__))' - |
    perl -ne 'while(/FEO\(\w+,"[^"]*","[^"]*",[^,]+,\([^)]*\)\)/g){print "$&\n"}' > "$work/entries.inc"
test "$(wc -l < "$work/entries.inc")" -eq 101
sed -n '/^static const uint8_t vp8\[\]/,/^static bool vt_av1_available/{ /^static bool vt_av1_available/!p; }' \
    "$host/tests/t_codec_video.c" > "$work/frames.inc"
sed -n '/^static pthread_mutex_t g_vt_mu =/,/^static int md_slot_hz/{ /^static int md_slot_hz/!p; }
    /^static int md_threads(/,/^\/\/ decode one packet into output/p' "$host/hle_movie.c" > "$work/movie.inc"
set --
san=
feature=
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        set -- +nightly -Zsanitizer=address
        san=-fsanitize=address
        feature='#![feature(sanitize)]'
        # Keep the swforce array dense, as registration.h does for C.
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" > "$work/codec_video.rs"
        src="$work/codec_video.rs"
        ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Dwarnings --crate-type=staticlib -Cpanic=abort -Ctarget-cpu="$cpu" -O - -o "$work/rust.a" <<RS
$feature
#[allow(unused_macros, unused_imports)]
#[path="$PWD/native/force.rs"] mod force;
#[path="$PWD/native/video.rs"] mod video;
#[path="$PWD/native/movie_avc.rs"] mod movie_avc;
#[path="$PWD/native/movie_av1.rs"] mod movie_av1;
#[path="$src"] mod codec_video;
RS

set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fno-sanitize-link-runtime "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
for side in reference rust; do
    if [ "$side" = reference ]; then
        set -- "$host/hle_codec_video.c" "$host/hle_movie_avc.c" "$host/hle_movie_av1.c" "$@"
    else
        shift 3
        set -- "$@" "$work/rust.a" -Wl,-u,_feo_codec_video_services
    fi
    "$cc" $san -Wall -Werror -Wno-unused-function -mcpu="$cpu" -O2 \
        -I"$host" -I"$dm/third_party/libvpx" -I"$dm/third_party/dav1d/include" -I"$work" \
        native/checks/codec_video.c "$host/hle_bigstack.c" "$@" \
        "$gen/vpx/libvpx.a" "$gen/dav1d/libdav1d.a" -Wl,-dead_strip \
        -framework CoreMedia -framework CoreVideo -framework VideoToolbox -framework CoreFoundation \
        -o "$work/$side"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin DM_AV1_DAV1D=1 \
        "$work/$side" > "$work/$side.out" 2> "$work/$side.log" || {
        tail -20 "$work/$side.log" >&2; exit 1;
    }
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Video codec matched 101 SDK entries, 256 trials per codec, native image lifecycle and backpressure'
