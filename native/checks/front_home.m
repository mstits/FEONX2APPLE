// Feed the same synthetic events to the pinned front_mac.m functions and
// the Rust host. Do not construct NSApplication, NSWindow or any real view.
#import <Cocoa/Cocoa.h>
#import <GameController/GameController.h>
#import <QuartzCore/QuartzCore.h>
#include "home_quit.h"
#include <assert.h>

static int mode, buttons, count, modal, mini, key, hidden, active, full, ready;
static double now;
static bool malformed;
static void (^click)(NSInteger);
static void (^timer)(NSTimer *);
static NSMutableArray *jobs;
static NSNotificationCenter *local;
static id window, application, pad;
static struct { int pad_on; } g_in;
int G_MOUSE_DOWN;
int fake_pid(void) { return 804; }
int fake_modal(void) { return modal; }
NSWindow *fake_window(void) { return ready ? window : nil; }
NSApplication *fake_app(void) { return application; }
bool pad_enabled(void) { return g_in.pad_on; }
double fake_now(void) { return now; }
uint64_t fake_time(uint64_t t, int64_t d) { return t + d; }
static void enqueue(uint64_t due, void (^block)(void)) {
    printf("after %llu\n", due);
    [jobs addObject:[block copy]];
}
void fake_after(uint64_t due, void *q, void *ctx, void (*run)(void *)) {
    (void)q;
    enqueue(due, ^{ run(ctx); });
}
static void drain(void) {
    while (jobs.count) {
        void (^block)(void) = jobs.firstObject;
        [jobs removeObjectAtIndex:0];
        block();
    }
}
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
}
void display_awake(int on) { printf("display %d\n", on); }
void input_sync(int k, int m, int box) {
    printf("sync %d %d %d\n", k, m, box);
    g_in.pad_on = k && !m && !box;
}
void dm_focus_set(int state) { printf("focus %d\n", state); }
void dm_audio_suspend(int on) { printf("audio %d\n", on); }
void dm_gfx_suspend(int on) { printf("graphics %d\n", on); }
void dm_touch_set(const void *p, int n) { assert(!p && !n); puts("touch"); }
void front_home_poll(void);
void front_controllers_quit_prompt(int on) {
    printf("block %d\n", on);
    if (on && mode % 5 == 0 && !count) front_home_poll();
}
int front_controllers_connected_count(void) { return count; }
GCController *front_controllers_quit_buttons(int *home, int *a, int *b, int *can) {
    *home = buttons & 1;
    *a = !!(buttons & 2);
    *b = !!(buttons & 4);
    *can = count > 0;
    return *home && count ? pad : nil;
}
void front_controllers_menu_dirs(int *up, int *down) {
    *up = !!(buttons & 8);
    *down = !!(buttons & 16);
}
struct Game { int program; const char *id, *tid, *name; };
static struct Game game = {0, NULL, NULL, "Test"};
struct Game *dm_game_cur(void) { return &game; }
void dm_mac_l10n_apply_hq_texts(const char *env, char out[8][256], const char *name) {
    assert(!strcmp(name, game.name));
    for (int i = 0; i < 7; i++) {
        char custom[256];
        hq_text_line(env, i, "", custom, 256);
        if (!custom[0] || !strcmp(custom, "\r")) snprintf(out[i], 256, "row %d", i);
    }
}
@interface Center : NSNotificationCenter @end
@implementation Center
- (void)postNotificationName:(NSString *)name object:(id)obj userInfo:(id)info deliverImmediately:(BOOL)flag {
    assert(!obj && !info && flag);
    printf("post %s\n", name.UTF8String);
}
@end

@interface Double : NSObject @end
@implementation Double
+ (id)defaultCenter { return local; }
+ (id)controllers { return count ? @[pad] : @[]; }
- (id)extendedGamepad { return self; }
- (id)buttonA { return self; }
- (id)buttonB { return self; }
- (NSString *)sfSymbolsName { return @"button"; }
- (NSInteger)readControllerHomeButtonInAppAction:(NSInteger *)by withError:(NSError **)error {
    *by = 1;
    *error = nil;
    return 1;
}
+ (id)scheduledTimerWithTimeInterval:(double)dt repeats:(BOOL)repeats block:(void (^)(NSTimer *))block {
    assert(dt == 1.0/60 && repeats);
    puts("start timer");
    timer = [block copy];
    return [Double new];
}
- (void)invalidate { timer = nil; puts("stop timer"); }
+ (void)runAnimationGroup:(void (^)(NSAnimationContext *))group completionHandler:(void (^)(void))done {
    group((id)[Double new]);
    void (^finish)(void) = [done copy];
    finish();
}
- (void)setDuration:(double)d { assert(d == 0.18); }
- (id)animator { return self; }
- (void)setAlphaValue:(double)a { printf("alpha %g\n", a); }
- (void)removeFromSuperview { puts("remove"); }
- (void)addSubview:(id)view { assert(view); puts("add"); }
- (id)contentView { return self; }
- (NSRect)bounds { return NSMakeRect(0, 0, 600 + mode, 300 + mode); }
- (BOOL)isActive { return active; }
- (BOOL)isHidden { return hidden; }
- (BOOL)isKeyWindow { return key; }
- (BOOL)isMiniaturized { return mini; }
- (NSUInteger)styleMask { return full ? NSWindowStyleMaskFullScreen : 0; }
- (void)toggleFullScreen:(id)sender { assert(!sender); puts("fullscreen"); }
+ (void)setHiddenUntilMouseMoves:(BOOL)value { assert(!value); puts("cursor"); }
+ (NSArray *)runningApplicationsWithBundleIdentifier:(NSString *)name {
    assert([name isEqual:@"mock"]);
    return mode % 2 ? @[application] : @[];
}
+ (id)sharedWorkspace { return application; }
+ (id)configuration { return application; }
+ (id)currentApplication { return application; }
- (id)URLForApplicationWithBundleIdentifier:(NSString *)name {
    assert([name isEqual:@"mock"]);
    return mode % 4 ? application : nil;
}
- (void)openApplicationAtURL:(id)url configuration:(id)config completionHandler:(id)handler {
    assert(url && config && !handler);
    puts("open");
}
- (void)yieldActivationToApplication:(id)other { assert(other); puts("yield"); }
- (BOOL)activateFromApplication:(id)other options:(NSUInteger)options {
    assert(other && options == NSApplicationActivateAllWindows);
    return mode % 3 != 0;
}
- (void)hide:(id)sender { assert(!sender); hidden = 1; active = key = 0; puts("hide"); }
- (void)unhide:(id)sender { assert(!sender); hidden = 0; puts("unhide"); }
- (void)makeKeyAndOrderFront:(id)sender { assert(!sender); key = mode % 11 != 0; puts("key"); }
- (void)activate { active = 1; puts("activate"); }
@end

Class fake_class(const char *name) {
    if (!strcmp(name, "GCControllerHomeButtonSettingsManager")) {
#if defined(__MAC_27_0)
        if (@available(macOS 27.0, *)) return Double.class;
#endif
        return Nil;
    }
    if (!strcmp(name, "NSMutableArray")) return NSMutableArray.class;
    if (!strcmp(name, "NSOperationQueue")) return NSOperationQueue.class;
    return Double.class;
}
NSView *feo_hq_menu_view_click(NSRect bounds, NSString *title, NSArray *labels, NSInteger sel, NSString *glyph, void (^choose)(NSInteger)) {
    printf("menu %.0f %s %s %ld %s\n", bounds.size.height, title.UTF8String, [labels componentsJoinedByString:@"|"].UTF8String, sel, (glyph ?: @"-").UTF8String);
    if (malformed) {
        assert([title isEqual:@""] && [labels.firstObject isEqual:@""]);
        assert([labels.lastObject isEqual:@"row 3"]);
        puts("invalid UTF-8 handled");
    }
    click = [choose copy];
    return (id)[Double new];
}
NSView *feo_hq_card_view(NSRect bounds, NSString *title, NSString *note, NSString *quit, NSString *cancel, NSString *a, NSString *b, int primary) {
    printf("card %.0f %s %s %s %s %s %s %d\n", bounds.size.width, title.UTF8String, note.UTF8String,
           quit.UTF8String, cancel.UTF8String, (a ?: @"-").UTF8String, (b ?: @"-").UTF8String, primary);
    return (id)[Double new];
}
NSView *feo_hq_hold_view(NSRect bounds, NSString *label, CAShapeLayer **ring) {
    printf("hold %.0f %s\n", bounds.size.width, label.UTF8String);
    *ring = (id)[Double new];
    return (id)[Double new];
}
void feo_hq_hold_set(CAShapeLayer *ring, double fill) { assert(ring); printf("fill %.14f\n", fill); }
#ifdef REFERENCE
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define DM_GAME_NAME game.name
#define getpid fake_pid
#define CACurrentMediaTime fake_now
#define dispatch_time fake_time
#define dispatch_after(deadline, queue, ...) enqueue(deadline, __VA_ARGS__)
#define NSApp fake_app()
#define g_win fake_window()
#define g_mouse_down G_MOUSE_DOWN
#define g_text_box modal
#define hq_hold_view feo_hq_hold_view
#define hq_hold_set feo_hq_hold_set
#define hq_menu_view_click feo_hq_menu_view_click
#define hq_prompt_view(...) feo_hq_card_view(__VA_ARGS__, 1)
static void focus_sync(void);
#include "reference.h"
#define test_key dc_handle_key
#define test_prompt() (g_hq.phase == HQ_PROMPT)
#define bg_active() (!!g_bg)
#define dc_paused() (!!g_dc.paused)
#else
extern void hq_start(void), bg_start(void), hq_log_setting(void), hq_close(void), dc_count_changed(int);
extern int test_key(unsigned short, int);
extern bool test_prompt(void), bg_active(void), dc_paused(void);
#endif
void focus_sync(void) { printf("sync focus %d\n", test_prompt()); }
void request_app_terminate(void) { puts("terminate"); }

static void poll(int mask, double elapsed) {
    now += elapsed;
    buttons = mask;
    if (timer && mode % 2) timer(nil);
    else front_home_poll();
}
static void set_count(int n) {
    count = n;
    dc_count_changed(n);
}
static void fire(NSString *name, id obj) {
    [local postNotificationName:name object:obj];
}
static void session(void) {
    // The real process starts once. Reset only the per-session Home gesture
    // state here, after closing the previous session and draining its jobs.
#ifdef REFERENCE
    g_hq = (home_quit){0};
#endif
    printf("round %d\n", mode);
    setenv("DM_HOME_QUIT", mode % 13 ? "1" : "0", 1);
    setenv("DM_HOME_MENU", mode % 9 ? "1" : "0", 1);
    setenv("DM_HOME_MENU_LAUNCHER", mode % 4 ? "1" : "0", 1);
    setenv("DM_DISCONNECT_PAUSE", mode % 7 ? "1" : "0", 1);
    setenv("DM_LAUNCHER_BUNDLE_ID", mode % 6 ? "mock" : "", 1);
    char labels[1024];
    snprintf(labels, sizeof labels, "Hold %d\n\n\r\nQuit %d\n\nResume\n\n%s", mode, mode, mode % 2 ? "Title" : "");
    setenv("DM_HOME_QUIT_TEXT", labels, 1);
    hq_start();
    buttons = modal = mini = hidden = full = 0;
    key = active = ready = g_in.pad_on = 1;
    G_MOUSE_DOWN = mode % 2;
    set_count(mode % 8 + 1);
    hq_log_setting();
    poll(0, 0);
    poll(1, 0);
    poll(1, 0.29);
    poll(1, 0.01 + (mode % 30) / 50.);
    poll(1 | (mode % 2 ? 2 : 0), 2.0);
    poll(0, 0);
    printf("key %d %d\n", test_key(53, 0), test_prompt());
    if (mode == 255) {
        assert(test_key(36, 1));
        return;
    }
    switch (mode % 4) {
        case 0: poll(6, 0); break;
        case 1: test_key(53, 1); break;
        case 2: count = 0; poll(0, 0); count = 1; break;
        default: hq_close(); break;
    }
    poll(0, 0);
    poll(1, 0);
    poll(0, (mode % 61) * 0.01);
    poll(16, 0);
    poll(16, 0);
    poll(0, 0);
    poll(24, 0);
    poll(0, 0);
    if (mode % 12 == 0) {
        poll(8, 0);
        poll(0, 0);
    }
    if (click) {
        click(-1);
        click(3);
    }
    full = (mode % 3 != 0);
    modal = mode % 17 == 0;
    if (mode % 5 && click) click(mode % 10 == 2 ? 2 : 1);
    else poll(2, 0);
    buttons = 0;
    if (bg_active()) {
        if (mode % 4 == 1) fire(@"org.nxnative.resume.804", nil);
        if (mode % 5 && mode % 13) {
            full = 0;
            fire(NSWindowDidExitFullScreenNotification, window);
        }
        drain();
        if (mode % 2) fire(NSApplicationDidUnhideNotification, application);
        else fire(NSApplicationDidBecomeActiveNotification, application);
        drain();
    }
    test_key(53, 1);
    hq_close();
    key = active = g_in.pad_on = 1;
    modal = 0;
    poll(0, 0);
    set_count(1);
    set_count(0);
    set_count(2);
    set_count(0);
    mini = mode % 10 == 1;
    ready = mode % 19 != 1;
    if (mode % 12 == 7) count = 1;
    if (mode % 11 == 5) {
        poll(1, 0);
        poll(1, 2);
    }
    drain();
    mini = 0;
    ready = 1;
    printf("disconnect %d\n", dc_paused());
    hq_close();
    key = mode % 7 != 1;
    bool disabled_resume = mode % 13 == 0 && mode % 9 == 0 && dc_paused() && key;

    switch (mode % 6) {
        case 0: test_key(49, 1); break;
        case 1: if (click) click(0); break;
        case 2: fire(@"org.nxnative.quit.804", nil); break;
        case 3: test_key(36, 1); break;
        default: set_count(1); break;
    }
    set_count(1);
    poll(0, 0);
    hq_close();
    if (disabled_resume) {
        // The pinned code has no subsequent eligible poll to stop this
        // timer. Assert the leak, then explicitly tear it down at the session
        // boundary. The Rust callback must already have stopped it.
        assert(!dc_paused() && !test_prompt());
#ifdef REFERENCE
        assert(timer && g_hq_timer && g_hq.phase == HQ_IDLE);
        [g_hq_timer invalidate];
        g_hq_timer = nil;
#else
        assert(!timer);
#endif
    }
    fire(@"org.nxnative.resume.804", nil);
    drain();
}
// The reference would throw when adding a nil label to the array. Exercise
// this extra guard independently of the byte-for-byte comparison.
static void truncated_labels(void) {
    char field[257], lines[600];
    memset(field, 'x', 254);
    memcpy(field + 254, "\xC3\xA9", 3);
    snprintf(lines, sizeof lines, "\n\n\n\n\n%s\n\n%s", field, field);
    setenv("DM_HOME_QUIT_TEXT", lines, 1);
    malformed = true;
    ready = key = active = g_in.pad_on = 1;
    hq_start();
    set_count(1);
    poll(1, 0);
    poll(0, 0.1);
    assert(click);
    hq_close();
}
static void disabled_gestures(void) {
    setenv("DM_HOME_QUIT", "0", 1);
    setenv("DM_HOME_MENU", "0", 1);
    setenv("DM_DISCONNECT_PAUSE", "1", 1);
    unsetenv("DM_HOME_QUIT_TEXT");
    malformed = false;
    hq_start();
    set_count(1);
    set_count(0);
    drain();
    assert(dc_paused() && timer);
    assert(test_key(49, 1));
    assert(!dc_paused() && !timer);
    puts("disconnect timer retired");
}
int main(int argc, char **argv) {
    (void)argv;
    @autoreleasepool {
        local = [Center new];
        window = [Double new];
        application = [Double new];
        pad = [Double new];
        jobs = [NSMutableArray new];
        bg_start();
        if (argc == 2) {
            truncated_labels();
            disabled_gestures();
        }
        else for (mode = 0; mode < 256; mode++) @autoreleasepool { session(); }
    }
    return 0;
}
