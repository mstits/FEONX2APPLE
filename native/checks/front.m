// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Run the front entry point and focus transitions with Foundation doubles.
// No AppKit, task policy, LAN, audio, power assertion or guest is started.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <mach/mach.h>
#include <mach/task_policy.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include "front_mac_input.h"

static int policy_rc;
int test_policy_set(unsigned task, int flavor, int *policy, unsigned count) {
    assert(task == mach_task_self() && flavor == TASK_CATEGORY_POLICY);
    assert(count == TASK_CATEGORY_POLICY_COUNT && *policy == TASK_DEFAULT_APPLICATION);
    printf("role(%d) ", policy_rc);
    return policy_rc;
}

void feo_front_power_observe(void) { printf("power "); }
void dm_lan_apply_saved_peers(void) { printf("peers "); }
void dm_lan_discovery_start(void) { printf("discovery "); }
void dm_haptics_apple_hold(int v) { printf("rumble%d ", v); }
void dm_gfx_suspend(int v) { printf("graphics%d ", v); }
void dm_audio_suspend(int v) { printf("suspend%d ", v); }
void dm_audren_pause(int v) { printf("render%d ", v); }
void dm_audio_pause(int v) { printf("pause%d ", v); }
void guest_clock_freeze_for(int reason, int v) { printf("clock%d/%d ", reason, v); }
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar(' ');
}

static void guest(void) { printf("guest "); }
void feo_front_window(void (*fn)(void)) {
    assert(fn == guest);
    printf("window ");
}

@interface TestProcessInfo : NSObject
+ (instancetype)processInfo;
- (id<NSObject>)beginActivityWithOptions:(NSActivityOptions)opts reason:(NSString *)reason;
- (void)endActivity:(id<NSObject>)token;
@end
@implementation TestProcessInfo
+ (instancetype)processInfo {
    static TestProcessInfo *info;
    if (!info) info = [self new];
    return info;
}
- (id<NSObject>)beginActivityWithOptions:(NSActivityOptions)opts reason:(NSString *)reason {
    assert(opts == (NSActivityUserInitiated | NSActivityLatencyCritical));
    assert([reason isEqualToString:@"game"]);
    printf("start ");
    return self;
}
- (void)endActivity:(id<NSObject>)token {
    assert(token == self);
    printf("end ");
}
@end

int g_bg;
struct { int paused; } g_dc;
enum { DM_CLOCK_MAC_FOCUS = 6 };
#ifdef REFERENCE
#define task_policy_set test_policy_set
#include "front_role.h"
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define mac_power_observe feo_front_power_observe
#define NSProcessInfo TestProcessInfo
static _Atomic int g_quit_waiting;
static int g_text_box;
static id<NSObject> game_activity;
#include "entry.inc"
static void transition(BOOL pause, BOOL key, BOOL mini) {
#include "hold.inc"
    sync_hold(pause, key, mini);
}
#else
extern void front_run(void (*fn)(void));
extern void feo_sync_window_hold(BOOL pause, BOOL key, BOOL mini);
extern _Atomic int G_QUIT_WAITING;
extern void test_modal(int dialog);
bool bg_active(void) { return g_bg != 0; }
bool dc_paused(void) { return g_dc.paused != 0; }
#define transition feo_sync_window_hold
#endif

static void setting(const char *key, const char *value) {
    assert(!(value ? setenv(key, value, 1) : unsetenv(key)));
}

int main(void) {
    @autoreleasepool {
        static const char *roles[] = {NULL, "0", "1", "00", "", "off"};
        static const char *windows[] = {NULL, "", "0", "1"};
        static const char *net[] = {NULL, "lan", "LAN", "lan "};
        unsigned seed = 0x6af30b13;
        for (int i = 0; i < 384; i++) {
            policy_rc = i / 96;
            setting("DM_NETWORK", net[(i / 24) % 4]);
            setting("DM_WINDOW", windows[(i / 6) % 4]);
            setting("DM_WINDOWLESS_ROLE", roles[i % 6]);
            printf("%d ", i);
            front_run(guest);
            // Cover every combination, then vary order and transition history.
            for (int j = 0; j < 32; j++) {
                seed = seed * 1664525u + 1013904223u;
                unsigned bits = j ? seed >> 25 : (unsigned)i;
                g_bg = (bits >> 5) & 1;
                g_dc.paused = (bits >> 6) & 1;
#ifdef REFERENCE
                g_text_box = (bits >> 3) & 1;
                g_quit_waiting = (bits >> 4) & 1;
#else
                test_modal((bits >> 3) & 1);
                G_QUIT_WAITING = (bits >> 4) & 1;
#endif
                printf("%u ", bits);
                transition(bits & 1, (bits >> 1) & 1, (bits >> 2) & 1);
            }
            putchar('\n');
        }
    }
}
