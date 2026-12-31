// SPDX-License-Identifier: MIT
// Synthetic register frames and pthreads only. No guest executable is loaded.
#include "dm.h"
#include <assert.h>
#include <mach/mach.h>
#include <pthread/qos.h>
#include <signal.h>
#include <stdatomic.h>
#include <sys/ucontext.h>
#include <time.h>

_Static_assert(sizeof(pthread_attr_t) == 64 && sizeof(pthread_cond_t) == 48, "pthread ABI");
_Static_assert(sizeof(pthread_mutex_t) == 64 && PTHREAD_CREATE_DETACHED == 2, "mutex ABI");
_Static_assert(offsetof(ucontext_t, uc_mcontext) == 48 && sizeof(struct sigaction) == 16, "signal ABI");
_Static_assert(offsetof(struct __darwin_mcontext64, __ss.__pc) == 272, "pc");
_Static_assert(offsetof(struct __darwin_mcontext64, __ns.__v) == 288, "q0");
_Static_assert(offsetof(struct __darwin_mcontext64, __ns.__fpsr) == 800, "fpsr");
_Static_assert(SIGUSR2 == 31 && (SA_SIGINFO | SA_RESTART | SA_ONSTACK) == 0x43, "signal values");
_Static_assert(ARM_THREAD_STATE64 == 6 && ARM_THREAD_STATE64_COUNT == 68, "Mach registers");
_Static_assert(THREAD_BASIC_INFO == 3 && THREAD_BASIC_INFO_COUNT == 10, "Mach accounting");
_Static_assert(ETIMEDOUT == 60 && CLOCK_REALTIME == 0, "time ABI");

int svc_thread(int, uint64_t *);
uint32_t svc_thread_main_init(void);
void thr_svc_enter(uint64_t *, uint64_t);
void thr_svc_leave(void);
void dm_thread_native_wait(int);
void dm_thread_service_request(void);
void dm_thread_service_connect(void);
void dm_thread_register_host(int);
void dm_thread_exit_host(void);
void dm_threads_park_all(void);
int dm_qos_map_on(void);
uint32_t dm_guest_work_qos(unsigned *);

struct dm_flags g_flag;
pthread_key_t g_key18;
uint64_t g_t0_ns;
__thread _Atomic int dm_host_work;
__thread uint64_t dm_clock_reads, dm_clock_ticks[4];
static __thread int guest;
static __thread uint32_t handle;
static uint64_t test_now_ns, test_sleep_ns;
static unsigned test_nanosleeps;
static _Atomic unsigned loans_started, loans_ended;
pthread_override_t fixture_override_start(pthread_t thread, qos_class_t qos, int relative) {
    pthread_override_t loan = pthread_override_qos_class_start_np(thread, qos, relative);
    if (loan)
        ++loans_started;
    return loan;
}
int fixture_override_end(pthread_override_t loan) {
    ++loans_ended;
    return pthread_override_qos_class_end_np(loan);
}
uint64_t now_ns(void) { return test_now_ns ? test_now_ns : clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW); }
int fixture_sleep(const struct timespec *ts, struct timespec *rem) {
    if (!test_now_ns)
        return nanosleep(ts, rem);
    uint64_t delta = ts->tv_sec * UINT64_C(1000000000) + ts->tv_nsec;
    test_now_ns += delta;
    test_sleep_ns += delta;
    ++test_nanosleeps;
    return 0;
}
int dm_detclock_enabled(void) { return 0; }
int mtl_sw_mode(const char *name, int dflt) { return dflt; }
int mtl_sw_on(int mode) { return mode == 1; }
void guest_thread_init(void) {}
void guest_thread_set_handle(uint32_t h) { handle = h; }
void guest_gate_stack(int own) { assert(own == 1); }
uint64_t guest_gate_top_self(void) { return 0; }
void crash_thread_init(void) {}
void dm_gl_thread_teardown_unlock(void) {}
void dm_gfx_wake_teardown(void) {}
void dm_guest_clock_wake_teardown(void) {}
void dm_web_wake_teardown(void) {}
void dm_net_wake_teardown(void) {}
void dm_oe_wake_teardown(void) {}
module_t *module_of(const void *p) {
    static module_t image;
    return guest ? &image : NULL;
}

// Thread census, name lookup and delta reporting before the first worker starts.
extern int thr_list(pthread_t *, int);
extern void thr_counts(int *, int *, int *);
extern int thr_limit_used(void);
extern int thr_name_of(pthread_t, char *, size_t);
extern uint32_t thr_cur_handle(void);
extern int thr_find_by_name(const char *, pthread_t *);
extern void dm_yield_top(char *, size_t);
extern void dm_thread_cpu(char *, size_t, double);
extern void dm_spin_wait(uint64_t, uint64_t);

static void thread_diag_tests(void) {
    int handles = 0, live = 0, objects = 0;
    thr_counts(&handles, &live, &objects);
    assert(handles == 1 && live == 1 && objects == 1 && thr_limit_used() == 1);
    assert(thr_cur_handle() == 0x1001);
    pthread_t workers[2] = {0};
    assert(thr_list(NULL, -1) == 0 && thr_list(NULL, 0) == 0);
    assert(thr_list(workers, 2) == 1 && workers[0] == pthread_self() && !workers[1]);
    assert(!thr_find_by_name("missing", &workers[1]) && !workers[1]);
    assert(thr_find_by_name("main thread", &workers[1]) && workers[1] == workers[0]);
    char out[260], want[260];
    dm_thread_cpu(out, sizeof out, 1.0);
    assert(!strcmp(out, "by guest priority ≤44 0 / 45–59 0 / ≥60 0 ms/s; top: none"));
    for (size_t cap = 0; cap < 256; cap++) {
        memset(out, 0x5a, sizeof out);
        memset(want, 0x5a, sizeof want);
        assert(!thr_name_of(NULL, out, cap) && !memcmp(out, want, sizeof out));
        assert(thr_name_of(pthread_self(), out, cap));
        snprintf(want, cap, "0x1001 main thread");
        assert(!memcmp(out, want, sizeof out));
        uint64_t regs[128] = {0};
        assert(svc_thread(0x10, regs) == 1);
        uint64_t site = cap * UINT64_C(0x9e3779b97f4a7c15);
        dm_spin_wait(0, site);
        dm_yield_top(out, cap);
        snprintf(want, cap,
                 "0x1001 'main thread' 0 times (back-off sleeps 0; spin passes 1, last at ?+%#llx)",
                 (unsigned long long)site);
        assert(!memcmp(out, want, sizeof out));
        dm_yield_top(out, sizeof out);
        assert(!strcmp(out, "none"));
    }
}
// The fixture advances the synthetic clock by the duration of nanosleep.
// Every test starts with a non-yield SVC to close the previous run.
extern void dm_guest_sleep_ns(int64_t);
extern void dm_guest_cond_wait_ns(pthread_cond_t *, pthread_mutex_t *, int64_t);
extern void dm_spin_wait(uint64_t, uint64_t);
extern void dm_main_yield_stats(uint64_t *, uint64_t *);

static void break_yield_run(void) {
    uint64_t regs[32] = {0};
    assert(svc_thread(0x10, regs) == 1);
}

static void thread_yield_tests(void) {
    uint64_t n0, ns0, n, ns;
    dm_main_yield_stats(&n0, &ns0);
    const unsigned initial_calls = test_nanosleeps;
    const uint64_t initial_time = test_sleep_ns;
    test_now_ns = 1000000000;
    dm_guest_sleep_ns(-1);
    dm_guest_sleep_ns(0);
    assert(test_nanosleeps == initial_calls);
    pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
    pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
    assert(!pthread_mutex_lock(&mutex));
    dm_guest_cond_wait_ns(&cv, &mutex, 0);
    assert(!pthread_mutex_unlock(&mutex));
    assert(!pthread_cond_destroy(&cv));
    assert(!pthread_mutex_destroy(&mutex));

    for (unsigned i = 0; i < 256; ++i) {
        uint64_t regs[32] = {0};
        uint64_t before = test_sleep_ns;
        uint64_t small = i & 1 ? 99999 - i : 1 + i;
        unsigned calls = test_nanosleeps;
        dm_guest_sleep_ns((int64_t)small);
        assert(test_nanosleeps == calls + 1 && test_sleep_ns - before == small);
        uint64_t large = 100000 + (UINT64_C(16777619) * i % 3000000000);
        before = test_sleep_ns;
        dm_guest_sleep_ns((int64_t)large);
        uint64_t slept = test_sleep_ns - before;
        assert(slept <= large && large - slept <= 20000);

        // A clock read alone does not imply a poll while work progresses.
        // A changing live tick in a callee-saved register does.
        before = test_sleep_ns;
        break_yield_run();
        regs[0] = -(uint64_t)(i % 3);
        for (unsigned j = 0; j < 6; ++j) {
            regs[19 + i % 10] = 0x8000 + i * 7 + j;
            ++dm_clock_reads;
            assert(svc_thread(0x0b, regs) == 1 && test_sleep_ns == before);
        }
        break_yield_run();
        for (unsigned j = 0; j < 6; ++j) {
            uint64_t tick = 0x100000 + i * 11 + j;
            dm_clock_ticks[++dm_clock_reads & 3] = tick;
            regs[19 + i % 10] = tick;
            assert(svc_thread(0x0b, regs) == 1);
            assert(test_sleep_ns - before == j * 10000);
        }

        // A pure clock loop needs 16 matching polls after its first
        // observation. A new site, x29 or a long gap restarts the count.
        before = test_sleep_ns;
        for (unsigned j = 0; j < 17; ++j) {
            uint64_t tick = 0x200000 + i * 19 + j;
            dm_clock_ticks[++dm_clock_reads & 3] = tick;
            regs[19 + i % 10] = tick;
            dm_clock_poll(0x400 + i, regs);
            assert(test_sleep_ns - before == (j == 16 ? 10000 : 0));
            test_now_ns += i + 1;
        }
        before = test_sleep_ns;
        ++regs[29];
        dm_clock_poll(0x400 + i, regs);
        test_now_ns += 10001;
        dm_clock_poll(0x400 + i, regs);
        assert(test_sleep_ns == before);

        // Exactly 2 ms at the maximum allowed 20 us gap. The zero-timeout
        // wait must return TimedOut even when it slept after the poll.
        uint32_t word = i + 17;
        break_yield_run();
        for (unsigned j = 0; j <= 100; ++j) {
            regs[0] = (uint64_t)&word;
            regs[1] = 2;
            regs[2] = word;
            regs[3] = 0;
            regs[30] = i + 8;
            assert(svc_thread(0x34, regs) == 1 && regs[0] == 0xea01);
            assert(test_sleep_ns - before == (j == 100 ? 250000 : 0));
            test_now_ns += 20000;
        }
        before = test_sleep_ns;
        regs[0] = (uint64_t)&word;
        ++regs[30];
        assert(svc_thread(0x34, regs) == 1 && regs[0] == 0xea01);
        assert(test_sleep_ns == before);

        break_yield_run();
        for (unsigned j = 0; j <= 100; ++j) {
            dm_spin_wait(0, 4 * i);
            assert(test_sleep_ns - before == (j == 100 ? 250000 : 0));
            test_now_ns += 20000;
        }
        ++test_now_ns;
        dm_spin_wait(0, 4 * i);
        assert(test_sleep_ns - before == 250000);
    }
    dm_main_yield_stats(&n, &ns);
    assert(n - n0 == 256 * 12 && ns - ns0 >= 256 * 50000);

    // Repeated frame periods should trigger predicted sleeps. Change the
    // period twice to exercise early and late predictions on the same loop.
    unsigned predictions = 0;
    uint64_t end = test_now_ns + 2000000000;
    for (unsigned i = 0; i < 256; ++i) {
        uint64_t period = i >= 64 && i < 160 ? 33366666 : 16683333;
        test_now_ns = end + 3000000;
        break_yield_run();
        uint64_t regs[32] = {[19] = 0x11112222};
        ++dm_clock_reads;
        assert(svc_thread(0x0b, regs) == 1);
        uint64_t before = test_sleep_ns;
        ++dm_clock_reads;
        assert(svc_thread(0x0b, regs) == 1);
        if (test_sleep_ns - before > 250000)
            ++predictions;
        end += period;
        if (test_now_ns < end) {
            test_now_ns = end;
            ++dm_clock_reads;
            assert(svc_thread(0x0b, regs) == 1);
        }
        end = test_now_ns;
    }
    assert(predictions >= 220);
    dm_main_yield_stats(&n, &ns);
    printf("yield %llu %llu %u %llu %u\n", (unsigned long long)(n - n0), (unsigned long long)(ns - ns0),
           test_nanosleeps - initial_calls, (unsigned long long)(test_sleep_ns - initial_time),
           predictions);
    test_now_ns = 0;
}

enum { BAD_HANDLE = 0xe401, BAD_STATE = 0xfa01, TIMEOUT = 0xea01, CANCEL = 0xec01 };
static const uint32_t current = 0xffff8000, waiters = 0x40000000;
static uint64_t call(int svc, uint64_t a, uint64_t b, uint64_t c, uint64_t d) {
    uint64_t r[32] = {a, b, c, d};
    assert(svc_thread(svc, r) == 1);
    return r[0];
}
static void close_h(uint32_t h) { assert(!call(0x16, h, 0, 0, 0)); }
static int poll_h(uint32_t h) { return (int)call(0x18, 0, (uintptr_t)&h, 1, 0); }

struct event {
    uint32_t read, write;
    int mode;
};
static uint32_t create_event(struct event *e, int mode, int interprocess) {
    assert(interprocess);
    e->read = hle_new_event(&e->write);
    e->mode = mode;
    return 0;
}
static uint32_t write_handle(const struct event *e) { return e->write; }
static void destroy_event(struct event *e) {
    close_h(e->write);
    close_h(e->read);
}
void *guest_sym(const char *s) {
    if (strstr(s, "CreateSystemEvent"))
        return create_event;
    if (strstr(s, "DestroySystemEvent"))
        return destroy_event;
    if (strstr(s, "GetWritableHandleOfSystemEvent"))
        return write_handle;
    abort();
}

static void test_events(unsigned i) {
    uint64_t r[32] = {0};
    assert(svc_thread(0x45, r) && !r[0]);
    uint32_t w = r[1], h = r[2], copy = hle_dup_readable_handle(h);
    assert(copy && copy != h && !hle_dup_readable_handle(w));
    assert(!hle_signal_event_handle(h));
    assert(call(0x11, h, 0, 0, 0) == BAD_HANDLE);
    assert(call(0x17, w, 0, 0, 0) == BAD_HANDLE);
    assert(call(0x17, h, 0, 0, 0) == BAD_STATE);
    assert(poll_h(w) == BAD_HANDLE && poll_h(current) == BAD_HANDLE);
    uint32_t n = i % 64 + 1, ids[64];
    uint32_t index = (i * 17 + 7) % n;
    for (unsigned j = 0; j < n; j++)
        ids[j] = j == index ? copy : handle;
    assert(!call(0x19, current, 0, 0, 0));
    assert(poll_h(copy) == TIMEOUT);
    assert(hle_signal_event_handle(w));
    ids[n - 1] = w;
    assert(call(0x18, 0, (uintptr_t)ids, n, 0) == BAD_HANDLE);
    ids[n - 1] = index == n - 1 ? copy : handle;
    r[1] = (uintptr_t)ids;
    r[2] = n;
    r[3] = -1;
    assert(svc_thread(0x18, r) && !r[0] && r[1] == index);
    assert(!call(0x12, (i & 1) ? w : h, 0, 0, 0));
    assert(call(0x18, 0, (uintptr_t)ids, n, -1) == CANCEL);
    assert(call(0x18, 0, 0, 65 + i, 0) == 0xee01);
    assert(call(0x18, 0, 0, -1, 0) == 0xee01);
    assert(call(0x18, 0, 0, 0, 0) == TIMEOUT);
    close_h(h);
    assert(!call(0x11, w, 0, 0, 0) && !poll_h(copy));
    close_h(copy);
    close_h(w);
    struct event e = {0};
    hle_bind_system_event(&e, i & 1);
    uint64_t old = hle_system_event_binding(&e);
    hle_bind_system_event(&e, !(i & 1));
    assert(old && e.mode == (i & 1) && hle_signal_system_event_binding(old));
    assert(!poll_h(e.read));
    hle_clear_system_event(&e);
    assert(poll_h(e.read) == TIMEOUT);
    assert(hle_signal_bound_system_event(&e));
    hle_destroy_system_event(&e);
    assert(!hle_system_event_binding(&e) && !hle_signal_bound_system_event(&e));
    hle_signal_system_event(&e);
    assert(!e.mode && !poll_h(e.read) && hle_system_event_binding(&e) != old);
    assert(!call(0x17, e.read, 0, 0, 0) && !hle_signal_system_event_binding(old));
    assert(poll_h(e.read) == TIMEOUT);
    hle_destroy_system_event(&e);
    hle_readonly_shmem ro = {&n, sizeof n};
    hle_transfer_memory input = {(uintptr_t)&n, i * 4096, i & 7}, out = {0};
    uint32_t a = hle_new_readonly_shmem(&ro), b = hle_new_transfer_memory(input);
    assert(a && b && hle_get_readonly_shmem(a) == &ro && !hle_get_readonly_shmem(b));
    assert(!hle_get_transfer_memory(a, &out) && hle_get_transfer_memory(b, &out));
    assert(out.address == input.address && out.size == input.size &&
           out.owner_perm == input.owner_perm);
    close_h(a);
    close_h(b);
    assert(!hle_get_readonly_shmem(a) && !hle_get_transfer_memory(b, &out));
}

static void test_words(unsigned i) {
    uint64_t word = UINT64_C(0x3141592600000000) | (uint32_t)(i * 0x9e3779b9);
    uintptr_t address = (uintptr_t)&word;
    assert(call(0x34, address, 3, word, 0) == TIMEOUT);
    assert(call(0x34, address, 3, (uint32_t)word, 0) == BAD_STATE);
    assert(call(0x34, address, 2, word, 0) == TIMEOUT);
    uint32_t before = word;
    assert(call(0x34, address, 1, before + 1, 0) == TIMEOUT && (uint32_t)word == before - 1);
    assert(call(0x35, address, 2, before, 0) == BAD_STATE);
    assert(!call(0x35, address, 1 + i % 2, before - 1, i % 3) && (uint32_t)word == before);
    uint32_t lock = (0x3000 + i) | waiters, key = 0;
    assert(call(0x1a, lock & ~waiters, (uintptr_t)&lock, handle, 0) == BAD_HANDLE);
    assert(!call(0x1a, handle, (uintptr_t)&lock, handle, 0));
    assert(call(0x1c, (uintptr_t)&lock, (uintptr_t)&key, handle, 0) == TIMEOUT);
    assert(!lock && key == 1 && !call(0x1d, (uintptr_t)&key, 0, 0, 0) && !key);
    uint64_t mask = 1ull << (i % 3), r[32] = {0, 0, current};
    assert(!call(0x0f, current, -3, mask, 0));
    assert(svc_thread(0x0e, r) && !r[0] && r[1] == i % 3 && r[2] == mask);
    assert(call(0x10, 0, 0, 0, 0) == i % 3 && !call(0x0f, current, -2, mask, 0));
    assert(!call(0x10, 0, 0, 0, 0));
    assert(call(0x32, current, 1, 0, 0) == 0xf401);
    assert(call(0x32, current, 2, 0, 0) == 0xf001);
    assert(call(0x33, 0, current, 0, 0) == 0xf401);
}

struct work {
    unsigned kind, round;
    uint32_t ids[2], write, lock, key, owner;
    uint64_t word;
    _Atomic unsigned ready, done;
};
typedef struct {
    uint64_t r[29], fp, lr, sp, pc;
    uint32_t state, pad;
    __uint128_t v[32];
    uint32_t fpcr, fpsr;
    uint64_t tpidr;
} context_t;
_Static_assert(sizeof(context_t) == 0x320, "guest ThreadContext");
static _Atomic unsigned progress;
static uint64_t queue_word;
static void finish(void) {
    call(0x0a, 0, 0, 0, 0);
    abort();
}
void dm_thread_enter(uint64_t entry, uint64_t arg, uint64_t sp) {
    struct work *w = (void *)arg;
    assert(entry == w->round + 1 && sp == 0x70000000 && handle == thr_cur_handle());
    uint64_t r[100];
    for (unsigned i = 0; i < 100; i++)
        r[i] = (uint64_t)w->round * 1024 + i;
    assert(!pthread_setspecific(g_key18, (void *)(uintptr_t)(0xcafe + w->round)));
    if (w->kind == 8) {
        atomic_store(&w->ready, 1);
        while (!dm_teardown_is_parking())
            sched_yield();
        dm_teardown_check_current_thread();
        abort();
    }
    if (w->kind == 5) {
        guest = 1;
        atomic_store(&w->ready, 1);
        while (!atomic_load(&w->done))
            atomic_fetch_add(&progress, 1);
        guest = 0;
        finish();
    }
    if (w->kind == 6) {
        dm_thread_service_request();
        atomic_store(&w->done, 1);
        finish();
    }
    thr_svc_enter(r, 0x45678 + w->round);
    atomic_store(&w->ready, 1);
    switch (w->kind) {
    case 0:
    case 1: {
        uint64_t sync[32] = {0, (uintptr_t)w->ids, 2, -1};
        assert(svc_thread(0x18, sync));
        if (!w->kind)
            assert(!sync[0] && sync[1] == 1);
        else
            assert(sync[0] == CANCEL && !sync[1]);
        break;
    }
    case 2:
        w->lock = handle;
        assert(!call(0x1c, (uintptr_t)&w->lock, (uintptr_t)&w->key, handle, -1));
        assert(w->lock == handle);
        assert(!call(0x1b, (uintptr_t)&w->lock, 0, 0, 0));
        break;
    case 3:
        assert(!call(0x34, (uintptr_t)&w->word, 3, w->word, -1));
        break;
    case 4:
        assert(!call(0x1a, w->owner, (uintptr_t)&w->lock, handle, 0));
        assert(w->lock == handle);
        assert(!call(0x1b, (uintptr_t)&w->lock, 0, 0, 0));
        break;
    case 7:
        assert(!call(0x34, (uintptr_t)&queue_word, 3, queue_word, -1));
        break;
    default:
        abort();
    }
    thr_svc_leave();
    atomic_store(&w->done, 1);
    finish();
}
static uint32_t spawn(struct work *w) {
    uint64_t r[32] = {0, w->round + 1, (uintptr_t)w, 0x7000000f, 32 - w->round % 16, 0};
    if (w->kind == 5)
        r[5] = 1;
    assert(svc_thread(0x08, r) && !r[0]);
    return r[1];
}
static void test_worker(unsigned i, unsigned kind) {
    struct work w = {
        .round = i, .kind = kind, .owner = handle, .word = UINT64_C(0x1234567800000000) + i};
    w.ids[0] = handle;
    w.ids[1] = hle_new_event(&w.write);
    w.lock = waiters | handle;
    uint32_t h = spawn(&w);
    assert(call(0x32, h, 1, 0, 0) == BAD_STATE);
    assert(!call(0x0d, h, 16 + i % 24, 0, 0));
    uint64_t r[32] = {0, h};
    assert(svc_thread(0x0c, r) && !r[0] && r[1] == 16 + i % 24);
    r[1] = h;
    assert(svc_thread(0x25, r) && !r[0] && r[1] > 0x51);
    assert(!call(0x09, h, 0, 0, 0));
    if (kind < 5) {
        assert(atomic_load(&w.ready) == 1 && !atomic_load(&w.done));
        assert(!call(0x32, h, 1, 0, 0));
        assert(call(0x32, h, 1, 0, 0) == BAD_STATE);
        context_t ctx = {0};
        assert(!call(0x33, (uintptr_t)&ctx, h, 0, 0));
        assert(ctx.pc == 0x45678 + i && ctx.r[18] == 0xcafe + i);
        assert(ctx.sp == 1024 * i + 99 && ctx.fp == 1024 * i + 29 && ctx.lr == 1024 * i + 30);
        assert(ctx.fpcr == 1024 * i + 98 && ctx.fpsr == 1024 * i + 97 && ctx.state == 1024 * i + 96);
        assert((uint64_t)ctx.v[31] == 1024 * i + 94 && !ctx.tpidr && !ctx.pad);
        assert(!call(0x32, h, 0, 0, 0));
        assert(call(0x33, (uintptr_t)&ctx, h, 0, 0) == BAD_STATE);
        if (kind == 0) {
            uint32_t old = w.ids[1];
            close_h(old);
            uint32_t fresh = hle_new_event(NULL);
            assert(fresh == old && poll_h(fresh) == TIMEOUT);
            assert(!call(0x11, w.write, 0, 0, 0) && poll_h(fresh) == TIMEOUT);
        } else if (kind == 1) {
            assert(!call(0x19, h, 0, 0, 0));
        } else if (kind == 2) {
            assert(!w.lock && w.key == 1);
            w.lock = handle;
            assert(!call(0x1d, (uintptr_t)&w.key, 1, 0, 0));
            assert(!w.key && w.lock == (handle | waiters));
            assert(!call(0x1b, (uintptr_t)&w.lock, 0, 0, 0));
        } else if (kind == 3) {
            uint32_t value = w.word;
            assert(!call(0x35, (uintptr_t)&w.word, 2, value, 0));
            assert((uint32_t)w.word == value - 2);
        } else {
            assert(!call(0x1b, (uintptr_t)&w.lock, 0, 0, 0));
        }
        assert(atomic_load(&w.done));
    } else if (kind == 5) {
        while (!atomic_load(&w.ready))
            sched_yield();
        for (unsigned j = 0; j < 8; j++) {
            assert(!call(0x32, h, 1, 0, 0));
            unsigned start = atomic_load(&progress);
            context_t ctx = {0};
            assert(!call(0x33, (uintptr_t)&ctx, h, 0, 0));
            assert(ctx.pc && ctx.sp && ctx.r[18] == 0xcafe + i);
            assert(start == atomic_load(&progress));
            assert(!call(0x32, h, 0, 0, 0));
        }
        atomic_store(&w.done, 1);
    }
    assert(!call(0x18, 0, (uintptr_t)&h, 1, 1000000000));
    assert(atomic_load(&w.done) && call(0x32, h, 1, 0, 0) == BAD_STATE);
    close_h(w.write);
    close_h(w.ids[1]);
    close_h(h);
}
// StartThread on the pinned core returns after its higher-priority peer
// blocks. That gives a deterministic registration order without sleeps.
static void test_queue(unsigned round) {
    struct work workers[12] = {0};
    uint32_t handles[12], priority[12];
    unsigned n = round % 16 == 0 ? 12 : 3;
    queue_word = 0x11000000 + round;
    for (unsigned i = 0; i < n; i++) {
        workers[i].round = round + i;
        workers[i].kind = 7;
        priority[i] = 20 + ((round >> (i % 6)) & 3);
        handles[i] = spawn(&workers[i]);
        assert(!call(0x0d, handles[i], priority[i], 0, 0));
        assert(!call(0x09, handles[i], 0, 0, 0));
        assert(atomic_load(&workers[i].ready) && !atomic_load(&workers[i].done));
    }
    if (n > 8) {
        // Force both the deferred wake queue and immediate overflow path.
        assert(!call(0x35, (uintptr_t)&queue_word, 2, queue_word, 0));
        assert(queue_word == 0x11000000 + round - 2);
    } else {
        for (unsigned j = 0; j < n; j++) {
            unsigned first = 0;
            for (unsigned k = 1; k < n; k++)
                if (priority[k] < priority[first])
                    first = k;
            uint64_t before = queue_word;
            assert(!call(0x35, (uintptr_t)&queue_word, 2, before, 1));
            assert(queue_word == before - (j + 1 == n));
            assert(atomic_load(&workers[first].done));
            priority[first] = UINT32_MAX;
            for (unsigned k = 0; k < n; k++)
                assert(atomic_load(&workers[k].done) == (priority[k] == UINT32_MAX));
        }
    }
    for (unsigned i = 0; i < n; i++) {
        assert(atomic_load(&workers[i].done) && !poll_h(handles[i]));
        close_h(handles[i]);
    }
}
static void *host_test(void *arg) {
    assert(!dm_teardown_is_guest_thread());
    dm_thread_register_host(46);
    assert(handle == thr_cur_handle() && thr_limit_used() == 1);
    dm_thread_native_wait(1);
    dm_thread_native_wait(1);
    dm_thread_native_wait(0);
    dm_thread_native_wait(0);
    dm_thread_exit_host();
    abort();
}
static void *park_test(void *arg) {
    assert(!dm_teardown_is_guest_thread());
    dm_threads_park_all();
    return NULL;
}
static void *main_test(void *arg) {
    assert(svc_thread_main_init() == 0x1001 && handle == 0x1001);
    assert(dm_qos_map_on() == atoi(getenv("DM_QOS_MAP")));
    thread_diag_tests();
    thread_yield_tests();
    for (unsigned i = 0; i < 256; i++) {
        test_events(i);
        test_words(i);
        test_worker(i, i % 7);
        test_queue(i);
        if (!(i % 8)) {
            struct work w = {0};
            uint32_t h = spawn(&w);
            close_h(h);
            while (thr_limit_used() > 1)
                usleep(100);
        }
    }
    dm_thread_service_connect();
    unsigned count = 1;
    assert(!dm_guest_work_qos(&count) && !count);
    pthread_t helper;
    assert(!pthread_create(&helper, NULL, host_test, NULL) && !pthread_join(helper, NULL));
    int handles, live, objs;
    thr_counts(&handles, &live, &objs);
    assert(handles == 1 && live == 1 && objs == 1);
    printf("threads 256, diagnostic capacities 256, events 256, words 256, priority queues 256, QoS "
           "map %d\n",
           dm_qos_map_on());
    static struct work parked;
    parked.ids[0] = handle;
    parked.ids[1] = hle_new_event(&parked.write);
    assert(!call(0x09, spawn(&parked), 0, 0, 0));
    assert(atomic_load(&parked.ready));
    atomic_store_explicit((_Atomic int *)arg, 1, memory_order_release);
    call(0x18, 0, 0, 0, -1);
    abort();
}
// Interrupt StartThread while the lower-priority caller waits for its
// same-core peer. Both threads need the scheduler lock to exit cleanly.
static void *blocked_starter(void *arg) {
    struct work *w = arg;
    assert(svc_thread_main_init() == 0x1001);
    assert(!call(0x09, spawn(w), 0, 0, 0));
    assert(dm_teardown_is_parking());
    dm_teardown_check_current_thread();
    abort();
}
static void park_during_handoff(void) {
    for (unsigned i = 0; i < 256; i++) {
        struct work w = {.round = i, .kind = 8};
        pthread_t th;
        assert(!pthread_create(&th, NULL, blocked_starter, &w));
        while (!atomic_load(&w.ready))
            usleep(50);
        if (i % 4)
            usleep((i * 317) % 600);
        dm_threads_park_all();
        assert(!pthread_join(th, NULL));
        int handles, live, objects;
        thr_counts(&handles, &live, &objects);
        assert(!handles && !live && !objects && !dm_teardown_is_parking());
        dm_thread_sig_teardown();
    }
    puts("256 shutdowns during handoff");
}
static void *lock_owner(void *arg) {
    struct work *w = arg;
    w->owner = svc_thread_main_init();
    assert(!call(0x0d, w->owner, 60 + w->round % 4, 0, 0));
    w->lock = waiters | w->owner;
    // StartThread waits until the higher priority worker blocks in ArbitrateLock.
    assert(!call(0x09, spawn(w), 0, 0, 0));
    atomic_store(&w->done, 1);
    call(0x18, 0, 0, 0, -1);
    abort();
}
static void park_during_override(void) {
    for (unsigned i = 0; i < 256; ++i) {
        struct work w = {.round = i, .kind = 4};
        pthread_t th;
        assert(!pthread_create(&th, NULL, lock_owner, &w));
        while (!atomic_load(&w.done))
            usleep(50);
        assert(loans_started == i + 1 && loans_ended == i);
        dm_threads_park_all();
        assert(!pthread_join(th, NULL));
        assert(loans_started == loans_ended);
        dm_thread_sig_teardown();
    }
    puts("256 shutdowns during QoS override");
}
int main(int argc, char **argv) {
    alarm(30);
    assert(!pthread_key_create(&g_key18, NULL));
    if (argc == 2) {
        if (!strcmp(argv[1], "override"))
            park_during_override();
        else {
            assert(!strcmp(argv[1], "handoff"));
            park_during_handoff();
        }
        assert(!pthread_key_delete(g_key18));
        return 0;
    }
    _Atomic int running = 0;
    pthread_t main, helper;
    assert(!pthread_create(&main, NULL, main_test, &running));
    while (!atomic_load_explicit(&running, memory_order_acquire))
        usleep(500);
    assert(!pthread_create(&helper, NULL, park_test, NULL));
    assert(!pthread_join(helper, NULL) && !pthread_join(main, NULL));
    int handles, live, objs;
    thr_counts(&handles, &live, &objs);
    assert(!handles && !live && !objs && !dm_teardown_is_parking());
    dm_thread_sig_teardown();
    assert(!pthread_key_delete(g_key18));
    puts("thread teardown clean");
}
