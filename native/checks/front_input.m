// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import <Cocoa/Cocoa.h>
#import <GameController/GameController.h>
#include <assert.h>
#include <stdarg.h>
#include "front_text_apple.h"
#include "front_mac_input.h"
#include "input_map.h"
#include "ctrl_prompt.h"
#include "keyboard.h"

static NSWindow *g_win;
static id g_layer;
static NSApplication *testApp;
static int g_text_box, trial, players, avail, a, b, kb_a, kb_b, active, registered;
static int focus, slot, consume, applet, close_count;
static bool malformed;
static kbd_hid_front keyboard;
static void drive_prompt(void);
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vprintf(fmt, args);
    va_end(args);
    putchar('\n');
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)

@interface TestCursor : NSObject
@end
@implementation TestCursor
+ (void)setHiddenUntilMouseMoves:(BOOL)hidden { printf("cursor %d\n", hidden); }
@end
@interface TestProcess : NSObject
@property(class, readonly) TestProcess *processInfo;
@end
@implementation TestProcess
+ (TestProcess *)processInfo { return [TestProcess new]; }
- (id)beginActivityWithOptions:(NSActivityOptions)options reason:(NSString *)reason {
    assert(options == NSActivityIdleDisplaySleepDisabled);
    printf("awake %s\n", reason.UTF8String);
    return [NSObject new];
}
- (void)endActivity:(id)token { assert([token isKindOfClass:NSObject.class]); puts("sleep"); }
@end
@interface TestView : NSObject
@end
@implementation TestView
- (NSRect)bounds { return NSMakeRect(-3, -2, 141, 83); }
- (NSPoint)convertPoint:(NSPoint)p fromView:(NSView *)view {
    assert(!view);
    return NSMakePoint(p.x - 5, p.y - 9);
}
- (void)addSubview:(NSView *)v { assert(v); puts("add"); }
- (void)removeFromSuperview { puts("remove"); }
@end
@interface TestWindow : NSObject
@property BOOL key, mini, active;
@property NSPoint mouse;
@property(strong) TestView *contentView;
@end
@implementation TestWindow
- (BOOL)isKeyWindow { return self.key; }
- (BOOL)isActive { return self.active; }
- (BOOL)isMiniaturized { return self.mini; }
- (NSPoint)mouseLocationOutsideOfEventStream { return self.mouse; }
@end
@interface TestEvent : NSObject
@property(strong) NSWindow *window;
@property unsigned short keyCode;
@property NSEventType type;
@property NSEventModifierFlags modifierFlags;
@property(copy) NSString *charactersIgnoringModifiers;
@property BOOL isARepeat;
@end
@implementation TestEvent
@end
@interface TestPad : NSObject
@property(class, readonly) NSArray *controllers;
@property BOOL live;
@property(copy) NSString *sfSymbolsName;
@end
@implementation TestPad
+ (NSArray *)controllers {
    TestPad *p = [TestPad new];
    p.live = YES;
    return trial % 3 == 0 ? @[] : trial % 3 == 1 ? @[[TestPad new]] : @[[TestPad new], p];
}
- (id)extendedGamepad { return self.live ? self : nil; }
- (TestPad *)buttonA { TestPad *p = [TestPad new]; p.sfSymbolsName = @"a"; return p; }
- (TestPad *)buttonB { TestPad *p = [TestPad new]; p.sfSymbolsName = @"b"; return p; }
@end

void dm_input_set(uint64_t buttons, int32_t lx, int32_t ly, int32_t rx, int32_t ry) {
    printf("input %llx %d %d %d %d\n", (unsigned long long)buttons, lx, ly, rx, ry);
}
void dm_pad_set_player(int p, uint64_t buttons, int32_t lx, int32_t ly, int32_t rx, int32_t ry) {
    printf("pad %d ", p);
    dm_input_set(buttons, lx, ly, rx, ry);
}
void dm_touch_set(const void *touch, int n) { assert(!touch && !n); puts("touch released"); }
int dm_focus_now(void) { return focus; }
void dm_focus_set(int n) { focus = n; printf("focus %d\n", n); }
int dm_players_reported(void) { return players; }
void front_controllers_window(int on) { printf("window %d\n", on); }
void front_controllers_miniaturized(int on) { printf("mini %d\n", on); }
void front_controllers_modal(int on) { printf("modal %d\n", on); }
void front_controllers_mouse(const void *t) { assert(!t); puts("mouse released"); }
void front_controllers_applet(int on) {
    printf("applet %d\n", on);
    applet = on;
    if (on) dispatch_async(dispatch_get_main_queue(), ^{ drive_prompt(); });
    else close_count++;
}
void front_controllers_applet_buttons(int *x, int *y) { *x = a; *y = b; }
int front_controllers_waiting(void) { return avail; }
int front_cp_poll(void);
int front_controllers_kbd_slot_of(const void *owner) { assert(owner); return slot; }
int front_controllers_kbd_slot_join(const void *owner, const char *name) {
    assert(owner);
    slot = (trial % 11 == 0) ? -1 : trial % 8;
    printf("join %s %d\n", name, slot);
    if (slot >= 0 && applet) {
        players++;
        front_cp_poll();
    }
    return slot;
}
void front_controllers_kbd_slot_leave(const void *owner, int p) {
    assert(owner && p == slot); slot = -1; puts("leave");
}
void front_controllers_reassign(void) { slot = -1; puts("reassign"); }
int kbd_hid_start(const kbd_hid_front *front) {
    registered = 1; keyboard = *front;
    active = trial % 2;
    return active;
}
int kbd_hid_active(void) { return active; }
int kbd_hid_should_join(int down, uint32_t held) { return down && held; }
void kbd_hid_ab(int *x, int *y) { *x |= kb_a; *y |= kb_b; }
int kbd_hid_waiting(void) { return active && (trial & 8); }
void kbd_hid_release(void) { kb_a = kb_b = 0; puts("release"); }
void kbd_hid_release_keys(int n) { printf("release keys %d\n", n); }
void kbd_hid_reread(void) { puts("reread"); }

typedef struct { int phase; } home_quit;
enum { HQ_PROMPT = 3 };
static home_quit g_hq;
bool hq_prompting(void) { return g_hq.phase == HQ_PROMPT; }
#ifdef REFERENCE
#define INPUT_HELPER static
#else
#define INPUT_HELPER
#endif
INPUT_HELPER void hq_close(void) { g_hq.phase = 0; puts("close"); }
void hq_fade(NSView *v, bool on) { assert(v); printf("fade %d\n", on); }
INPUT_HELPER int dc_handle_key(unsigned short code, int down) {
    printf("key %u %d\n", code, down);
    return consume;
}
void sync_hold(void) { printf("hold %d\n", g_text_box); }
id mock_window(void) { return g_win; }
id mock_app(void) { return testApp; }
id mock_layer(void) { return g_layer; }
void mock_modal(int n) { g_text_box = n; }
static const char *label(NSString *s) { return s ? s.UTF8String : "(nil)"; }
NSView *feo_hq_card_view(NSRect bounds, NSString *title, NSString *note, NSString *done,
                         NSString *cancel, NSString *as, NSString *bs, int on) {
    assert(NSEqualRects(bounds, NSMakeRect(-3, -2, 141, 83)));
    if (malformed) {
        // Foundation rejects the truncated UTF-8 and malformed action
        // strings. The Rust caller protects AppKit's nonnull arguments.
#ifdef REFERENCE
        assert(!title && !done && !cancel);
#else
        assert([title isEqualToString:@""] && [done isEqualToString:@""] && [cancel isEqualToString:@""]);
#endif
        assert([note isEqualToString:@"remaining"]);
    }
    printf("card %s|%s|%s|%s|%s|%s|%d\n", label(title), label(note), label(done),
           label(cancel), label(as), label(bs), on);
    return (NSView *)[TestView new];
}

#ifdef REFERENCE
#define NSProcessInfo TestProcess
#define NSCursor TestCursor
#define NSApp testApp
#define GCController TestPad
#define hq_card_view feo_hq_card_view
#include "input.h"
static void init_bindings(const char *spec) {
    key_map_default(&g_keys); key_state_clear(&g_key_state);
    if (spec) key_map_parse(&g_keys, spec);
}
static void init_input(int bg, int key, int mini) { front_mac_input_init(&g_in, bg, key, mini); }
static void test_modal(int n) { n ? input_modal_begin() : input_modal_end(); }
static void test_reassign(void) { pads_reassign(); }
static int test_route(void) { return g_in.kbd_on | g_in.pad_on << 1 | g_merge << 2; }
#else
extern int G_FOCUS_KEEP, G_MOUSE_DOWN;
#define g_focus_keep G_FOCUS_KEEP
#define g_mouse_down G_MOUSE_DOWN
void init_bindings(const char *spec);
void init_input(int bg, int key, int mini);
void test_modal(int n);
void test_reassign(void);
int test_route(void);
void input_sync(int key, int mini, int modal);
void focus_sync(void);
void display_awake(int on);
void kbd_player_start(void);
void front_game_input(void);
NSEvent *key_event(NSEvent *event);
int front_ctrl_support(int min, int max);
#endif

static void key(unsigned short code, NSEventType type, NSUInteger flags, NSString *chars,
                BOOL repeat, BOOL other) {
    TestEvent *event = [TestEvent new];
    event.keyCode = code;
    event.type = type;
    event.window = other ? nil : g_win;
    event.modifierFlags = flags;
    event.charactersIgnoringModifiers = chars;
    event.isARepeat = repeat;
    id out = key_event((NSEvent *)event);
    assert(!out || out == event);
    printf("passthrough %d\n", !!out);
}
static void tap(unsigned short code) {
    key(code, NSEventTypeKeyDown, 0, @"j", NO, NO);
    key(code, NSEventTypeKeyUp, NSEventModifierFlagCommand, @"j", NO, NO);
}

static void setup(int round) {
    trial = round;
    printf("session %d\n", trial);
    TestWindow *win = (TestWindow *)g_win;
    win.key = !(round % 5);
    win.mini = !(round % 7);
    win.active = round % 3 != 0;
    win.mouse = NSMakePoint(round % 150, round % 96);
    const char *modes[] = {"own", "separate", "each", "each", "default", "unknown"};
    if (round % 23) setenv("DM_KBD_PLAYER", modes[round % 6], 1);
    else unsetenv("DM_KBD_PLAYER");
    if (round % 17) setenv("DM_PAD_MERGE", round % 9 == 0 ? "-2" : "0", 1);
    else unsetenv("DM_PAD_MERGE");
    switch (round % 5) {
        case 0: unsetenv("DM_CTRL_PROMPT_TEXT"); break;
        case 1: setenv("DM_CTRL_PROMPT_TEXT", "{min}/{max}/{joined}\n\n{joined}\nOK\nBack", 1); break;
        case 2: setenv("DM_CTRL_PROMPT_TEXT", "Prêt\n参加 {joined}\n{min}\nOui\nNon", 1); break;
        case 3: setenv("DM_CTRL_PROMPT_TEXT", "\n\xff\n\xff\n{unknown}\n", 1); break;
        default: {
            char text[320]; memset(text, 'f', 254); strcpy(text+254, "{max}\n{min} {joined}");
            setenv("DM_CTRL_PROMPT_TEXT", text, 1);
        }
    }
    if (malformed) {
        char text[320];
        memset(text, 'x', 254);
        strcpy(text + 254, "\xc3\xa9\n\xff\nremaining\n\xfe\n\xff");
        setenv("DM_CTRL_PROMPT_TEXT", text, 1);
    }
    registered = active = 0;
    init_bindings(round % 13 == 0 ? NULL : round % 2 ? "A=40,B=38,Plus=56,RLeft=47" : "L=59,R=58,bad");
    kbd_player_start();
    init_input(round & 1, 1, 0);
    focus = 1 + round % 3;
    g_focus_keep = !!(round & 8);
    g_hq.phase = round & 16 ? HQ_PROMPT : 0;
    g_mouse_down = round % 4;
    consume = round % 13 == 0;
    tap(38);
    tap(126);
    key(123, NSEventTypeKeyDown, NSEventModifierFlagShift, @"", NO, NO);
    tap(47);
    key(123, NSEventTypeKeyUp, 0, @"", NO, NO);
    key(56, NSEventTypeFlagsChanged, NSEventModifierFlagShift, @"", NO, NO);
    key(56, NSEventTypeFlagsChanged, NSEventModifierFlagCommand, @"", NO, NO);
    key(59, NSEventTypeFlagsChanged, NSEventModifierFlagControl | NSEventModifierFlagCommand, @"", NO, NO);
    key(3, NSEventTypeKeyDown, NSEventModifierFlagFunction, @"é", NO, NO);
    key(3, NSEventTypeKeyDown, NSEventModifierFlagFunction, @"\U0001f642", NO, NO);
    key(3, NSEventTypeKeyDown, NSEventModifierFlagFunction, @"ff", NO, NO);
    key(3, NSEventTypeKeyDown, NSEventModifierFlagCommand, @"f", NO, NO);
    key(3, NSEventTypeKeyDown, 0, @"f", YES, NO);
    key(3, NSEventTypeKeyDown, 0, @"f", NO, YES);
    key(126, NSEventTypeKeyDown, NSEventModifierFlagFunction, @"\uf700", NO, NO);
    tap(round);
    tap(USHRT_MAX);
    front_game_input();
    @autoreleasepool {
        display_awake(1);
        display_awake(1);
    }
    for (int i = 0; i < 8; i++) {
        int bits = (i + round) % 8;
        input_sync(bits & 1, !!(bits & 2), !!(bits & 4));
        focus_sync();
        printf("routing %d %d\n", test_route(), g_mouse_down);
        tap(36);
    }
    test_modal(1);
    test_modal(0);
    display_awake(0); display_awake(0);
    if (registered) {
        static char owner;
        int p = keyboard.join(&owner, "external");
        assert(p == keyboard.slot_of(&owner));
        printf("keyboard %d %u %d %d\n", keyboard.can_input(), keyboard.prompt_phase(),
               keyboard.prompt_poll(), key_map_fn(keyboard.keys, 38));
        keyboard.on_activity();
        keyboard.publish(2, 99, 1, -2, 3, -4);
        keyboard.leave(&owner, p);
    }
    test_reassign();
    consume = 0;
    input_sync(1, 0, 0);
    players = trial % 4;
    avail = (trial % 3) + 1;
    a = !!(trial & 1); b = !!(trial & 2);
    close_count = 0;
}

static void drive_prompt(void) {
    if (registered) printf("prompt phase %u\n", keyboard.prompt_phase());
    printf("first %d\n", front_cp_poll());
    a = b = 0;
    printf("released %d\n", front_cp_poll());
    if (applet) {
        if (trial & 16) tap(38);
        players = 2 + trial % 4;
        a = !!(trial & 4);
        printf("after join %d\n", front_cp_poll());
        a = 0;
        front_cp_poll();
    }
    if (applet) {
        switch (trial % 8) {
            case 0: a = b = 1; break;
            case 1: tap(36); break;
            case 2: tap(53); break;
            case 3: tap(40); break;
            case 4: kb_a = 1; break;
            case 5: kb_b = 1; break;
            case 6: avail = 0; break;
            case 7: if (registered) keyboard.prompt_key(1, 1); else a = 1; break;
        }
        printf("step %d\n", front_cp_poll());
        if (registered) printf("settle phase %u\n", keyboard.prompt_phase());
        if (applet) tap(13);
    }
    a = b = kb_a = kb_b = 0;
    if (applet) front_cp_poll();
    if (applet) {
        b = 1; front_cp_poll(); b = 0; front_cp_poll();
    }
    assert(!applet && close_count == 1 && front_cp_poll() == 0);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        malformed = argc == 2 && !strcmp(argv[1], "--malformed");
#ifdef REFERENCE
        g_sync_hold = ^{ sync_hold(); };
#endif
        assert(front_ctrl_support(2, 4) == -1);
        init_bindings(NULL);
        test_modal(1);
        test_modal(0);
        TestWindow *window = [TestWindow new];
        window.contentView = [TestView new];
        g_win = (NSWindow *)window;
        g_layer = [NSObject new];
        testApp = (NSApplication *)window;
        __block BOOL finished = NO;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
            for (int i = 0; i < (malformed ? 4 : 256); ++i) {
                dispatch_sync(dispatch_get_main_queue(), ^{ @autoreleasepool { setup(i); } });
                int result = front_ctrl_support(1 + i % 5, (i % 7) ? 1 + i % 5 + i % 3 : 0);
                dispatch_sync(dispatch_get_main_queue(), ^{
                    printf("answer %d\n", result);
                    assert(!applet && close_count == 1);
                });
            }
            dispatch_async(dispatch_get_main_queue(), ^{
                finished = YES;
                CFRunLoopStop(CFRunLoopGetMain());
            });
        });
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 30.0, false);
        assert(finished);
    }
}
