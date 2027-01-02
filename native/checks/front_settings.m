// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Foundation-only AppKit doubles. Preferences and all live host state are
// intercepted here. Nothing is applied to the user's session or defaults.
#import <Foundation/Foundation.h>
#import <objc/message.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int round_id, opmode, rumble, muted, g_hud_on, g_fps_on, available;
static NSString *resources;
static struct Game { const char *id; int opmode; } game = {"Fixture", 0};
const struct Game *dm_game_cur(void) { return &game; }
#define DM_GAME_OPMODE game.opmode
#define DM_GAME_ID game.id
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vprintf(fmt, args);
    va_end(args);
    putchar('\n');
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
int dm_opmode(void) { return opmode; }
void dm_set_opmode(int n) { opmode = n; printf("mode %d\n", n); }
int dm_haptics_enabled(void) { return rumble; }
void dm_haptics_set_enabled(int n) { rumble = n; printf("rumble %d\n", n); }
int dm_audio_muted(void) { return muted; }
void dm_audio_mute_set(int n) { muted = n; printf("mute %d\n", n); }
bool hud_live_available(void) { return available; }
bool hud_on(void) { return g_hud_on; }
bool fps_on(void) { return g_fps_on; }
void fps_overlay_set(bool next) { g_fps_on = next; printf("fps %d\n", next); }

@interface FixtureLayer : NSObject
@property(nonatomic, copy) NSDictionary *developerHUDProperties;
@end
@implementation FixtureLayer
- (void)setDeveloperHUDProperties:(NSDictionary *)d {
    _developerHUDProperties = [d copy];
    printf("layer %s\n", [d[@"mode"] UTF8String]);
}
@end
static FixtureLayer *g_layer;
void set_hud(bool on) {
    g_hud_on = on;
    g_layer.developerHUDProperties = @{@"mode": on ? @"default" : @"disabled"};
}

@interface FixtureBundle : NSObject
+ (instancetype)mainBundle;
@property(readonly) NSURL *resourceURL;
@property(readonly) NSString *bundleIdentifier;
@end
@implementation FixtureBundle
+ (instancetype)mainBundle { return [self new]; }
- (NSURL *)resourceURL { return [NSURL fileURLWithPath:resources isDirectory:YES]; }
- (NSString *)bundleIdentifier { return round_id % 3 ? @"org.test.menu" : nil; }
@end

void CFPreferencesSetAppValue(CFStringRef key, CFPropertyListRef value, CFStringRef domain) {
    printf("write %s %s %s\n", ((__bridge NSString *)domain).UTF8String,
           ((__bridge NSString *)key).UTF8String, value ? ((__bridge NSString *)value).UTF8String : "default");
}
Boolean CFPreferencesAppSynchronize(CFStringRef domain) {
    assert(domain); puts("flush");
    return round_id % 9 != 0;
}

@class NSMenu;
@protocol NSMenuDelegate
- (void)menuNeedsUpdate:(NSMenu *)menu;
@end
enum { NSControlStateValueOn = 1, NSControlStateValueOff = 0 };
@interface NSMenuItem : NSObject
@property(copy) NSString *title, *subtitle, *toolTip, *keyEquivalent;
@property NSUInteger keyEquivalentModifierMask;
@property(weak) id target;
@property(strong) NSMenu *submenu;
@property SEL action;
@property BOOL enabled;
@property NSInteger tag, state;
+ (instancetype)separatorItem;
- (instancetype)initWithTitle:(NSString *)title action:(SEL)action keyEquivalent:(NSString *)key;
@end
@implementation NSMenuItem
+ (instancetype)separatorItem { return [[self alloc] initWithTitle:@"|" action:nil keyEquivalent:@""]; }
- (instancetype)initWithTitle:(NSString *)title action:(SEL)action keyEquivalent:(NSString *)key {
    if ((self = [super init])) {
        assert(title && [key isEqual:@""]);
        _title = [title copy]; _action = action; _enabled = YES;
    }
    return self;
}
- (BOOL)respondsToSelector:(SEL)sel {
    if (sel == @selector(setSubtitle:) && (round_id % 4) == 1) return NO;
    return [super respondsToSelector:sel];
}
@end
@interface NSMenu : NSObject
@property(copy) NSString *title;
@property(strong) NSMutableArray<NSMenuItem *> *items;
@property(weak) id<NSMenuDelegate> delegate;
@property BOOL autoenablesItems;
@property(readonly) NSInteger numberOfItems;
@end
@implementation NSMenu
- (instancetype)initWithTitle:(NSString *)title {
    if ((self = [super init])) {
        _title = [title copy]; _items = [NSMutableArray new]; _autoenablesItems = YES;
    }
    return self;
}
- (NSInteger)numberOfItems { return (NSInteger)_items.count; }
- (void)addItem:(NSMenuItem *)item { [_items addObject:item]; }
- (void)removeItem:(NSMenuItem *)item { [_items removeObject:item]; }
- (void)removeAllItems { [_items removeAllObjects]; }
- (void)insertItem:(NSMenuItem *)item atIndex:(NSInteger)idx { [_items insertObject:item atIndex:idx]; }
- (NSMenuItem *)itemWithTitle:(NSString *)title {
    for (NSMenuItem *item in _items) if ([item.title isEqual:title]) return item;
    return nil;
}
- (NSMenuItem *)addItemWithTitle:(NSString *)title action:(SEL)action keyEquivalent:(NSString *)key {
    NSMenuItem *it = [[NSMenuItem alloc] initWithTitle:title action:action keyEquivalent:key];
    [self addItem:it];
    return it;
}
@end

NSString *dm_mac_menu_str(const char *key, NSString *fallback) {
    return round_id % 5 ? fallback : [@"Δ " stringByAppendingString:@(key)];
}
NSString *dm_mac_menu_fmt1(const char *key, NSString *fallback, NSString *arg) {
    NSString *text = [fallback stringByReplacingOccurrencesOfString:@"%@" withString:arg];
    return round_id % 5 ? text : [NSString stringWithFormat:@"%@ %@", @(key), arg];
}
void dm_mac_l10n_apply(NSMenu *bar) {
    printf("bar");
    for (NSMenuItem *it in bar.items) printf(" / %s", it.title.UTF8String);
    putchar('\n');
}

#ifdef REFERENCE
#define NSBundle FixtureBundle
#include "reference.inc"
#else
extern void dm_mac_menu_finalize(NSMenu *bar);

// Keep the reference comparison on the unsupported path. Only the Rust
// menu offers the additional session setting when the host supports it.
static int cap = -1;
int fixture_frame_cap(bool toggle) {
    if (toggle && cap >= 0) cap ^= 1;
    return cap;
}

static void check_cap(NSMenu *settings, int i) {
    NSString *title = dm_mac_menu_str("settings.hostFPSCap", @"Host FPS cap");
    NSString *hint = dm_mac_menu_str("settings.sessionOnly", @"For this session only");
    assert(![settings itemWithTitle:title]);
    cap = i & 1;
    [settings.delegate menuNeedsUpdate:settings];
    NSMenuItem *item = [settings itemWithTitle:title];
    assert(settings.items.count == 8 && item == settings.items[3]);
    assert(item.enabled && item.target == settings.delegate && item.state == cap);
    assert(item.action == NSSelectorFromString(@"toggleHostFPSCap:"));
    assert([item.keyEquivalent isEqual:@"L"]);
    assert(item.keyEquivalentModifierMask == ((1u << 17) | (1u << 20)));
    assert([(i % 4 == 1 ? item.toolTip : item.subtitle) isEqual:hint]);
    int fps = g_fps_on;
    // Vary repeated shortcut presses and stale checkmarks. The backend's
    // new state must reach the sender before the menu is next opened.
    if (i & 2) cap ^= 1;
    for (int j = 0; j < 1 + (i >> 2) % 4; j++) {
        int next = !cap;
        ((void (*)(id, SEL, id))objc_msgSend)(item.target, item.action, item);
        assert(cap == next && item.state == next && g_fps_on == fps);
    }
    [settings.delegate menuNeedsUpdate:settings];
    item = [settings itemWithTitle:title];
    assert(item && item.state == cap);
    int last = cap;
    cap = -1;
    ((void (*)(id, SEL, id))objc_msgSend)(item.target, item.action, item);
    assert(cap == -1 && item.state == last);
    [settings.delegate menuNeedsUpdate:settings];
    assert(settings.items.count == 7 && ![settings itemWithTitle:title]);
}
#endif

static void dump(NSMenu *menu, id delegate) {
    assert(menu && !menu.autoenablesItems);
    for (NSMenuItem *item in menu.items) {
        if (item.action) assert(item.enabled && item.target == delegate);
        printf("row %s %s %d %ld %ld %d %s %s\n", item.title.UTF8String,
               item.action ? sel_getName(item.action) : "-", item.enabled, (long)item.tag,
               (long)item.state, item.target == delegate,
               item.subtitle.UTF8String ?: "-", item.toolTip.UTF8String ?: "-");
        if (item.submenu) dump(item.submenu, delegate);
    }
}

static void env(const char *name, const char *value) {
    assert(!(value ? setenv(name, value, 1) : unsetenv(name)));
}

static void configure(int i) {
    const char *locks[] = {NULL, "", "DM_OPMODE", "DM_RUMBLE", "DM_SHOW_FPS DM_METAL_HUD",
        "DM_OPMODE_X DM_SHOW_FPS2", "DM_AUDIO  DM_RUMBLE DM_METAL_HUD", "DM_OPMODE DM_RUMBLE DM_SHOW_FPS",
        "DM_OPMODE\tDM_RUMBLE", "DM_SHOW_FPS", "DM_METAL_HUD"};
    env("DM_ENV_FILE_KEYS", locks[i % 11]);
    env("DM_ENV_LAUNCH_KEYS", locks[(i / 11) % 11]);
    env("DM_AUDIO", i % 3 == 1 ? "0" : i % 3 == 2 ? "00" : NULL);
    env("DM_SAVED_CHOICES", i % 7 == 2 ? "0" : i % 7 == 3 ? "1" : NULL);
    available = i % 6 != 1;
}

static void run(int i) {
    printf("round %d\n", i);
    configure(i);
    opmode = i & 1; game.opmode = (i >> 1) & 1;
    rumble = (i >> 2) & 1; muted = (i >> 3) & 1;
    g_fps_on = (i >> 4) & 1; g_hud_on = (i >> 5) & 1;
    g_layer = i % 8 ? [FixtureLayer new] : nil;
    NSString *path = [resources stringByAppendingPathComponent:@"dm/launcher.json"];
    NSArray *rows = @[@{@"env":@"DM_OPMODE", @"default": i % 3 ? @"1" : @"0"},
                      @{@"env":@"DM_RUMBLE", @"default": i % 2 ? @"0" : @"1"},
                      @{@"env":@"DM_METAL_HUD", @"default": i % 4 ? @"0" : @"1"},
                      @{@"env":@"DM_SHOW_FPS", @"default": @"1"}];
    NSData *data = [NSJSONSerialization dataWithJSONObject:@{@"settings": i % 4 ? rows : @[]} options:0 error:NULL];
    assert([data writeToFile:path atomically:NO]);
    NSMenu *bar = [[NSMenu alloc] initWithTitle:@"bar"];
    if (i % 6) [bar addItemWithTitle:@"App" action:nil keyEquivalent:@""];
    if (i % 3) [bar addItemWithTitle:@"Window" action:nil keyEquivalent:@""];
    if (i % 2) [bar addItemWithTitle:@"Controls" action:nil keyEquivalent:@""];
    @autoreleasepool { dm_mac_menu_finalize(bar); }
    NSMenu *settings = bar.items[i % 6 ? 1 : 0].submenu;
    id delegate = settings.delegate;
    assert(delegate && settings.items.count == 7);
    dump(settings, delegate);
    // The launcher may impose a lock after the menu is displayed. Invoke
    // each action directly to also cover validation of stale targets.
    configure((i * 97 + 11) % 512);
    NSMenuItem *mode = settings.items[0].submenu.items[i % 2];
    NSArray *actions = @[@"pickConsoleMode:", @"toggleShowFPS:", @"togglePerformanceHUD:",
                         @"toggleRumble:", @"toggleMuteAudio:"];
    NSArray *items = @[mode, settings.items[2], settings.items[3], settings.items[5], settings.items[6]];
    for (unsigned j=0; j<5; j++) {
        unsigned at = (j + i) % 5;
        SEL sel = NSSelectorFromString(actions[at]);
        ((void (*)(id, SEL, id))objc_msgSend)(delegate, sel, items[at]);
    }
    [settings.delegate menuNeedsUpdate:settings];
    dump(settings, delegate);
#ifndef REFERENCE
    check_cap(settings, i);
#endif
    printf("end %d %d %d %d %d\n", opmode, g_fps_on, g_hud_on, rumble, muted);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    @autoreleasepool {
        resources = @(argv[1]);
        dm_mac_menu_finalize(nil);
        for (round_id = 0; round_id < 512; round_id++) @autoreleasepool { run(round_id); }
    }
}
