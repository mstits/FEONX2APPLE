// Synthetic startup. The "guest" only records invocation of the saved entry
// pointer. The fake run loop can activate the app after the pool has drained.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>

#define NSApplication TestApp
#define NSWindow FixtureWindow
#define CAMetalLayer FixtureLayer
#define NSScreen FixtureScreen
#define NSColor FixtureColor

#ifdef REFERENCE
#include "front_mac_present.h"
#include "front_mac_input.h"
#endif

static int round_id, live_devices, live_windows, live_layers, focus_calls, run_calls;
static bool bad_title;
static const struct { const char *name; } profiles[] = {
    {"One"}, {"Two ∆"}, {"日本語"}, {"Title 7% 🐈"}, {NULL}, {"cut\xc3"}
};
const void *dm_game_cur(void) { return &profiles[bad_title ? 4 + round_id : round_id % 4]; }
#define DM_GAME_NAME profiles[round_id % 4].name
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define die(...) abort()
void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    putchar('\n');
}

enum {
    NSApplicationActivationPolicyRegular = 0,
    NSWindowStyleMaskTitled = 1, NSWindowStyleMaskClosable = 2, NSWindowStyleMaskResizable = 8,
    NSBackingStoreBuffered = 2,
    NSWindowCollectionBehaviorCanJoinAllSpaces = 1,
    NSWindowCollectionBehaviorFullScreenPrimary = 128,
    NSWindowCollectionBehaviorFullScreenAuxiliary = 256,
    NSFloatingWindowLevel = 3, NSNormalWindowLevel = 0,
};

@interface DmAppDelegate : NSObject @end
@implementation DmAppDelegate @end
@interface DmWinDelegate : NSObject @end
@implementation DmWinDelegate @end
@class TestApp;
static TestApp *NSApp;
@interface TestApp : NSObject
+ (instancetype)sharedApplication;
- (void)run;
@property(weak) DmAppDelegate *delegate;
- (BOOL)setActivationPolicy:(NSInteger)value;
- (void)activateIgnoringOtherApps:(BOOL)flag;
@end
@implementation TestApp
+ (instancetype)sharedApplication {
    if (!NSApp) NSApp = [TestApp new];
    puts("app");
    return NSApp;
}
- (void)run {
    assert(self.delegate);
    run_calls++;
    puts("run");
}
- (BOOL)setActivationPolicy:(NSInteger)value { printf("policy %ld\n", (long)value); return YES; }
- (void)activateIgnoringOtherApps:(BOOL)flag { assert(self.delegate); printf("activate %d\n", flag); }
@end
id test_app(void) { return NSApp; }

@interface Device : NSObject @end
@implementation Device
- (instancetype)init { if ((self = [super init])) live_devices++; return self; }
- (void)dealloc { live_devices--; }
@end
Device *MTLCreateSystemDefaultDevice(void) NS_RETURNS_RETAINED;
Device *MTLCreateSystemDefaultDevice(void) { puts("device"); return round_id % 13 ? [Device new] : nil; }

@interface CAMetalLayer : NSObject
@property(strong) Device *device;
@property double contentsScale;
+ (instancetype)layer;
@end
@implementation CAMetalLayer
+ (instancetype)layer { live_layers++; puts("layer"); return [self new]; }
- (void)dealloc { live_layers--; }
@end

@interface NSScreen : NSObject
+ (id)mainScreen;
@end
@implementation NSScreen
+ (id)mainScreen { return @"fallback"; }
@end
@interface NSColor : NSObject
+ (id)blackColor;
@end
@implementation NSColor
+ (id)blackColor { return @"black"; }
@end

@interface DmGameView : NSObject
@property BOOL pauseOnFocusLoss, keepOnTop, wantsLayer;
@property(copy) void (^syncKeepOnTop)(BOOL);
@property(strong) CAMetalLayer *layer;
- (instancetype)initWithFrame:(NSRect)frame;
- (void)fitDrawable;
@end
@implementation DmGameView
- (instancetype)initWithFrame:(NSRect)frame {
    assert(NSEqualRects(frame, NSMakeRect(0, 0, 1280, 720)));
    puts("view");
    return [super init];
}
- (void)fitDrawable {
    assert(self.layer && self.wantsLayer);
    printf("fit %g %d\n", self.layer.contentsScale, self.layer.device != nil);
}
@end

@interface NSWindow : NSObject
@property(weak) DmWinDelegate *delegate;
@property(copy) NSString *title;
@property(strong) id backgroundColor;
@property NSUInteger collectionBehavior;
@property NSInteger level;
@property(strong) DmGameView *contentView;
@property(strong) NSString *screen;
- (instancetype)initWithContentRect:(NSRect)r styleMask:(NSUInteger)mask backing:(NSUInteger)backing defer:(BOOL)defer;
- (double)backingScaleFactor;
- (void)center;
- (void)makeKeyAndOrderFront:(id)sender;
- (void)orderFrontRegardless;
@end
@implementation NSWindow
- (instancetype)initWithContentRect:(NSRect)r styleMask:(NSUInteger)mask backing:(NSUInteger)backing defer:(BOOL)defer {
    assert(NSApp.delegate && NSEqualRects(r, NSMakeRect(0, 0, 1280, 720)));
    if ((self = [super init])) {
        live_windows++;
        self.screen = round_id % 3 == 0 ? nil : @"initial";
    }
    printf("window %lu %lu %d\n", (unsigned long)mask, (unsigned long)backing, defer);
    return self;
}
- (void)dealloc { live_windows--; }
- (double)backingScaleFactor { return (round_id % 6 + 1) * 0.5; }
- (void)center { assert(self.delegate); puts("center"); }
- (void)makeKeyAndOrderFront:(id)sender { assert(!sender); puts("key"); }
- (void)orderFrontRegardless { puts("order"); }
@end

#ifdef REFERENCE
static NSWindow *g_win;
#else
static __weak NSWindow *g_win; // Rust must own the published window across pools.
#endif
static __weak CAMetalLayer *published;
#ifdef REFERENCE
static CAMetalLayer *g_layer;
static _Atomic int g_has_window;
static int g_focus_keep;
static void (^activation)(void);
static int test_published(bool reset) { return reset ? atomic_exchange(&g_has_window, 0) : g_has_window; }
static int test_focus(void) { return g_focus_keep; }
@interface LevelObserver : NSObject
- (void)syncWindowLevel;
@end
@implementation LevelObserver
- (void)syncWindowLevel { printf("sync %ld\n", (long)g_win.level); }
@end
static LevelObserver *g_cheats_panel;
#else
extern int test_published(bool reset);
extern int test_focus(void);
extern void sync_keep_on_top(bool on);
extern void feo_front_window(void (*guest)(void));
id test_window(void) { return g_win; }
void feo_front_set_window(NSWindow *win) { g_win = win; }
void feo_front_set_layer(CAMetalLayer *layer) { published = layer; }
void feo_sync_panel_level(void) { if (round_id % 3) printf("sync %ld\n", (long)g_win.level); }
static void (^activation)(void);
void test_dispatch(dispatch_queue_t queue, void *data, dispatch_function_t task) {
    assert(queue == dispatch_get_main_queue() && !activation);
    activation = ^{ task(data); };
}
#endif

bool test_hidden(void) { return (round_id % 7) < 3; }
double test_prepare(bool *hidden) { *hidden = test_hidden(); puts("prepare"); return round_id % 11 * 0.25; }
void test_cursor(NSWindow *win, double idle, bool hidden) {
    assert(win == g_win);
    printf("cursor %g %d\n", idle, hidden);
}
void front_hdr_layer_apply(CAMetalLayer *layer, int mode) {
#ifdef REFERENCE
    published = g_layer;
#endif
    assert(layer == published && !test_published(false));
    printf("hdr %d %d\n", mode, layer.device != nil);
}
void layer_opaque_sync(NSString *screen, int full) { printf("opacity %s %d\n", screen.UTF8String, full); }
void dm_mac_hud_init(CAMetalLayer *layer) {
    assert(layer == published);
    printf("hud %g\n", layer.contentsScale);
}
void place(NSWindow *win, DmGameView *view) {
    assert(win.contentView == view);
    win.screen = round_id % 5 == 1 ? nil : @"placed";
    puts("place");
}
void screen_refresh(NSString *s) { printf("refresh %s\n", s.UTF8String); }
void dm_mac_fps_init(void) {
    assert(test_published(false) && g_win.contentView.layer == published);
    puts("fps");
}
void occlusion(NSWindow *win) { assert(win == g_win && activation); puts("occlusion"); }
void test_menu(TestApp *app, DmGameView *view, NSString *title, int top, int strict) {
    assert(app == NSApp && view == g_win.contentView);
    assert([g_win.title isEqual:title] && [g_win.backgroundColor isEqual:@"black"]);
    printf("menu %s %d %d %d %d %d %ld %lu\n", title.UTF8String, top, strict,
        test_focus(), view.pauseOnFocusLoss, view.keepOnTop,
        (long)g_win.level, (unsigned long)g_win.collectionBehavior);
}
void startup(NSWindow *win) { assert(win == g_win); puts("fullscreen"); }
void test_devices(NSWindow *win) { assert(win == g_win); puts("devices"); }
void lifecycle(NSWindow *win, DmGameView *view) {
    assert(win == g_win && view == win.contentView);
    puts("lifecycle");
}

static void (*guest_fn)(void);
static void *(*entry)(void *);
static void *context;
static int invocations;
static void guest_a(void) { invocations++; puts("a"); }
static void guest_b(void) { invocations++; puts("b"); }
typedef struct { void (*fn)(void); } guest_arg;
void *guest_tramp(void *arg) {
    void (*fn)(void) = ((guest_arg *)arg)->fn;
    assert(fn && fn == guest_fn);
    fn();
    return NULL;
}
int test_thread(pthread_t *thread, const pthread_attr_t *attributes, void *(*start)(void *), void *arg) {
    size_t stack = 0;
    assert(thread && !entry && !pthread_attr_getstacksize(attributes, &stack) && stack == (64u << 20));
    entry = start;
    context = arg;
    printf("spawn %zu\n", stack);
    return 0;
}

#ifdef REFERENCE
#define dispatch_async(queue, fn) do { assert((queue) == dispatch_get_main_queue() && !activation); activation = fn; } while (0)
#define pthread_create test_thread
static void feo_front_window(void (*guest)(void)) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        bool start_hidden;
        double idle = test_prepare(&start_hidden);
#include "reference.inc"
        [NSApp run];
    }
}
#endif

static void env(const char *key, const char *value) {
    assert(!(value ? setenv(key, value, 1) : unsetenv(key)));
}
static void round_trip(int i) {
    printf("round %d\n", i);
    const char *top[] = {NULL, "0", "1", "spaces", "-2", "", "Spaces", "  +1suffix"};
    const char *fs[] = {NULL, "0", "1", "", "00", "false"};
    const char *keep[] = {NULL, "0", "1", NULL, "", "  -3", "bad", NULL};
    env("DM_WINDOW_TOP", top[i % 8]);
    env("DM_FULLSCREEN", fs[(i / 8) % 6]);
    env("DM_FOCUS_KEEP", keep[(i / 48) % 8]);
    env("DM_PAUSE_ON_FOCUS_LOSS", i >= 384 ? "1" : (i % 3 ? "0" : NULL));
    env("DM_KEYS", i % 11 == 2 ? "x" : (i % 4 == 0 ? "" : NULL));
    env("DM_CTL", i % 7 == 3 ? "x" : NULL);
    env("DM_PAD_BACKGROUND", i % 5 == 1 ? "-3" : NULL);
    guest_fn = i % 2 ? guest_a : guest_b;
#ifdef REFERENCE
    g_cheats_panel = i % 3 ? [LevelObserver new] : nil;
#endif
    feo_front_window(guest_fn);
    assert(run_calls == i + 1);
    assert(g_win.delegate && NSApp.delegate && g_win.contentView.layer == published && published);
    assert(live_windows == 1 && live_layers == 1 && live_devices == (i % 13 != 0));
    assert(entry && activation);
    entry(context);
    entry = NULL;
    activation();
    activation = nil;
    for (int j = 0; j < 2; ++j) {
        BOOL on = (i + j) % 2;
#ifdef REFERENCE
        g_win.contentView.syncKeepOnTop(on);
#else
        sync_keep_on_top(on);
#endif
        assert(g_win.level == (on ? NSFloatingWindowLevel : NSNormalWindowLevel));
    }
    g_win.contentView.syncKeepOnTop = nil;
    focus_calls += test_focus() != 0;
    assert(test_published(true));
}

int main(int argc, char **argv) {
    bad_title = argc == 2 && strcmp(argv[1], "bad-title") == 0;
    @autoreleasepool {
        for (round_id = 0; round_id < (bad_title ? 2 : 768); ++round_id)
            @autoreleasepool { round_trip(round_id); }
        assert(invocations == round_id);
        if (!bad_title) assert(focus_calls > 0 && focus_calls < round_id);
    }
}
