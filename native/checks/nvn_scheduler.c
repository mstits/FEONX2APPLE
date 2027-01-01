// SPDX-License-Identifier: MIT
// Link the pinned C functions to the same synthetic callbacks as Rust.
// Keep pthread mutexes real. The fixture drives wakeups and dispatch.
#include <assert.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/qos.h>
#include "nvn_protos.h"
#include "nvn_queue.h"
#include "state.inc"

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
void capture_log(const char *);
void dm_log(const char *format, ...) {
    char line[512];
    va_list ap;
    va_start(ap, format);
    int n = vsnprintf(line, sizeof line, format, ap);
    va_end(ap);
    assert(n > 0 && (size_t)n < sizeof line);
    capture_log(line);
}

int fixture_work(void) { return dm_host_work; }
static void *susp_bg_group(void) { return &g_susp_mu; }
int dm_teardown_is_parking(void), dm_detclock_enabled(void);
void dm_teardown_check_current_thread(void), dm_thread_native_wait(int);
void dm_vk_drain(void), dm_gl_drain(void), mtl_set_present_suspended(int);
void mtl_drop_queued_presents(void), mtl_suspend_drain(void), mtl_warm_stop(void);
void mtl_arch_save(int, int), sleep_until_ns(uint64_t), trow(uint64_t, const char *, double);
int mtl_present_screen_wait_timeout(double, uint64_t, uint64_t *);
int present_unpaced(const win_t *), link_ready(const win_t *), link_wait(const win_t *, uint64_t);
uint64_t now_ns(void), guest_ns(void), present_period(const win_t *);
static int fps_step_cap(void) { return (int)g_frame; }
#include "accessors.inc"

typedef void (*worker)(void *);
void *fixture_dispatch_get_global_queue(long, unsigned long);
void fixture_dispatch_group_async_f(void *, void *, void *, worker);
void fixture_dispatch_async_f(void *, void *, worker);
uint64_t fixture_clock_gettime_nsec_np(clockid_t);
int fixture_pthread_cond_wait(pthread_cond_t *, pthread_mutex_t *);
int fixture_pthread_cond_timedwait_relative_np(pthread_cond_t *, pthread_mutex_t *, const struct timespec *);
int fixture_pthread_cond_broadcast(pthread_cond_t *);
#define dispatch_get_global_queue fixture_dispatch_get_global_queue
#define dispatch_group_async_f fixture_dispatch_group_async_f
#define dispatch_async_f fixture_dispatch_async_f
#define clock_gettime_nsec_np fixture_clock_gettime_nsec_np
#define pthread_cond_wait fixture_pthread_cond_wait
#define pthread_cond_timedwait_relative_np fixture_pthread_cond_timedwait_relative_np
#define pthread_cond_broadcast fixture_pthread_cond_broadcast
#define dm_gfx_enter ref_enter
#define dm_gfx_leave ref_leave
#define dm_gfx_suspend ref_suspend
#define dm_gfx_quit ref_quit
#define dm_gfx_quit_begin ref_quit_begin
#define nvn_acq_ref ref_retain
#define nvn_acq_snapshot ref_snapshot
#define nvn_acq_unref_take_ticket ref_take
#define feo_nvn_acquire_unref ref_unref
#define feo_nvn_acquire_pace ref_pace
#define feo_nvn_sync_acquire ref_acquire
#include "reference.inc"

// The real-time clock, Mach policy calls and thread identity are synthetic.
// Drive the pinned stall callback directly, as in the engine policy checks.
#define RT_STALL_NO_TIMER
#define nvn_rt_join ref_join
#define nvn_rt_tick ref_tick
#include "nvn_rt.h"
static _Atomic double g_rt_comp_ms;
void thr_counts(uint64_t *, uint64_t *);
int fixture_tid(pthread_t, uint64_t *);
mach_port_t fixture_port(pthread_t);
int fixture_info(thread_act_t, int, void *, unsigned *);
int fixture_policy(thread_act_t, int, thread_policy_t, unsigned);
#define pthread_threadid_np fixture_tid
#define pthread_mach_thread_np fixture_port
#define thread_info fixture_info
#define thread_policy_set fixture_policy
#include "rt.inc"
#include "rt_accessors.inc"

void ref_rt(uint64_t ns) { rt_acquire(ns); }
void ref_stall(uint64_t ns) { rt_stall_check(ns); }
void ref_line(char *out, size_t n) { rt_line(out, n); }
void fixture_reset(void) {
    memset(g_rtt, 0, sizeof g_rtt);
    g_rtt_n = g_rt_frame_ns = g_rt_stall_warn = 0;
    g_rt_comp_ms = 0;
}
// Model a second acquire worker leaving the loop. After one sampling
// window the original worker must retire it and can reclaim its slot.
void fixture_previous(void) {
    rt_thr *t = rt_register("earlier worker", 1);
    assert(t);
    t->r.frame = 1;
    t->seen_ns = 1;
    t->period_ns = 16666666;
    t->comp_us = 2100;
}
void fixture_transfer(void) {
    assert(g_rtt[1].retired);
    g_rtt[0].tid = 5678;
    g_rtt[0].port = 5678;
}
double fixture_comp(void) { return g_rt_comp_ms; }
void fixture_slots(rt_thr *out) {
    memcpy(out, g_rtt, sizeof g_rtt);
    for (int i = 0; i < RT_THREADS; i++) out[i].name = NULL;
}

void fixture_run(int);
void fixture_cap(int cap) { g_frame = (uint64_t)cap; }
int main(int argc, char **argv) { (void)argv; fixture_run(argc > 1); }
