#!/bin/sh
# Exercise the production VideoToolbox callbacks on two synthetic 64x64 streams.
# The pinned C decoder and Rust decoder see the same packets and timestamps.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cat > "$work/reference.c" <<'C'
#define DM_LOG_IMPL
#include "hle_movie_avc.c"
#include "tests/movie_vt_data.h"
_Static_assert(sizeof(mavc_picture) == 56 && offsetof(mavc_picture, pts_us) == 48, "picture");
_Static_assert(sizeof(CMTime) == 24 && sizeof(CMSampleTimingInfo) == 72, "time");
_Static_assert(kVTInvalidSessionErr == -12903 && kVTVideoDecoderNotAvailableNowErr == -12913, "status");
_Static_assert(kVTDecodeFrame_DoNotOutputFrame == 2 && kCVPixelBufferLock_ReadOnly == 1, "flags");
void dm_log(const char *format, ...) {}
int movie_vt_wait(movie_vt_control *c) { return !c || !c->cancelled; }
int movie_vt_wait_unavailable(movie_vt_control *c) { return 0; }
const uint8_t *test_packet(int ramp, int i, size_t *len, int *pts) {
    if (ramp) {
        *len = vt_avc_mmco_packets[i].size;
        *pts = vt_avc_mmco_packets[i].pts;
        return vt_avc_mmco_data + vt_avc_mmco_packets[i].offset;
    }
    *len = vt_avc_packets[i].size;
    *pts = vt_avc_packets[i].pts;
    return vt_avc_data + vt_avc_packets[i].offset;
}
void reference_loss(mavc *a) { VTDecompressionSessionInvalidate(a->vs); }
void reference_order(mavc *a, const int *args, const unsigned *ops, int64_t *out) {
    a->sp = (avc_sps){.valid=1, .frame_only=1, .depth=4, .frame_bits=4, .poc_bits=4, .refs=4};
    a->depth = 4;
    avc_slice s = {.valid=1, .frame=args[0], .lsb=args[1], .bottom=args[2],
        .reference=args[3], .idr=args[4], .long_term=args[5], .adaptive=args[6], .nmmco=args[7]};
    for (int i = 0; i < s.nmmco; i++) {
        s.mmco[i] = (avc_mmco){.op=ops[3*i], .a=ops[3*i+1], .b=ops[3*i+2]};
        s.mmco5 |= s.mmco[i].op == 5;
    }
    avc_picture_sequence(a, s.idr);
    avc_frame f = avc_order_picture(a, &s);
    int64_t fields[] = {f.sequence, f.ref, f.poc, f.ordered, a->ordered, a->dpb_tracked,
        a->prev_frame, a->prev_lsb, a->prev_msb, a->dpb_tracked ? a->max_lt_idx+1 : 0};
    memcpy(out,fields,sizeof fields);
    if (a->dpb_tracked) for (int i = 0; i < 16; i++) if (a->dpb[i].used) {
        out[10+3*i] = a->dpb[i].ref_id;
        out[11+3*i] = a->dpb[i].frame_num;
        out[12+3*i] = a->dpb[i].used == 2 ? a->dpb[i].lt_idx+1 : 0;
    }
}
void reference_state(mavc *a, int *out) {
    int fields[] = {a->nsps, a->npps, a->dirty, a->sp.valid, a->pp.valid, a->depth,
        a->sp.reorder, a->sp.dpb, a->ordered, a->dpb_tracked, a->history.key,
        (int)a->history.count, a->nq, mavc_ready(a), (int)a->sequence, a->locked != NULL};
    memcpy(out, fields, sizeof fields);
}
C
set --
for symbol in new free drop param_sets avcc decode queued ready bt709 set_rgba take take_picture; do
    set -- "$@" "-Dmavc_$symbol=ref_$symbol"
done
clang -Wall -Werror -O2 -mcpu="$cpu" -I"$host" "$@" -c "$work/reference.c" -o "$work/reference.o"
cp native/movie_avc.rs "$work/probe.rs"
cp native/checks/movie_avc.rs "$work/checks.rs"
printf '\nmod checks;\n' >> "$work/probe.rs"
set --
if [ "${FEO_SANITIZER:-}" = address ]; then set -- +nightly -Zsanitizer=address; fi
rustc "$@" --edition 2024 -O --test -Dwarnings -Ctarget-cpu="$cpu" "$work/probe.rs" \
    -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check" --nocapture
