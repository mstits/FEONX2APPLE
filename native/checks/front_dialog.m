// Foundation-only AppKit doubles. Neither implementation opens an application,
// calls WindowServer, observes real windows or presents a dialog.
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdio.h>
#include "front.h"

typedef NSInteger NSWindowLevel, NSModalResponse;
enum { NSWindowAbove = 1, NSModalPanelWindowLevel = 8, NSWindowCollectionBehaviorFullScreenAuxiliary = 256,
       NSWindowStyleMaskFullScreen = 16384, NSAlertStyleWarning = 0, NSAlertStyleCritical = 2,
       NSAlertFirstButtonReturn = 1000, NSAlertSecondButtonReturn, NSAlertThirdButtonReturn };

static unsigned round_id, attempt;
static NSString *bytes(NSString *s) { return s ?: @"<nil>"; }

@interface NSScreen : NSObject
@property NSRect visibleFrame;
@end
@implementation NSScreen
+ (NSScreen *)mainScreen {
    NSScreen *s = [NSScreen new];
    s.visibleFrame = NSMakeRect(0, 0, 1200, 900);
    return s;
}
@end
@interface NSWindow : NSObject
@property NSWindowLevel level;
@property NSUInteger styleMask, collectionBehavior;
@property(getter=isVisible) BOOL visible;
@property(getter=isMiniaturized) BOOL miniaturized;
@property(strong) id initialFirstResponder;
@property(strong) NSScreen *screen;
@property NSRect frame;
@end
@implementation NSWindow
- (void)setFrameOrigin:(NSPoint)p { printf("place %.1f %.1f\n", p.x, p.y); }
- (void)addChildWindow:(NSWindow *)child ordered:(NSInteger)order {
    printf("attach %ld %lu\n", (long)order, child.collectionBehavior);
    child.level = self.level;
    child.collectionBehavior = 64;
}
- (void)removeChildWindow:(NSWindow *)child {
    assert(child);
    puts("detach");
}
- (void)orderFront:(id)sender { assert(!sender); puts("order"); }
- (void)toggleFullScreen:(id)sender { assert(!sender); puts("toggle"); }
@end

@interface MockItem : NSObject
@property(copy) NSString *title;
@property NSInteger tag;
@property BOOL enabled;
@end
@implementation MockItem
@end
@interface NSPopUpButton : NSObject
@property(strong) NSMutableArray<MockItem *> *items;
@property NSInteger selected;
@end
@implementation NSPopUpButton
- (instancetype)initWithFrame:(NSRect)f pullsDown:(BOOL)pull {
    assert(NSEqualRects(f, NSMakeRect(0, 0, 300, 28)) && !pull);
    if ((self = [super init])) _items = [NSMutableArray new];
    return self;
}
- (void)addItemWithTitle:(NSString *)title {
    MockItem *item = [MockItem new];
    item.title = title;
    [_items addObject:item];
}
- (MockItem *)lastItem { return _items.lastObject; }
- (MockItem *)selectedItem { return _items.count ? _items[_selected] : nil; }
- (void)selectItemAtIndex:(NSInteger)idx { _selected = idx; }
- (NSInteger)numberOfItems { return _items.count; }
@end
@interface NSTextField : NSObject
@property(copy) NSString *stringValue, *placeholderString;
@end
@implementation NSTextField
- (instancetype)initWithFrame:(NSRect)f {
    assert(NSEqualRects(f, NSMakeRect(0, 0, 300, 24)));
    return [super init];
}
@end
@interface NSAlert : NSObject
@property(strong) NSWindow *window;
@property(copy) NSString *messageText, *informativeText;
@property(strong) id accessoryView;
@property(strong) NSMutableArray<MockItem *> *buttons;
@property NSUInteger alertStyle;
@end
@implementation NSAlert
- (instancetype)init {
    if ((self = [super init])) {
        _window = [NSWindow new];
        _window.level = round_id % 13;
        _window.collectionBehavior = 4;
        _window.frame = NSMakeRect(0, 0, 300 + round_id, 130 + round_id);
        _buttons = [NSMutableArray new];
        _alertStyle = 1;
    }
    return self;
}
- (MockItem *)addButtonWithTitle:(NSString *)title {
    MockItem *b = [MockItem new];
    b.title = title;
    b.enabled = YES;
    [_buttons addObject:b];
    return b;
}
- (void)layout { puts("layout"); }
- (NSInteger)runModal {
    printf("alert %lu {%s} {%s} level %ld behavior %lu\n", _alertStyle,
           bytes(_messageText).UTF8String, bytes(_informativeText).UTF8String, _window.level, _window.collectionBehavior);
    assert(_accessoryView == _window.initialFirstResponder);
    for (MockItem *b in _buttons) printf("button %d %s\n", b.enabled, b.title.UTF8String);
    if ([_accessoryView isKindOfClass:NSPopUpButton.class]) {
        NSPopUpButton *list = _accessoryView;
        printf("default %ld\n", list.selected);
        for (MockItem *i in list.items) printf("item %ld %s\n", i.tag, i.title.UTF8String);
        if (list.items.count && round_id & 1) list.selected = (round_id >> 1) % list.items.count;
        return 1000 + round_id % 5 % 3;
    }
    if ([_accessoryView isKindOfClass:NSTextField.class]) {
        NSTextField *f = _accessoryView;
        printf("field {%s} {%s}\n", bytes(f.stringValue).UTF8String, bytes(f.placeholderString).UTF8String);
        assert(attempt < 4);
        f.stringValue = (@[@"", @"é", @"🐾", @"the answer is 42"])[attempt];
        return attempt++ == round_id % 7 ? 1001 : 1000;
    }
    return 1000 + round_id % 2;
}
@end

@interface FakeApp : NSObject
@end
@implementation FakeApp
- (void)activateIgnoringOtherApps:(BOOL)activate { assert(activate); puts("activate"); }
@end
FakeApp *NSApp;
NSString *const NSWindowDidExitFullScreenNotification = @"Exit";
NSString *const NSWindowDidEnterFullScreenNotification = @"Enter";

static NSWindow *g_win;
static id g_layer;
static int in_modal;
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
}
void input_modal_begin(void) {
    assert([NSThread isMainThread] && !in_modal);
    in_modal = 1;
    puts("begin");
}
void input_modal_end(void) {
    assert([NSThread isMainThread] && in_modal);
    in_modal = 0;
    puts("end");
}
void request_app_terminate(void) {
    assert([NSThread isMainThread] && !in_modal);
    puts("quit");
}
void dm_touch_set(const dm_touch *p, int n) {
    assert(!p && !n && in_modal);
    puts("touch");
}
typedef struct { const char *name; } Profile;
const Profile *dm_game_cur(void) {
    static const Profile p = {"Démo %s"};
    return &p;
}
const char *dm_game_app_title_id(void) { return "synthetic"; }

#ifdef REFERENCE
#import "front_text_apple.h"
#import "user_select_mac.h"
#import "err_dialog_mac.h"
#define DM_GAME_NAME (dm_game_cur()->name)
#define DM_GAME_APP_TITLE_ID (dm_game_app_title_id())
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define die(...) do { LOG("FATAL " __VA_ARGS__); abort(); } while (0)
static _Atomic int g_quit_waiting, g_has_window, g_fs_exiting, g_fullscreen, g_fs_entering, g_fs_starting;
static void (^g_fs_failed)(void), (^g_fs_exit_failed)(void), (^g_fs_cancel)(void);
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Warc-retain-cycles"
#include "reference.inc"
#pragma clang diagnostic pop
#else
typedef void (*Fail)(void);
static Fail g_fs_failed, g_fs_exit_failed;
void set_fs_failed(Fail cb) { g_fs_failed = cb; }
void set_fs_exit_failed(Fail cb) { g_fs_exit_failed = cb; }
extern void feo_front_set_layer(void *);
extern void feo_front_set_window(void *);
extern _Atomic int G_QUIT_WAITING, G_HAS_WINDOW, G_FS_EXITING, G_FULLSCREEN, G_FS_ENTERING, G_FS_STARTING;
#define g_quit_waiting G_QUIT_WAITING
#define g_has_window G_HAS_WINDOW
#define g_fs_exiting G_FS_EXITING
#define g_fullscreen G_FULLSCREEN
#define g_fs_entering G_FS_ENTERING
#define g_fs_starting G_FS_STARTING
#endif

static void publish(void) {
#ifndef REFERENCE
    feo_front_set_window((__bridge void *)g_win);
    feo_front_set_layer((__bridge void *)g_layer);
#endif
}

static void notify(NSString *event) {
    [NSNotificationCenter.defaultCenter postNotificationName:event object:g_win];
}
void fs_cancel(void) {
    assert([NSThread isMainThread]);
    puts("cancel startup");
    g_fs_starting = 0;
    if (round_id == 511 || (!g_fs_entering && !g_fs_exiting && !g_fullscreen &&
                            !(g_win.styleMask & NSWindowStyleMaskFullScreen))) return;
    // Run after the main queue has installed the notification observers.
    dispatch_async(dispatch_get_main_queue(), ^{
        // Match the delegate's strong local copy. The finish handler clears
        // these globals while the selected callback is executing.
        if (g_fs_failed && round_id % 3 == 0) {
            __auto_type cb = g_fs_failed; cb();
        } else {
            if (g_fs_failed) notify(NSWindowDidEnterFullScreenNotification);
            if (round_id % 3 == 1) {
                assert(g_fs_exit_failed);
                __auto_type cb = g_fs_exit_failed; cb();
            } else {
                notify(NSWindowDidExitFullScreenNotification);
            }
        }
    });
}

static void setup(unsigned i) {
    g_win = [NSWindow new];
    g_win.level = (int)(i % 16) - 3;
    g_win.visible = (i / 2) & 1;
    g_win.miniaturized = (i / 4) & 1;
    if (i % 13) {
        g_win.screen = NSScreen.mainScreen;
        if (i % 7) g_win.screen.visibleFrame = NSMakeRect(-1480, 140, 930 - i, 624 - i);
    }
    g_win.styleMask = (i & 16) ? NSWindowStyleMaskFullScreen : 0;
    g_layer = i % 17 ? [NSObject new] : nil;
    g_quit_waiting = i % 11 == 0;
    g_has_window = i % 19 != 0;
    g_fs_exiting = (i & 8) != 0;
    g_fs_entering = (i & 4) != 0;
    g_fullscreen = (i & 2) != 0;
    g_fs_starting = (i & 1) != 0;
#ifdef REFERENCE
    g_fs_cancel = ^{ fs_cancel(); };
#endif
    publish();
    // No handoff on the main thread.
    front_before_exec();
}
static void session(unsigned i) {
    round_id = i;
    attempt = 0;
    printf("round %u\n", i);
    dispatch_sync(dispatch_get_main_queue(), ^{ setup(i); });
    static const char *strings[] = {NULL, "", "Démo", "50% %s", "a\nb", "入力", "\xff"};
    front_user users[8] = {0};
    int count = (i / 2) % 9;
    for (int j = 0; j < count; j++) {
        users[j].slot = (i + j) % 8;
        users[j].open = (i >> j) & 1;
        const char *s = strings[(i + j) % 7];
        if (s) strcpy(users[j].nickname, s);
    }
    printf("choice %d\n", front_user_select(users, count, i & 1, i & 4));
    int cap = i % 19;
    char out[20];
    memset(out, 0x3b, sizeof out);
    int result = front_text_input(strings[i % 7], strings[(i / 7) % 7], strings[i % 7],
                                  strings[(i / 4) % 7], (int)(i % 9) - 2, i % 3, out, cap);
    printf("text %d ", result);
    for (size_t j = 0; j < sizeof out; j++) printf("%02x", (unsigned char)out[j]);
    putchar('\n');
    printf("message %d\n", front_message(strings[i % 7], strings[(i / 7) % 7]));
    printf("handoff %d\n", front_fullscreen_handoff());
    front_before_exec();
    dispatch_sync(dispatch_get_main_queue(), ^{
        assert(!g_fs_exit_failed && !g_fs_failed && !in_modal);
        notify(NSWindowDidEnterFullScreenNotification);
        notify(NSWindowDidExitFullScreenNotification);
    });
}

int main(int argc, char **argv) {
    @autoreleasepool {
        NSApp = [FakeApp new];
        if (argc > 1) {
            round_id = (unsigned)atoi(argv[1]);
            setup(round_id);
            g_layer = [NSObject new];
            g_win.styleMask = (round_id & 1) ? NSWindowStyleMaskFullScreen : 0;
            publish();
            front_gpu_lost();
            if ((round_id & 1) && round_id != 255) {
                dispatch_async(dispatch_get_main_queue(), ^{ notify(NSWindowDidExitFullScreenNotification); });
            }
        } else {
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
                for (unsigned i = 0; i < 512; i++) {
                    @autoreleasepool { session(i); }
                }
                exit(0);
            });
        }
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ exit(1); });
        CFRunLoopRun();
    }
    return 1;
}
