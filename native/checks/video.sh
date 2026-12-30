#!/bin/sh
# Synthetic VPX frames, movie decoder and codec pool tests.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host="$work/dm/host"
mkdir "$work/dm"
rsync -a --exclude=gen --exclude=build --exclude=dmhost --exclude='*.dSYM' \
    engine/dm/host engine/dm/sanitizers engine/dm/third_party engine/dm/mac engine/dm/gfx "$work/dm/"
"${FEO_INSTALL:-"$PWD/target/release/feo-install"}" adapt video "$work"

# Compile only the original conversion entry points and their staged peers.
# No player, codec process or display is opened by the comparison executable.
vpx="$work/dm/third_party/libvpx"
converters() {
    source=$1
    object=$2
    shift 2
    awk '/^void md_nv12\(/ {show=1} /^\/\/ decode one packet into output/ {exit} show' \
        "$source/hle_movie.c" > "$work/convert.c"
    clang -Wall -Werror -O2 -mcpu="$cpu" -I "$vpx" -I "$vpx/config" \
        -include arm_neon.h -include string.h -include "$source/hle_movie_yuv.h" \
        "$@" -c "$work/convert.c" -o "$object"
}
converters engine/dm/host "$work/ref.o" -Dmd_rgba=ref_rgba -Dmd_nv12=ref_nv12
converters "$host" "$work/host.o"
lib="$work/libvideo.a"
rustc --edition=2024 --crate-type=staticlib -Dwarnings -O -Cpanic=abort -Ctarget-cpu="$cpu" \
    native/video.rs -o "$lib"
rustc --edition=2024 -O -Dwarnings -Ctarget-cpu="$cpu" native/checks/video_trials.rs \
    -C link-arg="$work/ref.o" -C link-arg="$work/host.o" -C link-arg="$lib" -o "$work/run"
"$work/run"
make -C "$host/tests" -sj10 B=check "CLANG=clang '$lib'" check/t_movie_vpx check/t_codec_video
for name in t_movie_vpx t_codec_video; do
    if ! "$host/tests/check/$name" > "$work/log" 2>&1; then
        cat "$work/log"
        exit 1
    fi
    echo "$name passed"
done
