#!/bin/sh
# Synthetic raw movie packets only. The system encoder and both decoders
# operate in memory, with no audio device or media files.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-movie-audio.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
vendor=engine/dm/third_party
set --
san=
if [ "${FEO_SANITIZER:-}" = address ]; then
    set -- +nightly -Zsanitizer=address
    # Apple Clang uses a different ASan runtime. An LLVM CC matching
    # rustc nightly also instruments the C reference and the vendored codec.
    case $("${CC:-clang}" --version) in
        *"Apple clang"*) ;;
        *) san=-fsanitize=address ;;
    esac
fi
# Reuse only the upstream synthetic Vorbis packet and AAC input generators.
sed -n '/^typedef struct .*} vpkt;/,/^static void vorbis_flush(void)/{ /^static void vorbis_flush(void)/!p; }
        /^typedef struct .*} aac_input;/,/^static void aac_output_capacity(void)/{ /^static void aac_output_capacity(void)/!p; }' \
    "$host/tests/t_movie_vpx.c" > "$work/fixtures.h"
"${CC:-clang}" -Wall -Werror -Wno-unused-function -O2 -mcpu="$cpu" $san \
    -I"$host" -I"$vendor/libvpx" -I"$vendor/libvpx/config" -I"$vendor/stb_vorbis" -I"$work" \
    -c native/checks/movie_audio.c -o "$work/reference.o"
cp native/movie_audio.rs "$work/probe.rs"
cp native/checks/movie_audio.rs "$work/checks.rs"
printf '\nmod checks;\n' >> "$work/probe.rs"
rustc "$@" --edition 2024 -O -Dwarnings --test -Ctarget-cpu="$cpu" "$work/probe.rs" \
    -Clink-arg="$work/reference.o" -Clink-arg=-Wl,-dead_strip -o "$work/check"
"$work/check" --nocapture --test-threads=1
