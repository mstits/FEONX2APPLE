// SPDX-License-Identifier: MIT
// Drive the real pre- and post-present code with synthetic frame and display
// state. Capture all callbacks in order, including their view of the FPS page.
#include <assert.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "nvn_obj.h"
#include "nvn_fstep.h"

extern void check_begin(void *window, uint64_t presents);
extern void check_finish(void *queue);
extern void check_configure(int target, int profile, int ticks);
extern int check_toggle(void);

static nvn_fstep g_fs;
static nvn_fgpu g_fg;
static nvn_fstep_screen g_fscr;
static _Atomic int g_fs_k, g_fs_fine, g_hz, feo_auto_hz;
static int live, fine, resets, last_rate;
static void mtl_set_fstep_fine(int on) { fine = on; }
void fixture_restart_sample(void) { ++resets; }

static unsigned round_id, frame;
static int high, movie, cap, thermal, has_window, screen, t120;
static win_t window;
static queue_t queue;
static uint64_t g_movie_presents;
uint8_t *dm_fps_state;
static char long_reason[432];

typedef struct {
    uint32_t words[17];
    uint64_t sequence;
    char callbacks[4096];
    size_t used;
    unsigned queries;
} trace_t;
static trace_t traces[2], *active;

void dm_log(const char *format, ...) {
    size_t left = sizeof(active->callbacks) - active->used;
    va_list ap;
    va_start(ap, format);
    int n = vsnprintf(active->callbacks + active->used, left, format, ap);
    va_end(ap);
    assert(n >= 0 && (size_t)n + 1 < left);
    active->used += (size_t)n;
    active->callbacks[active->used++] = '\n';
}

void dm_ue_cvar_tick(void) { dm_log("tick"); }
void dm_movie_present(uint64_t sequence, int target) {
    last_rate = target;
    dm_log("movie %llu target %d", sequence, target);
}
int dm_movie_hz(void) { dm_log("hz"); return movie; }
int mtl_has_window(void) { dm_log("window"); return has_window; }
int front_screen_max_fps(void) {
    // The value may change between the check and the diagnostic read.
    int sample = screen + (active->queries == 2 ? 1 : 0);
    active->queries++;
    dm_log("screen %d", sample);
    return sample;
}
void dm_fps_lock_tick(void) { dm_log("lock"); }
void nvn_queue_finish(queue_t *q) { assert(q == &queue); dm_log("finish"); }
int usleep(useconds_t micros) {
    if (active) dm_log("delay %u", micros);
    return 0;
}

// The reference and the port use the same deterministic helper functions.
int fps_high(void) { dm_log("high"); return high; }
void high_cap_tick(void) { dm_log("high cap"); }
int fps_step_cap(void) {
    if (live) cap = nvn_fstep_cap(last_rate, movie, thermal);
    dm_log("cap %d marker %#x", cap, active->words[1]);
    return cap;
}
int thermal_capped(void) { dm_log("thermal"); return thermal; }
int fstep_kmax(int value, const char **why) {
    assert(value == cap && value != 0);
    dm_log("kmax %d", value);
    *why = (round_id + frame) % 7 ? "synthetic hold" : long_reason;
    return (int)((round_id + frame) % 5 + 1);
}
int fstep_t120(void) { dm_log("unit"); return t120; }
void fstep_tick(const win_t *o, int value) {
    assert(o == &window && value == cap && value != 0);
    if (live) {
        // Only an actual transition into capped mode reaches this tick.
        assert(!g_fs.k && !g_fs.debt && !g_fs_k && !active->words[8]);
        g_fs.t120 = t120;
        int min = (t120 ? 120 : 60) / value;
        int n = nvn_fstep_next(&g_fs, 5000, 5000, min, min, 0, 0);
        assert(n == min);
        active->words[8] = (uint32_t)n;
        g_fs_k = g_fs.k;
    }
    dm_log("step %d", value);
}
void present_cfg(const win_t *o) {
    assert(o == &window);
    dm_log("configure %llu", o->presents);
}

#include "accessors.inc"
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#include "reference.inc"

static void configure(void) {
    static const char *const waits[] = {NULL, "", "0", "0.1", "  +1", "-1", "2 trailing", "off"};
    const char *wait = waits[round_id % 8];
    if (wait) assert(!setenv("DM_NVN_PRESENT_FINISH", wait, 1));
    else assert(!unsetenv("DM_NVN_PRESENT_FINISH"));

    static const char *const special[] = {
        NULL, "", "nonsense", "0,3", "-2,3", "7", "2,2,bad;1,4", "1,10;12,30,3",
        "1,8;1,-8", "2,5,-1;;1,2", "4,-1,2", "1,2,3;1,4;1,6;1,9;1,100",
        "2,5;0,7;1,999", "3,11,0;", " 4, 7, 2;5, 9", "2,1,8",
    };
    char generated[192];
    const char *lag;
    if (round_id < sizeof(special) / sizeof(*special)) {
        lag = special[round_id];
    } else {
        int n = snprintf(generated, sizeof(generated), "%u,%u,%u;%u,%u;%u,%u,%u;1,%u;1,999",
                         1 + round_id % 17, round_id, round_id % 6, 2 + round_id % 7,
                         round_id % 13, 3 + round_id % 19, round_id % 11, round_id % 5,
                         round_id % 3);
        assert(n > 0 && (size_t)n < sizeof(generated));
        lag = generated;
    }
    if (lag) assert(!setenv("DM_TEST_PRESENT_LAG", lag, 1));
    else assert(!unsetenv("DM_TEST_PRESENT_LAG"));
}

static void test_frame(void) {
    // Explicit 60 -> 30 pairs isolate each diagnostic reason, then mix
    // page-free engine pacing, inactive targets and repeated caps.
    static const int caps[] = {60,30,60,30,60,30,60,30,60,30,60,30,0,0,40,40,
                               120,60,30,120,0,60,40,30,30,60,0,120,30,60,60,0};
    int k = (int)(frame % 32);
    cap = caps[k];
    high = k == 16 || k == 17 || k == 27;
    movie = k == 1 ? 24 : k == 14 ? 50 : k == 19 ? 60 : 0;
    thermal = k == 3;
    has_window = k != 9;
    screen = k == 5 ? 24 : k == 7 ? 0 : 60;
    t120 = ((round_id + frame) % 3) != 0;
    float target = k == 11 ? 29.97f : k == 12 ? 0.0f : k == 9 ? 40.0f : 59.94f;
    if (k >= 20) target = (float)((round_id * 7 + frame) % 121) + 0.75f;
    int page = !(high || k == 20 || k == 26);
    // Recreate the window locally, then reset the host movie count on
    // simulated graphics teardown. The option caches survive both events.
    if (frame == 0 || frame == 31) window.presents = 0;
    if (frame == 62) window.presents = UINT64_MAX - 1;
    window.presents++;
    for (int side = 0; side < 2; ++side) {
        active = &traces[side];
        uint64_t previous = active->sequence;
        memset(active, 0, sizeof(*active));
        memset(active->words, 0x9d, sizeof(active->words));
        g_movie_presents = frame == 48 ? 0 : previous;
        if (frame == 28) g_movie_presents = UINT64_MAX - 1;
        dm_fps_state = page ? (uint8_t *)active->words : NULL;
        if (page) {
            nvn_fstep_target_put(dm_fps_state, target);
            active->words[FSTEP_UNIT_OFF / 4] = t120 ? 120 : 0;
        }
        if (side) check_begin(&window, window.presents);
        else ref_begin(&window);
        if (frame == 0 || frame == 48) assert(g_movie_presents == 1);
        if (frame == 29) assert(g_movie_presents == 0);
        dm_log("graphics");
        if (side) check_finish(&queue);
        else ref_finish(&queue);
        active->sequence = g_movie_presents;
    }
    if (memcmp(&traces[0], &traces[1], sizeof(traces[0]))) {
        fprintf(stderr, "Present case %u frame %u differs\n%s---\n%s", round_id, frame,
                traces[0].callbacks, traces[1].callbacks);
        exit(1);
    }
    if (!frame) {
        assert(!setenv("DM_TEST_PRESENT_LAG", "1,999", 1));
        assert(!setenv("DM_NVN_PRESENT_FINISH", "1", 1));
    }
}

static void test_live(void) {
    // Each process exercises a different launch policy, display clock,
    // movie cadence and initial mode across four live switches.
    live = 1;
    high = 0;
    t120 = (round_id & 1) != 0;
    int automatic = (round_id & 2) != 0;
    int clock = (int[]){0, 60, 90, 120}[(round_id >> 2) % 4];
    int profile = (int[]){30, 40, 60, 60}[(round_id >> 4) % 4];
    int restore = profile == 40 && !t120 ? 30 : profile;
    int initial = round_id & 64 ? restore : 0;
    feo_auto_hz = automatic;
    g_hz = automatic ? (initial && t120 ? 120 : 60) : clock;
    check_configure(initial, profile, t120);
    active = &traces[1];
    memset(active, 0, sizeof(*active));
    dm_fps_state = (uint8_t *)active->words;
    nvn_fstep_target_put(dm_fps_state, (float)initial);
    for (unsigned i = 2; i < 17; ++i) active->words[i] = 1000 + i + round_id;
    active->words[FSTEP_UNIT_OFF / 4] = t120 ? 120 : 0;
    for (int i = 0; i < 4; ++i) {
        int expected = check_toggle() ? restore : 0;
        assert(expected == (i % 2 ? initial : initial ? 0 : restore));
        movie = (int[]){0, 24, 60, 0}[(round_id + i) % 4];
        thermal = (round_id & 128) && i == 1;
        window.pace = 888;
        window.ticket[0] = 777;
        window.avail[0] = 666;
        g_fs.k = g_fs_k = 3;
        g_fs.debt = 42;
        g_fg.fail = g_fscr.slow_bits = 7;
        g_fs_fine = fine = 1;
        active->words[8] = 99;
        active->used = 0;
        uint64_t seq = g_movie_presents;
        check_begin(&window, ++window.presents);
        assert(g_movie_presents == seq + 1 && last_rate == expected);
        assert(nvn_fstep_target(dm_fps_state) == expected && resets == i + 1);
        assert(g_hz == (automatic ? (expected && t120 ? 120 : 60) : clock));
        assert(!g_fs_fine && !fine && !g_fg.fail && !g_fscr.slow_bits && !g_fs.debt);
        assert(!window.pace && window.ticket[0] == 777 && window.avail[0] == 666);
        int effective = nvn_fstep_cap((float)expected, movie, thermal);
        int step = effective ? (t120 ? 120 : 60) / effective : 0;
        assert(g_fs_k == step && active->words[8] == (uint32_t)step);
        assert(active->words[1] == (uint32_t)(movie != 0));
        for (unsigned j = 2; j < 17; ++j) {
            if (j == 8) continue;
            if (j == FSTEP_UNIT_OFF / 4) assert(active->words[j] == (t120 ? 120u : 0u));
            else assert(active->words[j] == 1000 + j + round_id);
        }
    }
}

int main(int argc, char **argv) {
    assert(argc == 2);
    round_id = (unsigned)atoi(argv[1]);
    memset(long_reason, 'a', sizeof(long_reason) - 1);
    configure();
    for (frame = 0; frame < 64; ++frame) test_frame();
    test_live();
    return 0;
}
