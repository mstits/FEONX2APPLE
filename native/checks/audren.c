// A synthetic SDK, PCM queue and event table shared by the reference and
// replacement. Exercise the actual swforce trampolines on both sides.
#include "hle.h"
#include <assert.h>
#include <stdatomic.h>
#define dm_audren_work_size ref_size
#define dm_audio_device_changed ref_output
#define dm_audio_input_device_changed ref_input
#define dm_audren_pause ref_pause
#define dm_audren_stop_all ref_stop
#define dm_audren_teardown_post ref_teardown
#include "hle_audren.c"
#undef dm_audren_work_size
#undef dm_audio_device_changed
#undef dm_audio_input_device_changed
#undef dm_audren_pause
#undef dm_audren_stop_all
#undef dm_audren_teardown_post

extern size_t dm_audren_work_size(const uint8_t *, uint32_t);
extern void dm_audren_stop_all(void), dm_audren_teardown_post(void);
extern const hle_force_ent feo_audren_services[25];
#define REF(name) &hle_force_##name
static const hle_force_ent *ref[] = {
    REF(h_ar_WorkSize), REF(h_ar_Open), REF(h_ar_Open0), REF(h_ar_Close),
    REF(h_up_Allocate), REF(h_ar_ImplExec), REF(h_ars_Exec), REF(h_ars_Update),
    REF(h_ad_List), REF(h_ad_Active), REF(h_ad_List12), REF(h_ad_Active12),
    REF(h_ad_Channels), REF(h_ad_SetVol), REF(h_ad_GetVol), REF(h_ad_SetAutoTune),
    REF(h_ad_AutoTune), REF(h_ad_Notify), REF(h_ad_Notify21), REF(h_ad_NotifyRelease21),
    REF(h_ad_NotifyIn), REF(h_ad_NotifyIn21), REF(h_ad_NotifyInRelease21),
    REF(h_ad_Notify7), REF(h_ad_Channels7)
};
static int rust, sdk;
#define CALL(i,name) ((__typeof__(&name))(rust ? feo_audren_services[i].fn : ref[i]->fn))
enum { ROUNDS=240, SDK_BYTES=0x80000 };
static _Alignas(16) uint8_t impl[0x550], commands[1024], event[128];
#define SYS (impl + 0x50)
static _Alignas(4096) uint8_t work[SDK_BYTES];
static int32_t mix[8][1024];
static uint8_t saved[ROUNDS][FRAME_MAX * 16];
static size_t lengths[ROUNDS];
static int nonsilent;
static void *owned, *bound;
static int nested, fail_open, running, manual, starts, joins, clears, attaches, locked, processed;
static uint64_t serial, signals;
static _Atomic int written;
static pthread_t thread;
static void (*launch)(void *);
static void *context;
static aout_buf *queue[4];
__thread _Atomic int dm_host_work;
int dm_guest_as_contains(uintptr_t address) { return 0; }
void dm_thread_native_wait(int entering) {}
void dm_host_lock(pthread_mutex_t *m) { pthread_mutex_lock(m); }
module_t *module_of(const void *address) { return NULL; }
void objmap_put(const void *key, void *value) { assert(!owned && key == value); owned = value; }
void *objmap_del(const void *key) {
    void *p = owned;
    if (p == key) { owned = NULL; return p; }
    return NULL;
}
uint64_t now_ns(void) { return atomic_load(&written) * 5000000ULL; }
int dm_audio_route(void) { return sdk & 1 ? 6 : 2; }
void dm_audio_input_watch(void) {}
void hle_bind_system_event(void *ev, int ac) { assert(ev); ++serial; }
void hle_clear_system_event(void *ev) { assert(ev == bound); ++clears; }
uint32_t hle_dup_readable_handle(uint32_t handle) { return handle + 1; }
uint64_t hle_system_event_binding(void *ev) { return serial; }
int hle_signal_system_event_binding(uint64_t id) { signals += id; return !!id; }

static void *launch_worker(void *unused) { launch(context); return NULL; }
void *dm_guest_thread_spawn(void (*fn)(void *), void *arg, int prio, size_t stack) {
    assert(!manual && prio == 9 && stack == 0x10000);
    ++starts;
    launch = fn; context = arg;
    if (running) assert(!pthread_create(&thread, NULL, launch_worker, NULL));
    return &thread;
}
void dm_guest_thread_join(void *t) {
    assert(t == &thread);
    if (running) assert(!pthread_join(thread, NULL));
    ++joins;
}
void *dm_pcmout_open_sink(void) { return queue; }
void dm_pcmout_start(void *k) { assert(k == queue); }
void dm_pcmout_close(void *k) { assert(k == queue); }
void dm_pcmout_wake(void *k) { assert(k == queue); }
void dm_pcmout_wait(void *k, int ms) { assert(ms == 10); usleep(100); }
void *dm_pcmout_released(void *k) {
    int n = written;
    return n < ROUNDS ? queue[n % 4] : NULL;
}
int dm_pcmout_append(void *k, void *buf) {
    int n = written;
    aout_buf *b = buf;
    assert(n < ROUNDS && b->size <= sizeof saved[0] && b->size <= b->cap);
    if (n < 4) for (int j = 0; j < n; ++j) assert(queue[j] != b);
    queue[n % 4] = b;
    if (rust) {
        assert(lengths[n] == b->size);
        assert(!memcmp(saved[n], b->ptr, b->size));
        for (int i = 0; i < b->size; ++i) {
            if (((uint8_t *)b->ptr)[i]) { ++nonsilent; break; }
        }
    } else {
        lengths[n] = b->size;
        memcpy(saved[n], b->ptr, b->size);
    }
    ++written;
    return 1;
}

static void put32(uint8_t *p, unsigned v) { memcpy(p, &v, 4); }
static void put16(uint8_t *p, unsigned v) { uint16_t s = v; memcpy(p, &s, 2); }
static void putptr(uint8_t *p, void *v) { memcpy(p, &v, sizeof v); }
static size_t generate(void *system, void *buffer, size_t len) {
    assert(locked && system == SYS && buffer == commands && len == sizeof commands);
    int n = written, count = 1 + n % 6;
    int samples = 1 + n * 73 % 681;
    int rate = n % 3 ? 48000 : 32000;
    if (n && n % 31 == 0) rate = 22050;
    if (n && n % 41 == 0) samples = 1025;
    for (int i = 0; i < 8192; ++i) mix[i / 1024][i % 1024] = (i * 337 + n * 991) % 175441 - 87720;
    memset(commands, 0, sizeof commands);
    put32(commands + 4, 6);
    putptr(commands + 8, mix);
    put32(commands + 16, 8);
    put32(commands + 20, samples);
    put32(commands + 24, rate);
    uint8_t *q = commands + 32;
    for (int i = 0; i < 6; i++) {
        int sink = i == 3;
        int size = !sink ? 32 : sdk == 4 ? 0x130 : sdk == 5 ? 0x138 : sdk == 21 ? 0x140 : 0x148;
        int id = !sink ? i : sdk < 6 ? 15 : sdk <= 8 ? 16 : sdk >= 20 ? 20 : 19;
        int on = !sink || n % 17;
        if (sdk != 21) put32(q, 0xcafebabe);
        if (sdk <= 6) { put16(q + 4, size); put16(q + 6, id); q[16] = on; }
        else if (sdk == 21) { q[0] = on; q[1] = id; put16(q + 2, size); }
        else { q[4] = on; q[5] = id; put16(q + 6, size); }
        if (sink) {
            int at = sdk <= 5 ? 0x120 : sdk == 21 ? 0x128 : 0x130;
            put32(q + at, count);
            for (int j = 0; j < 6; j++) {
                int ch = (j + n) % 8;
                if (sdk == 4) q[at + 4 + j] = ch;
                else put16(q + at + 4 + 2 * j, ch);
            }
        }
        if (i == 5 && !(n % 23)) memset(q, 0, size); // incomplete startup and late malformed tail
        q += size;
    }
    return q - commands;
}
static span_t generate_span(void *s, void *buffer, size_t len) {
    return (span_t){buffer,generate(s,buffer,len)};
}
static int mode(void *s) { assert(s == SYS); return 1; }
static void *cbuf(void *s) { return commands; }
static size_t capacity(void *s) { return sizeof commands; }
static void limit(void *proc, uint32_t v) { assert(((uintptr_t)proc & 15) == 0); assert(v == UINT32_MAX); }
static void setup(void *proc, const void *data, size_t len) { assert(!locked && data == commands && len <= sizeof commands); }
static void process(void *proc) { processed++; }
static void take_lock(void *p) { assert(p == SYS + 0x2d8 && !locked); locked = 1; }
static void unlock(void *p) { assert(p == SYS + 0x2d8 && locked); locked = 0; }
static void render(void *obj, void *state) {
    if (written & 1) assert(CALL(5,h_ar_ImplExec)(impl) == 0);
    else assert(CALL(6,h_ars_Exec)(SYS) == 0);
}
// The implementation overload locates the system by its prologue's ADD.
__attribute__((naked)) static Result impl_exec(void *object) {
    __asm__("add x8, x0, #0x50\nmov x0, #43\nret");
}
// Only inspected by the lock detector. Update runs the branch at the top.
__attribute__((naked)) static Result update(void *s, void *o, size_t n, void *p, size_t len, const void *in, size_t bytes) {
    __asm__("b 1f\nmov x8, x0\nadd x9, x8, #0x2d8\nmov x0, x9\nbl _take_lock\n1: mov x0, x2\nret");
}
static Result manual_exec(void *s) { assert(manual); return 42; }
static size_t backend(const uint8_t *p) { assert(p[P_DEVICE] == 1 && p[P_MODE] == 1); return SDK_BYTES; }
static Result plain(void **h, const uint8_t *p, void *storage, size_t n) {
    if (!storage || n < backend(p) || fail_open) return RES_FAIL;
    assert(!((uintptr_t)storage & 4095));
    h[0] = storage; h[1] = SYS;
    return 0;
}
static Result open_event(void **h, void *ev, const uint8_t *p, void *storage, size_t n) {
    bound = ev;
    assert((ev == event) == manual);
    return nested ? CALL(2,h_ar_Open0)(h,p,storage,n) : plain(h,p,storage,n);
}
static void close_sdk(void *obj, void *state) { assert(obj && state == SYS); }
static void destroy(void *ev) { assert(ev); }
static unsigned read_handle(void *ev) { assert(ev == bound); return 33; }
static void attach(void *ev, unsigned handle, int managed, int clear) {
    assert(ev == event && handle == 34 && clear == 1 && managed);
    ++attaches;
}
static void *allocate(void *mgr) { assert(mgr); return mgr; }
void *guest_sym(const char *name) {
    void *functions[] = {backend, open_event, plain, close_sdk, allocate, impl_exec, manual ? (void *)manual_exec : NULL, update};
    for (int i = 0; i < 8; i++) if (!strcmp(name,ref[i]->name)) return functions[i];
    if (strstr(name, "ExecuteAudioRendererRendering")) return render;
    if (strstr(name, "DestroySystemEvent")) return destroy;
    if (strstr(name, "GetReadableHandle")) return read_handle;
    if (strstr(name, "AttachReadableHandle")) return attach;
    if (strstr(name, "GenerateCommandENS")) return sdk >= 20 ? (void *)generate_span : NULL;
    if (strstr(name, "GenerateCommandEP")) return generate;
    if (strstr(name, "GetExecutionMode") || strstr(name, "GetRenderingDevice")) return mode;
    if (strstr(name, "GetCommandBufferWorkBufferSize")) return capacity;
    if (strstr(name, "GetCommandBufferWorkBuffer")) return cbuf;
    if (strstr(name, "SetProcessTimeMax")) return limit;
    if (strstr(name, "5Setup")) return setup;
    if (strstr(name, "7Process")) return process;
    if (strstr(name, "MutexType4Lock")) return take_lock;
    if (strstr(name, "MutexType6Unlock")) return unlock;
    return NULL;
}


static uint64_t test_devices(void) {
    uint8_t names[512], expected[512];
    uint8_t ev[12][128];
    signals = serial = 0;
    memset(expected,0,sizeof expected);
    strcpy((char *)expected,"AudioBuiltInSpeakerOutput");
    for (int i = 0; i < ROUNDS; i++) {
        memset(names,0,sizeof names);
        assert(!CALL(8,h_ad_List)(NULL,1));
        assert(!CALL(10,h_ad_List12)((char *)names,-i));
        assert(CALL(8,h_ad_List)((char *)names,2)==1);
        assert(!memcmp(names,expected,sizeof names));
        CALL(9,h_ad_Active)((char *)names);
        CALL(11,h_ad_Active12)((char *)names);
        assert(!memcmp(names,expected,sizeof names));
        assert(CALL(12,h_ad_Channels)() == dm_audio_route());
        assert(CALL(24,h_ad_Channels7)() == dm_audio_route());
        float v = (i - 43) / 128.f;
        CALL(13,h_ad_SetVol)(NULL,v);
        assert(CALL(14,h_ad_GetVol)(NULL) == v);
        CALL(15,h_ad_SetAutoTune)(i);
        assert(CALL(16,h_ad_AutoTune)() == (i & 1));
        assert(!CALL(17,h_ad_Notify)(ev[0]));
        assert(CALL(18,h_ad_Notify21)(ev[1]) == 0x499);
        CALL(23,h_ad_Notify7)(ev[1]);
        if (rust) dm_audio_device_changed(); else ref_output();
        CALL(19,h_ad_NotifyRelease21)(ev[0]);
        assert(CALL(20,h_ad_NotifyIn)(ev[2]) == (i ? 0x499 : 0));
        assert(CALL(21,h_ad_NotifyIn21)(NULL) == RES_FAIL);
        for (int j = 3; j < 12; j++)
            assert(CALL(21,h_ad_NotifyIn21)(ev[j]) == (j == 11 ? RES_FAIL : 0));
        assert(CALL(21,h_ad_NotifyIn21)(ev[3]) == 0x499);
        if (rust) dm_audio_input_device_changed(); else ref_input();
        for (int j = 3; j < 12; j++) CALL(22,h_ad_NotifyInRelease21)(ev[j]);
    }
    return signals;
}

static void run(void) {
    uint32_t p[16] = {48000, 240, 4, 1, 8, 1, 0, 0, 0, 2, 4, 0, 0, 0x38564552};
    const uint8_t *param = (void *)p;
    size_t bytes = CALL(0,h_ar_WorkSize)(param);
    assert(bytes == ref_size(param,p[13]) && bytes < SDK_BYTES);
    assert(!CALL(4,h_up_Allocate)(NULL) && CALL(4,h_up_Allocate)(event) == event);
    starts = joins = clears = attaches = processed = written = 0;
    void *h[2];
    assert(CALL(2,h_ar_Open0)(h,param,work,bytes - 4096) == RES_FAIL);
    fail_open = 1;
    assert(CALL(1,h_ar_Open)(h,event,param,work,bytes) == RES_FAIL);
    fail_open = 0;
    assert(!owned && !starts);
    for (int i = 0; i < ROUNDS; i++) {
        nested = i & 1;
        manual = i % 3 == 0;
        p[11] = p[12] = manual;
        size_t n = manual || i % 5 == 2 ? SDK_BYTES : bytes;
        int has_event = !!(i % 4);
        int b = clears, a = attaches;
        assert(!(has_event ? CALL(1,h_ar_Open)(h,event,param,work,n) : CALL(2,h_ar_Open0)(h,param,work,n)));
        assert(h[0] == (n == SDK_BYTES ? work : owned));
        assert(attaches == a + (!manual && has_event));
        assert(CALL(7,h_ars_Update)(SYS,NULL,91,NULL,0,NULL,0) == 91);
        assert(clears == b);
        assert(!CALL(7,h_ars_Update)(SYS,NULL,0,NULL,0,NULL,0));
        assert(clears == b + (!manual && has_event));
        if (manual) {
            assert(CALL(6,h_ars_Exec)(SYS) == 42);
            assert(CALL(5,h_ar_ImplExec)(impl) == 43);
        }
        CALL(3,h_ar_Close)(h[0],h[1]);
        assert(!owned && starts == joins);
    }
    manual = p[11] = p[12] = 0;
    put32(SYS + 0x48,1); put32(SYS + 0x4c,1);
    putptr(SYS + 0xf8,commands);
    put32(SYS + 0x100,sizeof commands);
    running = 1;
    void (*pause_audio)(int) = rust ? dm_audren_pause : ref_pause;
    pause_audio(1);
    assert(!CALL(2,h_ar_Open0)(h,param,work,SDK_BYTES));
    usleep(2000);
    assert(!written);
    pause_audio(0);
    for (int i = 0; i < 5000 && written < ROUNDS; i++) usleep(1000);
    assert(written == ROUNDS);
    if (rust) dm_audren_stop_all(); else ref_stop();
    CALL(3,h_ar_Close)(h[0],h[1]);
    assert(starts == joins && processed == ROUNDS);
    if (rust) assert(nonsilent > 150);
    running = 0;
    if (rust) dm_audren_teardown_post(); else ref_teardown();
    assert(CALL(14,h_ad_GetVol)(NULL) == 1.f && !CALL(16,h_ad_AutoTune)());
}
int compare(int layout) {
    sdk = layout;
    for (int i = 0; i < 25; i++) {
        const hle_force_ent *r = &feo_audren_services[i];
        assert(!strcmp(ref[i]->name,r->name) && !strcmp(ref[i]->why,r->why) && r->fn && !r->to);
    }
    for (unsigned i = 0; i < 4096; i++) {
        uint32_t param[11];
        for (int j = 0; j < 11; j++) param[j] = (i * 239 + j * 877) % 0x10001;
        if (!(i % 47)) param[i % 11] = UINT32_MAX;
        param[8] = 0xffffff00 | (i & 1);
        uint32_t rev = 0x30564552 + ((i % 17) << 24);
        assert(ref_size((void *)param,rev) == dm_audren_work_size((void *)param,rev));
    }
    uint64_t expected = test_devices();
    run();
    rust = 1;
    assert(test_devices() == expected);
    run();
    return 0;
}
