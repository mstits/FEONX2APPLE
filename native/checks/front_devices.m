// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Share the front_input doubles so both sides exercise their actual
// keyboard and focus policies. No device or preference services are linked.
#include "input_fixture.h"

static void drive_prompt(void) { abort(); }
static void (^connectObserver)(NSNotification *);
static void (^closeObserver)(NSNotification *);
static NSEvent *(^monitor)(NSEvent *);
static void (*countChanged)(int);
static int connections, registration;
static BOOL closing;

NSNotificationName const GCControllerDidConnectNotification = @"mock.connected";
NSNotificationName NSWindowWillCloseNotification = @"mock.willClose";

@interface TestQueue : NSObject
@property(class, readonly) id mainQueue;
@end
@implementation TestQueue
+ (id)mainQueue { puts("main queue"); return self; }
@end

@interface TestCenter : NSObject
@property(class, readonly) TestCenter *defaultCenter;
@end
@implementation TestCenter
+ (TestCenter *)defaultCenter { puts("default center"); return [TestCenter new]; }
- (id)addObserverForName:(NSNotificationName)name object:(id)object queue:(id)queue
              usingBlock:(void (^)(NSNotification *))block {
    assert(block);
    if (name == GCControllerDidConnectNotification) {
        assert(!object && queue == TestQueue.class && !connectObserver && !monitor);
        connectObserver = [block copy];
        puts("observe controller");
    } else {
        assert(name == NSWindowWillCloseNotification && object == g_win && !queue);
        assert(connectObserver && monitor && !closeObserver);
        closeObserver = [block copy];
        puts("observe close");
    }
    return [NSObject new];
}
@end

@interface TestMonitor : NSObject
@end
@implementation TestMonitor
+ (id)addLocalMonitorForEventsMatchingMask:(NSEventMask)mask handler:(NSEvent *(^)(NSEvent *))block {
    assert(mask == (NSEventMaskKeyDown | NSEventMaskKeyUp | NSEventMaskFlagsChanged));
    assert(connectObserver && !monitor && block);
    monitor = [block copy];
    printf("monitor %llu routing %d\n", (unsigned long long)mask, test_route());
    return [NSObject new];
}
@end

static NSString *input_preferences_domain(void) { return @"mock"; }
static NSString *input_preference_map(NSString *domain, const char *key, int pad) {
    assert([domain isEqualToString:@"mock"] && !strcmp(key, "DM_KEYMAP") && !pad);
    NSString *spec;
    switch (trial % 7) {
        case 0: spec = nil; break;
        case 1: spec = @""; break;
        case 2: spec = @"A=40,B=38"; break;
        case 3: spec = @"A=none,Plus=56"; break;
        case 4: spec = @"B=38,Left=126,bad"; break;
        default: spec = [NSString stringWithFormat:@"RUp=%d,Minus=%d", trial % 50, 70 + trial % 30];
    }
    printf("keymap %s\n", spec ? spec.UTF8String : "default");
    return spec;
}
NSString *feo_front_keymap(void) {
    return input_preference_map(input_preferences_domain(), "DM_KEYMAP", 0);
}
void dm_haptics_apple_init(void) { puts("haptics"); }
void hq_start(void) { puts("home"); }
void bg_start(void) { puts("background"); }
void front_controllers_start(void) { puts("controllers"); }
void dc_count_changed(int count) { printf("count %d %d\n", count, registration); }
void front_controllers_set_count_cb(void (*callback)(int)) {
    assert(!countChanged && callback == dc_count_changed);
    countChanged = callback;
    registration = 1;
    countChanged(trial % 9);
    registration = 0;
}
void hq_log_setting(void) { printf("log %d\n", ++connections); }

#ifdef REFERENCE
#define NSNotificationCenter TestCenter
#define NSOperationQueue TestQueue
static void setup_devices(NSWindow *win) {
#include "setup.h"
}
#else
void setup_devices(NSWindow *win);
#endif

static void send_event(NSWindow *target, NSEventType type, unsigned short code,
                       NSEventModifierFlags modifiers, BOOL repeat, NSString *chars) {
    TestEvent *e = [TestEvent new];
    e.window = target;
    e.type = type;
    e.keyCode = code;
    e.modifierFlags = modifiers;
    e.charactersIgnoringModifiers = chars;
    e.isARepeat = repeat;
    NSEvent *out = monitor((NSEvent *)e);
    assert(!out || out == (NSEvent *)e);
    printf("event %lu %u %d\n", (unsigned long)type, code, !!out);
}

static void session(int n) {
    trial = n;
    printf("session %d\n", trial);
    connectObserver = closeObserver = nil;
    monitor = nil;
    countChanged = NULL;
    connections = registered = active = 0;
    const char *background[] = {NULL, "", "0", "1", " -2", "+17abc", "garbage", "000"};
    const char *mode[] = {"own", "each", "separate", "default", "each"};
    const char *bg = background[(n >> 2) % 8];
    if (bg) setenv("DM_PAD_BACKGROUND", bg, 1); else unsetenv("DM_PAD_BACKGROUND");
    setenv("DM_KBD_PLAYER", mode[n % 5], 1);
    setenv("DM_PAD_MERGE", n % 13 ? "0" : "1", 1);

    TestWindow *window = [TestWindow new];
    window.key = !!(n & 1);
    window.mini = !!(n & 2);
    g_win = (NSWindow *)window;
    @autoreleasepool {
        setup_devices(g_win);
    }
    // Registration lost its stack frame and autorelease pool. Every callback
    // below must still be live, including the close handler on the last round.
    assert(connectObserver && closeObserver && monitor && countChanged && connections == 1);
    printf("initial %d keyboard %d\n", test_route(), registered);
    for (int j = 0; j < n % 4 + 1; j++) {
        countChanged((n + 3 * j) % 9);
        connectObserver([NSNotification notificationWithName:GCControllerDidConnectNotification
                                                    object:[NSObject new]]);
    }
    assert(connections == 2 + n % 4);
    send_event((NSWindow *)[TestWindow new], NSEventTypeKeyDown, 38, 0, NO, @"j");
    send_event(g_win, NSEventTypeKeyDown, 38, 0, NO, @"j");
    send_event(g_win, NSEventTypeKeyDown, 38, 0, YES, @"j");
    send_event(g_win, NSEventTypeKeyUp, 38, NSEventModifierFlagCommand, NO, @"j");
    send_event(g_win, NSEventTypeKeyDown, 3, NSEventModifierFlagFunction, NO, @"f");
    send_event(g_win, NSEventTypeKeyDown, 3, NSEventModifierFlagCommand, NO, @"f");
    send_event(g_win, NSEventTypeFlagsChanged, 56, NSEventModifierFlagShift, NO, @"");
    send_event(g_win, NSEventTypeKeyDown, 126, NSEventModifierFlagShift, NO, @"\uf700");
    send_event(g_win, NSEventTypeKeyUp, 126, 0, NO, @"\uf700");
    send_event(g_win, NSEventTypeFlagsChanged, 56, 0, NO, @"");
    send_event(g_win, NSEventTypeKeyDown, n % 50, 0, NO, @"a");
    // A monitor remains installed while a modal takes keyboard focus.
    test_modal(1);
    send_event(g_win, NSEventTypeKeyDown, 36, 0, NO, @"");
    test_modal(0);
    test_reassign();
}

static void finished(void) {
    assert(closing);
    puts("exit handlers ran");
}
int main(void) {
    @autoreleasepool {
#ifdef REFERENCE
        g_sync_hold = ^{ sync_hold(); };
#endif
        assert(!atexit(finished));
        for (int n = 0; n < 256; n++) {
            @autoreleasepool { session(n); }
        }
        closing = YES;
        closeObserver([NSNotification notificationWithName:NSWindowWillCloseNotification object:g_win]);
        abort();
    }
}
