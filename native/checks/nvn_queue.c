// SPDX-License-Identifier: MIT
// Compare opaque handle bytes, outputs, logs and host calls. Memory, device
// and queue services are synthetic. No GPU or guest executable is required.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdatomic.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_queue.h"

_Static_assert(sizeof(ev_builder_t) == 16 && sizeof(ev_t) == 32, "events");
_Static_assert(sizeof(queue_builder_t) == 56 && sizeof(queue_t) == 40, "queues");
_Static_assert(sizeof(win_builder_t) == 64 && sizeof(win_t) == 208, "windows");
_Static_assert(offsetof(dev_t_, origin) == 8 && offsetof(pool_t, mem) == 8, "resources");
_Static_assert(offsetof(tex_t, d.width) == 20 && offsetof(win_t, nactive) == 184, "textures");
_Static_assert(sizeof(NVNqueueErrorInfo) == 1 && sizeof(NVNrectangle) == 16, "outputs");
_Static_assert(offsetof(module_t, base) == 24 && NVN_WINDOW_ORIGIN_MODE_LOWER_LEFT == 0, "ABI");

// Use the same addresses for both runs, including pointer arguments in logs.
// Preserve sentinels around and within every opaque guest allocation.
#define HANDLE(type, name) _Alignas(8) type name; uint64_t name##_guard
static struct {
    uint64_t guard;
    HANDLE(NVNeventBuilder, eb);
    HANDLE(NVNevent, event);
    HANDLE(NVNqueueBuilder, qb);
    HANDLE(NVNqueue, queue);
    HANDLE(NVNwindowBuilder, wb);
    HANDLE(NVNwindow, window);
    HANDLE(NVNqueueErrorInfo, info);
    HANDLE(NVNrectangle, crop);
    dev_t_ device;
    tex_t tex[4];
    pool_t pool;
    uint32_t words[128];
} guest;

static uint8_t trace[131072];
static size_t cursor, limit;
static unsigned trial;
static int compare;
static void record(const void *p, size_t n, const char *what) {
    assert(n <= sizeof(trace) - cursor);
    if (!compare) {
        memcpy(trace + cursor, p, n);
    } else if (cursor + n > limit || memcmp(trace + cursor, p, n)) {
        size_t i = 0;
        while (i < n && trace[cursor + i] == ((const uint8_t *)p)[i]) ++i;
        fprintf(stderr, "trial %u: %s differs at byte %zu\n", trial, what, i);
        abort();
    }
    cursor += n;
}
#define SAVE(x) do { __auto_type result = (x); record(&result, sizeof result, #x); } while (0)
#define BYTES(x) record(&(x), sizeof(x), #x)

static int g_log, g_display_mode, waiting, offscreen, have_module;
static uint64_t serial;
static pthread_mutex_t g_sub_mu = PTHREAD_MUTEX_INITIALIZER;
void dm_log(const char *fmt, ...) {
    char text[256];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(text, sizeof text, fmt, ap);
    va_end(ap);
    assert(n > 0 && (size_t)n < sizeof text);
    record(text, (size_t)n + 1, "dm_log");
}
module_t *module_of(const void *pc) {
    assert(pc);
    if (!have_module) return NULL;
    static module_t module = {.name = "fixture"};
    module.base = (uint8_t *)((uintptr_t)pc - 0x1234);
    return &module;
}
int dm_native_window_offscreen(const void *native) {
    SAVE(native);
    return native == &offscreen;
}
static void present_cfg(const win_t *w) { SAVE(w); }
static int present_itv(const win_t *w) { SAVE(w); return (int)(trial % 5) + 1; }
static int fstep_hz(void) { return (trial & 1) ? 120 : 60; }

static void vpool_taken(const pool_t *pool) { SAVE(pool); }
void nvn_event_publish(volatile uint32_t *word, unsigned mode, uint32_t value) {
    SAVE(word);
    SAVE(mode);
    SAVE(value);
    _Atomic uint32_t *p = (_Atomic uint32_t *)word;
    if (mode == 1) atomic_fetch_add_explicit(p, value, memory_order_release);
    else atomic_store_explicit(p, value, memory_order_release);
}
uint64_t nvn_new_serial(void) { return ++serial; }
void dm_thread_native_wait(int entering) {
    assert(waiting != entering);
    waiting = entering;
    SAVE(entering);
}
void nvn_queue_finish(queue_t *queue) {
    assert(waiting);
    SAVE(queue);
}
void nvn_queue_forget(queue_t *queue) {
    assert(!waiting && pthread_mutex_trylock(&g_sub_mu) == 0);
    pthread_mutex_unlock(&g_sub_mu);
    SAVE(queue);
    SAVE(queue->magic);
}
void mtl_queue_forget(uint64_t id) {
    assert(pthread_mutex_trylock(&g_sub_mu) == EBUSY);
    assert(((queue_t *)&guest.queue)->magic == MAGIC('Q','U','E','U'));
    SAVE(id);
}

#define NVN(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define NVN_NOPROTO NVN
#include "reference.inc"
#undef NVN
#undef NVN_NOPROTO

int feo_nvn_logging(void) { return g_log; }
void *feo_nvn_submit_mutex(void) { return &g_sub_mu; }
void feo_nvn_vpool_taken(const void *p) { vpool_taken(p); }
int feo_nvn_queue_window_interval(const win_t *w) { return window_interval(w); }
_Atomic uint64_t *feo_nvn_queue_interval_changes(void) { return &g_itv_changes; }

#define NVN_NOPROTO(name, ret, ...) extern ret h_##name(__VA_ARGS__);
#define NVN(name, ret, ...) NVN_NOPROTO(name, ret, __VA_ARGS__) \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), #name);
#include "abi.inc"
#undef NVN
#undef NVN_NOPROTO
#define NVN_NOPROTO NVN
#define NVN(name, ret, ...) ret (*name)(__VA_ARGS__);
typedef struct {
#include "abi.inc"
} calls;
#undef NVN
#define NVN(name, ...) ref_##name,
static const calls reference = {
#include "abi.inc"
};
#undef NVN
#define NVN(name, ...) h_##name,
static const calls rust = {
#include "abi.inc"
};
#undef NVN
#undef NVN_NOPROTO

static uint32_t seed;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static void events(const calls *c) {
    NVNeventBuilder *b = &guest.eb;
    NVNevent *e = &guest.event;
    NVNmemoryPool *pool = (NVNmemoryPool *)&guest.pool;
    c->nvnEventBuilderSetDefaults(b);
    BYTES(*b);
    SAVE(c->nvnEventBuilderGetMemoryPool(b));
    SAVE(c->nvnEventBuilderGetMemoryOffset(b));
    SAVE(c->nvnEventInitialize(e, b));
    BYTES(*e);
    c->nvnEventBuilderSetStorage(b, pool, (trial & 1) ? INT64_MIN : INT64_MAX);
    SAVE(c->nvnEventBuilderGetMemoryOffset(b));
    SAVE(c->nvnEventInitialize(e, b));
    BYTES(*e);
    // Cover negative and positive byte offsets within one allocation.
    guest.pool.mem = (uint8_t *)&guest.words[64];
    int64_t off = ((int)(trial % 128) - 64) * 4;
    c->nvnEventBuilderSetStorage(b, pool, off);
    BYTES(*b);
    SAVE(c->nvnEventBuilderGetMemoryPool(b));
    SAVE(c->nvnEventBuilderGetMemoryOffset(b));
    SAVE(c->nvnEventInitialize(e, b));
    BYTES(*e);
    SAVE(c->nvnEventGetMemoryPool(e));
    SAVE(c->nvnEventGetMemoryOffset(e));
    SAVE(c->nvnEventGetValue(e));
    const unsigned modes[] = {0, 1, 1, UINT_MAX};
    for (unsigned i = 0; i < 4; ++i) {
        c->nvnEventSignal(e, modes[i], i == 2 ? UINT_MAX : next());
        SAVE(c->nvnEventGetValue(e));
    }
    c->nvnEventFinalize(e);
    BYTES(*e);
}

#define SIZE(name) do { \
    int size = -1; \
    SAVE(c->nvnQueueBuilderGet##name(b, &size)); \
    SAVE(size); \
} while (0)
static void sizes(const calls *c, NVNqueueBuilder *b) {
    BYTES(*b);
    SIZE(CommandMemorySize);
    SIZE(ComputeMemorySize);
    SIZE(ControlMemorySize);
    SIZE(RayTracingMemorySize);
    SIZE(CommandFlushThreshold);
    SAVE(c->nvnQueueBuilderGetQueueMemorySize(b));
    SAVE(c->nvnQueueBuilderGetMemorySize(b));
}
static void queues(const calls *c, NVNdevice *device) {
    NVNqueueBuilder *b = &guest.qb;
    NVNqueue *q = &guest.queue;
    c->nvnQueueBuilderSetDevice(b, device);
    BYTES(*b);
    c->nvnQueueBuilderSetDefaults(b);
    sizes(c, b);
    c->nvnQueueBuilderSetFlags(b, (int)next());
    c->nvnQueueBuilderSetQueuePriority(b, (int)next());
    c->nvnQueueBuilderSetPrimaryQueue(b, q);
    const size_t values[] = {0, 1, 4095, 4096, 4097, INT_MAX, UINT_MAX, SIZE_MAX, (1ULL << 32) + next()};
    size_t n = values[(trial >> 5) % 9];
    if (trial & 1) c->nvnQueueBuilderSetCommandMemorySize(b, n);
    if (trial & 2) c->nvnQueueBuilderSetComputeMemorySize(b, n);
    if (trial & 4) c->nvnQueueBuilderSetControlMemorySize(b, n);
    if (trial & 8) c->nvnQueueBuilderSetRayTracingMemorySize(b, next());
    if (trial & 16) c->nvnQueueBuilderSetCommandFlushThreshold(b, next());
    c->nvnQueueBuilderSetQueueMemory(b, guest.words, n);
    sizes(c, b);
    c->nvnQueueBuilderSetComputeMemorySize(b, next());
    sizes(c, b);
    SAVE(c->nvnQueueInitialize(q, b));
    BYTES(*q);
    atomic_fetch_xor(&guest.device.origin, 1);
    c->nvnQueueSetDebugLabel(q, "queue");
    SAVE(c->nvnQueueGetError(q, NULL));
    SAVE(c->nvnQueueGetError(q, &guest.info));
    SAVE(c->nvnQueueGetTotalCommandMemoryUsed(q));
    SAVE(c->nvnQueueGetTotalComputeMemoryUsed(q));
    SAVE(c->nvnQueueGetTotalControlMemoryUsed(q));
    SAVE(c->nvnQueueGetTotalRayTracingMemoryUsed(q));
    c->nvnQueueResetMemoryUsageCounts(q);
    c->nvnQueueFlush(q);
    c->nvnQueueFinish(q);
    assert(!waiting);
    BYTES(*q);
    c->nvnQueueFinalize(q);
    assert(pthread_mutex_trylock(&g_sub_mu) == 0);
    pthread_mutex_unlock(&g_sub_mu);
    BYTES(*q);
}

static void windows(const calls *c, NVNdevice *device) {
    NVNwindowBuilder *b = &guest.wb;
    NVNwindow *w = &guest.window;
    NVNtexture *list[4];
    for (int i = 0; i < 4; ++i) {
        guest.tex[i].d.width = next();
        guest.tex[i].d.height = next();
        guest.tex[i].d.format = (int)next();
        list[i] = (NVNtexture *)&guest.tex[i];
    }
    if (trial % 7 == 0) list[0] = NULL;
    const int counts[] = {INT_MIN, -1, 0, 1, 2, 3, 4, 5, INT_MAX};
    int count = counts[trial % 9], active = counts[(trial / 9) % 9];
    int interval = (int)next();
    c->nvnWindowBuilderSetDevice(b, device);
    c->nvnWindowBuilderSetDefaults(b);
    BYTES(*b);
    SAVE(c->nvnWindowBuilderGetPresentInterval(b));
    c->nvnWindowBuilderSetNativeWindow(b, (trial & 1) ? &offscreen : NULL);
    c->nvnWindowBuilderSetPresentInterval(b, interval);
    SAVE(c->nvnWindowBuilderGetPresentInterval(b));
    if (trial & 1) c->nvnWindowBuilderSetNumActiveTextures(b, active);
    SAVE(c->nvnWindowBuilderGetNumActiveTextures(b));
    c->nvnWindowBuilderSetTextures(b, 4, list);
    c->nvnWindowBuilderSetTextures(b, count, count > 0 ? list : NULL);
    if (!(trial & 1)) c->nvnWindowBuilderSetNumActiveTextures(b, active);
    BYTES(*b);
    SAVE(c->nvnWindowBuilderGetNumActiveTextures(b));
    SAVE(c->nvnWindowInitialize(w, b));
    BYTES(*w);
    c->nvnWindowSetDebugLabel(w, NULL);
    SAVE(c->nvnWindowGetNumActiveTextures(w));
    c->nvnWindowSetNumActiveTextures(w, active);
    SAVE(c->nvnWindowGetNumActiveTextures(w));
    c->nvnWindowGetCrop(w, &guest.crop);
    BYTES(guest.crop);
    c->nvnWindowSetPresentInterval(w, interval);
    for (int i = 0; i < 5; ++i) {
        c->nvnWindowSetPresentInterval(w, i);
        SAVE(c->nvnWindowGetPresentInterval(w));
        SAVE(atomic_load(&g_itv_changes));
        int x = (int)next(), y = (int)next();
        int width = i == 2 ? 0 : 1 + (int)(next() % 8192);
        int height = i == 4 ? -1 : 1 + (int)(next() % 8192);
        c->nvnWindowSetCrop(w, x, y, width, height);
        c->nvnWindowSetCrop(w, x, y, width, height);
        c->nvnWindowGetCrop(w, &guest.crop);
        BYTES(guest.crop);
        BYTES(*w);
    }
}

static void exercise(const calls *c) {
    cursor = 0;
    seed = 0x23c771c2 ^ trial;
    memset(&guest, (int)(next() >> 24), sizeof guest);
    guest.pool = (pool_t){0};
    guest.device.origin = trial % 3;
    g_display_mode = (trial & 2) != 0;
    g_log = trial & 4;
    have_module = trial & 8;
    serial = ((uint64_t)trial << 48) + next();
    atomic_store(&g_itv_changes, trial % 11 ? trial % 32 : UINT64_MAX);
    NVNdevice *device = trial % 5 ? (NVNdevice *)&guest.device : NULL;
    events(c);
    queues(c, device);
    windows(c, device);
    BYTES(guest);
}

int main(void) {
    for (trial = 0; trial < 512; ++trial) {
        compare = 0;
        exercise(&reference);
        limit = cursor;
        compare = 1;
        exercise(&rust);
        assert(cursor == limit);
    }
    puts("NVN event, queue and window checks matched 55 handlers across 512 synthetic rounds");
}
