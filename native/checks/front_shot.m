// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Real graphics and file I/O, deterministic scheduling and AppKit doubles.
#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#define DM_GAME_PROFILE_IMPL
#define DM_LOG_IMPL
#include "dm.h"
#include "front.h"
#include <assert.h>
#include <errno.h>
#include <unistd.h>

static int session, worker, attempts, collisions;
static NSMutableArray<dispatch_block_t> *ready, *expiry, *cancel;
@interface TestThread : NSObject
+ (BOOL)isMainThread;
@end
@implementation TestThread
+ (BOOL)isMainThread { return !worker; }
@end
@interface TestDate : NSObject
+ (NSDate *)date;
@end
@implementation TestDate
+ (NSDate *)date { return [NSDate dateWithTimeIntervalSinceReferenceDate:session * 123456]; }
@end
NSString *test_home(void) { return @"home"; }
const char *dm_game_app_title_id(void) { return "0123456789abcdef"; }
void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    putchar('\n');
}
static void enqueue(dispatch_queue_t q, dispatch_block_t block) {
    BOOL background = q != dispatch_get_main_queue();
    assert(!background || q == dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0));
    [ready addObject:^{ worker = background; block(); worker = 0; }];
}
uint64_t test_time(uint64_t now, int64_t ns) { assert(!now); return ns; }
static void enqueue_after(uint64_t time, dispatch_queue_t q, dispatch_block_t block) {
    assert(q == dispatch_get_main_queue());
    assert(time == 2200000000 || time == 3000000000);
    [(time == 2200000000 ? expiry : cancel) addObject:block];
}
void test_async_f(dispatch_queue_t q, void *data, dispatch_function_t fn) {
    enqueue(q, ^{ fn(data); });
}
void test_after_f(uint64_t time, dispatch_queue_t q, void *data, dispatch_function_t fn) {
    enqueue_after(time, q, ^{ fn(data); });
}
static void drain(NSMutableArray<dispatch_block_t> *jobs) {
    while (jobs.count) @autoreleasepool {
        dispatch_block_t next = jobs.firstObject;
        [jobs removeObjectAtIndex:0];
        next();
    }
}

enum {
    NSViewWidthSizable = 2, NSViewHeightSizable = 16, NSViewMinXMargin = 1,
    NSViewMaxXMargin = 4, NSViewMinYMargin = 8, NSViewMaxYMargin = 32,
    NSTextAlignmentCenter = 1, NSProgressIndicatorStyleBar = 0
};
typedef CGFloat NSFontWeight;
const NSFontWeight NSFontWeightSemibold = 0.3, NSFontWeightRegular = 0;
typedef NSObject NSMenuItem;
@interface NSColor : NSObject
@property(readonly) id CGColor;
+ (instancetype)whiteColor;
+ (instancetype)colorWithWhite:(double)white alpha:(double)alpha;
@end
@implementation NSColor
- (id)CGColor { return self; }
+ (instancetype)whiteColor { return [self new]; }
+ (instancetype)colorWithWhite:(double)white alpha:(double)alpha {
    printf("gray %g %g\n", white, alpha);
    return [self new];
}
@end

@interface NSView : NSObject
@property(nonatomic) NSRect frame;
@property(nonatomic,readonly) NSRect bounds;
@property(nonatomic) BOOL wantsLayer, translatesAutoresizingMaskIntoConstraints;
@property(nonatomic) NSUInteger autoresizingMask;
@property(nonatomic) CGFloat alphaValue, cornerRadius;
@property(nonatomic) id backgroundColor;
@property(nonatomic) NSMutableArray *children;
@property(nonatomic,weak) NSView *parent, *window, *firstResponder;
@property(nonatomic) NSView *contentView;
@property(nonatomic,readonly) NSView *layer, *animator, *leadingAnchor, *trailingAnchor;
@property(nonatomic,readonly) NSView *centerYAnchor, *heightAnchor, *bottomAnchor;
- (instancetype)initWithFrame:(NSRect)r;
- (void)addSubview:(NSView *)v;
- (void)removeFromSuperview;
- (NSView *)hitTest:(NSPoint)p;
- (BOOL)makeFirstResponder:(NSView *)v;
- (id)constraintEqualToAnchor:(NSView *)v constant:(double)gap;
- (id)constraintEqualToAnchor:(NSView *)v;
- (id)constraintEqualToConstant:(double)value;
@end
@implementation NSView
- (instancetype)initWithFrame:(NSRect)r {
    self = [super init];
    self.frame = r;
    return self;
}
- (NSRect)bounds { return self.frame; }
- (NSView *)hitTest:(NSPoint)p { (void)p; return self; }
- (void)addSubview:(NSView *)v {
    assert(!worker && v);
    NSRect f = v.frame;
    printf("add %s %g %g %g %g %lu %g %g\n", NSStringFromClass(v.class).UTF8String,
           f.origin.x, f.origin.y, f.size.width, f.size.height, (unsigned long)v.autoresizingMask,
           v.alphaValue, v.cornerRadius);
    if ([NSStringFromClass(v.class) isEqual:@"DmShotOverlay"]) {
        assert(![v hitTest:NSMakePoint(9, 11)]);
        assert(v.wantsLayer && v.backgroundColor);
    }
    if (!self.children) self.children = [NSMutableArray array];
    [self.children addObject:v];
    v.parent = self;
}
- (void)removeFromSuperview {
    printf("remove %s\n", NSStringFromClass(self.class).UTF8String);
    [self.parent.children removeObject:self];
}
- (BOOL)makeFirstResponder:(NSView *)v {
    assert(v == self.contentView);
    self.firstResponder = v;
    puts("focus");
    return YES;
}
- (NSView *)layer { return self; }
- (NSView *)animator { return self; }
- (NSView *)leadingAnchor { return self; }
- (NSView *)trailingAnchor { return self; }
- (NSView *)heightAnchor { return self; }
- (NSView *)bottomAnchor { return self; }
- (NSView *)centerYAnchor { return self; }
- (id)constraintEqualToAnchor:(NSView *)v constant:(double)gap {
    assert(v); printf("gap %g\n", gap); return self;
}
- (id)constraintEqualToAnchor:(NSView *)v { assert(v); return self; }
- (id)constraintEqualToConstant:(double)value { printf("height %g\n", value); return self; }
@end
#define NSLayoutConstraint TestLayoutConstraint
@interface NSLayoutConstraint : NSObject
+ (void)activateConstraints:(NSArray *)list;
@end
@implementation NSLayoutConstraint
+ (void)activateConstraints:(NSArray *)list { assert(list.count == 6); }
@end
@interface NSStackView : NSView
@property(nonatomic) double spacing;
+ (instancetype)stackViewWithViews:(NSArray *)views;
@end
@implementation NSStackView
+ (instancetype)stackViewWithViews:(NSArray *)views {
    assert(views.count == 2);
    NSStackView *v = [self new];
    v.children = [views mutableCopy];
    return v;
}
- (void)setSpacing:(double)value { _spacing = value; printf("spacing %g\n", value); }
@end
@interface NSAnimationContext : NSObject
@property(nonatomic) double duration;
+ (void)runAnimationGroup:(void (^)(NSAnimationContext *))group completionHandler:(dispatch_block_t)done;
@end
@implementation NSAnimationContext
+ (void)runAnimationGroup:(void (^)(NSAnimationContext *))group completionHandler:(dispatch_block_t)done {
    NSAnimationContext *c = [self new];
    group(c);
    printf("animate %g\n", c.duration);
    done();
}
@end
@interface NSFont : NSObject
+ (instancetype)monospacedDigitSystemFontOfSize:(double)size weight:(double)weight;
@end
@implementation NSFont
+ (instancetype)monospacedDigitSystemFontOfSize:(double)size weight:(double)weight {
    printf("font %g %g\n", size, weight); return [self new];
}
@end
@interface NSTextField : NSView
@property(nonatomic) NSInteger alignment;
@property(nonatomic) NSColor *textColor;
@property(nonatomic) NSFont *font;
@property(nonatomic) NSString *stringValue;
+ (instancetype)labelWithString:(NSString *)s;
@end
@implementation NSTextField
+ (instancetype)labelWithString:(NSString *)s { assert(!s.length); return [self new]; }
- (void)setStringValue:(NSString *)s {
    _stringValue = s;
    assert(self.alignment == NSTextAlignmentCenter && self.textColor && self.font);
    printf("text %s\n", s.UTF8String);
}
@end
@interface NSProgressIndicator : NSView
@property(nonatomic) NSUInteger style;
@property(nonatomic) BOOL indeterminate;
@property(nonatomic) double minValue, maxValue, doubleValue;
@end
@implementation NSProgressIndicator
- (void)setDoubleValue:(double)value {
    _doubleValue = value;
    assert(self.style == NSProgressIndicatorStyleBar && !self.indeterminate && !self.minValue);
    printf("progress %.17g %.17g\n", value, self.maxValue);
}
@end
@interface NSWorkspace : NSObject
+ (instancetype)sharedWorkspace;
- (BOOL)openURL:(NSURL *)url;
@end
@implementation NSWorkspace
+ (instancetype)sharedWorkspace { return [self new]; }
- (BOOL)openURL:(NSURL *)url {
    assert(url.isFileURL && [NSFileManager.defaultManager fileExistsAtPath:url.path]);
    printf("reveal %s\n", url.lastPathComponent.UTF8String);
    return YES;
}
@end
typedef NSView NSImageView;
NSTextField *feo_hq_label(NSString *s, double size, NSFontWeight weight, NSColor *c, int wrap) {
    assert(weight == NSFontWeightSemibold && c && !wrap);
    printf("toast %s %g\n", s.UTF8String, size);
    return [NSTextField new];
}
NSImageView *feo_hq_glyph(NSString *symbol, NSString *fallback, double size, NSColor *c) {
    assert([symbol isEqual:@"camera.fill"] && [fallback isEqual:@"camera"] && c);
    printf("glyph %g\n", size);
    return [NSImageView new];
}
void fade(NSView *v, bool visible, double duration) {
    assert(v && !worker);
    if (visible) v.alphaValue = 0;
    [NSAnimationContext runAnimationGroup:^(NSAnimationContext *c) {
        c.duration = duration;
        v.animator.alphaValue = visible ? 1 : 0;
    } completionHandler:^{ if (!visible) [v removeFromSuperview]; }];
}
void hq_fade(NSView *v, bool visible) { fade(v, visible, 0.18); }

static NSView *g_win, *g_layer;
NSView *test_window(void) { return g_win; }
NSView *test_layer(void) { return g_layer; }
static void (*capture)(void *, void *);
static void *context;
static uint64_t capture_id = 0x100000000;
static void finish(CGImageRef image) {
    assert(capture);
    void (*cb)(void *, void *) = capture;
    capture = NULL;
    cb((void *)image, context);
}
uint64_t dm_gfx_capture_next(void (*cb)(void *, void *), void *ctx) {
    assert(!worker && cb);
    if (capture) finish(NULL);
    capture = cb; context = ctx;
    printf("request %zu\n", (size_t)ctx);
    return ++capture_id;
}
void dm_gfx_capture_cancel(uint64_t token) {
    assert(!worker);
    printf("cancel %llu\n", token);
    if (capture && token == capture_id) finish(NULL);
}
CFURLRef test_file_url(CFAllocatorRef alloc, const UInt8 *bytes, CFIndex n, Boolean dir) {
    assert(worker && !alloc && n > 0 && !dir);
    if (session % 53 == 4) return NULL;
    return CFURLCreateFromFileSystemRepresentation(alloc, bytes, n, dir);
}
CGImageDestinationRef test_destination(CFURLRef url, CFStringRef type, size_t count, CFDictionaryRef options) {
    assert(worker && url && count == 1 && !options);
    assert(CFEqual(type, CFSTR("public.png")));
    if (session % 47 == 5) return NULL;
    return CGImageDestinationCreateWithURL(url, type, count, options);
}
Boolean test_finalize(CGImageDestinationRef dst) {
    assert(worker);
    Boolean ok = CGImageDestinationFinalize(dst);
    assert(ok);
    return session % 19 ? ok : false;
}
int test_link(const char *src, const char *dst) {
    assert(worker && strstr(src, ".dm-shot-") && strstr(src, ".tmp.png"));
    ++attempts;
    if (session % 17 == 1) { errno = EACCES; return -1; }
    if (attempts <= collisions) { errno = EEXIST; return -1; }
    return link(src, dst);
}

#ifdef REFERENCE
#define hq_label feo_hq_label
#define hq_glyph feo_hq_glyph
#define NSHomeDirectory test_home
#define NSThread TestThread
#define NSDate TestDate
#define dispatch_async enqueue
#define dispatch_after enqueue_after
#define dispatch_time test_time
#define CFURLCreateFromFileSystemRepresentation test_file_url
#define CGImageDestinationCreateWithURL test_destination
#define CGImageDestinationFinalize test_finalize
#define link test_link
#include "reference.h"
static DmShotTarget *shot_target(void) { return g_shot_target = [DmShotTarget new]; }
#else
@interface DmShotTarget : NSObject
- (void)takeScreenshot:(NSMenuItem *)item;
- (void)showScreenshots:(NSMenuItem *)item;
@end
DmShotTarget *shot_target(void);
void front_mac_screenshot_take(void);
void front_web_attach(NSView *view);
void front_web_detach(NSView *view);
#endif

static void hook(const char *s, long done, long total) {
    assert(!worker);
    printf("hook %s %ld %ld\n", s ?: "-", done, total);
}
static void progress_test(void) {
    char title[80];
    snprintf(title, sizeof title, "Step %d — preparing", session);
    worker = 1;
    g_layer = nil;
    front_progress("ignored", 0, 1);
    assert(!ready.count);
    g_layer = g_win;
    long done = session % 11 ? session * 654321L : LONG_MAX;
    long total = session % 7 ? session * 900001L : -3;
    front_progress(title, done, total);
    front_progress("Stage 2", -session, 0);
    front_progress(NULL, 0, 0);
    front_progress_hook = hook;
    front_progress(title, -done, total);
    front_progress(NULL, 0, 0);
    front_progress_hook = NULL;
    memset(title, 0, sizeof title);
    worker = 0;
    assert(ready.count == 5);
    drain(ready);
    assert(!g_win.contentView.children.count);
}
static void web_test(void) {
    NSView *web = [NSView new], *content = g_win.contentView;
    front_web_attach(web);
    assert(web.parent == content && NSEqualRects(web.frame, content.bounds));
    if (session % 3) web.window = g_win;
    g_win.firstResponder = session % 2 ? web : content;
    front_web_detach(web);
    if (web.window) assert(g_win.firstResponder == content);
    [web removeFromSuperview];
}
static void capture_test(DmShotTarget *target) {
    const char *dir = session % 13 == 0 ? "blocked/album" : session % 5 ? "album café" : "";
    setenv("DM_ALBUM_DIR", dir, 1);
    if (session % 13 && session % 7 == 0) [target showScreenshots:nil];
    attempts = 0;
    collisions = session % 31 ? session % 8 : 999;
    if (session % 2) {
        worker = 1;
        front_mac_screenshot_take();
        worker = 0;
        assert(ready.count == 1 && !capture);
        drain(ready);
    } else [target takeScreenshot:nil];
    assert(capture);
    if (session % 4 == 2) [target takeScreenshot:nil];
    if (session % 11 == 3) finish(NULL);
    else if (session % 11 != 2) {
        size_t w = 2 + session % 31, h = 3 + session % 47;
        CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
        CGContextRef ctx = CGBitmapContextCreate(NULL, w, h, 8, w * 4, cs, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
        CGColorSpaceRelease(cs);
        assert(ctx);
        CGContextSetRGBFillColor(ctx, session / 383., .25, .5, 1);
        CGContextFillRect(ctx, CGRectMake(0, 0, w, h));
        CGImageRef image = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        finish(image);
        CGImageRelease(image); // The worker must own its own reference.
    }
    drain(ready);
    drain(expiry);
    drain(cancel);
    drain(ready);
    drain(expiry);
    printf("attempts %d\n", attempts);
    assert(!capture && !g_win.contentView.children.count && attempts <= 999);
}
int main(void) {
    @autoreleasepool {
        ready = [NSMutableArray array];
        expiry = [NSMutableArray array];
        cancel = [NSMutableArray array];
        DmShotTarget *target = shot_target();
        assert(target);
        front_mac_screenshot_take();
        assert(!capture);
        assert([NSFileManager.defaultManager createFileAtPath:@"blocked" contents:nil attributes:nil]);
        for (session = 0; session < 384; ++session) @autoreleasepool {
            printf("session %d\n", session);
            g_win = [NSView new];
            NSRect r = NSMakeRect(1, 2, 300.5 + session * 10, 250 + session * 7);
            g_win.contentView = [[NSView alloc] initWithFrame:r];
            progress_test();
            web_test();
            capture_test(target);
        }
    }
    return 0;
}
