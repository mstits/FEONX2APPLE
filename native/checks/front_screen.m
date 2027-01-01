// SPDX-License-Identifier: MIT
// Simulate startup screen selection without loading AppKit.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>

static int enumerations, selected, moves, fits, logs;
static NSPoint movedTo;
static double scale;

@interface ScreenDouble : NSObject
@property NSDictionary *deviceDescription;
@property NSString *localizedName;
@property NSRect visible;
@property double scale;
@property int index;
+ (NSArray<ScreenDouble *> *)screens;
- (NSRect)visibleFrame;
@end

static NSArray<ScreenDouble *> *displays;

@implementation ScreenDouble
+ (NSArray<ScreenDouble *> *)screens {
    ++enumerations;
    return displays;
}
- (NSRect)visibleFrame {
    assert(selected < 0 && !moves);
    selected = _index;
    return _visible;
}
@end

@interface WindowDouble : NSObject
@property NSRect frame;
- (void)setFrameOrigin:(NSPoint)point;
- (double)backingScaleFactor;
@end

@implementation WindowDouble
- (void)setFrameOrigin:(NSPoint)point {
    assert(selected >= 0 && !moves && !fits);
    ++moves;
    movedTo = point;
    scale = displays[selected].scale;
    printf("move %d %a %a\n", selected, point.x, point.y);
}
- (double)backingScaleFactor {
    assert(fits == 1);
    return scale;
}
@end

@interface DmGameView : NSObject
- (void)fitDrawable;
@end

@implementation DmGameView
- (void)fitDrawable {
    assert(moves == 1 && !fits);
    ++fits;
    printf("fit %a\n", scale);
}
@end

void dm_log(const char *format, ...) {
    assert(fits == moves);
    ++logs;
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    puts("");
}

#ifdef REFERENCE
#include "front_mac_present.h"
#define NSScreen ScreenDouble
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
static void place_window(WindowDouble *win, DmGameView *v) {
#include "screen.inc"
}
#else
extern void place_window(WindowDouble *, DmGameView *);
#endif

static void trial(int number) {
    // Each row below runs with 16 desktop geometries and DPI combinations.
    const int layout = number / 32;
    const int row = number % 32;
    const double scales[] = { 2, 1, 1.25, 1.5, 2.25, 3 };
    const unsigned ids[] = { 100 + (unsigned)layout, 42, UINT32_MAX, 0, 42, 17 };
    NSString *names[] = {
        @"Studio \u00c9cran", @"Studio Wide", @"TV #bad 4294967296", nil,
        @"\u753b\u9762 100% 'external'", @"#4294967296 -7"
    };
    NSMutableArray *screens = [NSMutableArray new];
    for (int i = 0; i < 6; ++i) {
        ScreenDouble *screen = [ScreenDouble new];
        screen.index = i;
        if (i != 3) screen.deviceDescription = @{@"NSScreenNumber": @(ids[i])};
        screen.localizedName = names[i];
        screen.visible = NSMakeRect(
            (i - 3) * 1441.25 + layout * 0.5 + row * 2.75, (layout - 8) * 317.75 + i,
            1001.5 + layout * 73 + i * 11, 647.25 + layout * 29 + i * 33
        );
        screen.scale = scales[(i + layout) % 6];
        [screens addObject:screen];
    }
    displays = screens;
    char first_id[32];
    snprintf(first_id, sizeof first_id, "%u", ids[0]);
    const struct {
        const char *value;
        int expected;
    } queries[] = {
        {NULL, -1}, {"", -1}, {first_id, 0}, {"42", 1},
        {"4294967295", 2}, {"0", -1}, {"0000042", 1}, {"4294967296", -1},
        {"#0", 0}, {"#0004", 4}, {"#3", 3}, {"#5", 5},
        {"#6", -1}, {"#4294967296", -1}, {"#bad", 2}, {"#", 2},
        {"sTuDiO", 0}, {"wIdE", 1}, {"\u00c9CRan", 0}, {"\u00e9cran", -1},
        {"\u753b\u9762", 4}, {"100%", 4}, {"'ExTeRnAl'", 4}, {"-7", 5},
        {"99", -1}, {" ", 0}, {"#1", -1}, {"TV", -1},
        {"99999999999999999999999999999", -1}, {"#01", 1},
        {"unmatched", -1}, {"017", 5}
    };
    _Static_assert(sizeof queries / sizeof queries[0] == 32, "screen query matrix");
    if (row == 26) displays = @[];
    if (row == 27) displays = nil;

    const char *query = queries[row].value;
    const int expected = queries[row].expected;
    if ((query ? setenv("DM_SCREEN", query, 1) : unsetenv("DM_SCREEN")) != 0) abort();
    WindowDouble *win = [WindowDouble new];
    win.frame = NSMakeRect(25, -17, 899 + (layout % 5) * 271.25, 603.5 + layout * 43);
    selected = -1;
    enumerations = moves = fits = logs = 0;
    scale = 1;
    printf("trial %d\n", number);
    place_window(win, [DmGameView new]);
    assert(enumerations == (query && *query));
    assert(logs == enumerations && selected == expected);
    assert(moves == (expected >= 0) && fits == moves);
    if (expected >= 0) {
        NSRect area = displays[expected].visible;
        assert(movedTo.x == floor(NSMidX(area) - NSWidth(win.frame) / 2));
        assert(movedTo.y == floor(NSMidY(area) - NSHeight(win.frame) / 2));
    }
    displays = nil;
}

int main(void) {
    for (int i = 0; i < 512; ++i) @autoreleasepool {
        trial(i);
    }
    return 0;
}
