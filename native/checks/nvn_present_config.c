// SPDX-License-Identifier: MIT
// Drive the real pre- and post-present code with synthetic frame and display
// state. Capture all callbacks in order, including their view of the FPS page.
#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include "nvn_obj.h"
#include "nvn_fstep.h"

extern void check_begin(void *window, uint64_t presents);
extern void check_finish(void *queue);

static unsigned round_id, frame;
static int high, movie, cap, thermal, has_window, screen, t120;
static win_t window;
static queue_t queue;
static uint64_t g_movie_presents;
uint8_t *dm_fps_state;
static char long_reason[432];

typedef struct {
    uint32_t words[16];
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

int main(int argc, char **argv) {
    assert(argc == 2);
    round_id = (unsigned)atoi(argv[1]);
    memset(long_reason, 'a', sizeof(long_reason) - 1);
    configure();
    for (frame = 0; frame < 64; ++frame) test_frame();
    return 0;
}
