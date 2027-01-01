// SPDX-License-Identifier: MIT
// Synthetic queue and display callbacks. Both implementations use the real
// reference-count release primitive from hle_nvn.c and real pthread locks.
#include <assert.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include "nvn_protos.h"
#include "nvn_queue.h"
#include "helpers.inc"

_Static_assert(sizeof(win_t) == 208 && offsetof(win_t, pending_acq) == 200, "window ABI");
_Static_assert(sizeof(acq_wait_t) == 48 && offsetof(acq_wait_t, done) == 40, "wait ABI");

typedef struct {
    win_t window;
    sync_t sync;
    acq_wait_t pending, fence;
    uint64_t wait_ns;
    int index;
} snapshot;
typedef struct {
    snapshot frames[16];
    uint64_t events[256][2];
    unsigned frame_count, event_count;
} record;

static win_t window;
static sync_t object;
static record actual, expected;
static uint64_t clock_ns;
static _Atomic uint64_t g_pq_wait_ns;
static unsigned trial;
static int parking, native_wait, concurrent, notified;
static pthread_cond_t starting = PTHREAD_COND_INITIALIZER;

enum {
    RETIRE, SET_ACQUIRE, SET_FENCE, RUN, PERIOD, REGISTER, PACE, NATIVE,
    WAIT_PREVIOUS, WAIT_NEXT, PARK, READ_CLOCK, READ_FENCE
};

// Queue operations must happen after dropping the acquire mutex. Violating
// the lock order here would deadlock a concurrent queue-side sync release.
static void event(unsigned kind, uint64_t arg) {
    assert(!pthread_mutex_trylock(&acq_mu));
    assert(!pthread_mutex_unlock(&acq_mu));
    assert(actual.event_count < 256);
    actual.events[actual.event_count][0] = kind;
    actual.events[actual.event_count++][1] = arg;
}

static void snapshot_frame(int index) {
    assert(actual.frame_count < 16 && !native_wait);
    snapshot *s = &actual.frames[actual.frame_count++];
    s->index = index;
    s->wait_ns = atomic_load(&g_pq_wait_ns);
    memcpy(&s->window, &window, sizeof(window));
    memcpy(&s->sync, &object, sizeof(object));
    // Only allocation addresses vary. Compare pointer relationships and
    // all fields of both owning references, including refcounts.
    if (window.pending_acq) {
        memcpy(&s->pending, window.pending_acq, sizeof(s->pending));
        s->window.pending_acq = (void *)(uintptr_t)1;
    }
    if (object.fenced == 4) {
        void *fence = (void *)(uintptr_t)object.fence;
        memcpy(&s->fence, fence, sizeof(s->fence));
        s->sync.fence = fence == window.pending_acq ? 1 : 2;
    }
}

void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vfprintf(stderr, fmt, ap);
    va_end(ap);
}
#define die(...) do { dm_log("[dm] FATAL " __VA_ARGS__); abort(); } while (0)

void nvn_queue_present_release(uint64_t ticket) {
    assert(ticket);
    event(RETIRE, ticket);
}
static void drop_sync(sync_t *s) {
    if (s->fenced == 4) acq_wait_unref((acq_wait_t *)(uintptr_t)s->fence);
    s->fenced = 0;
    s->fence = 0;
}
void nvn_sync_set_acq(sync_t *s, uint64_t handle) {
    acq_wait_t *w = (acq_wait_t *)(uintptr_t)handle;
    assert(w == window.pending_acq && w->refs == 2 && w->win == &window);
    event(SET_ACQUIRE, w->avail);
    drop_sync(s);
    s->fenced = 4;
    s->fence = handle;
}
void nvn_sync_set_acq_fence(sync_t *s, uint64_t fence) {
    event(SET_FENCE, fence);
    drop_sync(s);
    s->fenced = 2;
    s->fence = fence;
}
uint64_t mtl_last_fence(void) {
    event(READ_FENCE, 0);
    return UINT64_MAX - trial;
}

static int acq_wait_run(acq_wait_t *aw, uint64_t timeout, int *waited) {
    assert(timeout == UINT64_MAX && !*waited && !window.pending_acq);
    event(RUN, aw->avail);
    if (!aw->done) {
        if (aw->ticket) nvn_queue_present_release(aw->ticket);
        if (aw->next) nvn_queue_present_release(aw->next);
        aw->ticket = aw->next = 0;
        aw->win = NULL;
        aw->done = 2;
        aw->paced = *waited = 1;
    }
    return 1;
}

int dm_detclock_enabled(void) { return (trial >> 3) & 1; }
static uint64_t present_period(const win_t *w) {
    event(PERIOD, w->pace);
    return w->pace;
}
static uint64_t rt_period_ns(const win_t *w, uint64_t period) {
    return period + w->presents;
}
static void rt_acquire(uint64_t period) { event(REGISTER, period); }
void dm_thread_native_wait(int entering) {
    assert(entering != native_wait);
    native_wait = entering;
    event(NATIVE, entering);
}
static int acq_pace_do(win_t *w, uint64_t at, uint64_t timeout, uint64_t deadline, int *waited) {
    assert(native_wait && w == &window && timeout == UINT64_MAX && deadline == UINT64_MAX && !*waited);
    event(PACE, at);
    *waited = 1;
    return 1;
}
int nvn_queue_present_gpu_wait_timeout(uint64_t ticket, uint64_t timeout, int texture) {
    assert(native_wait && ticket && timeout == UINT64_MAX);
    event(texture ? WAIT_PREVIOUS : WAIT_NEXT, ticket);
    return 1;
}
uint64_t now_ns(void) {
    clock_ns += trial + 71;
    event(READ_CLOCK, clock_ns);
    return clock_ns;
}

int dm_teardown_is_parking(void) {
    if (concurrent && !notified) {
        notified = 1;
        assert(!pthread_cond_signal(&starting));
    }
    return parking;
}
void dm_teardown_check_current_thread(void) {
    assert(parking);
    event(PARK, 0);
}

// The worker starts the transition only after finalization has observed a
// wait in progress. It takes acq_mu while the finalizer sleeps on acq_cv.
static void *finish_wait(void *arg) {
    acq_wait_t *w = arg;
    assert(!pthread_mutex_lock(&acq_mu));
    while (!notified) assert(!pthread_cond_wait(&starting, &acq_mu));
    assert(w->done == 1);
    w->done = 0;
    assert(!pthread_cond_broadcast(&acq_cv));
    assert(!pthread_mutex_unlock(&acq_mu));
    return NULL;
}

void *feo_nvn_acquire_mu(void) { return &acq_mu; }
void *feo_nvn_acquire_cv(void) { return &acq_cv; }
_Atomic uint64_t *feo_nvn_acquire_wait_ns(void) { return &g_pq_wait_ns; }
void feo_nvn_acquire_unref(acq_wait_t *aw) { acq_wait_unref(aw); }
void feo_nvn_acquire_rt(const win_t *w) { rt_acquire(rt_period_ns(w, present_period(w))); }
void feo_nvn_acquire_pace(win_t *w, uint64_t at) {
    int waited = 0;
    acq_pace_do(w, at, UINT64_MAX, UINT64_MAX, &waited);
}
int feo_nvn_sync_acquire(acq_wait_t *aw, uint64_t timeout, int *waited) {
    int result = acq_wait_run(aw, timeout, waited);
    acq_wait_unref(aw);
    return result;
}

#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), #name); \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"

static void replenish(int step) {
    uint64_t base = ((uint64_t)trial + 1) << 40 | (uint64_t)step << 16;
    for (int i = 0; i < 4; ++i) {
        window.avail[i] = base | (unsigned)i;
        if (!window.ticket[i] && ((trial + i + step) % 3 || step == 9)) {
            window.ticket[i] = base | (unsigned)(i + 1);
        }
        if (!window.next_ticket[i] && ((trial + i + step) % 5 || step == 9)) {
            window.next_ticket[i] = base | (unsigned)(i + 5);
        }
    }
    window.last_pres = step % 4 + 1;
}

static void run(int port) {
    NVNT_nvnWindowAcquireTexture acquire = port ? h_nvnWindowAcquireTexture : ref_nvnWindowAcquireTexture;
    NVNT_nvnWindowFinalize finalize = port ? h_nvnWindowFinalize : ref_nvnWindowFinalize;
    NVNT_nvnQueueAcquireTexture queue = port ? h_nvnQueueAcquireTexture : ref_nvnQueueAcquireTexture;
    memset(&actual, 0, sizeof(actual));
    memset(&window, 0, sizeof(window));
    memset(&object, 0, sizeof(object));
    object.magic = MAGIC('S','Y','N','C');
    clock_ns = UINT64_MAX - trial;
    atomic_store(&g_pq_wait_ns, trial);
    parking = concurrent = notified = native_wait = 0;
    window.ntex = trial % 37 ? 1 + (int)(trial % 4) : 0;
    window.pace = 12000000 + trial;
    window.presents = trial;
    for (int k = 0; k < 4; ++k) window.lru[k] = (uint8_t)((k + trial) % 4);
    NVNwindow *w = (NVNwindow *)&window;
    NVNsync *sync = (NVNsync *)&object;
    for (int step = 0; step < 9; ++step) {
        int idx = -1;
        window.nactive = (int)((step + trial) % 7) - 1;
        window.offscreen = step == 0 || step == 6;
        replenish(step);
        if (step == 3 || (step == 8 && trial % 7 == 0)) {
            assert(queue(NULL, w, &idx) == 0);
        } else {
            NVNsync *out = step == 4 || (step == 0 && trial & 1) ? NULL : sync;
            assert(acquire(w, out, &idx) == NVN_WINDOW_ACQUIRE_TEXTURE_RESULT_SUCCESS);
        }
        snapshot_frame(idx);
    }

    replenish(9);
    acq_wait_t *aw = window.pending_acq;
    pthread_t worker;
    if (aw && trial % 11 == 0) {
        // Parking interrupts an in-progress wait. The window must still own
        // its pending reference and every receipt on return.
        parking = aw->done = 1;
        finalize(w);
        assert(window.pending_acq == aw);
        snapshot_frame(-1);
        parking = aw->done = 0;
    }
    if (aw && trial % 16 == 1) {
        concurrent = aw->done = 1;
        assert(!pthread_create(&worker, NULL, finish_wait, aw));
    } else if (aw && trial % 9 == 1) {
        aw->done = 2;
        aw->win = NULL;
    }
    finalize(w);
    if (concurrent) assert(!pthread_join(worker, NULL));
    assert(!window.pending_acq && !window.last_pres);
    snapshot_frame(-2);
    finalize(w);
    drop_sync(&object);
    snapshot_frame(-3);
}

int main(void) {
    for (trial = 0; trial < 512; ++trial) {
        run(0);
        memcpy(&expected, &actual, sizeof(actual));
        run(1);
        if (memcmp(&actual, &expected, sizeof(expected))) {
            fprintf(stderr, "acquire mismatch in round %u\n", trial);
            return 1;
        }
    }
    puts("NVN window and queue acquisition matched 512 synthetic sessions, deferred waits and finalization");
}
