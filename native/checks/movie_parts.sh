#!/bin/sh
# Differential tests for the movie timeline, lifecycle and libvpx boundary.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/movie-parts.XXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
dm=engine/dm
vpx=$dm/third_party/libvpx
awk '
    /^#define MD_PLAYING_NS / || /^static int vp9_size\(/ || /^static int md_threads\(/ { show=1 }
    /^static void \*msym\(/ || /^static void md_dims\(/ || /^\/\/ decode one packet into output/ { show=0 }
    show
' "$dm/host/hle_movie.c" > "$work/reference.inc"
set --
for name in present active picture stopped hz; do
    set -- "$@" "-Ddm_movie_$name=ref_$name"
done
for name in cancel continue wait wait_unavailable; do
    set -- "$@" "-Dmovie_vt_$name=ref_$name"
done
clang -Wall -Werror -Wno-unused-function -O2 -mcpu="$cpu" -I"$work" -I"$dm/host" \
    -I"$vpx" -I"$vpx/config" "$@" -Dmd_vpx_open=ref_open -Dmd_nv12=ref_nv12 -Dmd_rgba=ref_rgba \
    -c native/checks/movie_parts.c -o "$work/reference.o"

cp native/movie_parts.rs "$work/probe.rs"
cp native/video.rs "$work/video.rs"
cp native/checks/movie_parts.rs "$work/checks.rs"
# Reuse the I420 corpus, including complete-pair guards for odd NV12 sizes.
cp native/checks/video_trials.rs "$work/yuv.rs"
printf '\n#[test] fn conversions() { main() }\n' >> "$work/yuv.rs"
printf '\nmod video;\nmod checks;\nmod yuv;\n' >> "$work/probe.rs"
set --
if [ "${FEO_SANITIZER:-}" = address ]; then set -- +nightly -Zsanitizer=address; fi
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" --test "$work/probe.rs" \
    -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check" --nocapture
