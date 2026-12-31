// Synthetic host audio client. Only the local HAL below can install or
// invoke a render callback. The capture backend generates integer ramps.
#define DM_LOG_IMPL
#include "hle.h"
#include "audio_input.h"
#include <AudioToolbox/AudioToolbox.h>
#include <assert.h>
#include <math.h>
#include <stdatomic.h>

#ifdef RUST
typedef struct { int32_t format, channels, rate; } os_format;
typedef struct { int64_t a, b, c; } os_stats;
typedef struct { char name[256]; int64_t min_ns; uint32_t word_108, pad; } vdev_props;
#else
#include "hle_audio.c"
#endif
void dm_audio_io_buffer_hint(unsigned frames);
void dm_audio_stop_all(void);
void *dm_pcmout_open(int channels);
void dm_pcmout_start(void *);
void dm_pcmout_close(void *);
int dm_pcmout_append(void *, void *);
void *dm_pcmout_released(void *);
void dm_pcmout_wait(void *, int);
void dm_pcmout_wake(void *);

enum { SERVICES = 80, ROUNDS = 240 };
static int reached[SERVICES];
static const hle_force_ent *entries;
static void *lookup(const char *name, const char *why) {
    for (int i = 0; i < SERVICES; i++) {
        const hle_force_ent *e = entries + i;
        if (!strcmp(e->name, name)) {
            assert(!strcmp(e->why, why) && e->fn && !e->to);
            reached[i]++;
            return e->fn;
        }
    }
    fprintf(stderr, "unregistered: %s\n", name);
    abort();
}
#include "calls.h"

static uint32_t checksum(const void *p, size_t len) {
    const uint8_t *b = p;
    uint32_t x = 0;
    for (size_t i = 0; i < len; i++) x = 33 * x + b[i];
    return x;
}
static void expect_zero(os_stats stats) { assert(!stats.a && !stats.b && !stats.c); }
#define AWAIT(test) do { \
    for (int tries = 0; !(test) && tries < 5000; tries++) usleep(1000); \
    assert(test); \
} while (0)

static const void *keys[48];
static void *objects[48];
void *objmap_get(const void *g) {
    for (int i = 0; i < 48; i++) if (keys[i] == g) return objects[i];
    return NULL;
}
void objmap_put(const void *g, void *obj) {
    assert(g && obj && !objmap_get(g));
    for (int i = 0; i < 48; i++) if (!keys[i]) { keys[i] = g; objects[i] = obj; return; }
    abort();
}
void *objmap_del(const void *g) {
    for (int i = 0; i < 48; i++) if (keys[i] == g) {
        void *p = objects[i];
        keys[i] = objects[i] = NULL;
        return p;
    }
    return NULL;
}
static int event, binds, rearmed, destroys, teardowns;
static _Atomic int signals, moves, joins;
static pthread_key_t worker;
static void exited(void *unused) { joins++; }
void dm_host_helper_qos(qos_class_t q) {
    assert(q == QOS_CLASS_USER_INTERACTIVE);
    assert(!pthread_setspecific(worker, &worker));
}
void hle_bind_system_event(void *ev, int ac) { assert(ev == &event && ac == 1); binds++; }
void hle_destroy_system_event(void *ev) { assert(ev == &event); destroys++; }
void hle_signal_system_event(void *ev) { assert(ev == &event); signals++; }
int hle_signal_bound_system_event(void *ev) { assert(ev == &event); rearmed++; return 1; }
void dm_audio_device_changed(void) { moves++; }
__thread _Atomic int dm_host_work;
void dm_thread_native_wait(int entering) {}
void dm_host_lock(pthread_mutex_t *mu) { assert(!pthread_mutex_lock(mu)); }
module_t *module_of(const void *address) { return NULL; }
void dm_log(const char *s, ...) {}
// Only explicit route changes advance device state. A slow runner cannot
// trip the HAL stall watchdog halfway through an otherwise identical trial.
uint64_t now_ns(void) { return 1000000000; }

// Capture publishes complete mono frames. Event workers and guest-side
// drains both call filled(), with reads serialized by the host.
struct dm_audio_input_stream {
    int capacity, muted, pos;
    _Atomic int state, available;
    float gain;
    dm_audio_input_notify_fn notify;
    void *context;
};
static dm_audio_input_stream *mic;
static int granted, fail_start;
int dm_audio_input_available(void) { return granted; }
void dm_audio_input_device_name(char *name) {
    memset(name, 0, 256);
    strcpy(name, DM_AUDIO_INPUT_DEVICE);
}
static dm_audio_input_stream *capture(int f, int ch, int rate, int cap, int muted) {
    assert(!mic && f == 2 && ch == 1 && rate == 48000 && cap > 0);
    if (!granted && !muted) return NULL;
    assert(!muted || !granted);
    mic = calloc(1, sizeof *mic);
    assert(mic);
    mic->capacity = cap;
    mic->state = DM_AUDIO_INPUT_STOPPED;
    mic->muted = muted;
    mic->gain = 1;
    return mic;
}
dm_audio_input_stream *dm_audio_input_open(int f, int ch, int rate, int cap) {
    return capture(f, ch, rate, cap, 0);
}
dm_audio_input_stream *dm_audio_input_open_muted(int f, int ch, int rate, int cap) {
    return capture(f, ch, rate, cap, 1);
}
void dm_audio_input_set_notify(dm_audio_input_stream *s, dm_audio_input_notify_fn fn, void *ctx) {
    assert(s == mic);
    s->notify = fn;
    s->context = ctx;
}
int dm_audio_input_start(dm_audio_input_stream *s) {
    if (fail_start) return -1;
    s->state = DM_AUDIO_INPUT_STARTED;
    return 0;
}
void dm_audio_input_stop(dm_audio_input_stream *s) { s->state = DM_AUDIO_INPUT_STOPPED; }
void dm_audio_input_close(dm_audio_input_stream *s) {
    assert(s == mic && !s->notify && s->state == DM_AUDIO_INPUT_STOPPED);
    free(s);
    mic = NULL;
}
void dm_audio_input_purge(dm_audio_input_stream *s) { s->available = 0; }
int dm_audio_input_state(const dm_audio_input_stream *s) { return s->state; }
int dm_audio_input_capacity(const dm_audio_input_stream *s) { return s->capacity; }
int dm_audio_input_filled(const dm_audio_input_stream *s) { return s->available; }
int dm_audio_input_free(const dm_audio_input_stream *s) { return s->capacity - s->available; }
float dm_audio_input_gain(const dm_audio_input_stream *s) { return s->gain; }
void dm_audio_input_set_gain(dm_audio_input_stream *s, float v) { s->gain = v; }
void dm_audio_input_teardown(void) { assert(!mic); teardowns++; }
int dm_audio_input_read(dm_audio_input_stream *s, void *dst, int n) {
    assert(n > 0);
    if (n > s->capacity) n = s->capacity;
    memset(dst, 0, 2 * n);
    if (s->state != DM_AUDIO_INPUT_STARTED) return 0;
    int have = s->available;
    if (n > have) n = have;
    for (int i = 0; i < n; i++) ((int16_t *)dst)[i] = s->muted ? 0 : (int16_t)(s->pos++ * 377 + 123);
    s->available -= n;
    return n;
}
static void feed(int n) {
    assert(n <= dm_audio_input_free(mic));
    mic->available += n;
    if (mic->notify) mic->notify(mic->context);
}

// One mock output unit at a time, plus a selectable speaker layout.
typedef struct {
    AURenderCallbackStruct callback;
    AudioStreamBasicDescription format;
    AudioUnitPropertyListenerProc listener;
    UInt32 buffer;
    int listeners, layout;
    _Atomic int started;
} MockUnit;
static _Atomic(MockUnit *) current;
static _Atomic int surround, fail_unit, fail_play, starts, stops, created, disposed;
static AudioObjectPropertyListenerProc device_change;
static const AudioDeviceID device_id = 71;
OSStatus AudioObjectGetPropertyDataSize(AudioObjectID id, const AudioObjectPropertyAddress *p,
        UInt32 len, const void *q, UInt32 *size) {
    assert(id == device_id && p->mSelector == kAudioDevicePropertyPreferredChannelLayout);
    *size = sizeof(AudioChannelLayout);
    return noErr;
}
OSStatus AudioObjectGetPropertyData(AudioObjectID id, const AudioObjectPropertyAddress *p,
        UInt32 len, const void *q, UInt32 *size, void *data) {
    switch (p->mSelector) {
        case kAudioHardwarePropertyDefaultOutputDevice:
            assert(id == kAudioObjectSystemObject && *size == sizeof device_id);
            memcpy(data, &device_id, *size);
            break;
        case kAudioObjectPropertyName:
            assert(id == device_id && *size == sizeof(CFStringRef));
            *(CFStringRef *)data = CFRetain(CFSTR("Mock Output"));
            break;
        case kAudioDevicePropertyStreamFormat:
            assert(id == device_id && *size == sizeof(AudioStreamBasicDescription));
            *(AudioStreamBasicDescription *)data = (AudioStreamBasicDescription){
                .mSampleRate = 48000, .mChannelsPerFrame = surround ? 6 : 2};
            break;
        case kAudioDevicePropertyPreferredChannelLayout:
            assert(id == device_id && *size == sizeof(AudioChannelLayout));
            *(AudioChannelLayout *)data = (AudioChannelLayout){.mChannelLayoutTag = kAudioChannelLayoutTag_MPEG_5_1_A};
            break;
        default: abort();
    }
    return noErr;
}
OSStatus AudioFormatGetPropertyInfo(AudioFormatPropertyID id, UInt32 n, const void *x, UInt32 *size) {
    assert(id == kAudioFormatProperty_ChannelMap && n == 2 * sizeof(void *));
    *size = 6 * sizeof(SInt32);
    return noErr;
}
OSStatus AudioFormatGetProperty(AudioFormatPropertyID id, UInt32 n, const void *x, UInt32 *size, void *data) {
    assert(id == kAudioFormatProperty_ChannelMap && *size >= 6 * sizeof(SInt32));
    for (int i = 0; i < 6; i++) ((SInt32 *)data)[i] = i;
    return noErr;
}
OSStatus AudioObjectAddPropertyListener(AudioObjectID id, const AudioObjectPropertyAddress *p,
        AudioObjectPropertyListenerProc listener, void *ctx) {
    assert(listener && !ctx);
    if (id == kAudioObjectSystemObject) device_change = listener;
    return noErr;
}
OSStatus AudioObjectRemovePropertyListener(AudioObjectID id, const AudioObjectPropertyAddress *p,
        AudioObjectPropertyListenerProc listener, void *ctx) { return noErr; }
AudioComponent AudioComponentFindNext(AudioComponent prev, const AudioComponentDescription *d) {
    assert(!prev && d->componentType == kAudioUnitType_Output);
    assert(d->componentSubType == kAudioUnitSubType_DefaultOutput && d->componentManufacturer == kAudioUnitManufacturer_Apple);
    return (AudioComponent)&current;
}
OSStatus AudioComponentInstanceNew(AudioComponent c, AudioComponentInstance *out) {
    assert(c == (AudioComponent)&current && !current);
    if (fail_unit) return -27;
    MockUnit *u = calloc(1, sizeof *u);
    assert(u);
    current = u;
    *out = (AudioUnit)u;
    created++;
    return noErr;
}
OSStatus AudioComponentInstanceDispose(AudioComponentInstance au) {
    MockUnit *u = (MockUnit *)au;
    assert(current == u && !u->listeners && !u->started);
    current = NULL;
    free(u);
    disposed++;
    return noErr;
}
OSStatus AudioUnitAddPropertyListener(AudioUnit au, AudioUnitPropertyID id,
        AudioUnitPropertyListenerProc proc, void *ctx) {
    MockUnit *u = (MockUnit *)au;
    assert(proc && !ctx);
    u->listener = proc;
    u->listeners++;
    return noErr;
}
OSStatus AudioUnitRemovePropertyListenerWithUserData(AudioUnit au, AudioUnitPropertyID id,
        AudioUnitPropertyListenerProc proc, void *ctx) {
    MockUnit *u = (MockUnit *)au;
    assert(u->listener == proc && !ctx && u->listeners);
    u->listeners--;
    return noErr;
}
OSStatus AudioUnitGetProperty(AudioUnit au, AudioUnitPropertyID id, AudioUnitScope scope,
        AudioUnitElement bus, void *data, UInt32 *size) {
    MockUnit *u = (MockUnit *)au;
    assert(u == current && !bus);
    switch (id) {
        case kAudioOutputUnitProperty_CurrentDevice:
            assert(*size == sizeof device_id);
            memcpy(data, &device_id, *size);
            break;
        case kAudioUnitProperty_StreamFormat:
            assert(scope == kAudioUnitScope_Output && *size == sizeof(AudioStreamBasicDescription));
            *(AudioStreamBasicDescription *)data = (AudioStreamBasicDescription){.mSampleRate = 48000};
            break;
        case kAudioDevicePropertyBufferFrameSizeRange:
            assert(*size == sizeof(AudioValueRange));
            *(AudioValueRange *)data = (AudioValueRange){64, 1024};
            break;
        case kAudioDevicePropertyBufferFrameSize:
            assert(*size == sizeof u->buffer);
            *(UInt32 *)data = u->buffer;
            break;
        default: abort();
    }
    return noErr;
}
OSStatus AudioUnitSetProperty(AudioUnit au, AudioUnitPropertyID id, AudioUnitScope scope,
        AudioUnitElement bus, const void *data, UInt32 size) {
    MockUnit *u = (MockUnit *)au;
    assert(u == current && !bus);
    switch (id) {
        case kAudioUnitProperty_SetRenderCallback:
            assert(scope == kAudioUnitScope_Input && size == sizeof u->callback);
            memcpy(&u->callback, data, size);
            break;
        case kAudioUnitProperty_StreamFormat:
            assert(scope == kAudioUnitScope_Input && size == sizeof u->format);
            memcpy(&u->format, data, size);
            break;
        case kAudioUnitProperty_AudioChannelLayout:
            assert(((const AudioChannelLayout *)data)->mChannelLayoutTag == kAudioChannelLayoutTag_MPEG_5_1_A);
            u->layout = 1;
            break;
        case kAudioDevicePropertyBufferFrameSize:
            assert(size == sizeof u->buffer);
            u->buffer = *(const UInt32 *)data;
            break;
        default: abort();
    }
    return noErr;
}
OSStatus AudioUnitInitialize(AudioUnit au) {
    MockUnit *u = (MockUnit *)au;
    assert(u == current && u->buffer == 240 && u->listeners == 2);
    assert(u->callback.inputProc && u->callback.inputProcRefCon);
    assert(u->format.mFormatID == kAudioFormatLinearPCM && u->format.mBitsPerChannel == 16);
    assert(u->format.mFormatFlags == (kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked));
    assert(u->format.mBytesPerFrame == 2 * u->format.mChannelsPerFrame);
    assert(u->layout == (u->format.mChannelsPerFrame == 6));
    return noErr;
}
OSStatus AudioUnitUninitialize(AudioUnit au) { return noErr; }
OSStatus AudioOutputUnitStart(AudioUnit au) {
    MockUnit *u = (MockUnit *)au;
    assert(u == current && !u->started);
    if (fail_play) return -17;
    u->started = 1;
    starts++;
    return noErr;
}
OSStatus AudioOutputUnitStop(AudioUnit au) {
    MockUnit *u = (MockUnit *)au;
    assert(u == current && u->started);
    u->started = 0;
    stops++;
    return noErr;
}

static _Alignas(16) uint8_t guest[34][2304];
static void *descriptor_data(void *p) {
    return g_is_arm32 ? (void *)(uintptr_t)arm32_addr(p) : p;
}
static void input_buffers(int i) {
    uint32_t g[16] = {0}, param[3] = {1, 1, 77};
    uint8_t *p = (void *)param;
    char name[256];
    granted = 0;
    h_ai_InitParam(p);
    assert(!param[0] && !param[1] && param[2] == 77);
    assert(!h_ai_List(name, 1) && h_ai_OpenDefNoEv(g, p) == RES_FAIL && !g[0]);
    granted = 1;
    assert(h_ai_List(name, 1) == 1 && !strcmp(name, DM_AUDIO_INPUT_DEVICE));
    assert(h_ai_OpenNoEv(g, "missing", p) == RES_FAIL);
    param[0] = 44100;
    assert(h_ai_OpenDefNoEv(g, p) == 0x699);
    param[0] = i % 2 ? 0 : 48000;
    param[1] = 3;
    assert(h_ai_OpenDefNoEv(g, p) == RES_FAIL);
    param[1] = i % 3;
    int ch = param[1] ? param[1] : 2;
    switch (i % 4) {
        case 0: assert(!h_ai_Open(g, &event, name, p)); break;
        case 1: assert(!h_ai_OpenNoEv(g, name, p)); break;
        case 2: assert(!h_ai_OpenDef(g, &event, p)); break;
        default: assert(!h_ai_OpenDefNoEv(g, p));
    }
    assert(h_ai_OpenDefNoEv(g, p) == RES_FAIL);
    assert(h_ai_Rate(g) == 48000 && h_ai_Ch(g) == ch && h_ai_Fmt(g) == 2);
    assert(!strcmp(h_ai_Name(g), name) && h_ai_State(g) == 1);
    aout_buf b[33];
    memset(guest, 0xa5, sizeof guest);
    g_is_arm32 = i % 5 == 0;
    aout_buf bad = {.ptr = guest[1], .cap = 4, .offset = 4};
    assert(!h_ai_Append(g, &bad) && !h_ai_Append(g, NULL));
    for (int j = 0; j < 33; j++) {
        int cap = 50 + (i * 67 + 43 * j) % 2100;
        b[j] = (aout_buf){.ptr = descriptor_data(guest[j + 1]), .cap = cap,
            .size = j % 3 ? (j % 2 ? cap + 10 : cap / 2) : 0, .offset = (j % 5) * 2};
        assert(h_ai_Append(g, b + j) == (j < 32));
        assert(!h_ai_Append(g, b + j));
    }
    assert(h_ai_BufCount(g) == 32);
    fail_start = 1;
    assert(h_ai_Start(g) == RES_FAIL);
    fail_start = 0;
    assert(!h_ai_Start(g) && !h_ai_State(g));
    int sent = 512 + i * 79 % 3900;
    feed(sent);
    unsigned left = h_ai_BufCount(g);
    assert(h_ai_Contains(g, b));
    if (i & 1) assert(h_ai_Flush(g) == (left != 0));
    h_ai_Stop(g);
    assert(!h_ai_Flush(g) && !h_ai_BufCount(g));
    size_t total = 0;
    for (int j = 0; j < 32; j++) {
        assert(h_ai_Released(g) == b + j && !h_ai_Contains(g, b + j));
        assert(b[j].size % (ch * 2) == 0 && b[j].size + b[j].offset <= b[j].cap);
        total += b[j].size;
    }
    assert(!h_ai_Released(g) && total == sent * ch * 2);
    h_ai_Close(g);
    assert(!mic && !objmap_get(g) && h_ai_State(g) == 1 && h_ai_Start(g) == RES_FAIL);
    printf("input %d %u %zu %x %x\n", i, left, total, checksum(g, sizeof g), checksum(guest, sizeof guest));
    g_is_arm32 = 0;
}

static void input_stream(int i) {
    uint32_t g[16] = {0};
    char name[256], raw[256], debug[80], dest[66];
    vdev_props props;
    granted = i % 5 != 0;
    h_is_DefaultDev(name);
    h_is_RawDevice(raw);
    assert(!memcmp(name, raw, 256) && !strcmp(name, "RawAudioIn"));
    assert(h_is_List(raw, 3) == 1 && !h_is_List(NULL, 1));
    assert(h_is_Props(&props, "missing") == RES_FAIL && !h_is_Props(&props, name));
    int n = 5 + i * 41 % 1700, threshold = i % 9 ? n / 2 : 0;
    os_format fmt = {i % 2 ? 2 : 5, 1 + (i / 2) % 2, 44100};
    assert(!h_is_FmtSupported(name, &fmt) && h_is_Open(g, NULL, 0, name, &fmt, n) == RES_FAIL);
    fmt.rate = 48000;
    assert(h_is_FmtSupported(name, &fmt));
    assert(h_is_OpenEv(g, &event, NULL, 0, name, &fmt, n, n + 1) == RES_FAIL);
    assert(h_is_OpenEv(g, NULL, NULL, 0, name, &fmt, n, 0) == RES_FAIL);
    int ev = (i / 4) % 2;
    if (ev) assert(!h_is_OpenEv(g, &event, NULL, 0, name, &fmt, n, threshold));
    else assert(!h_is_Open(g, NULL, 0, name, &fmt, n));
    assert(h_is_Open(g, NULL, 0, name, &fmt, n) == RES_FAIL);
    os_format got = h_is_Format(g);
    assert(!memcmp(&fmt, &got, sizeof got) && h_is_State(g) == 1);
    memset(debug, 'A' + i % 26, sizeof debug);
    debug[i % 80] = 0;
    memset(dest, 0x7b, sizeof dest);
    h_is_SetName(g, debug);
    h_is_GetName(dest, g);
    assert(!strncmp(dest, debug, 63) && !dest[63] && dest[64] == 0x7b);
    h_is_SetName(g, "xy");
    h_is_GetName(dest, g);
    float gain = (i - 13) / 64.f;
    h_is_SetGain(g, gain, 1LL << 35);
    assert(h_is_GetGain(g) == gain && h_is_Capacity(g) == n);
    expect_zero(h_is_Stats(g, i & 1));
    _Alignas(16) uint8_t samples[1800 * 8];
    memset(samples, 0x5e, sizeof samples);
    assert(!h_is_Read(g, samples, 3));
    assert(!h_is_Start(g) && h_is_State(g) == 2);
    int before = signals, count = n - i % (n / 2);
    feed(count);
    if (ev) AWAIT(signals > before);
    assert(h_is_Free(g) == n - count && h_is_Filled(g) == count);
    int want = i % 3 ? n + 15 : n / 3;
    int read = h_is_Read(g, samples, want);
    assert(read == (want < count ? want : count));
    printf("capture %d %d %x %x %x\n", i, read, checksum(samples, sizeof samples),
           checksum(dest, sizeof dest), checksum(&props, sizeof props));
    h_is_Purge(g);
    assert(!h_is_Filled(g));
    h_is_Stop(g);
    h_is_Close(g);
    h_is_Purge(g);
    expect_zero(h_is_Stats(g, false));
    assert(!mic && !h_is_State(g) && !h_is_Free(g) && !h_is_Capacity(g) && h_is_GetGain(g) == 1);
    got = h_is_Format(g);
    assert(got.format == 2 && got.channels == 1 && got.rate == 48000);
}

// Paused outputs keep real queues and notification workers, without
// introducing a race between the assertions and the silent consumer.
static void output_buffers(int i) {
    uint32_t g[16] = {0}, param[3] = {1, 1, 77};
    uint8_t *p = (void *)param;
    char name[256];
    h_au_InitParam(p);
    assert(!param[0] && !param[1] && param[2] == 77);
    assert(h_au_List(name, 2) == 1 && !strcmp(name, "DeviceOut") && !h_au_List(NULL, 0));
    param[0] = 32000;
    assert(h_au_OpenDef0(g, p) == 0x699 && !g[0]);
    param[0] = i & 1 ? 0 : 48000;
    param[1] = (uint32_t[]){0, 1, 2, 6}[i / 4 % 4];
    int ch = param[1] ? param[1] : 2;
    dm_audio_io_buffer_hint(i % 3 == 1 ? 768 : 0);
    switch (i % 4) {
        case 0: assert(!h_au_Open(g, &event, name, p)); break;
        case 1: assert(!h_au_Open4(g, name, p)); break;
        case 2: assert(!h_au_OpenDef(g, &event, p)); break;
        default: assert(!h_au_OpenDef0(g, p));
    }
    assert(!strcmp(h_au_Name(g), name) && h_au_State(g) == 1 && g[1] == ch);
    assert(h_au_GetVol(g) == 1);
    float v = i % 17 ? (i - 22) / 71.f : NAN;
    h_au_SetVol(g, v);
    assert(h_au_GetVol(g) == (v >= 0 ? v : 0));
    aout_buf b[65];
    g_is_arm32 = i % 7 == 0;
    int size = (1 + i * 37 % 151) * ch * 2;
    int n = i % 3 ? 64 : 1 + i % 64;
    int before = signals;
    for (int j = 0; j <= n; j++) {
        b[j] = (aout_buf){.ptr = descriptor_data(guest[1]), .cap = size, .size = size};
        if (j == 1) {
            h_au_Stop(g);
            assert(!h_au_Flush(g) && !h_au_Released(g));
            assert(!h_au_Start(g) && !h_au_Start(g) && !h_au_State(g));
        }
        if (j < n) assert(h_au_Append(g, b + j) && h_au_Contains(g, b + j));
    }
    if (n == 64) assert(!h_au_Append(g, b + n));
    printf("output %d %u %x", i, h_au_BufCount(g), checksum(g, sizeof g));
    if (i % 2) assert(h_au_Flush(g) && !h_au_Flush(g));
    h_au_Stop(g);
    assert(!h_au_Played(g) && !h_au_BufCount(g));
    for (int j = 0; j < n; j++) {
        aout_buf *r = h_au_Released(g);
        assert(r && !h_au_Contains(g, r));
        printf(" %td", r - b);
    }
    assert(!h_au_Released(g));
    h_au_Close(g);
    if (!(i % 2)) assert(signals > before);
    assert(h_au_State(g) == 1 && !h_au_Append(g, b) && !objmap_get(g));
    printf(" %x\n", checksum(g, sizeof g));
    g_is_arm32 = 0;
    dm_audio_io_buffer_hint(0);
}

static void output_stream(int i) {
    uint32_t g[16] = {0}, other[16] = {0};
    char names[9 * 256], name[256];
    vdev_props props;
    int rates[] = {8000,11025,12000,16000,22050,24000,32000,44100,48000,0};
    int cap = 64 + i * 79 % 810;
    int32_t fmt[] = {i / 4 % 2 ? 5 : 2, (int[]){1, 2, 6}[i % 3], rates[i / 3 % 10]};
    h_os_DefaultDev(name);
    memset(names, 0x5a, sizeof names);
    assert(h_os_List(names, 9) == 1 && !memcmp(names, name, 256));
    assert(!h_os_List(NULL, 1) && !strcmp(name, "AudioVirtualOutput"));
    assert(h_os_Props(&props, "missing") == RES_FAIL && !h_os_Props(&props, name));
    assert(h_os_FmtSupported(name, fmt) == (fmt[2] ? 0 : RES_FAIL));
    int32_t bad[] = {2, 1, 12345};
    assert(h_os_OpenPoll(g, NULL, 0, name, bad, cap) == RES_FAIL);
    assert(h_os_OpenPoll(g, NULL, 0, name, fmt, 0) == RES_FAIL);
    switch (i % 4) {
        case 0: assert(!h_os_Open(g, &event, NULL, 0, name, fmt, cap, 7, i)); break;
        case 1: assert(!h_os_OpenNoFlags(g, &event, NULL, 0, name, fmt, cap, 11)); break;
        case 2: assert(!h_os_OpenNoEv(g, NULL, 0, name, fmt, cap, i)); break;
        default: assert(!h_os_OpenPoll(g, NULL, 0, name, fmt, cap));
    }
    assert(h_os_State(g) == 1 && h_os_Free(g) == cap);
    const os_format *f = h_os_Format(g);
    assert(f->format == fmt[0] && f->channels == fmt[1] && f->rate == (fmt[2] ?: 48000));
    assert(!h_os_OpenPoll(other, NULL, 0, name, fmt, cap));
    void *both[] = {other, g};
    assert(!h_os_StartN(both, 2) && !h_os_Start(g) && h_os_State(other) == 2 && h_os_State(g) == 2);
    h_os_Close(other);
    float samples[900 * 6];
    for (int j = 0; j < 900 * 6; j++) samples[j] = (j % 37 - 18) / 9.f;
    h_os_Gain(g, (i - 7) / 96.f, 100000);
    assert(!h_os_Write(g, NULL, 1) && !h_os_Write(g, samples, -1));
    int block = i % 3 ? (cap / (1 + i % 20)) : 1;
    int count = 0;
    while (h_os_Write(g, samples, block)) { count += block; assert(count <= cap); }
    assert(h_os_Filled(g) == count);
    expect_zero(h_os_Stats(g, i & 1));
    printf("stream %d %d %d %x %x\n", i, count, h_os_Free(g), checksum(names, sizeof names), checksum(&props, sizeof props));
    h_os_Purge(g);
    assert(!h_os_Filled(g) && h_os_Free(g) == cap);
    h_os_Stop(g);
    assert(h_os_Write(g, samples, cap) == cap && !h_os_Free(g));
    h_os_Close(g);
    h_os_Close(g);
    assert(!h_os_State(g) && !h_os_Free(g) && !h_os_Write(g, samples, 1));
    f = h_os_Format(g);
    assert(f->format == 2 && f->channels == 2 && f->rate == 48000);
}

static FILE *renders;
static uint32_t render(unsigned frames, int save) {
    MockUnit *u = current;
    assert(u && u->started && frames <= 2048);
    int16_t pcm[2048 * 8];
    unsigned ch = u->format.mChannelsPerFrame, bytes = ch * frames * 2;
    memset(pcm, 0x5e, bytes);
    AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{ch, bytes, pcm}}};
    AudioTimeStamp stamp = {0};
    AudioUnitRenderActionFlags flags = 0;
    uint64_t before = dm_audio_render_calls();
    assert(!u->callback.inputProc(u->callback.inputProcRefCon, &flags, &stamp, 0, frames, &list));
    assert(dm_audio_render_calls() == before + 1);
    if (save) assert(fwrite(pcm, 1, bytes, renders) == bytes);
    return checksum(pcm, bytes);
}
// Prime the watchdog with callbacks on an empty queue. Once the silent
// thread exits the next append takes the registry lock after handoff.
static void handoff(int previous) {
    AWAIT(current && current->started);
    for (int n = 0; n < 5000 && joins == previous; n++) {
        assert(!render(240, 0));
        usleep(1000);
    }
    assert(joins > previous);
}
static void active_output(int mode) {
    int sink = mode < 2, host = mode < 3, stream = mode >= 5;
    int channels = sink ? 8 : mode == 4 || mode == 6 ? 2 : 6;
    surround = mode == 1 || mode == 5;
    assert(dm_audio_output_channels() == (surround ? 6 : 2));
    uint32_t guest_out[16] = {0}, param[2] = {48000, channels};
    int32_t fmt[3] = {mode == 5 ? 5 : 2, channels, mode == 5 ? 32000 : 48000};
    void *key = guest_out;
    int before = joins;
    if (host) {
        key = sink ? dm_pcmout_open_sink() : dm_pcmout_open(channels);
        dm_pcmout_start(key);
        dm_pcmout_wake(key);
        dm_pcmout_wait(key, 1);
    } else if (stream) {
        assert(!h_os_OpenPoll(key, NULL, 0, NULL, fmt, 4096));
        assert(!h_os_Start(key));
    } else {
        assert(!h_au_OpenDef0(key, (void *)param));
        assert(!h_au_Start(key));
    }
    handoff(before);
    assert(current->format.mChannelsPerFrame == (surround ? 6 : 2));
    assert(current->format.mSampleRate == fmt[2]);
    uint64_t played = 0;
    int nonzero = 0;
    for (int i = 0; i < ROUNDS; i++) {
        unsigned frames = 1 + (i * 193) % 961;
        int16_t samples[1024 * 8];
        float floats[1024 * 6];
        for (int j = 0; j < frames * channels; j++) {
            samples[j] = (int16_t)(i * 951 + j * 8191);
            if (stream) floats[j] = samples[j] / 18432.f;
        }
        unsigned size = 2 * frames * channels;
        aout_buf b = {.ptr = samples, .size = size, .cap = size};
        if (!stream && !host && i % 3 == 0) {
            g_is_arm32 = 1;
            memcpy(g_guest32_base + 8, samples, size);
            b.ptr = descriptor_data(g_guest32_base + 8);
        }
        dm_audio_mute_set(i % 19 == 0);
        float gain = (float[]){0, .125f, 1.f, 1.75f, 4.f, .96f}[i % 6];
        if (host) assert(dm_pcmout_append(key, &b));
        else if (stream) {
            h_os_Gain(key, gain, 1);
            assert(h_os_Write(key, fmt[0] == 5 ? (void *)floats : samples, frames) == frames);
        } else {
            h_au_SetVol(key, gain);
            assert(h_au_Append(key, &b));
        }
        int released = 0;
        uint32_t digest = 0;
        unsigned left = frames;
        while (left) {
            unsigned n = 1 + (i * 31 + left * 7) % 320;
            if (n > left) n = left;
            uint32_t hash = render(n, 1);
            if (dm_audio_muted()) assert(!hash);
            digest = digest * 33 + hash;
            nonzero += hash != 0;
            left -= n;
            played += n;
            if (!host && !stream) {
                assert(h_au_Played(key) == played && h_au_BufCount(key) == !!left);
                if (h_au_Released(key)) {
                    assert(!released);
                    released = n + left;
                    memset(samples, 0, size);
                    if (g_is_arm32) memset(g_guest32_base + 8, 0, size);
                }
            }
        }
        if (host) {
            dm_pcmout_wait(key, 1);
            assert(dm_pcmout_released(key) == &b);
        } else if (stream) assert(h_os_Free(key) == 4096);
        else assert(released && !h_au_Contains(key, &b));
        printf("render %d %d %d %x\n", mode, i, released, digest);
        g_is_arm32 = 0;
    }
    assert(nonzero > 150);
    dm_audio_mute_set(0);
    if (mode == 4) {
        // A large unexpected callback promotes pending PCM, holds four
        // times, drains and eventually returns to staged-tail playback.
        int16_t pcm[480];
        memset(pcm, 0x55, sizeof pcm);
        aout_buf b = {.ptr = pcm, .size = sizeof pcm, .cap = sizeof pcm};
        assert(h_au_Append(key, &b));
        for (int j = 0; j < 4; j++) assert(!render(1024, 1));
        assert(h_au_Released(key) == &b);
        memset(pcm, 0, sizeof pcm);
        assert(render(1024, 1));
        assert(h_au_Append(key, &b) && h_au_Released(key) == &b);
        for (int j = 0; j < 2100; j++) assert(!render(240, 0));
        assert(h_au_Append(key, &b) && !h_au_Released(key));
        assert(h_au_Flush(key) && h_au_Released(key) == &b);
    }
    if (host) dm_pcmout_close(key);
    else if (stream) h_os_Close(key);
    else h_au_Close(key);
    AWAIT(!current && created == disposed);
}

static void devices(void) {
    uint32_t g[16] = {0}, param[2] = {48000, 6};
    assert(!h_au_OpenDef0(g, (void *)param));
    assert(device_change);
    AudioObjectPropertyAddress prop = {kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    assert(!device_change(kAudioObjectSystemObject, 1, &prop, NULL));
    for (int i = 0; i < ROUNDS; i++) {
        surround = i % 3 != 0;
        dm_audio_suspend(1);
        dm_audio_route_changed();
        dm_audio_suspend(0);
        assert(dm_audio_route() == (surround ? 6 : 2));
        assert(current->format.mChannelsPerFrame == dm_audio_route());
        dm_audio_pause(1);
        fail_unit = i % 7 == 0;
        dm_audio_reset();
        assert(!!current == !fail_unit);
        fail_unit = 0;
        dm_audio_pause(0);
        MockUnit *u = current;
        assert(u && u->format.mChannelsPerFrame == dm_audio_route());
        u->listener(u, (AudioUnit)u, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0);
    }
    fail_play = 1;
    assert(!h_au_Start(g));
    int16_t samples[240] = {1};
    aout_buf b = {.ptr = samples, .size = sizeof samples, .cap = sizeof samples};
    assert(h_au_Append(g, &b));
    AWAIT(!h_au_BufCount(g));
    assert(h_au_Released(g) == &b);
    h_au_Close(g);
    AWAIT(!current && created == disposed);
    fail_play = 0;
    dm_audio_stop_all();
    assert(starts == stops && moves > 0 && dm_audio_muted() == 1);
}

// Reset with guest, renderer and stream descriptors still pending. The
// renderer owns its key and may close after global teardown removes it.
static void reset_queues(int i) {
    uint32_t g[16] = {0}, param[] = {0, i % 4 ? 2 : 6};
    uint32_t stream[16] = {0};
    int32_t fmt[] = {2, 2, 48000};
    int16_t samples[1008] = {1};
    aout_buf b = {.ptr = samples, .size = sizeof samples, .cap = sizeof samples};
    dm_audio_pause(1);
    dm_audio_io_buffer_hint(i % 4 ? 0 : 1024);
    assert(!h_au_OpenDef(g, &event, (void *)param));
    assert(!h_au_Start(g) && h_au_Append(g, &b));
    assert(!h_os_OpenPoll(stream, NULL, 0, NULL, fmt, 512));
    assert(!h_os_Start(stream) && h_os_Write(stream, samples, 1 + i) == 1 + i);
    void *key = dm_pcmout_open(2);
    dm_pcmout_start(key);
    aout_buf other = b;
    assert(dm_pcmout_append(key, &other));
    dm_audio_stop_all();
    assert(h_au_State(g) == 1 && !h_os_State(stream) && !objmap_get(key));
    assert(!dm_pcmout_released(key) && !dm_pcmout_append(key, &other));
    dm_pcmout_close(key);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    unsigned long size = 0;
    entries = (const hle_force_ent *)getsectiondata(DM_HOST_IMAGE, "__DATA", "swforce", &size);
    assert(entries && size == SERVICES * sizeof *entries);
    assert(!pthread_key_create(&worker, exited));
    g_guest32_base = (void *)guest;
    assert(dm_audio_muted());
    assert(!setenv("DM_AUDIO", "1", 1) && !setenv("DM_AUDIO_DUMP", argv[1], 1));
    char path[1024];
    assert(snprintf(path, sizeof path, "%s.renders", argv[1]) < sizeof path);
    renders = fopen(path, "wb");
    assert(renders);
    for (int mode = 0; mode < 7; mode++) active_output(mode);
    assert(!fclose(renders));
    devices();
    assert(!setenv("DM_AUDIO", "0", 1) && !unsetenv("DM_AUDIO_DUMP"));
    dm_audio_pause(1);
    for (int i = 0; i < ROUNDS; i++) {
        input_buffers(i);
        input_stream(i);
        output_buffers(i);
        output_stream(i);
    }
    dm_audio_stop_all();
    for (int i = 0; i < ROUNDS; i++) reset_queues(i);
    for (int i = 0; i < SERVICES; i++) assert(reached[i]);
    for (int i = 0; i < 48; i++) assert(!keys[i]);
    printf("events %d %d %d %d\n", binds, rearmed, destroys, teardowns);
    return 0;
}
