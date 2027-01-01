// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Foundation-only menu doubles. Dispatch fake actions after draining the
// construction pool, then replace the menu on the same application object.
#import <Foundation/Foundation.h>
#import <objc/message.h>
#include <assert.h>
#include "front_mac_present.h"

enum {
    NSControlStateValueOn = 1, NSControlStateValueOff = 0,
    NSEventModifierFlagShift = 1 << 17, NSEventModifierFlagControl = 1 << 18,
    NSEventModifierFlagCommand = 1 << 20
};

static int round_id, extra_count, muted, motion, calls;
int dm_audio_muted(void) { return muted; }
int dm_stick_motion_enabled(void) { return motion; }

@class NSMenu;
@interface NSMenuItem : NSObject
@property(copy) NSString *title, *keyEquivalent;
@property SEL action;
@property NSUInteger keyEquivalentModifierMask;
@property NSInteger state;
@property(weak) id target;
@property(strong) NSMenu *submenu;
+ (instancetype)separatorItem;
@end
@implementation NSMenuItem
+ (instancetype)separatorItem {
    NSMenuItem *item = [self new];
    item.title = @"|";
    item.keyEquivalent = @"";
    return item;
}
@end

@interface NSMenu : NSObject
@property(copy) NSString *title;
@property(strong) NSMutableArray<NSMenuItem *> *items;
@property(readonly) NSInteger numberOfItems;
- (instancetype)initWithTitle:(NSString *)title;
- (void)addItem:(NSMenuItem *)item;
- (NSMenuItem *)addItemWithTitle:(NSString *)s action:(SEL)a keyEquivalent:(NSString *)key;
- (NSMenuItem *)insertItemWithTitle:(NSString *)s action:(SEL)a keyEquivalent:(NSString *)key atIndex:(NSInteger)i;
@end
@implementation NSMenu
- (instancetype)init { return [self initWithTitle:@""]; }
- (instancetype)initWithTitle:(NSString *)title {
    assert(title);
    if ((self = [super init])) {
        _title = [title copy];
        _items = [NSMutableArray new];
    }
    return self;
}
- (NSInteger)numberOfItems { return (NSInteger)_items.count; }
- (void)addItem:(NSMenuItem *)item { [_items addObject:item]; }
- (NSMenuItem *)addItemWithTitle:(NSString *)s action:(SEL)a keyEquivalent:(NSString *)key {
    return [self insertItemWithTitle:s action:a keyEquivalent:key atIndex:self.numberOfItems];
}
- (NSMenuItem *)insertItemWithTitle:(NSString *)s action:(SEL)a keyEquivalent:(NSString *)key atIndex:(NSInteger)i {
    assert(s && key && i >= 0 && i <= self.numberOfItems);
    NSMenuItem *item = [NSMenuItem new];
    item.title = s;
    item.action = a;
    item.keyEquivalent = key;
    item.keyEquivalentModifierMask = NSEventModifierFlagCommand;
    [_items insertObject:item atIndex:(NSUInteger)i];
    return item;
}
@end

static void record(SEL action, NSMenuItem *sender) {
    assert(sender && sender.action == action);
    printf("action %s %s\n", sel_getName(action), sender.title.UTF8String);
    ++calls;
}

@interface FixtureApp : NSObject
@property(strong) NSMenu *mainMenu;
@end
@implementation FixtureApp
- (void)terminate:(NSMenuItem *)item { record(_cmd, item); }
- (void)toggleFullScreen:(NSMenuItem *)item { record(_cmd, item); }
@end
@interface FixtureView : NSObject
@property BOOL keepOnTop, pauseOnFocusLoss;
@end
@implementation FixtureView
- (void)toggleKeepOnTop:(NSMenuItem *)item { record(_cmd, item); }
- (void)togglePauseOnFocusLoss:(NSMenuItem *)item { record(_cmd, item); }
- (void)toggleMuteSound:(NSMenuItem *)item { record(_cmd, item); }
- (void)toggleStickMotion:(NSMenuItem *)item { record(_cmd, item); }
- (void)reassignPlayers:(NSMenuItem *)item { record(_cmd, item); }
@end
@interface DmShotTarget : NSObject
@end
@implementation DmShotTarget
- (void)takeScreenshot:(NSMenuItem *)item { record(_cmd, item); }
- (void)showScreenshots:(NSMenuItem *)item { record(_cmd, item); }
@end
DmShotTarget *shot_target(void) { return [DmShotTarget new]; }

// These submenus are separate host components. Check their insertion points
// and pass tagged placeholders through the rest of the installation.
void feo_front_extra_menus(NSMenu *bar) {
    assert(bar.numberOfItems == 1 && bar.items[0].submenu.numberOfItems == 1);
    for (int i = 0; i < extra_count; ++i) {
        NSString *name = [NSString stringWithFormat:@"Extra %d", i];
        [bar addItemWithTitle:name action:nil keyEquivalent:@""].submenu = [[NSMenu alloc] initWithTitle:name];
    }
}
void install_hdr_menu(NSMenu *window) {
    assert(window.numberOfItems == 4 && [window.title isEqual:@"Window"]);
    [window addItem:NSMenuItem.separatorItem];
    [window addItemWithTitle:@"HDR" action:nil keyEquivalent:@""].submenu =
        [[NSMenu alloc] initWithTitle:@"HDR"];
}
NSMenu *front_controllers_menu(void) { return [[NSMenu alloc] initWithTitle:@"Controllers"]; }
void dm_mac_menu_finalize(NSMenu *bar) {
    assert(bar.numberOfItems == extra_count + 4);
    NSMenuItem *window = bar.items[extra_count + 2];
    assert([bar.items[extra_count + 1].submenu.title isEqual:@"Controls"]);
    assert([window.submenu.title isEqual:@"Window"] && window.submenu.numberOfItems == 9);
    assert([bar.items.lastObject.submenu.title isEqual:@"Controllers"]);
    [bar insertItemWithTitle:@"Settings" action:nil keyEquivalent:@"" atIndex:1].submenu =
        [[NSMenu alloc] initWithTitle:@"Settings"];
    [bar.items removeObject:window];
    [bar addItem:window];
}

#ifdef REFERENCE
#define DM_GAME_NAME title.UTF8String
#define NSApp application
static DmShotTarget *g_shot_target;
static void build_menu(FixtureApp *application, FixtureView *v, NSString *title,
                       int want_top, int strict_focus_keep) {
#include "reference.inc"
}
#else
void build_menu(FixtureApp *app, FixtureView *view, NSString *title, int top, int strict);
#endif

static void inspect(NSMenu *menu, FixtureApp *app, FixtureView *view, DmShotTarget *shots) {
    printf("menu %s %ld\n", menu.title.UTF8String, (long)menu.numberOfItems);
    for (NSMenuItem *item in menu.items) {
        id target = item.target;
        assert(!target || target == view || target == shots);
        printf("item %s [%s] %s %lu %ld %s\n", item.title.UTF8String,
               item.keyEquivalent.UTF8String, item.action ? sel_getName(item.action) : "-",
               (unsigned long)item.keyEquivalentModifierMask, (long)item.state,
               target == view ? "view" : target == shots ? "capture" : "responder");
        if (item.action) {
            id receiver = target ?: app;
            assert([receiver respondsToSelector:item.action]);
            ((void (*)(id, SEL, id))objc_msgSend)(receiver, item.action, item);
        }
        if (item.submenu) inspect(item.submenu, app, view, shots);
    }
}

int main(void) {
    @autoreleasepool {
        FixtureApp *app = [FixtureApp new];
        __weak DmShotTarget *last = nil;
        __weak NSMenu *previous = nil;
        for (round_id = 0; round_id < 768; ++round_id) @autoreleasepool {
            int bits = round_id / 3;
            int top = round_id % 3;
            int strict = (bits & 1) ? (bits & 128 ? -7 : 1) : 0;
            FixtureView *view = [FixtureView new];
            view.keepOnTop = (bits & 2) != 0;
            view.pauseOnFocusLoss = (bits & 4) != 0;
            muted = bits & 8;
            motion = (bits & 16) ? -1 : 0;
            extra_count = (bits >> 5) & 3;
            calls = 0;
            printf("round %d top %d strict %d extras %d\n", round_id, top, strict, extra_count);
            @autoreleasepool {
                NSString *name = bits & 128 ? @"Écran 🔭 100% @ %@" : @"Fixture";
                NSString *title = round_id ? [NSString stringWithFormat:@"%@ %d", name, round_id] : @"";
                build_menu(app, view, title, top, strict);
            }
            assert(!last && !previous);
            NSMenu *bar = app.mainMenu;
            assert(bar.numberOfItems == extra_count + 5);
            NSMenu *window = bar.items.lastObject.submenu;
            DmShotTarget *target = window.items[7].target;
            assert([target isKindOfClass:DmShotTarget.class] && window.items[8].target == target);
            assert((window.items[1].action == NULL) == (top == FRONT_MAC_TOP_SPACES));
            assert((window.items[2].action == NULL) == (strict != 0));
            inspect(bar, app, view, target);
            assert(calls == 9 - (top == FRONT_MAC_TOP_SPACES) - (strict != 0));
            last = target;
            previous = bar;
        }
    }
    return 0;
}
