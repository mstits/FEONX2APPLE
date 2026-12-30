// The upstream test file defines every platform operation as an in-process
// synthetic stub. This binary neither links CoreAudio nor requests a device.
#define main upstream_capture_suite
#include "t_audio_input.c"
#undef main

enum { TRIALS = 200, LEN = 256 };
static uint32_t rng = 1729;
static uint32_t random_word(void) {
    rng = rng * 1664525u + 1013904223u;
    return rng;
}

static void observe(uint64_t value) {
    assert(fwrite(&value, sizeof(value), 1, stdout) == 1);
}
static void count_wake(void *count) { (*(uint32_t *)count)++; }

static void trials(int channels) {
    const int rates[] = {8000, 16000, 44100, 48000, 96000, 192000};
    float source[8][LEN];
    const float *planes[8];
    for (int j = 0; j < 8; j++) planes[j] = source[j];
    dm_audio_input_stream *streams[3];
    uint32_t wakes[3] = {0};
    for (int i = 0; i < 3; i++) {
        streams[i] = dm_audio_input_open(2, 1, 48000, (int[]){7, 257, 2011}[i]);
        assert(streams[i] && dm_audio_input_start(streams[i]) == 0);
        atomic_store(&streams[i]->head, UINT32_MAX - 8);
        atomic_store(&streams[i]->tail, UINT32_MAX - 8);
        dm_audio_input_set_notify(streams[i], count_wake, &wakes[i]);
    }
    for (int ri = 0; ri < 6; ri++) {
        for (int r = 0; r < TRIALS; r++) {
            uint32_t n = r == 0 ? LEN : 1 + random_word() % LEN;
            for (int j = 0; j < channels; j++) {
                for (uint32_t k = 0; k < n; k++) {
                    source[j][k] = (int32_t)random_word() / 1073741824.0f;
                }
            }
            if (r % 17 == 0) source[0][0] = NAN;
            if (r % 23 == 0) source[0][n - 1] = INFINITY;
            if (r % 11 == 0) dm_audio_input_stop(streams[1]);
            else assert(dm_audio_input_start(streams[1]) == 0);
            dm_audio_input_set_gain(streams[2], (float)(random_word() % 801) / 100);
            dm_audio_input_process(planes, channels, n, rates[ri]);
            for (unsigned i = 0; i < 3; i++) {
                dm_audio_input_stream *s = streams[i];
                // Keep the periodic diagnostics from clearing counters mid-trial.
                atomic_store(&s->last_report_ns, monotonic_ns());
                int16_t samples[LEN];
                memset(samples, 0x5a, sizeof samples);
                int got = dm_audio_input_read(s, samples, 1 + (int)(random_word() % LEN));
                observe(got);
                observe(wakes[i]);
                observe(atomic_load(&s->head));
                observe(atomic_load(&s->tail));
                observe(atomic_load(&s->dropped));
                observe(atomic_load(&s->captured));
                observe(atomic_load(&s->pre_peak));
                observe(atomic_load(&s->post_peak));
                observe(atomic_load(&s->pre_squares));
                observe(atomic_load(&s->post_squares));
                assert(fwrite(samples, sizeof samples, 1, stdout) == 1);
                if (r % 29 == 0) dm_audio_input_purge(s);
            }
        }
    }
    for (int i = 0; i < 3; i++) dm_audio_input_close(streams[i]);
}

enum { SAMPLES = 100000 };
static float sample(unsigned i) { return ((int)(i % 4096) - 2048) / 32768.f; }
static void *producer(void *ctx) {
    dm_audio_input_stream *s = ctx;
    for (unsigned i = 0; i < SAMPLES; i++) {
        unsigned spins = 0;
        while (atomic_load(&s->tail) - atomic_load(&s->head) >= s->capacity) {
            assert(++spins < 1000000);
            sched_yield();
        }
        float x = sample(i);
        feed(&x, 1, 48000);
    }
    return NULL;
}
static void stress(void) {
    dm_audio_input_stream *s = dm_audio_input_open(2, 1, 48000, 233);
    assert(s && dm_audio_input_start(s) == 0);
    atomic_store(&s->head, UINT32_MAX - 10000);
    atomic_store(&s->tail, UINT32_MAX - 10000);
    atomic_store(&s->last_report_ns, monotonic_ns());
    pthread_t t;
    assert(pthread_create(&t, NULL, producer, s) == 0);
    unsigned spins = 0;
    for (unsigned i = 0; i < SAMPLES;) {
        int16_t out[31];
        int n = dm_audio_input_read(s, out, 31);
        if (!n) {
            assert(++spins < 1000000);
            sched_yield();
            continue;
        }
        for (int k = 0; k < n; k++) assert(out[k] == (int16_t)(sample(i++) * 32768.f));
        for (int k = n; k < 31; k++) assert(!out[k]);
    }
    assert(!pthread_join(t, NULL));
    assert(!atomic_load(&s->dropped));
    dm_audio_input_close(s);
}

#ifdef FEO_CHECK
static void recurse(void *ctx) {
    uint32_t *calls = ctx;
    assert(++*calls == 1);
    float more = 0.5f;
    feed(&more, 1, 48000);
}

static void malformed(void) {
    dm_audio_input_stream *s = dm_audio_input_open(2, 1, 48000, 123);
    assert(s && dm_audio_input_start(s) == 0);
    uint32_t calls = 0;
    dm_audio_input_set_notify(s, recurse, &calls);
    float value = 0.25f;
    feed(&value, 1, 48000);
    assert(calls == 1 && atomic_load(&s->tail) == 1);
    dm_audio_input_set_notify(s, NULL, NULL);
    int16_t out[2] = {9, 9};
    atomic_store(&s->reader_active, 1);
    assert(!dm_audio_input_read(s, out, 2) && !out[0] && !out[1]);
    atomic_store(&s->reader_active, 0);
    assert(dm_audio_input_read(s, out, 2) == 1 && out[0] == 8192 && !out[1]);
    atomic_store(&s->tail, 300);
    assert(!dm_audio_input_read(s, out, 2) && !out[0] && !out[1]);
    dm_audio_input_purge(s);
    capture_clock.next_output = -INFINITY;
    feed(&value, 1, 48000);
    assert(dm_audio_input_read(s, out, 2) == 1 && out[0] == 8192);
    dm_audio_input_close(s);
}
#endif

int main(void) {
    setenv("DM_MIC", "1", 1);
    setenv("DM_MIC_GAIN", "1.375", 1);
    for (int channels = 1; channels <= 8; channels *= 2) trials(channels);
    unsetenv("DM_MIC_GAIN");
    stress();
#ifdef FEO_CHECK
    malformed();
#endif
    return 0;
}
