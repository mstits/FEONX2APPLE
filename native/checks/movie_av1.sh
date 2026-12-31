#!/bin/sh
# Test the two decoders with the pinned synthetic reference stream. Build
# dav1d in scratch to avoid generating content in the engine checkout.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
dm=$PWD/engine/dm
mkdir "$work/host"
ln -s "$dm/mac" "$work/mac"
ln -s "$dm/third_party" "$work/third_party"
make -s -C "$work/host" -f "$dm/host/Makefile" GAME= gen/dav1d/libdav1d.a
cat > "$work/reference.c" <<'C'
#include "hle_movie_av1.c"
#include "tests/movie_vt_data.h"
_Static_assert(sizeof(mav1_picture) == 56 && offsetof(mav1_picture, ts) == 48, "output");
_Static_assert(sizeof(Dav1dSettings) == 96 && offsetof(Dav1dSettings, logger) == 48, "settings");
_Static_assert(sizeof(Dav1dData) == 72 && offsetof(Dav1dData, m) == 24, "input");
_Static_assert(sizeof(Dav1dPicture) == 272 && offsetof(Dav1dPicture, m) == 72, "frame");
_Static_assert(offsetof(Dav1dSequenceHeader, mtrx) == 24 && offsetof(Dav1dSequenceHeader, color_range) == 33, "color");
_Static_assert(DAV1D_ERR(EAGAIN) == -35 && kCVPixelBufferLock_ReadOnly == 1, "constants");
int movie_vt_wait(movie_vt_control *control) { return !control || !control->cancelled; }
int movie_vt_wait_unavailable(movie_vt_control *control) { return 0; }
const uint8_t *packet_at(int i, size_t *n) {
    *n = vt_av1_packets[i].size;
    return vt_av1_data + vt_av1_packets[i].offset;
}
void reference_loss(mav1 *a) { VTDecompressionSessionInvalidate(a->vs); }
int reference_nv12(mav1 *a, const Dav1dPicture *p, mav1_picture *out) { return dav1d_nv12(a, p, out); }
int reference_key(const uint8_t *data, size_t n) {
    mav1 a = {0};
    const uint8_t *seq = find_seq(data, n, &a.nseq);
    if (!seq || a.nseq > sizeof a.seq) return -1;
    memcpy(a.seq, seq, a.nseq);
    return av1_key(&a, data, n);
}
C
set --
for symbol in new backend decode next av1c reset free; do
    set -- "$@" "-Dmav1_$symbol=ref_$symbol"
done
clang -O2 -Wall -Werror -Wno-unused-function -mcpu="$cpu" -I"$dm/host" \
    -I"$dm/third_party/dav1d/include" "$@" -c "$work/reference.c" -o "$work/reference.o"
cp native/movie_av1.rs "$work/probe.rs"
cp native/checks/movie_av1.rs "$work/checks.rs"
printf '\nmod checks;\n' >> "$work/probe.rs"
set --
if [ "${FEO_SANITIZER:-}" = address ]; then set -- +nightly -Zsanitizer=address; fi
rustc "$@" --edition 2024 -O -Dwarnings --test -Ctarget-cpu="$cpu" "$work/probe.rs" \
    -Clink-arg="$work/reference.o" -Clink-arg="$work/host/gen/dav1d/libdav1d.a" -o "$work/check"
DM_AV1_DAV1D=1 "$work/check" --nocapture
DM_AV1_DAV1D=0 "$work/check" decode_stream --nocapture
