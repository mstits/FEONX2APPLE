// Synthetic AppKit stand-ins. Avoid colliding with any real classes
// Foundation loads indirectly, such as QuartzCore's CAMetalLayer.
#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#include <assert.h>
#include <math.h>
#include <signal.h>
#include <stdatomic.h>
#include <unistd.h>
#include "front_mac_present.h"

#define CAMetalLayer FixtureMetalLayer
#define NSApplication FixtureApplication
#define NSEvent FixtureEvent
#define NSMenuItem FixtureMenuItem
#define NSWindow FixtureWindow
#define NSView FixtureView

typedef struct { uint32_t id; float x, y; } dm_touch;
typedef NSUInteger NSApplicationTerminateReply;
enum { NSTerminateNow = 1, NSTerminateLater = 2,
       NSEventPhaseBegan = 1, NSEventPhaseEnded = 8, NSEventPhaseCancelled = 16,
       NSControlStateValueOn = 1, NSControlStateValueOff = 0 };

@interface NSEvent : NSObject
@property NSPoint locationInWindow;
@property NSUInteger phase;
@property CGFloat magnification;
@end
@implementation NSEvent @end

@interface NSMenuItem : NSObject
@property SEL action;
@property NSInteger state;
@end
@implementation NSMenuItem @end

@interface CAMetalLayer : NSObject
@property CGFloat contentsScale;
@property CGSize drawableSize;
@end
@implementation CAMetalLayer @end

@interface NSWindow : NSObject
@property BOOL isKeyWindow, miniaturized, full;
@property CGFloat backingScaleFactor;
@property(strong) id screen;
@end
@implementation NSWindow @end

@interface NSView : NSObject
@property NSRect bounds;
@property(strong) NSWindow *window;
@property(strong) id layer;
@end
@implementation NSView
- (NSPoint)convertPoint:(NSPoint)p fromView:(id)src {
    assert(!src);
    return NSMakePoint(p.x + 2, p.y - 3);
}
- (NSSize)convertSizeToBacking:(NSSize)s {
    CGFloat k = self.window.backingScaleFactor;
    return NSMakeSize(s.width * k, s.height * k);
}
- (void)setFrameSize:(NSSize)s {
    self.bounds = NSMakeRect(0, 0, s.width, s.height);
    puts("base.frame");
}
- (void)viewDidChangeBackingProperties { puts("base.backing"); }
@end

@protocol NSWindowDelegate @end
@protocol NSApplicationDelegate @end
@interface NSApplication : NSObject @end
static int replies, requests;
@implementation NSApplication
- (void)terminate:(id)sender { assert(!sender); requests++; puts("terminate"); }
- (void)replyToApplicationShouldTerminate:(BOOL)yes { assert(yes); replies++; puts("reply"); }
@end
NSApplication *NSApp;

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
}
void dm_fstep_settle(void) { puts("settle"); }
static CGSize pixels;
int win_fullscreen(NSWindow *w) { return w.full; }
CGSize screen_native_pixels(id screen) { assert(screen); puts("native"); return pixels; }
static int muted, motion, g_merge;
static struct { int kbd_on; } g_in;
int dm_audio_muted(void) { return muted; }
void dm_audio_mute_set(int on) { printf("mute %d\n", muted = on); }
void mute_save_choice(int on) { printf("save %d\n", on); }
int dm_stick_motion_enabled(void) { return motion; }
void dm_stick_motion_set(int on) { printf("motion %d\n", motion = on); }
void pads_reassign(void) { puts("reassign"); }
bool merged(void) { return g_merge != 0; }
bool keyboard_enabled(void) { return g_in.kbd_on != 0; }
void sync_keep_on_top(bool on) { printf("top %d\n", on); }

void dm_touch_set(const dm_touch *points, int n) {
    assert(n == 0 || n == 1 || n == 2);
    printf("touch %d", n);
    for (int i = 0; i < n; i++) printf(" %u:%a,%a", points[i].id, points[i].x, points[i].y);
    putchar('\n');
}
void front_controllers_mouse(const dm_touch *point) {
    printf("controller ");
    dm_touch_set(point, point != NULL);
}

static void (^pending)(void), (^timer)(void);
static void (*unlock)(void);
static int locked, stack_ready;
void testPerformBlock(CFRunLoopRef loop, CFStringRef mode, void (^block)(void)) {
    assert(loop == CFRunLoopGetMain() && mode == kCFRunLoopCommonModes && !pending);
    pending = [block copy];
    puts("scheduled");
}
static void drain(void) {
    void (^block)(void) = pending;
    pending = nil;
    assert(block);
    block();
}
uint64_t test_time(uint64_t now, int64_t delta) {
    assert(now == DISPATCH_TIME_NOW && delta == 15000000000);
    return 73;
}
static void schedule(uint64_t when, dispatch_queue_t q, void (^body)(void)) {
    assert(when == 73 && q == dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0) && !timer);
    timer = [body copy];
    puts("timer");
}
void test_after_f(uint64_t when, dispatch_queue_t q, void *arg, void (*body)(void *)) {
    schedule(when, q, ^{ body(arg); });
}
int dm_oe_request_exit(void (*done)(void)) {
    if (locked) unlock = done;
    printf("exit %d\n", locked);
    return locked;
}
int test_stack(const stack_t *s, stack_t *old) {
    assert(!old && s->ss_sp && s->ss_size == 65536 && s->ss_flags == 0);
    stack_ready = 1;
    puts("stack");
    return 0;
}
int test_pause(void);
static void guest(void) { assert(stack_ready); puts("guest"); }
void sync_hold(void);

#ifdef REFERENCE
static int g_mouse_down;
static _Atomic int g_fs_entering, g_fs_exiting;
static void (^g_sync_hold)(void);
#define CFRunLoopPerformBlock testPerformBlock
#define dispatch_after schedule
#define dispatch_time test_time
#define pause test_pause
#define sigaltstack(...) test_stack(__VA_ARGS__)
#include "reference.h"
static int current_owner(void) { return g_mouse_down; }
#else
extern int current_owner(void);
extern void register_view_classes(void);
extern void front_picture_shape(int, int);
extern _Atomic int G_FS_ENTERING, G_FS_EXITING, G_QUIT_WAITING;
#define g_fs_entering G_FS_ENTERING
#define g_fs_exiting G_FS_EXITING
#define g_quit_waiting G_QUIT_WAITING
typedef struct { void (*fn)(void); } guest_arg;
extern void *guest_tramp(void *);

@interface DmGameView : NSView
@property BOOL pauseOnFocusLoss, keepOnTop;
- (BOOL)touchPoint:(NSEvent *)event into:(dm_touch *)out;
- (void)mouseDown:(NSEvent *)e;
- (void)mouseDragged:(NSEvent *)e;
- (void)mouseUp:(NSEvent *)e;
- (void)rightMouseDown:(NSEvent *)e;
- (void)rightMouseDragged:(NSEvent *)e;
- (void)rightMouseUp:(NSEvent *)e;
- (void)magnifyWithEvent:(NSEvent *)event;
- (void)fitDrawable;
- (void)togglePauseOnFocusLoss:(NSMenuItem *)item;
- (void)toggleKeepOnTop:(NSMenuItem *)item;
- (void)toggleMuteSound:(NSMenuItem *)item;
- (void)toggleStickMotion:(NSMenuItem *)item;
- (void)reassignPlayers:(NSMenuItem *)item;
- (BOOL)validateMenuItem:(NSMenuItem *)item;
@end
@interface DmWinDelegate : NSObject
- (void)windowDidFailToEnterFullScreen:(NSWindow *)w;
- (void)windowDidFailToExitFullScreen:(NSWindow *)w;
- (BOOL)windowShouldClose:(NSWindow *)w;
@end
@interface DmAppDelegate : NSObject
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)a;
@end
#endif

static DmGameView *view;
static DmAppDelegate *delegate;
void sync_hold(void) {
    printf("hold %d %d %d %d\n", view.pauseOnFocusLoss, view.window.isKeyWindow,
           view.window.miniaturized, g_quit_waiting);
}
void fs_failed(void) { assert(!g_fs_entering); puts("enter failed"); }
void fs_exit_failed(void) { assert(!g_fs_exiting); puts("exit failed"); }
int test_pause(void) {
    // Unlock must never return to the synthetic guest. Even if timeout and
    // unlock both fire, just one AppKit reply should have been enqueued.
    timer();
    drain();
    assert(!pending && replies == 1 && [delegate applicationShouldTerminate:NSApp] == NSTerminateNow);
    puts("paused");
    exit(0);
}

static void menu(int i) {
    NSMenuItem *item = [NSMenuItem new];
    view.keepOnTop = i & 1;
    view.pauseOnFocusLoss = (i >> 1) & 1;
    view.window.isKeyWindow = (i >> 2) & 1;
    view.window.miniaturized = (i >> 3) & 1;
    g_merge = (i >> 4) & 1;
    muted = (i >> 5) & 1;
    motion = (i >> 6) & 1;
    SEL actions[] = {@selector(togglePauseOnFocusLoss:), @selector(toggleKeepOnTop:),
                     @selector(toggleMuteSound:), @selector(toggleStickMotion:),
                     @selector(reassignPlayers:), @selector(description)};
    for (int j = 0; j < 6; j++) {
        item.action = actions[j];
        item.state = -1;
        BOOL enabled = [view validateMenuItem:item];
        printf("enabled %d %ld\n", enabled, item.state);
        switch (j) {
            case 0: [view togglePauseOnFocusLoss:item]; break;
            case 1: [view toggleKeepOnTop:item]; break;
            case 2: [view toggleMuteSound:item]; break;
            case 3: [view toggleStickMotion:item]; break;
            case 4: [view reassignPlayers:item]; break;
        }
        printf("state %ld %d %d\n", item.state, view.keepOnTop, view.pauseOnFocusLoss);
    }
}

static void initial_view(void) {
    DmGameView *other = [NSClassFromString(@"DmGameView") new];
    assert(!view.keepOnTop && !view.pauseOnFocusLoss);
    other.keepOnTop = YES;
    assert(other.keepOnTop && !other.pauseOnFocusLoss && !view.keepOnTop);
    view.pauseOnFocusLoss = YES;
    assert(!other.pauseOnFocusLoss && view.pauseOnFocusLoss);
    // A 16:9 picture centered in a 1600x1200 view starts 150 points down.
    view.bounds = NSMakeRect(0, 0, 1600, 1200);
    NSEvent *e = [NSEvent new];
    e.locationInWindow = NSMakePoint(398, 828);
    dm_touch p;
    assert([view touchPoint:e into:&p] && p.id == 0 && p.x == 0.25f && p.y == 0.25f);
    front_picture_shape(INT_MAX, INT_MAX);
    front_picture_shape(0, 4);
    assert([view touchPoint:e into:&p] && p.y == 0.3125f);
}

static void drawable(int i) {
    NSWindow *w = view.window;
    CAMetalLayer *layer = [CAMetalLayer new];
    NSSize size = NSMakeSize(i % 11 ? 120 + 9.5 * i : 0, i % 13 ? 1600 - 5.25 * i : -1);
    w.backingScaleFactor = 1 + (i % 4) * 0.5;
    w.full = (i >> 2) & 1;
    pixels = CGSizeMake(i % 17 ? 1440 : 0, i % 19 ? 900 : 0);
    view.layer = [NSObject new];
    [view setFrameSize:size];
    view.layer = layer;
    view.window = nil;
    [view fitDrawable];
    view.window = w;
    [view viewDidChangeBackingProperties];
    [view fitDrawable];
    printf("pixels %a %a %a\n", layer.contentsScale, layer.drawableSize.width, layer.drawableSize.height);
    w.backingScaleFactor = i % 3 ? 1 : 2;
    [view setFrameSize:NSMakeSize(size.height, size.width)];
    printf("resize %a %a %a\n", layer.contentsScale, layer.drawableSize.width, layer.drawableSize.height);
}

static void touches(int i) {
    NSEvent *e = [NSEvent new];
    if (i > 0) front_picture_shape(i % 7 ? (37*i)%1536 : 0, i % 5 ? (29*i)%962 : -5);
    e.locationInWindow = NSMakePoint((41*i)%2011 - 130, (67*i)%2101 - 250);
    if (i == 113) e.locationInWindow = NSMakePoint(NAN, INFINITY);
    dm_touch p = {44, -1, 2};
    BOOL took = [view touchPoint:e into:&p];
    printf("point %d %u %a %a\n", took, p.id, p.x, p.y);
    g_in.kbd_on = i % 9 != 0;
    [view mouseDragged:e];
    [view mouseDown:e];
    [view rightMouseDown:e];
    [view rightMouseUp:e];
    e.phase = NSEventPhaseBegan;
    [view magnifyWithEvent:e];
    e.locationInWindow = NSMakePoint((7*i)%2401, (89*i)%1799);
    [view mouseDragged:e];
    printf("owner %d\n", current_owner());
    [view mouseUp:e];
    [view rightMouseDragged:e];
    [view rightMouseDown:e];
    [view mouseDown:e];
    [view mouseUp:e];
    e.locationInWindow = NSMakePoint((109*i)%1301, (97*i)%721);
    [view rightMouseDragged:e];
    printf("owner %d\n", current_owner());
    [view rightMouseUp:e];
    g_in.kbd_on = 1;
    e.magnification = i * 0.0125 - 1.2;
    [view magnifyWithEvent:e];
    [view mouseDown:e];
    [view rightMouseDown:e];
    [view magnifyWithEvent:e];
    e.phase = 4;
    for (int step = 0; step < 5; step++) {
        e.magnification = step == 4 ? 12 : (i + step * 31) % 131 * 0.025 - 1.1;
        [view magnifyWithEvent:e];
    }
    printf("owner %d\n", current_owner());
    e.phase = i & 1 ? NSEventPhaseCancelled : NSEventPhaseEnded;
    [view magnifyWithEvent:e];
    assert(!current_owner());
}

int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        int mode = atoi(argv[1]);
        if (mode == 3) {
            guest_arg arg = {guest};
            guest_tramp(&arg);
            abort();
        }
        NSApp = [NSApplication new];
#ifdef REFERENCE
        g_fs_failed = ^{ fs_failed(); };
        g_fs_exit_failed = ^{ fs_exit_failed(); };
        g_fs_cancel = nil;
        g_sync_hold = ^{ sync_hold(); };
#else
        register_view_classes();
        register_view_classes();
#endif
        view = [NSClassFromString(@"DmGameView") new];
        DmWinDelegate *wd = [NSClassFromString(@"DmWinDelegate") new];
        delegate = [NSClassFromString(@"DmAppDelegate") new];
        assert(view && wd && delegate);
        assert([wd conformsToProtocol:@protocol(NSWindowDelegate)]);
        assert([delegate conformsToProtocol:@protocol(NSApplicationDelegate)]);
        view.window = [NSWindow new];
        view.window.screen = [NSObject new];
#ifdef REFERENCE
        view.syncWindowHold = ^(BOOL pause, BOOL key, BOOL mini) {
            assert(pause == view.pauseOnFocusLoss && key == view.window.isKeyWindow && mini == view.window.miniaturized);
            sync_hold();
        };
        view.syncKeepOnTop = ^(BOOL on) { sync_keep_on_top(on); };
#endif
        if (mode == 0) {
            initial_view();
            for (int i = 0; i < 256; i++) @autoreleasepool {
                printf("session %d\n", i);
                menu(i);
                drawable(i);
                touches(i);
                g_fs_entering = g_fs_exiting = 1;
                [wd windowDidFailToEnterFullScreen:view.window];
                assert(g_fs_exiting);
                [wd windowDidFailToExitFullScreen:view.window];
                assert(![wd windowShouldClose:view.window]);
                assert(requests == i);
                drain();
                assert(requests == i+1);
            }
            assert([delegate applicationShouldTerminate:NSApp] == NSTerminateNow && !timer);
        } else {
            locked = 1;
            assert([delegate applicationShouldTerminate:NSApp] == NSTerminateLater);
            assert([delegate applicationShouldTerminate:NSApp] == NSTerminateLater);
            assert(timer && unlock && g_quit_waiting && !pending);
            if (mode == 1) timer();
            unlock();
            abort();
        }
    }
    return 0;
}
