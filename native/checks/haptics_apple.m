// Synthetic comparison against the pinned queue adapter. Only the upstream
// test doubles own the simulated controllers, engines, and registry entries.
#import <AppKit/AppKit.h>
#import <CoreHaptics/CoreHaptics.h>
#import "haptics_apple.h"

CFMutableDictionaryRef mock_dictionary(const char *name) {
    assert(!strcmp(name, "IOHIDDevice"));
    return CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks,
                                    &kCFTypeDictionaryValueCallBacks);
}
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

static void send_levels(int p, int n) {
    float a = ((n * 29) % 251 + 1) / 252.f, b = ((n * 101) % 257 + 1) / 258.f;
    dm_vibration_update batch[] = {
        {p, 0, {a, 40 + n % 590, b, 82 + n % 1171}},
        {p, 1, {b * .33f, 160, a * .7f, 320}},
    };
    dm_haptics_send(batch, 2);
    drain();
}
static void zero(int p) {
    dm_vibration_update batch[] = {{p, 0, {0, 160, 0, 320}}, {p, 1, {0, 160, 0, 320}}};
    dm_haptics_send(batch, 2);
    drain();
}
static void hid_trial(int n, int kind) {
    static const int vendors[] = {0x054c,0x057e,0x2dc8,0x18d1,0x0171};
    static const int products[] = {0x05c4,0x2009,0x6012,0x9400,0x0419};
    int p = (n + kind) % DM_PLAYERS;
    TestController *pad = [TestController new];
    pad.productCategory = @[GCProductCategoryDualShock4, @"Switch Pro Controller", @"", @"", @""][kind];
    pad.vendorName = @[@"Sony", @"Pro", @"8bItDo test", @"Stadia", @"LUNA"][kind];
    int vendor = vendors[kind], product = products[kind];
    if (!kind && n % 3) product = n % 3 == 1 ? 0x09cc : 0x0ba0;
    TestHid *synthetic = hid_add_vp(vendor, product);
    synthetic.synthetic = YES;
    TestHid *bad = hid_add_vp(vendor, product);
    if (kind == 0) bad.failOpen = YES;
    else if (kind == 4 || (kind >= 2 && n % 2)) bad.usage = 6;
    else bad.failReport = YES;
    TestHid *device = kind ? hid_add_vp(vendor, product) : hid_add(product);
    device.bluetooth = (BOOL)(n % 2);
    if (kind >= 2 && device.bluetooth) device.transport = @"Bluetooth Low Energy";
    dm_haptics_apple_controller(p, (id)pad);
    drain();
    assert(!synthetic.opens && bad.opens == bad.closes && device.opens == 1);
    assert(dm_haptics_available() & (1u << p));
    dm_haptics_apple_controller(p, (id)pad);
    TestController *other = [TestController new];
    other.productCategory = pad.productCategory;
    other.vendorName = pad.vendorName;
    int q = (p + 1) % DM_PLAYERS;
    dm_haptics_apple_controller(q, (id)other);
    drain();
    assert(!(dm_haptics_available() & (1u << q)));
    dm_haptics_apple_controller(q, nil);
    drain();
    if (n % 23 == 0) device.reportError = kIOReturnError;
    if (kind >= 2 && n % 64 == 0) device.reportError = kIOReturnTimeout;
    send_levels(p, device.reportError == kIOReturnTimeout ? 8 : n * 11 + kind);
    if (device.reportError == kIOReturnTimeout) {
        assert(!(dm_haptics_available() & (1u << p)));
        dm_haptics_apple_controller(p, nil);
        dm_haptics_apple_controller(p, (id)pad);
        drain();
        assert(device.opens == 1);
    }
    device.reportError = 0;
    for (int j = 1; j < 5; j++) {
        advance(.001 * ((n + j) % 11));
        send_levels(p, n * 811 + j);
    }
    advance(.094);
    zero(p);
    advance(.12);
    send_levels(p, n + 77);
    dm_haptics_apple_hold(1);
    drain();
    send_levels(p, n + 22);
    dm_haptics_apple_hold(0);
    drain();
    dm_haptics_apple_controller(p, nil);
    drain();
    assert(device.opens == device.closes && objects == 0);
    printf("hid %d %d %d %d %d", n, kind, device.opens, device.closes, device.reportAttempts);
    for (NSData *r in device.reports) {
        putchar(' ');
        const uint8_t *bytes = r.bytes;
        for (NSUInteger i = 0; i < r.length; ++i) printf("%02x", bytes[i]);
    }
    putchar('\n');
    [registry removeAllObjects];
}
// While Luna is blocked on a BLE write, the second player must keep working.
// A focus stop or detach must queue a final zero behind the blocked write.
static void blocked_trial(int n) {
    TestHid *luna = hid_add_vp(0x0171, 0x0419);
    TestHid *sony = hid_add(0x05c4);
    TestController *a = [TestController new], *b = [TestController new];
    a.vendorName = @"Luna";
    b.productCategory = GCProductCategoryDualShock4;
    dm_haptics_apple_controller(0, (id)a);
    dm_haptics_apple_controller(1, (id)b);
    drain();
    luna.writeStarted = dispatch_semaphore_create(0);
    luna.writeGate = dispatch_semaphore_create(0);
    dm_vibration_update u = {0, 0, {1, 160, 0, 320}};
    dm_haptics_send(&u, 1);
    assert(!dispatch_semaphore_wait(luna.writeStarted, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)));
    u.player = 1;
    dm_haptics_send(&u, 1);
    dispatch_sync(queue, ^{});
    assert(sony.reports.count == 1);
    if (n % 2) dm_haptics_apple_controller(0, nil);
    else dm_haptics_apple_hold(1);
    dispatch_semaphore_signal(luna.writeGate);
    dispatch_semaphore_signal(luna.writeGate);
    drain();
    assert(luna.reports.count == 2 && luna.report.length == 9);
    const uint8_t *last = luna.report.bytes;
    assert(!last[4] && !last[5]);
    dm_haptics_apple_hold(0);
    dm_haptics_apple_controller(0, nil);
    dm_haptics_apple_controller(1, nil);
    drain();
    assert(luna.closes == 1 && sony.closes == 1);
    [registry removeAllObjects];
}
static void core_trial(int n) {
    TestController *pad = [TestController new];
    TestHaptics *h = [TestHaptics new];
    pad.haptics = h;
    int p = n % DM_PLAYERS;
    if (n % 4 == 1 || n % 4 == 2) {
        h.supportedLocalities = [NSSet setWithArray:@[GCHapticsLocalityDefault,
            GCHapticsLocalityLeftHandle, GCHapticsLocalityRightHandle, GCHapticsLocalityHandles]];
        if (n % 4 == 2) pad.productCategory = GCProductCategoryDualSense;
    } else if (n % 4 == 3) {
        h.supportedLocalities = [NSSet setWithArray:@[GCHapticsLocalityDefault, @"JoyCon (L)", @"JoyCon (R)"]];
    }
    h.noAdvanced = (n >> 2) & 1;
    h.failureStage = n / 8 % 6;
    dm_haptics_apple_controller(p, (id)pad);
    drain();
    assert(dm_haptics_available() & (1u << p));
    send_levels(p, n + 9);
    send_levels(p, n + 8);
    advance(1.05);
    send_levels(p, n + 19);
    advance(.44);
    TestEngine *last = h.engines.lastObject;
    void (^stale)(void) = last.startingReset;
    if (n % 7 == 0) last.testPlayer.raiseSend = YES;
    send_levels(p, n + 17);
    if (n % 5 == 0 && last.resetHandler) last.resetHandler();
    drain();
    zero(p);
    advance(1.2);
    send_levels(p, n + 27);
    dm_haptics_apple_controller(p, nil);
    if (stale) stale();
    drain();
    advance(1.35);
    printf("core %d %d", n, h.attempts);
    for (NSString *name in h.requestedLocalities) printf(" %s", name.UTF8String);
    for (TestEngine *engine in h.engines) {
        printf(" (%d,%d,%d,%d,%d,%d)", engine.starts, engine.stops, engine.handlersAtStart,
                engine.plainPlayers, engine.testPlayer.starts, engine.testPlayer.stops);
        for (NSNumber *value in engine.testPlayer.levels) printf(" %a", value.floatValue);
    }
    putchar('\n');
}
static void sink_trial(int n) {
    int p = n % DM_PLAYERS;
    dm_haptics_apple_set_sink(p, test_sink);
    drain();
    send_levels(p, n + 20);
    assert(recordedSink.player == p);
    printf("sink %d %a %a %a %a\n", n, recordedSink.motor[0].amplitude_low,
           recordedSink.motor[0].amplitude_high, recordedSink.motor[1].amplitude_low,
           recordedSink.motor[1].amplitude_high);
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center postNotificationName:NSApplicationWillResignActiveNotification object:nil];
    send_levels(p, n + 16);
    assert(!recordedSink.motor[0].amplitude_low);
    [center postNotificationName:NSApplicationDidBecomeActiveNotification object:nil];
    send_levels(p, n + 16);
    dm_haptics_apple_set_sink(p, NULL);
    drain();
    assert(!recordedSink.motor[0].amplitude_low && !dm_haptics_available());
}
int main(void) { @autoreleasepool {
    test_jobs = dispatch_group_create();
    registry = [NSMutableArray new];
    timers = [NSMutableArray new];
    for (int n = 0; n < 256; ++n) @autoreleasepool {
        const char *gain[] = {"1", "0.8", "1.25", "0.125", "12x", "nan", "1", "3"};
        const char *cut[] = {"0", "0.1", "-1", ".15x", "0.2", "inf", "0.03", "0.35"};
        setenv("DM_RUMBLE_GAIN", gain[n % 8], 1);
        setenv("DM_RUMBLE_MIN", cut[n / 5 % 8], 1);
        dm_haptics_apple_init();
        dm_haptics_apple_init();
#ifndef REFERENCE
        queue = mock_queue();
#endif
        drain();
        advance(2.);
        dm_haptics_apple_controller(-1, nil);
        dm_haptics_apple_set_sink(DM_PLAYERS, test_sink);
        sink_trial(n);
        if (n % 16 == 0) blocked_trial(n / 16);
        for (int kind = 0; kind < 5; ++kind) hid_trial(n, kind);
        core_trial(n);
        dm_haptics_apple_shutdown();
        drain();
        dm_haptics_apple_teardown();
        assert(!dm_haptics_available() && !dm_haptics_enabled());
    }
    assert(!timers.count);
    return 0;
} }
