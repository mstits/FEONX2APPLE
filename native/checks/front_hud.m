// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Foundation timers and formatting, simulated AppKit hierarchy and presentation clock.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <stdbool.h>
#include "front.h"

static uint64_t frames;
static double clock_s;
uint64_t mtl_present_count(void) { return frames; }
double CACurrentMediaTime(void) { return clock_s; }
void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    putchar('\n');
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)

static NSTimer *active;
@interface TestRunLoop : NSObject
+ (instancetype)mainRunLoop;
- (void)addTimer:(NSTimer *)timer forMode:(NSString *)mode;
@end
@implementation TestRunLoop
+ (instancetype)mainRunLoop { return [self new]; }
- (void)addTimer:(NSTimer *)timer forMode:(NSString *)mode {
    assert(!active.valid && timer.valid && timer.timeInterval == 1.0);
    assert([mode isEqual:NSRunLoopCommonModes]);
    active = timer;
    puts("timer");
}
@end

enum { NSViewMaxXMargin = 4, NSViewMinYMargin = 8, NSTextAlignmentCenter = 1 };
const CGFloat NSFontWeightSemibold = 0.3;
@interface NSFont : NSObject
+ (instancetype)monospacedDigitSystemFontOfSize:(CGFloat)size weight:(CGFloat)weight;
@end
@implementation NSFont
+ (instancetype)monospacedDigitSystemFontOfSize:(CGFloat)size weight:(CGFloat)weight {
    assert(size == 13 && weight == NSFontWeightSemibold);
    return [self new];
}
@end
@interface NSColor : NSObject
@property(nonatomic,readonly) id CGColor;
+ (instancetype)whiteColor;
+ (instancetype)colorWithWhite:(CGFloat)white alpha:(CGFloat)alpha;
@end
@implementation NSColor
+ (instancetype)whiteColor { return [self new]; }
+ (instancetype)colorWithWhite:(CGFloat)white alpha:(CGFloat)alpha {
    assert(white == 0 && alpha == 0.52);
    return [self new];
}
- (id)CGColor { return self; }
@end
@interface NSView : NSObject
@property(nonatomic) NSRect frame, bounds;
@property(nonatomic) BOOL wantsLayer, masksToBounds;
@property(nonatomic) CGFloat cornerRadius;
@property(nonatomic) NSUInteger autoresizingMask;
@property(nonatomic) id backgroundColor;
@property(nonatomic,readonly) NSView *layer;
@property(nonatomic) NSView *contentView, *child;
@property(nonatomic,weak) NSView *superview;
- (instancetype)initWithFrame:(NSRect)frame;
- (void)addSubview:(NSView *)view;
- (void)removeFromSuperview;
- (NSView *)hitTest:(NSPoint)p;
@end
@interface NSTextField : NSView
@property(nonatomic) NSColor *textColor;
@property(nonatomic) NSFont *font;
@property(nonatomic) NSInteger alignment;
@property(nonatomic,copy) NSString *stringValue;
+ (instancetype)labelWithString:(NSString *)s;
@end
@implementation NSTextField
+ (instancetype)labelWithString:(NSString *)s {
    assert([s isEqual:@"-- fps"]);
    NSTextField *field = [self new];
    field.stringValue = s;
    return field;
}
- (void)setStringValue:(NSString *)value {
    _stringValue = [value copy];
    printf("label %s\n", value.UTF8String);
}
@end

static __weak NSView *lastBadge;
static __weak NSTextField *lastLabel;
@implementation NSView
- (instancetype)initWithFrame:(NSRect)frame {
    self = [super init];
    self.frame = frame;
    return self;
}
- (void)addSubview:(NSView *)view {
    assert(!self.child && view);
    if ([view isKindOfClass:NSTextField.class]) {
        NSTextField *label = (NSTextField *)view;
        assert(label.font && label.textColor && label.alignment == NSTextAlignmentCenter);
        assert(NSEqualRects(label.frame, NSMakeRect(0, 3, 76, 18)));
        lastLabel = label;
    } else {
        assert([NSStringFromClass(view.class) isEqual:@"DmFpsBadgeView"]);
        assert(![view hitTest:NSMakePoint(13, 8)]);
        assert(view.wantsLayer && view.backgroundColor && view.masksToBounds);
        assert(view.cornerRadius == 6 && view.autoresizingMask == (NSViewMaxXMargin | NSViewMinYMargin));
        assert(view.child && view.child == lastLabel);
        NSRect r = view.frame;
        printf("badge %g %g %g %g\n", r.origin.x, r.origin.y, r.size.width, r.size.height);
        lastBadge = view;
    }
    view.superview.child = nil;
    view.superview = self;
    self.child = view;
}
- (void)removeFromSuperview {
    puts("remove");
    self.superview.child = nil;
    self.superview = nil;
}
- (NSView *)layer { return self; }
- (NSView *)hitTest:(NSPoint)p { (void)p; return self; }
@end
#define CAMetalLayer TestMetalLayer
@interface CAMetalLayer : NSObject
@property(nonatomic,copy) NSDictionary *developerHUDProperties;
@end
@implementation CAMetalLayer
- (void)setDeveloperHUDProperties:(NSDictionary *)props {
    assert(props.count == 1 && props[@"mode"]);
    _developerHUDProperties = [props copy];
    printf("layer %s\n", [props[@"mode"] UTF8String]);
}
@end
static NSView *g_win;
static CAMetalLayer *g_layer;
id test_win(void) { return g_win; }
id test_layer(void) { return g_layer; }

#ifdef REFERENCE
#define NSRunLoop TestRunLoop
#include "reference.h"
static void test_hud(bool next) {
#include "set_hud.inc"
}
static void test_fps(bool on) { fps_overlay_set(on); }
static int test_flags(void) { return hud_live_available() | (g_hud_on << 1) | (g_fps_on << 2); }
#else
void dm_mac_hud_env_init(void);
void dm_mac_hud_init(CAMetalLayer *);
void dm_mac_fps_init(void);
void test_hud(bool);
void test_fps(bool);
int test_flags(void);
#endif

static void tick(uint64_t n, double time) {
    assert(active.valid);
    frames = n;
    clock_s = time;
    [active fire];
    assert(active.valid);
}
static void run(int i) {
    const char *keys[] = { "MTL_HUD_ENABLED", "DM_METAL_HUD", "DM_HUD_PER_LAYER", "DM_WINDOW",
                           "DM_SHOW_FPS", "MTL_HUD_HIDE_METALFX_METRICS" };
    const char *values[] = { NULL, "", "0", "  -2tail", "1" };
    int x = i;
    for (int j = 0; j < 6; j++) {
        const char *s = values[x % 5];
        if (s) setenv(keys[j], s, 1);
        else unsetenv(keys[j]);
        x = j < 3 ? x / 5 : i / (j == 3 ? 7 : 13);
    }
    printf("session %d\n", i);
    dm_mac_hud_env_init();
    for (int j = 0; j < 6; j++) printf("[%s]", getenv(keys[j]) ?: "unset");
    putchar('\n');
    g_layer = [CAMetalLayer new];
    dm_mac_hud_init(i % 11 ? g_layer : nil);
    printf("initial %d\n", test_flags());
    dm_mac_hud_env_init();
    printf("again %d\n", test_flags());
    test_hud(true);
    printf("on %d\n", test_flags());
    test_hud(false);
    g_layer = nil;
    test_hud(i & 1);
    printf("no layer %d\n", test_flags());

    NSView *content = [NSView new];
    content.bounds = NSMakeRect(0, 0, i + 400, i * 3.5);
    NSView *window = [NSView new];
    if (i % 3) window.contentView = content;
    g_win = i % 7 ? window : nil;
    frames = i;
    clock_s = 0;
    dm_mac_fps_init();
    printf("fps %d %d\n", test_flags(), active.valid);
    window.contentView = content;
    g_win = window;
    test_fps(true);
    printf("show %d\n", test_flags());
    tick(i + 20, 0.05);
    tick(i + 55, 1.55);
    tick(i + 150, 2.55);
    tick(i, 3.55);
    tick(i + (i % 300), 4.23);
    tick(i, 0);
    tick(i + 1, 0.050001);
    tick(i + 2, 1.55);
    tick(UINT64_MAX, 2.55);
    tick(0, 3.55);
    tick(0, 4.55);
    clock_s = 0;
    test_fps(true);
    tick((uint64_t)i * 2 + 1, 0.4);
    window.contentView = nil;
    test_fps(true);
    assert(!active.valid && content.child);
    window.contentView = [NSView new];
    test_fps(true);
    assert(!content.child && window.contentView.child);
    tick(i * 5 + 1, 1.4);
    g_win = nil;
    test_fps(true);
    assert(!active.valid && !window.contentView.child);
    printf("no window %d\n", test_flags());
    g_win = window;
    test_fps(true);
    test_fps(false);
    test_fps(false);
    assert(!active.valid && !window.contentView.child);
    active = nil;
    g_win = nil;
    printf("hidden %d\n", test_flags());
}
int main(void) {
    // The first Metal device can be created before front_run.
    assert(getenv("MTL_HUD_ENABLED") && !strcmp(getenv("MTL_HUD_ENABLED"), "1"));
    assert(getenv("DM_HUD_PER_LAYER") && !strcmp(getenv("DM_HUD_PER_LAYER"), "1"));
    for (int i = 0; i < 625; i++) {
        @autoreleasepool { run(i); }
        assert(!lastBadge && !lastLabel);
    }
    return 0;
}
