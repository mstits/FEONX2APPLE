// Synthetic clock, log capture and libvpx call recorder for hle_movie.c.
#define DM_LOG_IMPL
#include "hle.h"
#include "hle_movie_vt.h"
#include "hle_movie_yuv.h"
#include "vpx/vp8dx.h"
#include <arm_neon.h>
#include <assert.h>
#include <stdarg.h>
#include <stdatomic.h>
#include "reference.inc"

_Static_assert(sizeof(movie_vt_control) == 4 && offsetof(movie_vt_control, cancelled) == 0, "control");
_Static_assert(offsetof(vpx_image_t, cs) == 4 && offsetof(vpx_image_t, range) == 8, "color");
_Static_assert(offsetof(vpx_image_t, d_w) == 24 && offsetof(vpx_image_t, d_h) == 28, "dimensions");
_Static_assert(offsetof(vpx_image_t, planes) == 48 && offsetof(vpx_image_t, stride) == 80, "planes");
_Static_assert(VPX_CS_UNKNOWN == 0 && VPX_CS_BT_709 == 2 && VPX_CR_FULL_RANGE == 1, "color enums");
_Static_assert(sizeof(vpx_codec_dec_cfg_t) == 12 && VPX_DECODER_ABI_VERSION == 12, "decoder");
_Static_assert(VP9D_SET_ROW_MT == 268 && _SC_NPROCESSORS_ONLN == 58, "thread controls");

static uint64_t wall;
void set_clock(uint64_t ns) { wall = ns; }
uint64_t now_ns(void) { return wall; }

static char trace[1024];
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    size_t pos = strlen(trace);
    int len = vsnprintf(trace + pos, sizeof trace - pos, fmt, args);
    assert(len >= 0 && pos + (size_t)len < sizeof trace);
    va_end(args);
}
void read_trace(char *out) {
    strcpy(out, trace);
    trace[0] = 0;
}
void ref_reset(void) {
    memset(g_md_slots, 0, sizeof g_md_slots);
    ref_present(0, 0);
}
void ref_slot(int index, int *values) {
    const md_slot *s = g_md_slots + index;
    int fields[] = { s->hz, s->unknown_hz, s->logged_hz, s->nwin, s->starved, (int)s->n, (int)s->pace_n };
    memcpy(values, fields, sizeof fields);
}

int ref_size(int vp9, const uint8_t *packet, int len, int *w, int *h) {
    return (vp9 ? vp9_size : vp8_size)(packet, len, w, h);
}

// The first member selects the decoder's synthetic return status. The
// remaining fields record all arguments and whether VP9 row MT was requested.
static int vp8, vp9;
vpx_codec_iface_t *vpx_codec_vp8_dx(void) { return (void *)&vp8; }
vpx_codec_iface_t *vpx_codec_vp9_dx(void) { return (void *)&vp9; }
vpx_codec_err_t vpx_codec_dec_init_ver(vpx_codec_ctx_t *ctx, vpx_codec_iface_t *iface,
        const vpx_codec_dec_cfg_t *cfg, vpx_codec_flags_t flags, int version) {
    unsigned *out = (void *)ctx;
    assert(iface == (void *)&vp8 || iface == (void *)&vp9);
    out[1] = iface == (void *)&vp9;
    out[2] = cfg->threads;
    out[3] = cfg->w;
    out[4] = cfg->h;
    out[5] = (unsigned)flags;
    out[6] = version;
    return (vpx_codec_err_t)out[0];
}
vpx_codec_err_t vpx_codec_control_(vpx_codec_ctx_t *ctx, int id, ...) {
    unsigned *out = (void *)ctx;
    va_list args;
    va_start(args, id);
    out[7] = id;
    out[8] = va_arg(args, int);
    out[9]++;
    va_end(args);
    return VPX_CODEC_ERROR; // Optional control failure leaves init's result intact.
}
