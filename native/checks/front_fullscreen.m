// Foundation delivers the notifications and copies the blocks. Synthetic
// windows never reach AppKit. Jobs are drained explicitly between events.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdio.h>

NSString *const NSApplicationDidBecomeActiveNotification = @"App active";
NSString *const NSWorkspaceActiveSpaceDidChangeNotification = @"Space changed";
NSString *const NSWindowWillEnterFullScreenNotification = @"Will enter";
NSString *const NSWindowWillExitFullScreenNotification = @"Will exit";
NSString *const NSWindowDidEnterFullScreenNotification = @"Did enter";
enum { NSWindowStyleMaskFullScreen = 1 << 14 };

@interface App : NSObject
@property(getter=isActive) BOOL active;
@end
@implementation App
@end
App *NSApp;

@interface NSWorkspace : NSObject
@property(strong) NSNotificationCenter *notificationCenter;
@end
@implementation NSWorkspace
+ (instancetype)sharedWorkspace {
    static NSWorkspace *workspace;
    if (!workspace) workspace = [NSWorkspace new];
    return workspace;
}
@end

static NSNotificationCenter *events;
static double now, g_fs_asked;
static unsigned pending, toggles, restored;
static dispatch_block_t jobs[8];
static void enqueue(dispatch_queue_t queue, dispatch_block_t job) {
    assert(queue == dispatch_get_main_queue() && pending < 8);
    jobs[pending++] = job;
    printf("queued %u\n", pending);
}
void dispatch_async_f(dispatch_queue_t queue, void *context, dispatch_function_t fn) {
    enqueue(queue, ^{ fn(context); });
}
static void drain(void) {
    while (pending) {
        dispatch_block_t run = jobs[0];
        --pending;
        for (unsigned i = 0; i < pending; ++i) jobs[i] = jobs[i + 1];
        jobs[pending] = nil;
        printf("running %u\n", pending);
        run();
    }
}

void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    putchar('\n');
}
void layer_opaque_sync(NSNumber *screen, int full) {
    assert(!full);
    ++restored;
    printf("opaque %d\n", screen.intValue);
}

typedef void (*Callback)(void);
void fs_failed(void), fs_exit_failed(void), fs_cancel(void);
void set_fs_failed(Callback), set_fs_exit_failed(Callback);

@interface Window : NSObject
@property NSUInteger styleMask;
@property(getter=isOnActiveSpace) BOOL onSpace;
@property(strong) NSNumber *screen;
@property unsigned nested;
@end

static void post(NSString *name, id object) {
    [events postNotificationName:name object:object];
}
static void space(void) {
    [NSWorkspace.sharedWorkspace.notificationCenter
        postNotificationName:NSWorkspaceActiveSpaceDidChangeNotification object:NSWorkspace.sharedWorkspace];
}
static void activate(void) { post(NSApplicationDidBecomeActiveNotification, NSApp); }
static void entered(Window *w) {
    w.styleMask |= NSWindowStyleMaskFullScreen;
    post(NSWindowDidEnterFullScreenNotification, w);
}

@implementation Window
- (void)toggleFullScreen:(id)sender {
    assert(!sender && NSApp.isActive && self.isOnActiveSpace);
    ++toggles;
    assert(!(self.styleMask & NSWindowStyleMaskFullScreen) && toggles <= 2);
    printf("toggle %u\n", toggles);
    unsigned action = self.nested;
    self.nested = 0;
    if (action) post(NSWindowWillEnterFullScreenNotification, self);
    switch (action) {
        case 1: puts("nested refusal"); fs_failed(); break;
        case 2: entered(self); break;
        case 3: fs_cancel(); break;
        case 4: activate(); space(); break;
    }
}
@end

#ifdef REFERENCE
// The original observers are permanent. Give each simulated launch its
// own real Foundation default center so previous launches are released.
@interface TrialCenter : NSNotificationCenter
@property(strong) NSMutableArray *tokens;
@end
@implementation TrialCenter
+ (NSNotificationCenter *)defaultCenter { return events; }
- (id<NSObject>)addObserverForName:(NSString *)name object:(id)object queue:(NSOperationQueue *)queue
                       usingBlock:(void (^)(NSNotification *))callback {
    id token = [super addObserverForName:name object:object queue:queue usingBlock:callback];
    if (!_tokens) _tokens = [NSMutableArray new];
    [_tokens addObject:token];
    return token;
}
- (void)detach {
    for (id token in _tokens) [self removeObserver:token];
    [_tokens removeAllObjects];
}
@end
static _Atomic int g_fs_starting;
static dispatch_block_t g_fs_failed, g_fs_exit_failed, g_fs_cancel;
void fs_failed(void) {
    dispatch_block_t cb = g_fs_failed;
    if (cb) cb();
}
void fs_exit_failed(void) {
    dispatch_block_t cb = g_fs_exit_failed;
    if (cb) cb();
}
void fs_cancel(void) {
    dispatch_block_t cb = g_fs_cancel;
    g_fs_cancel = nil;
    if (cb) cb();
}
void set_fs_failed(Callback cb) {
    if (cb) g_fs_failed = ^{ cb(); };
    else g_fs_failed = nil;
}
void set_fs_exit_failed(Callback cb) {
    if (cb) g_fs_exit_failed = ^{ cb(); };
    else g_fs_exit_failed = nil;
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define CACurrentMediaTime() now
#define dispatch_async(q, block) enqueue(q, block)
#define NSNotificationCenter TrialCenter
static void startup(Window *win) {
    const int want_fs = 1;
#include "fullscreen.inc"
}
#undef NSNotificationCenter
#undef dispatch_async
#else
extern _Atomic int G_FS_STARTING;
#define g_fs_starting G_FS_STARTING
extern void startup(Window *);
void start_fullscreen(void) {
    g_fs_asked = now;
    g_fs_starting = 1;
}
#endif

static void entry_second(void) {
    puts("entry replacement");
    set_fs_failed(NULL);
}
static void entry_first(void) {
    puts("entry callback");
    set_fs_failed(entry_second);
    fs_failed();
}
static void exit_failed(void) {
    puts("exit callback");
    set_fs_exit_failed(NULL);
    fs_exit_failed();
}
static void snapshot(void) {
    printf("state %d %u %u %u\n", g_fs_starting, pending, toggles, restored);
}

static void session(unsigned i) {
    assert(!pending);
    printf("session %u\n", i);
    toggles = restored = 0;
    now = i + 0.125;
    g_fs_asked = -1;
    g_fs_starting = 0;
    NSApp = [App new];
#ifdef REFERENCE
    NSWorkspace.sharedWorkspace.notificationCenter = [TrialCenter new];
    events = [TrialCenter new];
#else
    NSWorkspace.sharedWorkspace.notificationCenter = [NSNotificationCenter new];
    events = NSNotificationCenter.defaultCenter;
#endif
    set_fs_failed(entry_first);
    set_fs_exit_failed(exit_failed);

    // Drain the caller's autorelease pool before the first queued attempt.
    static __weak Window *previous;
    __weak Window *held;
    @autoreleasepool {
        Window *w = [Window new];
        w.screen = i % 7 ? @(i + 1) : nil;
        w.styleMask = i * 13;
        held = w;
        startup(w);
    }
    Window *w = held;
    assert(w && !previous && pending == 1 && g_fs_starting == 1 && g_fs_asked == now);
    previous = w;
    fs_failed(); // A refusal before our first request is unrelated.
    fs_exit_failed();
    Window *other = [Window new];
    post(NSWindowWillEnterFullScreenNotification, other);
    post(NSWindowWillExitFullScreenNotification, other);
    post(NSWindowDidEnterFullScreenNotification, other);
    snapshot();

    unsigned mode = i % 16;
    if (mode == 0) fs_cancel();
    if (mode == 1) post(NSWindowWillEnterFullScreenNotification, w);
    if (mode == 2) post(NSWindowWillExitFullScreenNotification, w);
    if (mode == 3) entered(w);
    if (mode == 4) w.styleMask |= NSWindowStyleMaskFullScreen;
    if (mode >= 12) w.nested = mode - 11;

    if (i & 16) drain();
    if (i & 32) {
        NSApp.active = YES;
        activate();
        w.onSpace = YES;
    } else {
        w.onSpace = YES;
        space();
        NSApp.active = YES;
    }
    // With both conditions now satisfied, the wrong center must not
    // accidentally trigger an attempt.
    post(NSWorkspaceActiveSpaceDidChangeNotification, NSWorkspace.sharedWorkspace);
    [NSWorkspace.sharedWorkspace.notificationCenter
        postNotificationName:NSApplicationDidBecomeActiveNotification object:NSApp];
    assert(!toggles);
    if (i & 64) drain();
    if (i & 32) space(); else activate();
    snapshot();
    if (mode == 4) {
        w.styleMask &= ~NSWindowStyleMaskFullScreen;
        activate();
    }
    if (i & 128) post(NSWindowWillEnterFullScreenNotification, w);
    if (mode == 5) entered(w);
    if (mode == 6) fs_cancel();
    if (mode == 7) post(NSWindowWillExitFullScreenNotification, w);
    if (mode == 8) w.onSpace = NO;
    if (mode == 9) NSApp.active = NO;
    fs_failed();
    fs_failed();
    snapshot();
    if (mode == 10) post(NSWindowWillEnterFullScreenNotification, w);
    if (mode == 11) fs_cancel();
    if (i & 256) drain();
    w.onSpace = YES;
    NSApp.active = YES;
    activate();
    space();
    drain();
    fs_failed();
    snapshot();
    assert(restored <= 1);
    if (mode <= 3) assert(!toggles);
    if (mode >= 7 && mode <= 9) assert(toggles == 2 && restored == 1);

    // Replace startup's callback with the handoff callbacks. Reentrant
    // changes must survive return to the delegate, including nil resets.
    fs_cancel();
    set_fs_failed(entry_first);
    set_fs_exit_failed(exit_failed);
    fs_cancel();
    fs_failed();
    fs_exit_failed();
    fs_failed();
    set_fs_failed(entry_first);
    post(i & 1 ? NSWindowWillExitFullScreenNotification : NSWindowWillEnterFullScreenNotification, w);
    fs_failed();
    set_fs_failed(entry_first);
    entered(w);
    fs_failed();
    snapshot();
    drain();
    set_fs_failed(NULL);
    set_fs_exit_failed(NULL);
#ifdef REFERENCE
    [(TrialCenter *)events detach];
    [(TrialCenter *)NSWorkspace.sharedWorkspace.notificationCenter detach];
#endif
}

// A window that started normally can still hand off a manual fullscreen
// transition. Exercise all four-step orderings before installing startup.
static void handoff(unsigned actions) {
    printf("handoff %u\n", actions);
    set_fs_failed(entry_first);
    set_fs_exit_failed(exit_failed);
    for (unsigned j = 0; j < 4; ++j, actions >>= 2) {
        switch (actions & 3) {
            case 0: fs_cancel(); break;
            case 1: fs_failed(); break;
            case 2: fs_exit_failed(); break;
            case 3: set_fs_failed(entry_second); break;
        }
    }
    fs_failed();
    fs_exit_failed();
    set_fs_failed(NULL);
    set_fs_exit_failed(NULL);
    assert(!pending);
}

int main(void) {
    for (unsigned i = 0; i < 256; ++i) {
        @autoreleasepool { handoff(i); }
    }
    for (unsigned i = 0; i < 512; ++i) {
        @autoreleasepool { session(i); }
    }
    return 0;
}
