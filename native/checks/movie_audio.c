// SPDX-License-Identifier: MIT
// Compare only the audio paths from the pinned host. No guest hooks.
#define DM_LOG_IMPL
#include "hle.h"
#undef HLE_FORCE
#define HLE_FORCE(mangled, why, ret, cname, ...) static ret cname(__VA_ARGS__)
#include "hle_movie.c"
#include <assert.h>
#include "fixtures.h"

_Static_assert(sizeof(stb_vorbis_info) == 24 && offsetof(stb_vorbis_info, channels) == 4, "info");
_Static_assert(offsetof(stb_vorbis, blocksize) == 144 && offsetof(stb_vorbis, mode_count) == 480 &&
               offsetof(stb_vorbis, mode_config) == 484 && sizeof(Mode) == 6 &&
               offsetof(Mode, blockflag) == 0, "push decoder modes");
_Static_assert(sizeof(AudioStreamBasicDescription) == 40 && sizeof(AudioStreamPacketDescription) == 16 &&
               offsetof(AudioBufferList, mBuffers) == 8 && sizeof(AudioBuffer) == 16, "AudioToolbox");
_Static_assert(kAudioConverterDecompressionMagicCookie == 'dmgc' && kAudioFormatMPEG4AAC_HE == 'aach' &&
               kAudioFormatMPEG4AAC == 'aac ' && kAudioFormatLinearPCM == 'lpcm' &&
               (kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked) == 12, "formats");
void dm_log(const char *fmt, ...) {}

size_t ref_page(uint8_t *out, const uint8_t *pkt, int len, int bos, uint32_t seq, int64_t gran) {
    mdec_t d = {.ogg_seq = seq, .ogg_gran = gran};
    return ogg_page(&d, out, pkt, len, bos);
}
int ref_asc(const uint8_t *p, int n, int *rate) { return aac_asc_sbr(p, n, rate); }
int ref_esds(const uint8_t *p, size_t n, const uint8_t **asc) { return esds_asc(p, n, asc); }

typedef struct {
    mdec_t d;
    vpkt id, setup, packet;
    aac_input input;
    AudioConverterRef encoder;
    uint8_t cookie[256], encoded[8192];
} Fixture;

Fixture *ref_vorbis(int blocks, int modes, int channels, int rate) {
    Fixture *f = calloc(1, sizeof *f);
    f->d.type = MD_TYPE_VORBIS;
    vstream(&f->d, &f->id, &f->setup, blocks, modes);
    f->id.data[11] = channels;
    memcpy(f->id.data + 12, &rate, 4);
    return f;
}
const uint8_t *vorbis_packet(Fixture *f, int modes, int mode, int prev, int next, int seed, int *len) {
    vpkt *p = &f->packet;
    memset(p, 0, sizeof *p);
    vbits(p, 0, 1);
    vbits(p, mode, ilog(modes - 1));
    if (mode & 1) { vbits(p, prev, 1); vbits(p, next, 1); }
    int ch = f->id.data[11];
    for (int i = 0; i < ch; i++) {
        vbits(p, 1, 1);
        vbits(p, 160 + (seed + i * 23) % 96, 8);
        vbits(p, 160 + (seed * 7 + i * 19) % 96, 8);
    }
    for (int i = 0; i < ch; i++) { vbits(p, 0, 1); vbits(p, 0, 32); }
    *len = (p->bits + 7) / 8;
    return p->data;
}

Fixture *ref_aac(unsigned ch, unsigned rate, int he, int with_header) {
    Fixture *f = calloc(1, sizeof *f);
    f->d.type = MD_TYPE_AAC;
    f->input.ch = ch;
    for (unsigned i = 0; i < 48000 * ch; i++)
        f->input.samples[i] = (int16_t)((i * (37 + ch) % 24000) - 12000);
    AudioStreamBasicDescription pcm = {.mSampleRate = rate, .mFormatID = kAudioFormatLinearPCM,
        .mFormatFlags = kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked,
        .mBytesPerPacket = 2 * ch, .mFramesPerPacket = 1, .mBytesPerFrame = 2 * ch,
        .mChannelsPerFrame = ch, .mBitsPerChannel = 16};
    AudioStreamBasicDescription compressed = {.mSampleRate = rate, .mFormatID = he ? kAudioFormatMPEG4AAC_HE : kAudioFormatMPEG4AAC,
        .mFramesPerPacket = he ? 2048 : 1024, .mChannelsPerFrame = ch};
    assert(!AudioConverterNew(&pcm, &compressed, &f->encoder));
    if (with_header) {
        const uint8_t *asc = NULL;
        UInt32 len = sizeof f->cookie;
        assert(!AudioConverterGetProperty(f->encoder, kAudioConverterCompressionMagicCookie, &len, f->cookie));
        f->d.vhdr_n[0] = esds_asc(f->cookie, len, &asc);
        assert(f->d.vhdr_n[0] > 0);
        f->d.vhdr[0] = (uint8_t *)asc;
    } else {
        f->d.ch = ch;
        f->d.rate = rate;
    }
    return f;
}
const uint8_t *aac_packet(Fixture *f, int *len) {
    AudioStreamPacketDescription desc;
    UInt32 count = 1;
    AudioBufferList b = {1, {{f->input.ch, sizeof f->encoded, f->encoded}}};
    assert(!AudioConverterFillComplexBuffer(f->encoder, aac_pcm, &f->input, &count, &b, &desc));
    assert(count == 1);
    *len = b.mBuffers[0].mDataByteSize;
    return f->encoded;
}
const uint8_t *ref_header(Fixture *f, int slot, int *len) {
    *len = f->d.vhdr_n[slot];
    return f->d.vhdr[slot];
}
int ref_decode(Fixture *f, const uint8_t *p, int len, const uint8_t **pcm, int *state) {
    mdec_t *d = &f->d;
    int got = d->type == MD_TYPE_AAC ? md_aac(d, p, len, 0) : md_vorbis(d, p, len, 0);
    *pcm = d->out[0].frm;
    int fields[] = {d->ch, d->rate, d->aac_out_rate, d->vb_prev, (int)d->hold_n, (int)d->ogg_seq, (int)d->ogg_gran};
    memcpy(state, fields, sizeof fields);
    return got ? (int)d->out[0].bytes : 0;
}
void ref_reset(Fixture *f, int close) {
    mdec_t *d = &f->d;
    if (d->vb) { stb_vorbis_close(d->vb); d->vb = NULL; }
    if (d->aac && (close || AudioConverterReset(d->aac))) { AudioConverterDispose(d->aac); d->aac = NULL; }
    if (close) d->aac_out_rate = 0;
    d->hold_n = 0;
    d->vb_prev = 0;
}
void ref_free(Fixture *f) {
    ref_reset(f, 1);
    if (f->encoder) AudioConverterDispose(f->encoder);
    if (f->d.type == MD_TYPE_VORBIS) {
        pthread_mutex_destroy(&f->d.mu);
        pthread_mutex_destroy(&f->d.dmu);
    }
    free(f->d.hold);
    free(f->d.out[0].frm);
    free(f);
}
