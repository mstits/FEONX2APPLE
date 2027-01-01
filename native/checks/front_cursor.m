// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Foundation/Foundation.h>
#import <AppKit/NSEvent.h> // Only the SDK mask constants are used.
#include <assert.h>
#include <math.h>
#include <stdbool.h>

static double now;
static unsigned reads, conversions;
static int depth;
double CACurrentMediaTime(void) {
    reads++;
    return now;
}

@interface TestCursor : NSObject
+ (void)hide;
+ (void)unhide;
@end
@implementation TestCursor
+ (void)hide { assert(depth == 0); depth++; putchar('H'); }
+ (void)unhide { assert(depth == 1); depth--; putchar('U'); }
@end

static NSEventMask mask;
@class TestEvent, TestTimer;
static TestEvent *(^monitor)(TestEvent *);
static void (^timer)(TestTimer *);

@interface TestEvent : NSObject
+ (id)addLocalMonitorForEventsMatchingMask:(NSEventMask)events handler:(TestEvent *(^)(TestEvent *))block;
@end
@implementation TestEvent
+ (id)addLocalMonitorForEventsMatchingMask:(NSEventMask)events handler:(TestEvent *(^)(TestEvent *))block {
    assert(!monitor && block);
    mask = events;
    monitor = [block copy];
    printf(" mask=%llu", (unsigned long long)events);
    return [self new];
}
@end
@interface TestTimer : NSObject
+ (id)scheduledTimerWithTimeInterval:(double)interval repeats:(BOOL)repeats block:(void (^)(TestTimer *))block;
@end
@implementation TestTimer
+ (id)scheduledTimerWithTimeInterval:(double)interval repeats:(BOOL)repeats block:(void (^)(TestTimer *))block {
    assert(monitor && !timer && block && repeats && interval == 0.25);
    timer = [block copy];
    putchar('T');
    return [self new];
}
@end

@interface TestApp : NSObject
@property(nonatomic) BOOL isActive;
@end
@implementation TestApp @end
static TestApp *application;
id test_app(void) { return application; }

@interface TestView : NSObject
@property(nonatomic) NSPoint offset;
@property(nonatomic) NSRect bounds;
- (NSPoint)convertPoint:(NSPoint)point fromView:(TestView *)other;
@end
@implementation TestView
- (NSPoint)convertPoint:(NSPoint)point fromView:(TestView *)other {
    assert(!other);
    conversions++;
    return NSMakePoint(point.x - self.offset.x, point.y - self.offset.y);
}
@end
@interface TestWindow : NSObject
@property(nonatomic) BOOL acceptsMouseMovedEvents, isKeyWindow;
@property(nonatomic) NSPoint mouseLocationOutsideOfEventStream;
@property(nonatomic) TestView *contentView;
@end
@implementation TestWindow @end

#ifdef REFERENCE
#define NSApp application
#define NSCursor TestCursor
#define NSEvent TestEvent
#define NSTimer TestTimer
#define NSView TestView
static double test_prepare(bool *hidden) {
#include "prepare.h"
    *hidden = start_hidden;
    return idle;
}
static void test_install(TestWindow *win, double idle, bool start_hidden) {
#include "install.h"
}
#else
double test_prepare(bool *hidden);
void test_install(TestWindow *win, double idle, bool start_hidden);
#endif

static void tick(TestWindow *win, bool key, bool active, NSPoint point, double time) {
    now = time;
    application.isActive = active;
    win.isKeyWindow = key;
    win.mouseLocationOutsideOfEventStream = point;
    timer(nil);
    putchar('0' + depth);
}

static void input(NSEventMask kind, double time) {
    now = time;
    if (mask & kind) {
        TestEvent *event = [TestEvent new];
        TestEvent *returned = monitor(event);
        assert(returned == event);
    }
    putchar('a' + depth);
}

static void setting(const char *key, const char *value) {
    if (value) setenv(key, value, 1);
    else unsetenv(key);
}

static void session(unsigned i) {
    static const char *const delays[] = {
        NULL, "", "0", "-0", "-1.7", "nan", "inf", "bad", "1", "3.5",
        "0.25", "  +1.75s", "1e-3", "0x1p-1", "9e1", "0.000001"
    };
    static const char *const starts[] = { NULL, "", "1", "0", "01", "1 ", " 1", "1" };
    static const NSEventMask inputs[] = {
        NSEventMaskLeftMouseDown, NSEventMaskRightMouseDown, NSEventMaskOtherMouseDown,
        NSEventMaskLeftMouseDragged, NSEventMaskRightMouseDragged, NSEventMaskOtherMouseDragged,
        NSEventMaskMouseMoved, NSEventMaskScrollWheel, NSEventMaskMouseEntered, NSEventMaskLeftMouseUp
    };
    setting("DM_CURSOR_HIDE", delays[i % 16]);
    setting("DM_CURSOR_HIDDEN", starts[i / 16 % 8]);
    double launch = (i & 64) ? 0.125 * i : 0;
    now = launch;
    reads = conversions = 0;
    depth = 0;
    mask = 0;
    bool hidden = false;
    printf("session %u ", i);
    double idle = test_prepare(&hidden);
    printf(" idle=%a hidden=%d", idle, hidden);
    assert(depth == hidden);
    __weak TestWindow *captured;
    @autoreleasepool {
        TestWindow *win = [TestWindow new];
        captured = win;
        TestView *view = [TestView new];
        view.offset = NSMakePoint(i + 4, -10);
        view.bounds = NSMakeRect(-4, 1, 80 + i, 60);
        win.contentView = view;
        @autoreleasepool { test_install(win, idle, hidden); }
        assert(win.acceptsMouseMovedEvents == (idle > 0));
        assert(!!timer == (idle > 0) && !!monitor == (idle > 0));
        if (idle > 0) {
            NSPoint inside = NSMakePoint(i + 8, 0), outside = NSMakePoint(i - 0.5, 1);
            double delay = isfinite(idle) ? idle : 1000.0;
            // Launch may precede activation and the first entry into the view.
            double deadline = launch + delay;
            tick(win, false, false, inside, launch);
            tick(win, true, false, inside, launch);
            tick(win, true, true, outside, launch);
            if (i & 128) input(NSEventMaskMouseMoved, launch);
            tick(win, true, true, inside, nextafter(deadline, launch));
            tick(win, true, true, inside, deadline);
            tick(win, true, true, inside, deadline + 1);
            tick(win, false, true, inside, deadline + 2);
            tick(win, true, true, inside, deadline + 3);
            tick(win, true, false, inside, deadline + 4);
            tick(win, true, true, inside, deadline + 5);
            tick(win, true, true, outside, deadline + 6);

            for (unsigned j = 0; j < 10; j++) {
                tick(win, true, true, inside, now + delay + 1);
                input(inputs[(j + i) % 10], now + 0.25);
                tick(win, true, true, inside, now + delay / 2);
                tick(win, true, true, inside, now + delay);
            }

            // Replacing the content view must change the conversion and hit test.
            TestView *replacement = [TestView new];
            replacement.offset = NSMakePoint(-8, 3);
            replacement.bounds = NSMakeRect(1, 4, 18, 22);
            win.contentView = nil;
            tick(win, true, true, inside, now + 0.25);
            win.contentView = replacement;
            NSPoint points[] = { NSMakePoint(-7, 7), NSMakePoint(11, 7),
                                 NSMakePoint(0, 29), NSMakePoint(0, 28.999) };
            for (unsigned j = 0; j < 32; j++) {
                unsigned k = (i * 13 + j * 7) ^ (i >> (j % 9));
                if ((k & 7) == 2) input(inputs[k % 10], now);
                tick(win, k & 4, k & 8, points[k % 4], now + 0.25);
            }
        }
    }
    // Release the two copied blocks in either order after the stack frame and
    // autorelease pool are gone. Only the timer should keep the window alive.
    @autoreleasepool { assert(!!captured == !!timer); }
    if (timer && (i & 256)) {
        monitor = nil;
        timer(nil);
    }
    timer = nil;
    @autoreleasepool { assert(!captured); }
    if (monitor) input(NSEventMaskScrollWheel, now + 1);
    monitor = nil;
    printf(" clock=%u converted=%u\n", reads, conversions);
}

int main(void) {
    application = [TestApp new];
    for (unsigned i = 0; i < 512; i++) @autoreleasepool { session(i); }
    return 0;
}
