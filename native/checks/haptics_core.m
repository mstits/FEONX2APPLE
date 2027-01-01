// SPDX-License-Identifier: MIT
// Only the pinned adapter's fakes and virtual timers are used. Never enumerate
// hardware or allow GameController to construct a real haptic engine.
#import <IOKit/IOKitLib.h>
extern CFMutableDictionaryRef mock_dictionary(const char *);
#define IOServiceMatching mock_dictionary
#define main unused_upstream_suite
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wreturn-type"
#include "tests/t_haptics_apple.m"
#pragma clang diagnostic pop
#undef main
#undef IOServiceMatching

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
// Keep the pinned controller objects and their block ownership under ARC.
// All snapshots and saved resets returned to Rust transfer one retain.
void mock_setup(BOOL faults) {
    dispatch_queue_attr_t attr = DISPATCH_QUEUE_SERIAL;
    if (faults) attr = dispatch_queue_attr_make_with_autorelease_frequency(attr, DISPATCH_AUTORELEASE_FREQUENCY_WORK_ITEM);
    queue = dispatch_queue_create("test.haptics", attr);
    dispatch_queue_set_specific(queue, &queue, &queue, NULL);
    timers = [NSMutableArray new];
}
void *mock_snapshot(TestHaptics *h, uint64_t start) {
    drain();
    NSMutableArray *engines = [NSMutableArray new];
    for (TestEngine *e in h.engines) {
        TestPlayer *x = e.testPlayer;
        [engines addObject:@[@(e.starts), @(e.stops), @(e.plainPlayers), @(e.handlersAtStart),
            @(e.playsHapticsOnly), @(e.autoShutdownEnabled), @(x.starts), @(x.stops),
            @(x.loopEnabled), @(x.isMuted), [x.levels copy] ?: @[]]];
    }
    return (__bridge_retained void *)@[@(dm_haptics_epoch(0) - start),
        @(dm_haptics_actual(0, 0).amplitude_low), @(dm_haptics_actual(0, 1).amplitude_low),
        [h.requestedLocalities copy], engines];
}
uint64_t mock_begin(TestController *pad, BOOL rust, float scale, float cutoff) {
    atomic_store(&testTime, 100 * NSEC_PER_SEC);
    gain = scale;
    rumble_min = cutoff;
    dm_haptics_init(rust ? submit : apply, 1);
    drain();
    uint64_t start = dm_haptics_epoch(0);
    dispatch_sync(queue, ^{
        if (rust) check_configure((__bridge void *)pad, gain, rumble_min);
        else configure(0, (id)pad);
    });
    return start;
}
void mock_send(float a, float b) { send_pair(a, b); }
void mock_advance(double seconds) { advance(seconds); }
void *mock_save_reset(TestHaptics *h) {
    return (__bridge_retained void *)h.engines.firstObject.startingReset;
}
void mock_raise(TestHaptics *h) { h.engines.lastObject.testPlayer.raiseSend = YES; }
void mock_interrupt(TestHaptics *h) {
    void (^stopped)(CHHapticEngineStoppedReason) = h.engines.lastObject.stoppedHandler;
    if (stopped) stopped(CHHapticEngineStoppedReasonSystemError);
}
void mock_stop(BOOL rust) {
    dispatch_sync(queue, ^{
        if (rust) check_stop();
        else for (DmRumbleChannel *c in channels[0]) [c stop];
    });
}
void mock_disconnect(BOOL rust) {
    dispatch_sync(queue, ^{
        if (rust) check_configure(NULL, 1, 0);
        else configure(0, nil);
    });
}
void mock_invoke(void (^reset)(void)) {
    if (!reset) return;
    reset();
    // Reset enqueues a stop that can in turn enqueue an idle snapshot.
    // Finish both submissions before the fixture moves the virtual clock.
    drain();
}
NSUInteger mock_pending(void) { return timers.count; }
