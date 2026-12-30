// Differential tests against the locally pinned engine. Nothing reaches an output device.
#include "reference.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

enum { RUNS = 200, INNER = 64 };
static uint32_t seed = 103;
static uint32_t next_u32(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static int32_t data[6][FRAME_MAX];
static const int32_t *channels[] = { data[0], data[1], data[2], data[3], data[4], data[5] };
static int16_t expected[FRAME_MAX * 8], actual[FRAME_MAX * 8];
static ar_t original, port;

static void renderer(void) {
    for (int rate = 32000; rate <= 48000; rate += 16000) {
        int limit = rate == 32000 ? 681 : FRAME_MAX;
        for (int k = 1; k <= 6; k++) {
            for (int r = 0; r < RUNS; r++) {
                uint32_t n = r < 3 ? r : r == 3 ? limit : next_u32() % (limit + 1);
                for (int j = 0; j < k; j++) {
                    for (unsigned i = 0; i < n; i++) {
                        int32_t sample = (int32_t)next_u32();
                        data[j][i] = r % 10 == 0 ? sample : r % 7 == 0 ? 0 : sample >> 15;
                    }
                }
                memset(expected, 0x5e, sizeof expected);
                memset(actual, 0x5e, sizeof actual);
                uint32_t a, b;
                uint32_t m = reference_mix(&original, channels, k, n, rate, expected, &a);
                assert(feo_audio_sink(channels, k, n, rate, port.up_buf, &port.up_pos, actual, &b) == m);
                assert(a == b && port.up_pos == original.up_pos);
                assert(!memcmp(port.up_buf, original.up_buf, 15 * 8 * sizeof(int32_t)));
                assert(!memcmp(expected, actual, sizeof actual));
            }
        }
    }
    uint32_t b;
    assert(!feo_audio_sink(channels, 6, 682, 32000, port.up_buf, &port.up_pos, actual, &b));
    assert(!feo_audio_sink(channels, 7, 100, 48000, port.up_buf, &port.up_pos, actual, &b));
    assert(!feo_audio_sink(channels, 6, 128, 44100, port.up_buf, &port.up_pos, actual, &b));
}

static void in_place(void) {
    static int32_t x[8*1024], y[8*1024];
    for (int width = 2; width <= 8; width += 2) {
        memset(&original, 0, sizeof original);
        memset(&port, 0, sizeof port);
        for (int r = 0; r < RUNS; r++) {
            uint32_t n = next_u32() % 682;
            for (int j = 0; j < 8*1024; j++) x[j] = y[j] = (int32_t)next_u32();
            uint32_t m = up_3_2(&original,x,n,x,width);
            assert(feo_audio_resample(port.up_buf,&port.up_pos,y,n,y,width) == m);
            assert(!memcmp(x,y,sizeof x));
        }
    }
}

static int16_t clip(float f) {
    return f > 32767.f ? 32767 : f < -32768.f ? -32768 : (int16_t)f;
}

static void device(void) {
    int16_t samples[8 * FRAME_MAX];
    float floats[FRAME_MAX];
    for (int r = 0; r < RUNS; r++) {
        unsigned n = r < 5 ? r : r == 5 ? FRAME_MAX : next_u32() % (FRAME_MAX+1);
        for (unsigned j = 0; j < 8*n; j++) samples[j] = (int16_t)next_u32();
        memset(actual, 0x44, sizeof actual);
        memset(expected, 0x44, sizeof expected);
        reference_fold(samples, expected, n);
        feo_audio_fold(samples, actual, n);
        assert(!memcmp(expected,actual,sizeof actual));
        for (int ch = 2; ch <= 6; ch += 4) {
            feo_audio_route(samples, actual, n, ch);
            for (int j = 0; j < n; j++) {
                memcpy(expected+j*ch, samples+j*8+(ch == 2 ? 6 : 0), ch*2);
            }
            assert(!memcmp(expected,actual,sizeof actual));
        }
        for (int i = 0; i < n; i++) {
            floats[i] = (float)(int32_t)next_u32() / (1u << 30);
            expected[i] = clip(floats[i] * 32767.f);
        }
        feo_audio_pcm(floats, actual, n);
        assert(!memcmp(expected,actual,sizeof actual));
        float gain = (float)(next_u32() % 501) / 100.f;
        for (int i = 0; i < n; i++) expected[i] = clip(expected[i] * gain);
        feo_audio_gain(actual,n,gain);
        assert(!memcmp(expected,actual,sizeof actual));
    }
}

static int cmp(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

static void benchmark(int rate) {
    uint64_t times[2][RUNS];
    int16_t packed[128 * 6];
    memcpy(packed, data, sizeof packed);
    uint32_t loud, n = rate == 32000 ? 160 : 240;
    for (int r = 0; r < RUNS; r++) {
        for (int k = 0; k < 2; k++) {
            int rust = k ^ (r & 1);
            uint64_t start = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            for (int j = 0; j < INNER; j++) {
                if (!rate) {
                    if (rust) feo_audio_fold(packed,actual,128);
                    else reference_fold(packed,expected,128);
                } else if (rust) {
                    feo_audio_sink(channels, 6, n, rate, port.up_buf, &port.up_pos, actual, &loud);
                } else {
                    reference_mix(&original, channels, 6, n, rate, expected, &loud);
                }
            }
            times[rust][r] = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start;
        }
    }
    assert(!memcmp(actual, expected, (rate ? 8 * 240 : 2 * 128) * sizeof(int16_t)));
    for (int k = 0; k < 2; k++) qsort(times[k], RUNS, sizeof(uint64_t), cmp);
    printf("%s median ns/block, C %.1f, Rust %.1f (%d alternating pairs, %d calls/sample)\n",
           rate == 32000 ? "32→48 kHz sink" : rate == 48000 ? "48 kHz sink" : "5.1→stereo fold",
           times[0][RUNS/2] / (double)INNER, times[1][RUNS/2] / (double)INNER, RUNS, INNER);
}

int main(void) {
    renderer();
    in_place();
    device();
    printf("Bit-exact audio checks passed, %d trials per rate/layout and device path\n", RUNS);
    for (int i = 0; i < 6; i++) for (int j = 0; j < 240; j++) data[i][j] = (int32_t)next_u32() >> 15;
    benchmark(32000);
    benchmark(48000);
    benchmark(0);
}
