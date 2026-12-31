// SPDX-License-Identifier: MIT
// Only the pinned adapter's fakes and virtual timers are used. Never enumerate
// hardware or allow GameController to construct a real haptic engine.
#define main unused_upstream_suite
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wreturn-type"
#include "tests/t_haptics_apple.m"
#pragma clang diagnostic pop
#undef main

extern void check_configure(void *controller, float scale, float cutoff);
extern void check_apply(dm_haptic_state state);
extern void check_stop(void);

uint64_t check_now(void) { return atomic_load(&testTime); }
void schedule(uint64_t delay, void *data, void (*run)(void *)) {
    if (delay == UINT64_MAX) dispatch_async(queue, ^{ run(data); });
    else test_dispatch_after(check_now() + delay, queue, ^{ run(data); });
}
static void submit(dm_haptic_state s) {
    if (!s.player) dispatch_async(queue, ^{ check_apply(s); });
}
static void record(NSMutableArray *trace, TestHaptics *h, uint64_t start) {
    drain();
    NSMutableArray *engines = [NSMutableArray new];
    for (TestEngine *e in h.engines) {
        TestPlayer *x = e.testPlayer;
        [engines addObject:@[@(e.starts), @(e.stops), @(e.plainPlayers), @(e.handlersAtStart),
            @(e.playsHapticsOnly), @(e.autoShutdownEnabled), @(x.starts), @(x.stops),
            @(x.loopEnabled), @(x.isMuted), [x.levels copy] ?: @[]]];
    }
    [trace addObject:@[@(dm_haptics_epoch(0) - start),
        @(dm_haptics_actual(0, 0).amplitude_low), @(dm_haptics_actual(0, 1).amplitude_low),
        [h.requestedLocalities copy], engines]];
}
static NSArray *exercise(int i, BOOL rust) {
    atomic_store(&testTime, 100 * NSEC_PER_SEC);
    TestController *pad = [TestController new];
    TestHaptics *h = [TestHaptics new];
    pad.haptics = h;
    int route = i % 6;
    if (route == 1) {
        h.supportedLocalities = [NSSet setWithObjects:GCHapticsLocalityDefault, @"JoyCon (L)", @"JoyCon (R)", nil];
    } else if (route >= 2) {
        NSMutableSet *keys = [NSMutableSet setWithObjects:GCHapticsLocalityDefault,
            GCHapticsLocalityLeftHandle, GCHapticsLocalityRightHandle, nil];
        if (route != 2) [keys addObject:GCHapticsLocalityHandles];
        if (route == 4) pad.productCategory = GCProductCategoryDualSense;
        if (route == 5) h.failingLocalities = [NSSet setWithObject:GCHapticsLocalityHandles];
        h.supportedLocalities = keys;
    }
    h.noAdvanced = (i / 6) % 2;
    h.failureStage = (i / 12) % 6;
    h.failureAttempt = 1 + (i / 72) % 2;
    gain = (i / 144) ? 2.5f : 1.0f;
    rumble_min = (i % 7) * 0.045f;
    dm_haptics_init(rust ? submit : apply, 1);
    drain();
    uint64_t start = dm_haptics_epoch(0);
    dispatch_sync(queue, ^{
        if (rust) check_configure((__bridge void *)pad, gain, rumble_min);
        else configure(0, (id)pad);
    });
    NSMutableArray *trace = [NSMutableArray new];
    float a = 0.37f + (i % 13) * 0.01f, b = 0.63f - (i % 11) * 0.01f;
    send_pair(a, b);
    record(trace, h, start);
    void (^oldReset)(void) = h.engines.firstObject.startingReset;
    send_pair(a, b);
    advance(0.41);
    record(trace, h, start);
    send_pair(0, 0);
    advance(0.72);
    send_pair(b, a);
    advance(1.03);
    record(trace, h, start);
    if (i % 3 == 0) {
        h.engines.lastObject.testPlayer.raiseSend = YES;
        send_pair(a, 0);
    } else if (i % 3 == 1) {
        void (^stopped)(CHHapticEngineStoppedReason) = h.engines.lastObject.stoppedHandler;
        if (stopped) stopped(CHHapticEngineStoppedReasonSystemError);
    } else {
        dispatch_sync(queue, ^{
            if (rust) check_stop();
            else for (DmRumbleChannel *c in channels[0]) [c stop];
        });
    }
    record(trace, h, start);
    send_pair(a, b);
    if (oldReset) oldReset();
    advance(1.17);
    send_pair(b, a);
    record(trace, h, start);
    send_pair(0, 0);
    if (i % 8 == 0) h.engines.lastObject.testPlayer.raiseSend = YES;
    advance(1.55);
    record(trace, h, start);
    dispatch_sync(queue, ^{
        if (rust) check_configure(NULL, 1, 0);
        else configure(0, nil);
    });
    if (oldReset) oldReset();
    advance(2);
    record(trace, h, start);
    dm_haptics_init(NULL, 0);
    assert(!timers.count);
    return trace;
}
void run_check(void) { @autoreleasepool {
    queue = dispatch_queue_create("test.haptics", DISPATCH_QUEUE_SERIAL);
    dispatch_queue_set_specific(queue, &queue, &queue, NULL);
    timers = [NSMutableArray new];
    for (int i = 0; i < 288; i++) @autoreleasepool {
        NSArray *reference = exercise(i, NO), *rust = exercise(i, YES);
        for (NSUInteger j = 0; j < reference.count; j++) {
            if (![reference[j] isEqual:rust[j]]) {
                NSLog(@"case %d step %lu expected %@ actual %@", i, (unsigned long)j, reference[j], rust[j]);
                abort();
            }
        }
    }
    puts("Core Haptics matched 288 mock route, pulse, failure, interruption and recovery sequences");
} }
