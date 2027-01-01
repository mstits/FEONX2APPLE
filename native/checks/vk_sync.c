// Each run compares the pinned and installed synchronization entry points
// with the same controlled completion timeline and a synthetic monotonic clock.
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "types.inc"

enum { FENCES = 9, QUERIES = 19, STEPS = 64 };
typedef struct {
    VkResult status[48];
    uint64_t original[FENCES], reset[FENCES], after[FENCES];
    uint64_t values[QUERIES], tickets[QUERIES];
    uint64_t clock, steps[STEPS], done;
    uint32_t timers, waits, reads, parking, parked, park_checks;
    uint32_t logs, pool_count;
    int pool_type;
    char messages[3][192];
    uint8_t data[1024], direct[32];
} Trace;
static Trace trace;
static unsigned seed, scenario;
static void *logged_pool;

static struct VkQueue_T { void *loader; } g_queue;
static pthread_mutex_t g_qmu = PTHREAD_MUTEX_INITIALIZER, g_done_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_done_cv = PTHREAD_COND_INITIALIZER;
static _Atomic uint64_t g_done;
static uint64_t g_ev_val;
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }

void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    if (!strcmp(fmt, "[dm] [vk] query pool %p: type %d, %u queries")) {
        logged_pool = va_arg(args, void *);
        trace.pool_type = va_arg(args, int);
        trace.pool_count = va_arg(args, unsigned);
    } else {
        assert(trace.logs < 3);
        vsnprintf(trace.messages[trace.logs++], sizeof trace.messages[0], fmt, args);
    }
    va_end(args);
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define VLOG(...) LOG("[vk] " __VA_ARGS__)

static void unlocked(pthread_mutex_t *m) {
    assert(pthread_mutex_trylock(m) == 0);
    assert(pthread_mutex_unlock(m) == 0);
}
int dm_teardown_is_parking(void) {
    assert(pthread_mutex_trylock(&g_done_mu) == EBUSY);
    trace.park_checks++;
    return trace.parking;
}
void dm_teardown_check_current_thread(void) {
    unlocked(&g_done_mu);
    trace.parked++;
}
uint64_t now_ns(void) {
    trace.reads++;
    return trace.clock;
}

// In the threaded pass a producer publishes the value and completion under
// the actual pthread lock. Request the next ticket only once a waiter is
// about to release the mutex, which makes wakeup ordering deterministic.
enum { PUBLICATIONS = 256 };
static pthread_cond_t request_cv = PTHREAD_COND_INITIALIZER;
static int threaded;
static uint64_t requested_ticket;
static _Atomic uint64_t published;
static void *producer(void *arg) {
    (void)arg;
    for (unsigned i = 1; i <= PUBLICATIONS; i++) {
        pthread_mutex_lock(&g_done_mu);
        while (requested_ticket < i) pthread_cond_wait(&request_cv, &g_done_mu);
        atomic_store(&published, UINT64_C(0x1234567800000000) | i);
        atomic_store(&g_done, i);
        pthread_cond_broadcast(&g_done_cv);
        pthread_mutex_unlock(&g_done_mu);
    }
    return NULL;
}

static int request_completion(const struct timespec *ts) {
    requested_ticket = g_ev_val;
    pthread_cond_signal(&request_cv);
    const struct timespec limit = {5, 0};
    int rc = pthread_cond_timedwait_relative_np(&g_done_cv, &g_done_mu, ts ? ts : &limit);
    assert(rc == 0 || (ts && rc == ETIMEDOUT));
    if (rc == ETIMEDOUT) trace.clock += (uint64_t)ts->tv_nsec;
    return rc;
}

// The callbacks hold the real completion mutex. Drive spurious wakeups,
// deadline expiry, teardown and eventually published tickets without sleeps.
static int tick(pthread_cond_t *cv, pthread_mutex_t *mu, const struct timespec *ts) {
    assert(cv == &g_done_cv && mu == &g_done_mu);
    assert(pthread_mutex_trylock(mu) == EBUSY);
    assert(ts->tv_sec == 0 && ts->tv_nsec > 0 && ts->tv_nsec <= 100000000);
    if (threaded) return request_completion(ts);
    assert(trace.timers < STEPS);
    trace.steps[trace.timers++] = ts->tv_nsec;
    trace.clock += (uint64_t)ts->tv_nsec;
    if (scenario == 3) atomic_store(&g_done, 100);
    if (scenario == 4) atomic_fetch_add(&g_done, 1);
    if (scenario == 5 || scenario == 7) trace.clock += 1900000000;
    if (scenario == 6 || (scenario == 3 && trace.timers == 4)) trace.parking = 1;
    return trace.timers % 2 ? ETIMEDOUT : 0;
}
static int signal_completion(pthread_cond_t *cv, pthread_mutex_t *mu) {
    assert(cv == &g_done_cv && mu == &g_done_mu);
    assert(pthread_mutex_trylock(mu) == EBUSY);
    unlocked(&g_qmu);
    if (threaded) return request_completion(NULL);
    assert(++trace.waits < STEPS);
    if (seed % 9 == 0) trace.parking = 1;
    else if (trace.waits % 3 != 1) atomic_store(&g_done, 1000);
    return 0;
}

#define pthread_cond_timedwait_relative_np tick
#define pthread_cond_wait signal_completion
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VKB VK
#define h_vkQueueWaitIdle ref_vkQueueWaitIdle
#define write_query_result ref_write_query_result
#define wait_done ref_wait_done
#define dm_vk_drain ref_dm_vk_drain
#include "reference.inc"
#undef dm_vk_drain
#undef wait_done
#undef write_query_result
#undef h_vkQueueWaitIdle
#undef VKB
#undef VK

// These callers already run on a host stack. Exercise the generated
// registration address and assembly argument forwarding on that path.
__asm__(".text\n.p2align 2\n.globl _dm_bigstack_enter\n_dm_bigstack_enter:\n    br x16\n");
typedef struct { const char *name; void *fn; } hle_ent;
#define DM_REGISTER(section, type, name, ...) static const type name = __VA_ARGS__
#include "installed.inc"
#undef pthread_cond_timedwait_relative_np
#undef pthread_cond_wait

#define CALL(name, ...) (reference ? ref_##name : (PFN_##name)e_##name.fn)(__VA_ARGS__)
#define SAVE(name, ...) trace.status[slot++] = CALL(name, __VA_ARGS__)

static void run(int reference) {
    memset(&trace, 0, sizeof trace);
    memset(trace.data, 0xa5, sizeof trace.data);
    memset(trace.direct, 0xab, sizeof trace.direct);
    logged_pool = NULL;
    unsigned slot = 0;
    scenario = seed % 8;
    trace.clock = seed & 16 ? UINT64_MAX - 1000 : seed * 7187;
    trace.parking = scenario == 0;
    atomic_store(&g_done, seed % 5);
    g_ev_val = (seed / 3) % 13;
    SAVE(vkQueueWaitIdle, &g_queue);
    atomic_store(&g_done, seed % 3);
    SAVE(vkDeviceWaitIdle, NULL);
    (reference ? ref_dm_vk_drain : dm_vk_drain)();

    VkFence fences[FENCES] = {0};
    unsigned count = (seed / 8) % (FENCES + 1);
    atomic_store(&g_done, (seed / 7) % 6);
    trace.parking = scenario == 0;
    for (unsigned i = 0; i < count; i++) {
        VkFenceCreateInfo info = {.flags = i + seed};
        SAVE(vkCreateFence, NULL, &info, NULL, &fences[i]);
        trace.original[i] = atomic_load(&fences[i]->val);
        SAVE(vkGetFenceStatus, NULL, fences[i]);
    }
    SAVE(vkResetFences, NULL, seed % (count + 1), fences);
    for (unsigned i = 0; i < count; i++) {
        trace.reset[i] = atomic_load(&fences[i]->val);
        uint64_t ticket = (seed + 3 * i) % 11;
        if (scenario == 3 || scenario == 4) ticket += 4;
        else if (scenario == 5 || scenario == 7 || i % 3 == 1) ticket = FENCE_NONE;
        atomic_store(&fences[i]->val, ticket);
        SAVE(vkGetFenceStatus, NULL, fences[i]);
    }
    const uint64_t deadlines[] = {0, 0, 1, UINT64_MAX, 1300000001, 10000000003, UINT64_MAX, 5000000001};
    uint32_t all = (seed / 5) % 3;
    SAVE(vkWaitForFences, NULL, count, fences, all, deadlines[scenario]);
    unlocked(&g_done_mu);
    for (unsigned i = 0; i < count; i++) {
        trace.after[i] = atomic_load(&fences[i]->val);
        SAVE(vkGetFenceStatus, NULL, fences[i]);
        CALL(vkDestroyFence, NULL, fences[i], NULL);
    }
    CALL(vkDestroyFence, NULL, NULL, NULL);

    VkSemaphore a, b;
    SAVE(vkCreateSemaphore, NULL, NULL, NULL, &a);
    SAVE(vkCreateSemaphore, NULL, NULL, NULL, &b);
    assert(a && b && a != b && !a->unused && !b->unused);
    CALL(vkDestroySemaphore, NULL, a, NULL);
    CALL(vkDestroySemaphore, NULL, b, NULL);
    CALL(vkDestroySemaphore, NULL, NULL, NULL);

    trace.parking = seed % 11 == 0;
    atomic_store(&g_done, seed % 7);
    VkQueryPoolCreateInfo info = {.queryCount = seed % (QUERIES + 1), .queryType = (VkQueryType)((seed / 3) % 4)};
    VkQueryPool pool;
    SAVE(vkCreateQueryPool, NULL, &info, NULL, &pool);
    assert(pool == logged_pool && pool->n == info.queryCount && pool->type == info.queryType);
    assert(pool->val && pool->ticket && pool->val != pool->ticket);
    for (uint32_t i = 0; i < umax(1, pool->n); i++) {
        trace.values[i] = atomic_load(&pool->val[i]);
        trace.tickets[i] = atomic_load(&pool->ticket[i]);
        uint64_t value = ((uint64_t)(seed + i) << 32) | ((seed * 73 + i) * 2654435761u);
        atomic_store(&pool->val[i], value);
        if ((i + seed) % 4 != 0) atomic_store(&pool->ticket[i], (seed + i * 3) % 16);
    }
    const uint64_t strides[] = {0, 1, 4, 8, 12, 16, 23, 32};
    const size_t sizes[] = {0, 3, 4, 7, 8, 15, 16, 23, 32, 55, 128, 512};
    uint32_t first = seed % 31 == 0 ? UINT32_MAX : (seed / 7) % 10;
    uint32_t requested = seed % 17 == 0 ? UINT32_MAX : (seed / 5) % 23;
    VkQueryResultFlags flags = (seed / 13) % 32;
    SAVE(vkGetQueryPoolResults, NULL, pool, first, requested, sizes[(seed / 11) % 12],
         trace.data + 1 + seed % 8, strides[(seed / 19) % 8], flags);
    (reference ? ref_write_query_result : write_query_result)(
        trace.direct + seed % 8, UINT64_C(0x89abcdef01234567) ^ seed, (seed / 3) & 1, flags);
    CALL(vkDestroyQueryPool, NULL, pool, NULL);
    CALL(vkDestroyQueryPool, NULL, NULL, NULL);
    assert(slot <= sizeof trace.status / sizeof trace.status[0]);
    trace.done = atomic_load(&g_done);
    unlocked(&g_qmu);
    unlocked(&g_done_mu);
}

static void threaded_run(int reference) {
    threaded = 1;
    memset(&trace, 0, sizeof trace);
    requested_ticket = 0;
    atomic_store(&g_done, 0);
    pthread_t worker;
    assert(pthread_create(&worker, NULL, producer, NULL) == 0);
    for (unsigned i = 1; i <= PUBLICATIONS; i++) {
        g_ev_val = i;
        struct VkFence_T fence = {.val = i};
        VkFence handle = &fence;
        _Atomic uint64_t ticket = i;
        struct VkQueryPool_T pool = {.type = VK_QUERY_TYPE_TIMESTAMP, .n = 1, .val = &published, .ticket = &ticket};
        VkQueryResultFlags flags = VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT;
        uint64_t data[2] = {0};
        switch (i % 4) {
            case 0: assert(CALL(vkQueueWaitIdle, &g_queue) == VK_SUCCESS); break;
            case 1: assert(CALL(vkDeviceWaitIdle, NULL) == VK_SUCCESS); break;
            case 2: assert(CALL(vkWaitForFences, NULL, 1, &handle, i & 4, UINT64_C(5000000000)) == VK_SUCCESS); break;
            case 3: flags |= VK_QUERY_RESULT_WAIT_BIT; break;
        }
        assert(CALL(vkGetQueryPoolResults, NULL, &pool, 0, 1, sizeof data, data, sizeof data, flags) == VK_SUCCESS);
        assert(data[0] == (UINT64_C(0x1234567800000000) | i) && data[1] == 1);
        assert(CALL(vkGetFenceStatus, NULL, handle) == VK_SUCCESS);
    }
    assert(pthread_join(worker, NULL) == 0);
}

int main(void) {
    unsigned warnings = 0, parked = 0, timed = 0, waits = 0;
    for (seed = 0; seed < 1024; seed++) {
        Trace expected;
        run(1);
        memcpy(&expected, &trace, sizeof expected);
        run(0);
        const unsigned char *a = (void *)&expected, *b = (void *)&trace;
        for (size_t i = 0; i < sizeof trace; i++) {
            if (a[i] != b[i]) {
                fprintf(stderr, "sync round %u byte %zu expected %02x got %02x\n", seed, i, a[i], b[i]);
                return 1;
            }
        }
        warnings += strstr(trace.messages[0], "fence wait over 5 s") != NULL;
        parked += trace.parked;
        timed += trace.timers;
        waits += trace.waits;
    }
    assert(warnings && parked && timed && waits);
    threaded_run(1);
    threaded_run(0);
    printf("Vulkan sync: 1024 rounds and 256 threaded publications, %u timed waits, %u completion waits, %u parks, %u warnings\n",
           timed, waits, parked, warnings);
}
