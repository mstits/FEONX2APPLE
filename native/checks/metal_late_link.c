// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <time.h>

enum { PQ = 8, STALL_NS = 100000000, LINK_RESCUE_NS = 500000000, STALL_RED_NS = 2000000000, LINK_DRAIN_LATCH = 256 };
static pthread_mutex_t g_link_mu = PTHREAD_MUTEX_INITIALIZER, g_pq_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_link_cv = PTHREAD_COND_INITIALIZER, g_pq_cv = PTHREAD_COND_INITIALIZER;
static struct Item { double t_in; } g_pq[PQ];
static _Atomic uint64_t g_cur_frame, g_rec_frame, g_seen_frame, g_pres_seen, g_sdw_n, g_sdw_ns, g_sdw_to;
static _Atomic uint64_t g_link_blocked_ns, g_link_drain_ns, g_link_drained;
static _Atomic int g_link_drain_req, g_rescue_mode, g_present_discard, g_covered;
static uint64_t g_pq_in, g_pq_read, g_pq_done, g_link_tick_n, g_link_tick_ns, g_link_waiter;
static uint64_t g_stall_t0, g_stall_n, g_stall_drop, g_link_probe_at, g_link_probe_fail;
static uint64_t g_sdw_silent_seen, g_rescue_n, g_rescue_back_ns, g_rescue_back_at, g_link_dropped;
static int g_link_waiter_end, g_link_owns_layer, g_pq_inflight, g_stall_red, g_stall_logged, g_link_probe_pending;
static int g_dm_present_link, g_link_mode, g_classic, g_sdw_mode, g_sdw_depth, g_sdw_silent, g_present_history;
static double g_link_vperiod;
static unsigned round_id, waits, parked;
static uint64_t clock_ns;
static void record(uint64_t n) { assert(fwrite(&n, sizeof n, 1, stdout) == 1); }
void dm_log(const char *fmt, ...) { va_list p; va_start(p, fmt); vprintf(fmt, p); va_end(p); }
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
uint64_t now_ns(void) { return clock_ns; }
uint64_t dm_focus_in_since(void) { return round_id % 7 ? 0 : 6000000000; }
int dm_teardown_is_parking(void) { return parked; }
int nvn_vsync_hz(void) { return round_id & 4 ? 120 : 60; }
int mtl_link_rate(void) { return g_link_mode == 3 ? 30 : g_link_mode == 2 ? 120 : 60; }
int mtl_link_active(void) { return round_id % 17; }
static int link_screen_slow(int hz) { return round_id % 23 == 1 && hz > 30; }
static int link_watchdog_active(void) { return round_id % 5; }
static uint64_t link_probe_ns(void) { return g_link_mode == 3 ? 134000000 : 67000000; }
static int front_screen_max_fps(void) { return 120; }
static int front_screen_variable_refresh(void) { return 1; }
static int front_window_covered(void) { return round_id % 71 == 2; }
static int period_screen_slow(double p) { return round_id % 19 == 2 && p > 0; }
static double nvn_link_tick_period(int rate, double v, int max, int vr) { (void)max; (void)vr; return v ? v : 1.0/rate; }
static int mtl_fps_target(void) { return 60; }
static int mtl_snap_on(void) { return 0; }
static int link_on(void) { return round_id % 61 == 2; }
static int sw_on(int m) { return m; }
static void present_screen_init(void) {}
static void fg_owe_clear_locked(void) { record(42); }
static void pq_drop_item(struct Item *i) { record(i-g_pq); }
static void nvn_present_history_put(int *h, uint64_t k, int n) { (void)h; record(k); record(n); }
static double CACurrentMediaTime(void) { return clock_ns / 1e9; }

// Simulate the callback that would own the mutex between sleep and wake.
// Record absolute and relative deadlines, including latch state at the wake.
static int advance(pthread_cond_t *cv, pthread_mutex_t *mu, uint64_t delay) {
    assert(++waits < 32);
    assert(mu == (cv == &g_link_cv ? &g_link_mu : &g_pq_mu));
    record(delay); record(g_link_waiter); record(g_link_waiter_end);
    if (waits > 6) g_present_discard = 1;
    unsigned event = (round_id + 5 * waits) % 11;
    int expired = event < 3 && delay != UINT64_MAX;
    clock_ns += expired ? delay : delay > 1000000 ? 1000000 : delay;
    if (!expired) {
        if (event == 3) parked = 1;
        else if (event == 4) g_present_discard = 1;
        else if (cv == &g_link_cv) g_link_tick_n += 1 + event % 3;
        else if (event == 5) g_pq_inflight = 0;
        else if (event == 6) { g_pres_seen++; g_seen_frame++; }
        else { g_pq_done = 15; g_seen_frame = g_pres_seen = 15; }
    }
    return expired ? ETIMEDOUT : 0;
}
static uint64_t ticks_ns(const struct timespec *ts) { return (uint64_t)ts->tv_sec * 1000000000 + ts->tv_nsec; }
static void fake_time(struct timespec *ts) { *ts = (struct timespec){clock_ns / 1000000000, clock_ns % 1000000000}; }
#define clock_gettime(clock, ts) fake_time(ts)
#define pthread_cond_timedwait(cv, mu, ts) advance(cv, mu, ticks_ns(ts) - clock_ns)
#define pthread_cond_timedwait_relative_np(cv, mu, ts) advance(cv, mu, ticks_ns(ts))
#define pthread_cond_wait(cv, mu) advance(cv, mu, UINT64_MAX)
#include "deadline.inc"
int mtl_link_wait_ticks(int, uint64_t);
#ifdef PORT
int mtl_present_screen_ready(void);
int mtl_present_screen_wait_timeout(double,uint64_t,uint64_t *);
uint64_t mtl_present_screen_wait(double);
int mtl_link_ready_tick(int);
int mtl_link_wait_tick(int,uint64_t);
int mtl_link_wait_vsync(uint64_t *,uint64_t);
uint64_t mtl_link_drain_take_ns(void);
int mtl_present_wait_timeout(uint64_t,uint64_t);
void mtl_present_wait(uint64_t);
#include "installed.inc"
#else
#include "pinned.inc"
#endif
static void reset(void) {
    unsigned i = round_id;
    clock_ns = 5000000000ull + i * 12345;
    parked = waits = g_present_discard = 0;
    g_link_tick_n = 8 + i % 5; g_link_started_tick = 6 + i % 8;
    g_link_tick_ns = clock_ns - (uint64_t)(i % 41) * 90000000;
    g_link_mode = 1 + i % 3; g_link_owns_layer = i % 4 != 1;
    g_link_drain_req = i % 5 | (i & 256); g_link_vperiod = i % 2 ? 0 : 0.0083;
    g_pq_in = 12; g_pq_read = 6 + i % 6; g_pq_done = 6 + i % 3;
    g_pq_inflight = !(i % 7); g_sdw_mode = 1; g_sdw_depth = i % 4;
    g_rec_frame = i % 2 ? 14 : 0; g_pres_seen = g_seen_frame = i % 14;
    g_link_probe_at = i % 8 ? 0 : clock_ns - 89000000; g_link_probe_pending = !!g_link_probe_at;
    g_dm_present_link = i % 3; g_rescue_mode = 0; g_rescue_back_ns = i % 2 ? 3000000000 : 30000000000;
    g_stall_t0 = i % 5 ? 0 : 600000000; g_pq[2].t_in = i % 2 ? 4.0 : 0;
}
int main(void) {
    const uint64_t times[] = {0, 1, 20000000, 33333333, 99000000, 500000000, UINT64_MAX};
    for (round_id = 0; round_id < 1024; round_id++) {
        uint64_t timeout = times[round_id % 7], dt = 99;
        reset();
        record(mtl_present_screen_ready());
        record(mtl_present_screen_wait_timeout(round_id % 3 ? 1.0 / 60 : 0, timeout, &dt));
        record(dt); record(g_sdw_silent_seen); record(g_sdw_silent); record(g_sdw_n); record(g_sdw_ns); record(g_sdw_to);
        reset(); record(mtl_present_screen_wait(1.0 / 120));
        reset(); record(present_wait_timeout(11, timeout, round_id % 3 == 2));
        record(g_pq_read); record(g_pq_done); record(g_link_dropped); record(g_stall_drop); record(g_stall_n);
        record(g_rescue_mode); record(g_rescue_back_at); record(g_rescue_back_ns); record(g_link_probe_fail);
        reset(); record(mtl_present_wait_timeout(11, timeout));
        reset(); mtl_present_wait(11);
        int vs = (int)(round_id % 7) - 2;
        reset(); record(mtl_link_ready_tick(vs)); record(mtl_link_wait_tick(vs, timeout));
        record(g_link_blocked_ns); record(mtl_link_drain_take_ns()); record(g_link_started_tick);
        reset(); uint64_t seen = round_id % 16;
        record(mtl_link_wait_vsync(&seen, timeout)); record(seen); record(clock_ns);
        assert(pthread_mutex_trylock(&g_pq_mu) == 0); pthread_mutex_unlock(&g_pq_mu);
        assert(pthread_mutex_trylock(&g_link_mu) == 0); pthread_mutex_unlock(&g_link_mu);
    }
}
