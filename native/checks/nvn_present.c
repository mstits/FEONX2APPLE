// SPDX-License-Identifier: MIT
// Exercise the real queue entry point with deterministic synthetic displays.
// No mocks hold the acquire mutex on entry; a blocked queue callback would
// invert the lock order between the present and acquisition paths.
#include <assert.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "nvn_protos.h"
#include "nvn_queue.h"
#include "nvn_pace.h"

_Static_assert(sizeof(win_t) == 208 && offsetof(win_t,pace) == 112, "NVN window");
_Static_assert(offsetof(queue_t,dev) == 8 && offsetof(dev_t_,origin) == 8, "NVN queue");
_Static_assert(offsetof(tex_t,d.width) == 20 && offsetof(tex_t,d.height) == 24, "NVN texture");
#define TWIN 300
static pthread_mutex_t acq_mu = PTHREAD_MUTEX_INITIALIZER;
static _Atomic uint64_t g_screen_at, g_frame;
static uint8_t g_hold_ring[16];
static double g_ext_ms_ring[16];
static int g_hz;

static dev_t_ device;
static tex_t textures[4];
static queue_t queue;
static win_t window;
static uint64_t clock_ns, period, next, serial;
static int crop[4], active, det, vrr, fast, port, detach, submitted;
static unsigned trial, pass;
static uint8_t trace[65536];
static size_t cursor, limit;

static void record(const void *p, size_t n) {
    assert(cursor+n <= sizeof trace);
    if (!port) memcpy(trace+cursor,p,n);
    else if (cursor+n > limit || memcmp(trace+cursor,p,n)) {
        fprintf(stderr,"NVN present trial %u step %u, trace offset %zu\n",trial,pass,cursor);
        abort();
    }
    cursor += n;
}
#define EVENT(...) do { const uint64_t e_[] = {__VA_ARGS__}; record(e_,sizeof e_); } while(0)
static void unlocked(void) {
    assert(pthread_mutex_trylock(&acq_mu) == 0);
    pthread_mutex_unlock(&acq_mu);
}
void dm_log(const char *fmt, ...) {
    char line[384];
    va_list args;
    va_start(args,fmt);
    int n = vsnprintf(line,sizeof line,fmt,args);
    va_end(args);
    assert(n > 0 && n < (int)sizeof line);
    record(line,n+1);
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
void *feo_nvn_acquire_mu(void) { return &acq_mu; }
void test_begin(void *w, uint64_t n) {
    unlocked(); assert(!active && w == &window && window.presents == n);
    EVENT(1,n);
}
void dm_gfx_enter(void) { unlocked(); assert(!active); active=1; EVENT(2); }
void dm_gfx_leave(void) { unlocked(); assert(active); active=0; EVENT(3); }
#define gfx_enter dm_gfx_enter
#define gfx_leave dm_gfx_leave
uint64_t now_ns(void) { clock_ns += 837; EVENT(4,clock_ns,active); return clock_ns; }
uint64_t guest_ns(void) { EVENT(5,clock_ns); return clock_ns+3801; }
int dm_detclock_enabled(void) { EVENT(6,det); return det; }
void dm_vi_layer_crop(int out[4]) { assert(active); EVENT(7); memcpy(out,crop,sizeof crop); }
static uint64_t present_period(const win_t *w) {
    unlocked(); assert(w == &window);
    // The frame policy may change at the callback boundary.
    EVENT(8,active,period);
    return active ? next : period;
}
uint64_t nvn_queue_present(queue_t *q,const tex_t *t,double sec,const int rect[4],int origin) {
    unlocked(); assert(active && q == &queue && !submitted);
    submitted=1;
    EVENT(9,t->serial,origin);
    record(&sec,sizeof sec); record(rect,sizeof crop);
    return ++serial;
}
void nvn_queue_present_ref(uint64_t ticket) {
    assert(active && ticket == serial); unlocked(); EVENT(10,ticket);
    if (detach) {
        // Simulate an intervening acquire after enqueue. Its detached
        // receipts are no longer owned by the next ticket replacement.
        pthread_mutex_lock(&acq_mu);
        int i = (trial + pass) % 4;
        window.ticket[i] = window.next_ticket[i] = 0;
        pthread_mutex_unlock(&acq_mu);
    }
}
void nvn_queue_present_release(uint64_t ticket) {
    unlocked(); assert(active); EVENT(11,ticket);
    record(window.ticket,sizeof window.ticket);
    record(window.next_ticket,sizeof window.next_ticket);
}
void test_finish(void *q) { unlocked(); assert(!active && q == &queue); EVENT(12); }
uint64_t test_collect(void *w, uint64_t start) {
    unlocked(); assert(w == &window && !active); EVENT(13,start,g_frame);
    return g_frame;
}
static void dump_frame(void) { unlocked(); EVENT(14,g_frame); g_frame++; }
static void tsummary(uint64_t frame) { EVENT(15,frame); }
uint64_t dm_nvn_frame_count(void) { return g_frame; }
static int present_itv(const win_t *w) { assert(w == &window); EVENT(16,w->interval); return w->interval; }
int nvn_vrr_fps(void) { EVENT(17,vrr); return vrr; }
static int native_120(void) { EVENT(18,fast); return fast; }
void dm_vi_frame_queued(uint64_t f,uint64_t now,uint64_t target,uint64_t tick) {
    unlocked(); EVENT(19,f,now,target,tick,window.pace,atomic_load(&g_screen_at));
    record(window.avail,sizeof window.avail);
}
void dm_vi_frame_ticket(uint64_t f,uint64_t ticket) {
    unlocked(); assert(!submitted && !ticket); EVENT(20,f,ticket);
}
void test_observe(uint64_t f,uint64_t slot,uint64_t ns) {
    unlocked(); EVENT(21,f,slot,ns);
    record(window.avail,sizeof window.avail);
}
void test_complete(uint64_t now) { unlocked(); EVENT(22,now); }
#define NVN(name,ret,...) extern ret h_##name(__VA_ARGS__); static ret reference(__VA_ARGS__)
#define CTX(p) ((const tex_t *)(p))
#include "reference.inc"
#include "accessors.inc"

static void session(void) {
    unsigned random = trial*101 + 3;
#define RAND() (random = random * 1664525u + 1013904223u)
    cursor = 0;
    serial = (trial % 13 ? (uint64_t)trial << 8 : UINT64_MAX-2);
    clock_ns = 3000000000ull + trial*10000u;
    g_frame = trial % 7 ? trial * 17u : 297;
    memset(&window,0,sizeof window);
    memset(g_hold_ring,0x91,sizeof g_hold_ring);
    memset(g_ext_ms_ring,0,sizeof g_ext_ms_ring);
    queue.dev = trial % 5 ? (void *)&device : NULL;
    window.presents = trial % 37 ? 0 : UINT64_MAX-3;
    window.ntex = 1 + trial % 4;
    window.last_pres = (int)(trial % 7)-1;
    window.origin_ll = (int)(trial % 3)-1;
    for (int i=0; i<4; ++i) {
        textures[i].serial = 100+i;
        textures[i].d.width = 640 + 80*i;
        textures[i].d.height = 480;
        window.tex[i] = (void *)&textures[i];
        window.ticket[i] = trial & (1u<<i) ? 500+i : 0;
        window.next_ticket[i] = trial & (16u<<i) ? 600+i : 0;
    }
    for (pass=0; pass<24; ++pass) {
        unsigned bits = RAND();
        clock_ns += pass % 9 ? RAND()%15000000 : 120000000;
        window.offscreen = (bits & 31) == 0;
        window.follow = (bits >> 5) & 1;
        window.interval = (bits >> 6) & 3;
        window.crop[0] = pass;
        window.crop[1] = 4;
        window.crop[2] = bits & 0x100 ? 0 : 250;
        window.crop[3] = bits & 0x200 ? 0 : 240;
        crop[0] = 7; crop[1] = 2;
        crop[2] = bits & 0x400 ? 1920 : 480;
        crop[3] = bits & 0x800 ? 420 : 0;
        static const int rates[] = {-1,0,60,72,90,100,120,144};
        g_hz = rates[(bits >> 12) & 7];
        g_screen_at = bits & 0x8000 ? clock_ns + (bits & 0x10000 ? 12000 : 0) : 0;
        det = (bits >> 17) & 1; vrr = bits & 0x40000 ? 88 : 0;
        fast = (bits >> 19) & 1; detach = (bits >> 20) & 1;
        device.origin = (bits >> 21) & 1;
        period = bits & 0x400000 ? 0 : (bits & 0x800000 ? 16666667 : 8333333);
        next = pass % 3 ? period : 33333333;
        int i = pass % 7 == 0 ? (int)(bits >> 29)-2 : (int)(RAND() % window.ntex);
        submitted=0;
        (port ? h_nvnQueuePresentTexture : reference)((void *)&queue,(void *)&window,i);
        unlocked(); assert(!active);
        record(&window,sizeof window);
        record(g_hold_ring,sizeof g_hold_ring);
        record(g_ext_ms_ring,sizeof g_ext_ms_ring);
        EVENT(23,g_frame,g_screen_at,serial);
    }
#undef RAND
}
int main(void) {
    for (trial=0; trial<512; ++trial) {
        port=0; session(); limit=cursor;
        port=1; session(); assert(cursor == limit);
    }
    puts("NVN presentation matched 512 synthetic sessions across 12,288 frame attempts");
}
