// Synthetic comparison against the pinned queue adapter. Only the upstream
// test doubles own the simulated controllers, engines, and registry entries.
#import <AppKit/AppKit.h>
#import <CoreHaptics/CoreHaptics.h>
#import "haptics_apple.h"

extern CFMutableDictionaryRef mock_dictionary(const char *);
_Static_assert(DM_PLAYERS == 8 && sizeof(dm_vibration_update) == 24, "Rust trial ABI");
// A failed HID write can post an idle snapshot before leaving its write
// group. Track every immediate submission, including nested callbacks, so
// drain() cannot race that snapshot when the fixture clears reportError.
static dispatch_group_t test_jobs;
#include "fakes.h"
#ifndef REFERENCE
uint64_t test_clock_gettime_nsec_np(clockid_t clock) {
    assert(clock == CLOCK_MONOTONIC);
    return atomic_load(&testTime);
}
void test_dispatch_async_f(dispatch_queue_t q, void *data, void (*work)(void *)) {
    dispatch_group_async_f(test_jobs, q, data, work);
}
void test_dispatch_after_f(dispatch_time_t when, dispatch_queue_t q, void *data, void (*work)(void *)) {
    test_dispatch_after(when, q, ^{ work(data); });
}
#endif

// Rust drives the same fixture on both sides.
// The mock registry retains HID devices until mock_clear.
void mock_drain(void) { drain(); }
void mock_sync(void) { dispatch_sync(queue, ^{}); }
void mock_advance(double seconds) { advance(seconds); }
void mock_clear(void) { [registry removeAllObjects]; }
int mock_outstanding(void) { return objects; }
NSUInteger mock_pending(void) { return timers.count; }
TestHid *mock_hid(int vendor, int product) {
    return vendor == 0x054c ? hid_add(product) : hid_add_vp(vendor, product);
}
void mock_error(TestHid *h, BOOL timeout, BOOL fail) {
    h.reportError = timeout ? kIOReturnTimeout : fail ? kIOReturnError : kIOReturnSuccess;
}
void mock_log_hid(int n, int kind, TestHid *device) {
    printf("hid %d %d %d %d %d", n, kind, device.opens, device.closes, device.reportAttempts);
    for (NSData *r in device.reports) {
        putchar(' ');
        const uint8_t *bytes = r.bytes;
        for (NSUInteger i = 0; i < r.length; ++i) printf("%02x", bytes[i]);
    }
    putchar('\n');
}
void mock_block(TestHid *h) {
    h.writeStarted = dispatch_semaphore_create(0);
    h.writeGate = dispatch_semaphore_create(0);
}
BOOL mock_started(TestHid *h) {
    return !dispatch_semaphore_wait(h.writeStarted, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
}
void mock_resume(TestHid *h) {
    dispatch_semaphore_signal(h.writeGate);
    dispatch_semaphore_signal(h.writeGate);
}
void *mock_stale(TestEngine *engine) { return (__bridge_retained void *)engine.startingReset; }
void mock_invoke(void (^reset)(void)) { if (reset) reset(); }
void mock_log_core(int n, TestController *pad) {
    TestHaptics *h = pad.haptics;
    printf("core %d %d", n, h.attempts);
    for (NSString *name in h.requestedLocalities) printf(" %s", name.UTF8String);
    for (TestEngine *engine in h.engines) {
        printf(" (%d,%d,%d,%d,%d,%d)", engine.starts, engine.stops, engine.handlersAtStart,
                engine.plainPlayers, engine.testPlayer.starts, engine.testPlayer.stops);
        for (NSNumber *value in engine.testPlayer.levels) printf(" %a", value.floatValue);
    }
    putchar('\n');
}
void mock_sink(int p, BOOL on) { dm_haptics_apple_set_sink(p, on ? test_sink : NULL); }
BOOL mock_silent(void) { return !recordedSink.motor[0].amplitude_low; }
int mock_log_sink(int n) {
    printf("sink %d %a %a %a %a\n", n, recordedSink.motor[0].amplitude_low,
           recordedSink.motor[0].amplitude_high, recordedSink.motor[1].amplitude_low,
           recordedSink.motor[1].amplitude_high);
    return recordedSink.player;
}
void mock_focus(BOOL active) {
    NSString *event = active ? NSApplicationDidBecomeActiveNotification : NSApplicationWillResignActiveNotification;
    [NSNotificationCenter.defaultCenter postNotificationName:event object:nil];
}
void mock_environment(const char *gain, const char *cut) {
    setenv("DM_RUMBLE_GAIN", gain, 1);
    setenv("DM_RUMBLE_MIN", cut, 1);
}
void mock_ready(void) {
#ifndef REFERENCE
    queue = mock_queue();
#endif
    drain();
}
extern void run_trials(void);
int main(void) { @autoreleasepool {
    test_jobs = dispatch_group_create();
    registry = [NSMutableArray new];
    timers = [NSMutableArray new];
    run_trials();
    return 0;
} }
