// SPDX-License-Identifier: MIT
// AppKit's names, flags and types at compile time, Foundation doubles at run
// time. Never create an application, screen, window, cursor or live observer.
#import <AppKit/NSApplication.h>
#import <AppKit/NSWindow.h>
#import <Foundation/Foundation.h>
#include <assert.h>
#include <stdatomic.h>

#define NOTIFICATION(name) __typeof__(name) name = @#name
NOTIFICATION(NSWindowDidChangeOcclusionStateNotification);
NOTIFICATION(NSWindowDidChangeScreenNotification);
NOTIFICATION(NSApplicationDidChangeScreenParametersNotification);
NOTIFICATION(NSWindowWillEnterFullScreenNotification);
NOTIFICATION(NSWindowWillExitFullScreenNotification);
NOTIFICATION(NSWindowDidEnterFullScreenNotification);
NOTIFICATION(NSWindowDidExitFullScreenNotification);
NOTIFICATION(NSWindowDidResignKeyNotification);
NOTIFICATION(NSWindowDidBecomeKeyNotification);
NOTIFICATION(NSWindowDidMiniaturizeNotification);
NOTIFICATION(NSWindowDidDeminiaturizeNotification);

_Atomic int G_FS_ENTERING, G_FS_EXITING, G_FS_STARTING, G_FULLSCREEN, G_WINDOW_COVERED;
int G_FOCUS_KEEP;
static int g_bg, g_text_box;
static struct { int paused; } g_dc;
static int nested_screen, nested_visibility, refit, mutate_input;
static unsigned trial;
static void trace(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    // Compare the values visible inside every call, not just the final state.
    printf(" | %d%d%d%d%d\n", G_FS_ENTERING, G_FS_EXITING, G_FS_STARTING,
           G_FULLSCREEN, G_WINDOW_COVERED);
}

@interface FixtureWindow : NSObject
@property(nonatomic, getter=isKeyWindow) BOOL keyWindow;
@property(nonatomic, getter=isMiniaturized) BOOL miniaturized;
@property(nonatomic) BOOL full;
@property(nonatomic, strong) id screen;
@property(nonatomic) NSWindowOcclusionState occlusionState;
@property(nonatomic) NSWindowLevel level;
@end
@implementation FixtureWindow
- (void)setLevel:(NSWindowLevel)level {
    assert(level == NSNormalWindowLevel || level == NSFloatingWindowLevel);
    _level = level;
    trace("level %ld", (long)level);
}
@end

@interface FixtureView : NSObject
@property(nonatomic) BOOL keepOnTop, pauseOnFocusLoss;
@end
@implementation FixtureView
- (void)fitDrawable { trace("fit"); }
@end

@interface FixtureCursor : NSObject @end
@implementation FixtureCursor
+ (void)setHiddenUntilMouseMoves:(BOOL)hidden { assert(!hidden); trace("cursor"); }
@end

@interface FixturePanel : NSObject @end
@implementation FixturePanel
- (void)syncWindowLevel { trace("sync panel"); }
@end

static __weak FixtureWindow *window;
static __weak FixtureView *view;
static FixturePanel *g_cheats_panel;

// Each registration copies the block. The mock center does not own the
// window or view, which checks the capture lifetime independently of filters.
typedef void (^Handler)(NSNotification *);
static Handler handlers[11];
static NSNotificationName names[11];
static int installed;
@interface FixtureCenter : NSObject @end
@implementation FixtureCenter
+ (instancetype)defaultCenter {
    static FixtureCenter *center;
    if (!center) center = [FixtureCenter new];
    return center;
}
- (id)addObserverForName:(NSNotificationName)name object:(id)obj
                   queue:(NSOperationQueue *)queue usingBlock:(Handler)block {
    assert(installed < 11 && name && block);
    assert(obj == (name == NSApplicationDidChangeScreenParametersNotification ? nil : window));
    assert(queue == (name == NSWindowDidChangeOcclusionStateNotification ? NSOperationQueue.mainQueue : nil));
    for (int i = 0; i < installed; i++) assert(names[i] != name);
    trace("observe %s", name.UTF8String);
    names[installed] = name;
    handlers[installed++] = [block copy];
    return block;
}
@end

static void notify(NSNotificationName name) {
    for (int i = 0; i < installed; i++) {
        if (names[i] == name) {
            trace("post %s", name.UTF8String);
            id obj = name == NSApplicationDidChangeScreenParametersNotification ? @"app" : (id)window;
            handlers[i]([NSNotification notificationWithName:name object:obj]);
            return;
        }
    }
    assert(!"observer missing");
}

Class fixture_class(const char *name) {
    if (!strcmp(name, "NSCursor")) return FixtureCursor.class;
    if (!strcmp(name, "NSNotificationCenter")) return FixtureCenter.class;
    if (!strcmp(name, "NSOperationQueue")) return NSOperationQueue.class;
    abort();
}

static dispatch_block_t jobs[2];
static int scheduled;
dispatch_time_t dispatch_time(dispatch_time_t when, int64_t delta) {
    assert(when == DISPATCH_TIME_NOW && delta == NSEC_PER_SEC);
    return (dispatch_time_t)delta;
}
void dispatch_after(dispatch_time_t due, dispatch_queue_t q, dispatch_block_t block) {
    assert(q == dispatch_get_main_queue() && due == NSEC_PER_SEC && scheduled < 2);
    trace("after %llu", due);
    jobs[scheduled++] = [block copy];
}
void dispatch_after_f(dispatch_time_t due, dispatch_queue_t q, void *ctx, dispatch_function_t callback) {
    dispatch_after(due, q, ^{ callback(ctx); });
}
static void run_job(int i) {
    assert(scheduled == 2 && jobs[i]);
    trace("run %d", i);
    jobs[i]();
    jobs[i] = nil;
}

void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    puts("");
}
void dm_fstep_settle(void) {
    trace("settle");
    if (nested_visibility) {
        nested_visibility = 0;
        trace("nested visibility");
        window.occlusionState ^= NSWindowOcclusionStateVisible;
        notify(NSWindowDidChangeOcclusionStateNotification);
    }
}
void dm_focus_set(int state) { trace("focus %d", state); }
void feo_sync_panel_level(void) { [g_cheats_panel syncWindowLevel]; }
void feo_sync_window_hold(bool pause, bool key, bool mini) {
    trace("hold %d %d %d", pause, key, mini);
}
int fixture_modal(void) { return g_text_box; }
bool bg_active(void) { return !!g_bg; }
bool dc_paused(void) { return !!g_dc.paused; }
void hq_close(void) { trace("home close"); }
void display_awake(int on) { trace("awake %d", on); }
void focus_sync(void) { trace("focus sync"); }
void input_sync(int key, int mini, int modal) {
    trace("input %d %d %d", key, mini, modal);
    if (mutate_input) {
        // Reentrant input callbacks can change the flags a later hold or
        // focus check needs to read.
        mutate_input = 0;
        window.miniaturized = !window.miniaturized;
        window.keyWindow = !window.keyWindow;
        view.pauseOnFocusLoss = !view.pauseOnFocusLoss;
        g_text_box = !g_text_box;
    }
}
int win_fullscreen(FixtureWindow *w) { assert(w == window); return w.full; }
void layer_opaque_sync(NSString *screen, int full) {
    trace("opaque %s %d", screen ? screen.UTF8String : "-", full);
}
void screen_refresh(NSString *screen) {
    trace("refresh %s", screen ? screen.UTF8String : "-");
    if (refit) {
        refit = 0;
        window.screen = screen ? nil : @"replacement";
    }
}
void screen_match_apply(void) {
    trace("match");
    if (nested_screen) {
        nested_screen = 0;
        trace("nested screen");
        window.screen = @"nested";
        notify(NSWindowDidChangeScreenNotification);
    }
}

#ifdef REFERENCE
#define NSNotificationCenter FixtureCenter
#define NSCursor FixtureCursor
#define g_fs_entering G_FS_ENTERING
#define g_fs_exiting G_FS_EXITING
#define g_fs_starting G_FS_STARTING
#define g_fullscreen G_FULLSCREEN
#define g_window_covered G_WINDOW_COVERED
#define g_focus_keep G_FOCUS_KEEP
#define sync_hold feo_sync_window_hold
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
static void install_observers(FixtureWindow *win, FixtureView *v) {
#include "observers.inc"
}
#else
extern void install_observers(FixtureWindow *win, FixtureView *v);
#endif

static void setup(void) {
    FixtureWindow *win = [FixtureWindow new];
    FixtureView *v = [FixtureView new];
    window = win;
    view = v;
    win.screen = trial % 3 ? @"main" : nil;
    win.keyWindow = !!(trial & 1);
    win.miniaturized = !!(trial & 2);
    win.full = !!(trial & 4);
    v.pauseOnFocusLoss = !!(trial & 8);
    v.keepOnTop = !!(trial & 16);
    g_text_box = !!(trial & 32);
    G_FOCUS_KEEP = !!(trial & 64);
    g_bg = (trial & 128) ? (int)(1 + trial % 2) : 0;
    g_dc.paused = !!(trial & 256);
    g_cheats_panel = trial % 4 ? [FixturePanel new] : nil;
    G_FS_ENTERING = G_FS_EXITING = 0;
    G_FULLSCREEN = win.full;
    G_FS_STARTING = trial % 3 == 1;
    refit = nested_screen = nested_visibility = mutate_input = 0;
    scheduled = installed = 0;
    install_observers(win, v);
    assert(installed == 11 && scheduled == 2);
}

static void occlusion_cases(void) {
    // Bits other than Visible must not change the host's pacing.
    NSWindowOcclusionState extra = (trial << 2) | (trial & 1);
    window.occlusionState = extra | ((trial & 4) ? NSWindowOcclusionStateVisible : 0);
    if (trial % 3 != 0) notify(NSWindowDidChangeOcclusionStateNotification);
    if (trial % 5 == 0) window.occlusionState ^= NSWindowOcclusionStateVisible;
    run_job(0);
    assert(G_WINDOW_COVERED == !(window.occlusionState & NSWindowOcclusionStateVisible));
    window.occlusionState ^= 1;
    notify(NSWindowDidChangeOcclusionStateNotification);
    window.occlusionState = extra;
    notify(NSWindowDidChangeOcclusionStateNotification);
    assert(G_WINDOW_COVERED == 1);
    nested_visibility = trial % 7 == 1;
    window.occlusionState |= NSWindowOcclusionStateVisible;
    notify(NSWindowDidChangeOcclusionStateNotification);
    assert(G_WINDOW_COVERED == !(window.occlusionState & NSWindowOcclusionStateVisible));
    notify(NSWindowDidChangeOcclusionStateNotification);
}

static void display_cases(void) {
    refit = trial % 3 == 2;
    notify(NSApplicationDidChangeScreenParametersNotification);
    refit = trial % 5 == 2;
    notify(NSWindowDidChangeScreenNotification);
    notify(NSWindowWillEnterFullScreenNotification);
    assert(G_FS_ENTERING == 1);
    nested_screen = trial % 5 == 1;
    if (trial % 7 == 2) window.screen = nil;
    window.full = YES;
    notify(NSWindowDidEnterFullScreenNotification);
    assert(!G_FS_ENTERING && G_FULLSCREEN && !G_FS_STARTING);
    notify(NSWindowWillExitFullScreenNotification);
    assert(G_FS_EXITING == 1);
    nested_screen = trial % 7 == 3;
    if (trial % 11 == 3) window.screen = nil;
    window.full = NO;
    notify(NSWindowDidExitFullScreenNotification);
    assert(!G_FS_EXITING && !G_FULLSCREEN);
    assert(window.level == (view.keepOnTop ? NSFloatingWindowLevel : NSNormalWindowLevel));
}

static void focus_cases(void) {
    @autoreleasepool { run_job(1); }
    // The two startup callbacks have released their captures. The observers
    // alone must keep both objects available for subsequent notifications.
    assert(window && view);
    if (trial % 5 == 4) mutate_input = 1;
    notify(NSWindowDidResignKeyNotification);
    if (trial % 7 == 2) mutate_input = 1;
    notify(NSWindowDidBecomeKeyNotification);
    if (trial % 9 == 1) mutate_input = 1;
    notify(NSWindowDidMiniaturizeNotification);
    notify(NSWindowDidDeminiaturizeNotification);
    // Complete the cycle after releasing the dialog, controller pause or
    // launcher state to verify that foreground behavior is restored.
    g_dc.paused = g_bg = g_text_box = G_FOCUS_KEEP = 0;
    window.miniaturized = NO;
    window.keyWindow = NO;
    notify(NSWindowDidResignKeyNotification);
    window.miniaturized = YES;
    notify(NSWindowDidMiniaturizeNotification);
    window.miniaturized = NO;
    notify(NSWindowDidDeminiaturizeNotification);
    window.keyWindow = YES;
    notify(NSWindowDidBecomeKeyNotification);
}

static void release_observers(void) {
    for (int i = 0; i < installed; i++) handlers[i] = nil;
    g_cheats_panel = nil;
}

static void delayed_lifetime(void) {
    // Exercise the reverse ownership order. Pending work must still retain
    // its inputs after every installed observer has been torn down.
    @autoreleasepool {
        setup();
        release_observers();
    }
    assert(window && view);
    @autoreleasepool { run_job(0); }
    assert(window && view);
    @autoreleasepool { run_job(1); }
    assert(!window && !view);
    puts("startup lifetime checked");
}

int main(void) {
    for (trial = 0; trial < 512; trial++) {
        printf("trial %u\n", trial);
        @autoreleasepool {
            @autoreleasepool { setup(); }
            assert(window && view);
            @autoreleasepool { occlusion_cases(); }
            @autoreleasepool { display_cases(); }
            focus_cases();
            assert(!jobs[0] && !jobs[1]);
            release_observers();
        }
        assert(!window && !view);
    }
    delayed_lifetime();
    return 0;
}
