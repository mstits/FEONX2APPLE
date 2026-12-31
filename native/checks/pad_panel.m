// Headless controller panel comparison. All UI classes are Foundation doubles.
// Both runs use the same mock registry, in-memory preferences, and private plist.
#import <Foundation/Foundation.h>
#import <objc/message.h>
#include <assert.h>
#define DM_GAME_PROFILE_IMPL
#include "game_profile.h"
#include "input_map.h"
#include "pad_map.h"

const dm_game_t *dm_game_cur(void) {
    static dm_game_t game = {.id = "SYNTHETIC"};
    return &game;
}

static NSMutableDictionary *prefs;
static int fail_sync, syncs, alerts, published, resets, attached, keepalive;
static void check_domain(CFStringRef domain) {
    assert([(__bridge NSString *)domain isEqual:@"org.nxnative.synthetic"]);
}
CFPropertyListRef CFPreferencesCopyAppValue(CFStringRef key, CFStringRef domain) {
    check_domain(domain);
    return CFBridgingRetain(prefs[(__bridge NSString *)key]);
}
void CFPreferencesSetAppValue(CFStringRef key, CFPropertyListRef value, CFStringRef domain) {
    check_domain(domain);
    prefs[(__bridge NSString *)key] = (__bridge id)value;
}
Boolean CFPreferencesAppSynchronize(CFStringRef domain) {
    check_domain(domain);
    syncs++;
    return !fail_sync;
}

enum {
    NSWindowStyleMaskTitled = 1, NSWindowStyleMaskClosable = 2,
    NSBackingStoreBuffered = 2, NSControlStateValueOff = 0, NSControlStateValueOn = 1,
    PAD_OFF = 0, PAD_DPAD, PAD_LEFT_STICK, PAD_RIGHT_STICK, PAD_TOUCH
};

@interface NSView : NSObject
@property NSRect frame;
@property NSMutableArray<NSView *> *subviews;
@property NSString *title;
@property NSString *stringValue;
@property NSInteger tag;
@property NSInteger state;
@property BOOL enabled;
@property BOOL hidden;
@property(weak) id target;
@property SEL action;
- (instancetype)initWithFrame:(NSRect)rect;
- (void)addSubview:(NSView *)view;
- (void)scrollToPoint:(NSPoint)point;
@end

@implementation NSView
- (instancetype)init {
    self = [super init];
    _subviews = [NSMutableArray array];
    _enabled = YES;
    return self;
}
- (instancetype)initWithFrame:(NSRect)rect {
    self = [self init];
    self.frame = rect;
    return self;
}
- (void)addSubview:(NSView *)view { [_subviews addObject:view]; }
- (void)scrollToPoint:(NSPoint)point { assert(point.x == 0 && point.y == 343); }
@end

@interface NSScrollView : NSView
@property(nonatomic) NSView *documentView;
@property BOOL hasVerticalScroller;
@property(readonly) NSView *contentView;
@property(readonly) NSSize contentSize;
@end
@implementation NSScrollView
- (NSView *)contentView { return self; }
- (NSSize)contentSize { return self.frame.size; }
- (void)setDocumentView:(NSView *)v { _documentView = v; [self addSubview:v]; }
@end

@interface NSButton : NSView
+ (instancetype)buttonWithTitle:(NSString *)title target:(id)t action:(SEL)a;
+ (instancetype)checkboxWithTitle:(NSString *)title target:(id)t action:(SEL)a;
@end
@implementation NSButton
+ (instancetype)buttonWithTitle:(NSString *)title target:(id)t action:(SEL)a {
    NSButton *b = [self new]; b.title = title; b.target = t; b.action = a;
    return b;
}
+ (instancetype)checkboxWithTitle:(NSString *)title target:(id)t action:(SEL)a {
    return [self buttonWithTitle:title target:t action:a];
}
@end
@interface NSTextField : NSView
+ (instancetype)labelWithString:(NSString *)title;
+ (instancetype)wrappingLabelWithString:(NSString *)title;
@end
@implementation NSTextField
+ (instancetype)labelWithString:(NSString *)title {
    NSTextField *f = [self new]; f.stringValue = title; return f;
}
+ (instancetype)wrappingLabelWithString:(NSString *)title { return [self labelWithString:title]; }
@end

@interface NSPopUpButton : NSButton
@property NSMutableArray *items;
@property NSInteger indexOfSelectedItem;
- (void)addItemWithTitle:(NSString *)str;
- (void)addItemsWithTitles:(NSArray *)arr;
- (void)removeAllItems;
- (void)selectItemAtIndex:(NSInteger)i;
@end
@implementation NSPopUpButton
- (instancetype)init {
    self = [super init]; _items = [NSMutableArray array]; return self;
}
- (void)addItemWithTitle:(NSString *)str { [self.items addObject:str]; }
- (void)addItemsWithTitles:(NSArray *)arr { [self.items addObjectsFromArray:arr]; }
- (void)removeAllItems { [self.items removeAllObjects]; self.indexOfSelectedItem = 0; }
- (void)selectItemAtIndex:(NSInteger)i {
    assert(i >= 0 && i < (NSInteger)self.items.count); self.indexOfSelectedItem = i;
}
@end

@interface NSPanel : NSObject
@property NSString *title;
@property BOOL releasedWhenClosed;
@property NSView *contentView;
- (instancetype)initWithContentRect:(NSRect)r styleMask:(NSUInteger)s backing:(NSUInteger)b defer:(BOOL)d;
- (void)center;
- (void)makeKeyAndOrderFront:(id)sender;
@end
static __weak NSPanel *window;
@implementation NSPanel
- (instancetype)initWithContentRect:(NSRect)r styleMask:(NSUInteger)s backing:(NSUInteger)b defer:(BOOL)d {
    assert(!window && NSEqualRects(r, NSMakeRect(0,0,520,770)) && s == 3 && b == 2 && !d);
    self = [super init];
    self.contentView = [[NSView alloc] initWithFrame:r]; window = self;
    return self;
}
- (void)center { assert([self.title isEqual:@"Controller Mapping"]); }
- (void)makeKeyAndOrderFront:(id)sender { assert(!sender && !self.releasedWhenClosed); }
@end
@interface NSMenuItem : NSView
@end
@implementation NSMenuItem
@end
@interface NSMenu : NSObject
@property NSMenuItem *item;
- (instancetype)initWithTitle:(NSString *)str;
- (NSMenuItem *)addItemWithTitle:(NSString *)str action:(SEL)a keyEquivalent:(NSString *)key;
@end
@implementation NSMenu
- (instancetype)initWithTitle:(NSString *)str {
    assert([str isEqual:@"Controllers"]); return [super init];
}
- (NSMenuItem *)addItemWithTitle:(NSString *)str action:(SEL)a keyEquivalent:(NSString *)key {
    assert([str isEqual:@"Button Mapping…"] && !key.length);
    self.item = [NSMenuItem new]; self.item.action = a; return self.item;
}
@end

@interface NSAlert : NSObject
@property NSString *messageText;
@property NSString *informativeText;
- (NSInteger)runModal;
@end
@implementation NSAlert
- (NSInteger)runModal {
    printf("alert %s %s\n", self.messageText.UTF8String, self.informativeText.UTF8String);
    alerts++;
    return 1;
}
@end
static int views, menus, windows, messages;
void dm_mac_l10n_apply_view(NSView *v) { assert(v == window.contentView); views++; }
void dm_mac_l10n_apply(NSMenu *m) { assert(m.item.target); menus++; }
void dm_mac_l10n_apply_window(NSPanel *p) { assert(p == window); windows++; }
void dm_mac_l10n_apply_alert(NSAlert *a) { assert(a.messageText.length); messages++; }

@interface DMController : NSObject {
@public
    int slot, map[24], pad_mode[2];
    BOOL gyro_enabled;
}
@property NSString *model;
@property NSString *name;
@end
@implementation DMController
@end
static NSMutableArray<DMController *> *g_devices;
static int g_merge;
static void controller_reset_motion(DMController *d) { assert(d); resets++; }
static void controller_attach_motion(DMController *d) { assert(d); attached++; }
static void steam_keepalive(DMController *d) { assert(d); keepalive++; }
static void controller_publish(DMController *d) { assert(d); published++; }

#ifdef REFERENCE
#include "input_preferences_mac.h"
#include "reference.h"
static const pad_map *controller_button_map(void) { return &g_button_map; }
static void controller_panel_start(void) {
    g_maps = [NSMutableDictionary dictionary];
    g_controls_domain = input_preferences_domain();
    controller_reload_maps();
    NSString *root = @(getenv("DM_ROOT"));
    g_legacy_maps = [NSDictionary dictionaryWithContentsOfFile:[root stringByAppendingPathComponent:@"controllers.plist"]];
}
#else
extern void controller_panel_start(void);
extern const pad_map *controller_button_map(void);
extern NSMenu *front_controllers_menu(void);
extern void controller_panel_refresh(void);
extern void controller_map_for(const char *, int *, int *, int *);
static void controller_load_map(DMController *d) {
    int gyro;
    controller_map_for(d.model.UTF8String, d->map, d->pad_mode, &gyro);
    d->gyro_enabled = gyro;
}
void controller_panel_reload(void) {
    for (DMController *d in g_devices) {
        BOOL old = d->gyro_enabled;
        controller_load_map(d);
        if (d->gyro_enabled != old) {
            controller_reset_motion(d); controller_attach_motion(d); steam_keepalive(d);
        }
    }
}
size_t controller_panel_count(void) {
    size_t count = 0;
    for (DMController *d in g_devices) count += d->slot >= 0;
    return count;
}
void *controller_panel_pad(size_t index, const char **name, const char **model, int *player, int *map, int *pads, int *gyro) {
    for (DMController *d in g_devices) if (d->slot >= 0 && index-- == 0) {
        *name = d.name.UTF8String;
        *model = d.model.UTF8String;
        *player = g_merge ? 0 : d->slot;
        memcpy(map, d->map, sizeof d->map);
        memcpy(pads, d->pad_mode, sizeof d->pad_mode);
        *gyro = d->gyro_enabled;
        return (__bridge void *)d;
    }
    return NULL;
}
void controller_panel_update(const char *model, const int *map, const int *pads, int gyro, int reset) {
    for (DMController *d in g_devices) {
        if (!model) { memcpy(d->map, map, 16 * sizeof(int)); continue; }
        if (strcmp(model, d.model.UTF8String)) continue;
        int prev = d->gyro_enabled;
        memcpy(d->map + 16, map + 16, 8 * sizeof(int));
        memcpy(d->pad_mode, pads, sizeof d->pad_mode);
        d->gyro_enabled = gyro;
        if (reset == 1 || (reset == 2 && prev != gyro)) {
            controller_reset_motion(d); controller_attach_motion(d); steam_keepalive(d);
        }
    }
}
void controller_panel_recenter(void *handle) {
    DMController *d = (__bridge DMController *)handle;
    controller_reset_motion(d); controller_attach_motion(d);
}
void controller_panel_publish(void) {
    for (DMController *d in g_devices) controller_publish(d);
}
#endif

static NSView *find_control(NSView *v, SEL sel, int tag) {
    if (v.action == sel && v.tag == tag) return v;
    for (NSView *sub in v.subviews) {
        NSView *b = find_control(sub, sel, tag);
        if (b) return b;
    }
    return nil;
}
static NSView *control(const char *name, int tag) {
    NSView *b = find_control(window.contentView, sel_registerName(name), tag);
    assert(b);
    return b;
}
static void fire(NSView *b) {
    assert(b.action && b.target);
    ((void (*)(id, SEL, id))objc_msgSend)(b.target, b.action, b);
}
static void choose(const char *action, int tag, int n) {
    NSPopUpButton *b = (NSPopUpButton *)control(action, tag);
    if (!b.enabled) return;
    [b selectItemAtIndex:n];
    fire(b);
}
static void describe(NSView *v, int verbose) {
    if (verbose) printf("frame %.0f %.0f %.0f %.0f %s %s\n", v.frame.origin.x, v.frame.origin.y,
        v.frame.size.width, v.frame.size.height, (v.title ?: @"").UTF8String, (v.stringValue ?: @"").UTF8String);
    if (v.action) {
        if (verbose) printf("action %s %ld ", sel_getName(v.action), v.tag);
        printf("%d%d%ld", v.enabled, v.hidden, v.state);
        if ([v isKindOfClass:NSPopUpButton.class]) {
            NSPopUpButton *b = (NSPopUpButton *)v;
            printf(".%ld", b.indexOfSelectedItem);
            if (verbose || b.action == sel_registerName("selectDevice:")) {
                printf("(%s)", [b.items componentsJoinedByString:@"|"].UTF8String);
            }
        }
        printf(" ");
    }
    for (NSView *child in v.subviews) describe(child, verbose);
}
static void snapshot(int step, int verbose) {
    printf("step %d sync %d publish %d reset %d keepalive %d alerts %d l10n %d %d %d\n",
        step, syncs, published, resets, keepalive, alerts, views, menus, windows);
    assert(resets == attached && alerts == messages && windows == 1);
    describe(window.contentView, verbose);
    printf(" %s\n", window.contentView.subviews[1].stringValue.UTF8String);
    const pad_map *shared = controller_button_map();
    for (unsigned i = 0; i < IM_PAD_N; i++) printf("%d ", shared->to[i]);
    putchar('\n');
    for (DMController *d in g_devices) {
        printf("pad %d %d %d %d", d->slot, d->pad_mode[0], d->pad_mode[1], d->gyro_enabled);
        for (int i = 0; i < DM_PAD_BUTTONS; i++) printf(" %d", d->map[i]);
        putchar('\n');
    }
    NSData *data = [NSJSONSerialization dataWithJSONObject:prefs options:NSJSONWritingSortedKeys error:NULL];
    assert(data); fwrite(data.bytes, 1, data.length, stdout); putchar('\n');
}
static DMController *device(NSString *name, NSString *model, int slot) {
    DMController *d = [DMController new];
    d.name = name; d.model = model; d->slot = slot;
    controller_load_map(d);
    [g_devices addObject:d];
    return d;
}
static void set_env(const char *key, const char *value) {
    if (value) setenv(key, value, 1);
    else unsetenv(key);
}
static void fixture(int n) {
    const char *launch[] = {NULL, "DM_PAD_MAP", " DM_PAD_MAP_EXTRA  DM_OTHER ", "DM_KEYMAP", "", "DM_KEYMAP  DM_PAD_MAP "};
    set_env("DM_ENV_LAUNCH_KEYS", launch[n % 6]);
    set_env("DM_ENV_FILE_KEYS", n % 7 == 0 ? "DM_OTHER DM_PAD_MAP" : "DM_PAD_MAP_OTHER");
    set_env("DM_PAD_MAP", n % 4 == 0 ? NULL : "A=Y,Y=none,LS=Shake,GL=A,broken,GR=Y");
    set_env("DM_SAVED_CHOICES", n % 5 <= 1 ? "0" : NULL);
    NSArray *maps = @[@"A=B,B=A,X=Shake,Y=none,GL=R,GR=Plus", @"A=A,unknown", @42, @"",
        @"Paddle1=L,BackL=R,GL=Y,Touchpad=Minus", @"GL=Shake,GR=none", @"LS=X,Down=R",
        [@"A=A," stringByPaddingToLength:1024 withString:@"A=A," startingAtIndex:0]];
    NSArray *values = @[@(-1), @(-2), @0, @2, @15, @16, @63, @64, @"7", @1.5, @NO, @YES, @4];
    NSMutableDictionary *buttons = [@{@"0": @63} mutableCopy];
    for (int i = 16; i < 24; i++) buttons[@(i).stringValue] = values[(n+i) % values.count];
    id options = @{@"pads": @[values[n % values.count], values[(n+3) % values.count]],
                   @"buttons": buttons, @"gyro": values[(n+5) % values.count]};
    prefs = [@{@"launcher.DM_PAD_MAP": maps[(n / 3) % maps.count],
        @"controller.Valve Triton": options,
        @"controller.Model X": n % 3 ? @{@"buttons": @[], @"gyro": @NO, @"pads": @[@1]} : @55,
        @"controller.Model Y": @{@"pads": @[@2, @4], @"buttons": @{@"19":@63}, @"gyro": @YES}} mutableCopy];
    g_merge = n & 1;
    fail_sync = n % 11 == 3;
}

int main(void) {
    @autoreleasepool {
        assert(getenv("DM_ROOT") && !strcmp(getenv("DM_ROOT"), getenv("TMPDIR")));
        NSMutableArray *legacy = [NSMutableArray array];
        NSArray *targets = @[@3, @(-1), @63, @4, @(-2), @16, @1.25, @"0"];
        for (int i = 0; i < DM_PAD_BUTTONS; i++) [legacy addObject:targets[i % targets.count]];
        NSDictionary *models = @{@"Valve Triton": @{@"buttons": legacy, @"pads": @[@3, @9], @"gyro": @NO},
                                 @"Model X": legacy, @"Model Y": @{@"buttons": @[@0]}};
        assert([models writeToFile:@"controllers.plist" atomically:YES]);
        prefs = [NSMutableDictionary dictionary];
        g_devices = [NSMutableArray array];
        controller_panel_start();
        const pad_map *shared = controller_button_map();
        NSMenu *menu = front_controllers_menu();
        controller_panel_refresh();
        assert(!window);
        for (int n = 0; n < 256; n++) @autoreleasepool {
            printf("round %d\n", n);
            [g_devices removeAllObjects];
            controller_panel_refresh();
            fixture(n);
            if (n % 16 == 0) menu = front_controllers_menu();
            fire(menu.item);
            if (n == 0) snapshot(0, 1);
            DMController *first = device(@"Éast", @"Valve Triton", n % 8);
            DMController *other = device(@"West", @"Model X", (n+1) % 8);
            device(@"Twin", @"Valve Triton", (n+2) % 8);
            device(@"Wait", @"Model X", -1);
            device(@"Gyro", @"Model Y", (n+4) % 8);
            controller_panel_refresh();
            snapshot(1, 0);
            choose("mapButton:", n % 16, (n*7) % 18);
            choose("mapButton:", 16+n % 8, (n*13) % 18);
            choose("mapPad:", n % 2, n % 5);
            NSView *gyro = control("mapGyro:", 0);
            assert(gyro.enabled);
            gyro.state = (n/2) % 2; fire(gyro);
            if (control("recenterGyro:", 0).enabled) fire(control("recenterGyro:", 0));
            snapshot(2, 0);
            choose("selectDevice:", 0, n % 4);
            NSView *import = control("importPrevious:", 0);
            if (import.enabled && !import.hidden) fire(import);
            NSView *preset = control("preset:", (n/4) % 2);
            if (preset.enabled) fire(preset);
            choose("mapButton:", 16+(n+3) % 8, n % 18);
            first->slot = -1;
            [g_devices removeObject:other];
            controller_panel_refresh();
            snapshot(3, 0);
            if (n % 3 == 0) set_env("DM_SAVED_CHOICES", "0");
            else if (n % 3 == 1) unsetenv("DM_SAVED_CHOICES");
            fire(menu.item);
            device(@"Added", @"Valve Triton", 6);
            device(@"Unseen", @"No legacy", 7);
            controller_panel_refresh();
            choose("selectDevice:", 0, 3);
            assert(control("importPrevious:", 0).hidden);
            snapshot(4, 0);
            assert(shared == controller_button_map());
        }
        assert([models isEqual:[NSDictionary dictionaryWithContentsOfFile:@"controllers.plist"]]);
        assert(alerts > 0 && published > 0 && keepalive > 0 && views > 200);
    }
    return 0;
}
