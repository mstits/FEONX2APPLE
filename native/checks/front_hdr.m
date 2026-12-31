// Synthetic menu and layer doubles. The test intercepts preference writes
// and main-queue work. No AppKit, Metal device, audio or game is involved.
#import <Foundation/Foundation.h>
#import <CoreGraphics/CGColorSpace.h>
#import <Metal/MTLPixelFormat.h>
#import <objc/runtime.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdio.h>

#define DM_GAME_ID "Synthetic"
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
static int round_id, requested, native, repoll;
static id rules;
static NSMutableArray<dispatch_block_t> *jobs;
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vprintf(fmt, args);
    va_end(args);
    puts("");
}
int mtl_hdr_requested(void) { return requested; }
int mtl_hdr_game_native(void) { return native; }
void mtl_hdr_set_requested(int mode) { printf("choose %d\n", mode); requested = mode; }
void front_edr_poll(void);
void mtl_present_edr(float potential, float live) {
    printf("edr %a %a\n", potential, live);
    if (repoll) {
        repoll = 0;
        front_edr_poll();
    }
}

CFStringRef CFBundleGetIdentifier(CFBundleRef bundle) {
    assert(bundle);
    return round_id % 19 ? CFSTR("org.example.synthetic") : NULL;
}
CFTypeRef CFBundleGetValueForInfoDictionaryKey(CFBundleRef bundle, CFStringRef key) {
    assert(bundle && CFEqual(key, CFSTR("DMSettings")));
    return (__bridge CFTypeRef)rules;
}
void CFPreferencesSetAppValue(CFStringRef key, CFPropertyListRef value, CFStringRef domain) {
    assert(CFEqual(domain, CFSTR("org.example.synthetic")));
    printf("write %s %s\n", ((__bridge NSString *)key).UTF8String,
           value ? ((__bridge NSString *)value).UTF8String : "<removed>");
}
Boolean CFPreferencesAppSynchronize(CFStringRef domain) {
    assert(CFEqual(domain, CFSTR("org.example.synthetic")));
    puts("sync");
    return round_id % 7 != 0;
}

void dispatch_async_f(dispatch_queue_t queue, void *ctx, dispatch_function_t task) {
    assert(queue == dispatch_get_main_queue());
    [jobs addObject:^{ task(ctx); }];
}
static void drain(void) {
    printf("queued %lu\n", (unsigned long)jobs.count);
    while (jobs.count) {
        dispatch_block_t work = jobs.firstObject;
        [jobs removeObjectAtIndex:0];
        work();
    }
}

#define CATransaction TestTransaction
#define CAMetalLayer TestLayer
@interface CATransaction : NSObject
+ (void)begin;
+ (void)setDisableActions:(BOOL)disabled;
+ (void)commit;
@end
@implementation CATransaction
+ (void)begin { puts("begin"); }
+ (void)setDisableActions:(BOOL)disabled { printf("disabled %d\n", disabled); }
+ (void)commit { puts("commit"); }
@end
@interface CAMetalLayer : NSObject
@property(nonatomic) BOOL wantsExtendedDynamicRangeContent;
@property(nonatomic) MTLPixelFormat pixelFormat;
@property(nonatomic) CGColorSpaceRef colorspace;
@end
@implementation CAMetalLayer
- (void)setWantsExtendedDynamicRangeContent:(BOOL)on {
    printf("extended %d\n", on);
    _wantsExtendedDynamicRangeContent = on;
}
- (void)setPixelFormat:(MTLPixelFormat)format {
    printf("format %lu\n", (unsigned long)format);
    _pixelFormat = format;
}
- (void)setColorspace:(CGColorSpaceRef)space {
    assert(space);
    CFStringRef name = CGColorSpaceCopyName(space);
    printf("space %s\n", ((__bridge NSString *)name).UTF8String);
    CFRelease(name);
    CGColorSpaceRelease(_colorspace);
    if (round_id % 23 == 0) _colorspace = NULL;
    else if (round_id % 37 == 0) _colorspace = CGColorSpaceCreatePattern(NULL);
    else _colorspace = CGColorSpaceRetain(space);
}
- (void)dealloc { CGColorSpaceRelease(_colorspace); }
@end

@interface NSScreen : NSObject
@property double maximumPotentialExtendedDynamicRangeColorComponentValue;
@property double maximumExtendedDynamicRangeColorComponentValue;
@end
@implementation NSScreen @end
@interface NSWindow : NSObject
@property(strong) NSScreen *screen;
@end
@implementation NSWindow @end

@class NSMenu, NSMenuItem;
@protocol NSMenuDelegate
- (void)menuNeedsUpdate:(NSMenu *)menu;
@end
@protocol NSMenuItemValidation
- (BOOL)validateMenuItem:(NSMenuItem *)item;
@end
@protocol ControlActions
- (void)pick:(NSMenuItem *)item;
- (void)cycle:(id)sender;
@end
enum {
    NSControlStateValueOn = 1, NSControlStateValueOff = 0,
    NSEventModifierFlagControl = 1 << 18, NSEventModifierFlagCommand = 1 << 20
};
@interface NSMenuItem : NSObject
@property(weak) id target;
@property(strong) NSMenu *submenu;
@property(copy) NSString *title, *keyEquivalent;
@property SEL action;
@property NSInteger tag, state;
@property NSUInteger keyEquivalentModifierMask;
+ (instancetype)separatorItem;
@end
@implementation NSMenuItem
+ (instancetype)separatorItem { return [self new]; }
@end
@interface NSMenu : NSObject
@property(weak) id<NSMenuDelegate> delegate;
@property(strong) NSMutableArray<NSMenuItem *> *items;
@property(copy) NSString *title;
- (instancetype)initWithTitle:(NSString *)title;
- (void)addItem:(NSMenuItem *)item;
- (NSMenuItem *)addItemWithTitle:(NSString *)title action:(SEL)action keyEquivalent:(NSString *)key;
- (void)update;
@end
@implementation NSMenu
- (instancetype)initWithTitle:(NSString *)title {
    if ((self = [super init])) {
        _title = [title copy];
        _items = [NSMutableArray array];
    }
    return self;
}
- (void)addItem:(NSMenuItem *)item { [self.items addObject:item]; }
- (NSMenuItem *)addItemWithTitle:(NSString *)title action:(SEL)action keyEquivalent:(NSString *)key {
    NSMenuItem *item = [NSMenuItem new];
    item.title = title;
    item.action = action;
    item.keyEquivalent = key;
    [self addItem:item];
    return item;
}
- (void)update {
    puts("update");
    for (NSMenuItem *item in self.items) {
        if (!item.action) continue;
        assert(item.target);
        BOOL enabled = [item.target validateMenuItem:item];
        printf("  %ld %ld %d\n", (long)item.tag, (long)item.state, enabled);
    }
}
@end

static NSWindow *g_win;
static CAMetalLayer *g_layer;
#import "shared.h"
#ifdef REFERENCE
#import "front_mac_prefs.h"
static void dm_mac_hdr_save_choice(int);
static void hdr_menu_log(const char *);
#define dispatch_async(queue, block) [jobs addObject:block]
#import "reference.h"
static void install_hdr_menu(NSMenu *wm) {
#include "install.inc"
}
static void test_screen(NSScreen *s) { hdr_screen(s); hdr_menu_screen(); }
static void test_mute(int muted) { mute_save_choice(muted); }
#else
extern void front_hdr_layer_apply(CAMetalLayer *, int);
extern void front_layer_hdr(int);
extern void install_hdr_menu(NSMenu *);
extern void test_screen(NSScreen *);
extern void test_mute(int);
id test_win(void) { return g_win; }
id test_layer(void) { return g_layer; }
NSArray *feo_dm_mac_launcher_json_rows(NSString *path) { return dm_mac_launcher_json_rows(path); }
BOOL feo_dm_mac_setting_persist_choice(NSString *domain, const char *env, NSString *value, NSString *def) {
    return dm_mac_setting_persist_choice(domain, env, value, def);
}
#endif

static void settings(NSString *path, unsigned n) {
    NSArray *options = @[@[@"0"], @[@"1", @"bt"], @[@"2"]];
    NSMutableArray *rows = [NSMutableArray arrayWithObject:@{@"env": @"DM_HDR_X"}];
    if (n % 7 != 1) [rows addObject:@{@"env": @"DM_AUDIO_MUTE"}];
    if (n % 5) {
        id offered = @[options, @[], @[@[], @1, @[@"1"]], @0, @[@[@"2"]]][(n / 5) % 5];
        [rows addObject:@{@"env": @"DM_HDR", @"options": offered,
                          @"default": @[@"0", @"1", @"2", @1][(n / 7) % 4]}];
        [rows addObject:@{@"env": @"DM_HDR", @"options": options}];
    }
    if (n % 31 == 0) {
        [NSFileManager.defaultManager removeItemAtPath:path error:NULL];
    } else {
        NSData *data = n % 31 == 1 ? [@"invalid" dataUsingEncoding:NSUTF8StringEncoding] :
            [NSJSONSerialization dataWithJSONObject:@{@"settings": rows} options:0 error:NULL];
        assert([data writeToFile:path atomically:NO]);
    }
    rules = @[@[], @1, @[@0, @{@"env": @"DM_HDR", @"values": @[@"0", @"1", @"2"]}],
              @[@{@"env": @"DM_HDR"}, @{@"env": @"DM_HDR", @"values": @[@"1"]}],
              @[@{@"env": @"DM_HDR", @"values": @2}]][(n / 11) % 5];
    const char *lists[] = {"DM_HDR", "DM_HDR_X DM_AUDIO_MUTE", " A   DM_HDR  DM_AUDIO_MUTE ",
                           "XDM_HDR DM_AUDIO_MUTE1", "DM_HDR\tDM_AUDIO_MUTE", "", "X DM_HDR"};
    if (n % 11) setenv("DM_ENV_FILE_KEYS", lists[n % 7], 1);
    else unsetenv("DM_ENV_FILE_KEYS");
    if (n % 13) setenv("DM_ENV_LAUNCH_KEYS", lists[(n / 7) % 7], 1);
    else unsetenv("DM_ENV_LAUNCH_KEYS");
    if (n % 4) setenv("DM_SAVED_CHOICES", n % 4 == 1 ? "0" : n % 4 == 2 ? "1" : "00", 1);
    else unsetenv("DM_SAVED_CHOICES");
}

static NSMenu *install(void) {
    NSMenu *window = [[NSMenu alloc] initWithTitle:@"Window"];
    install_hdr_menu(window);
    NSMenu *menu = window.items.lastObject.submenu;
    assert(window.items.count == 2 && menu.items.count == 5);
    assert([menu.title isEqual:@"HDR"] && [window.items.lastObject.title isEqual:menu.title]);
    for (NSMenuItem *item in menu.items) {
        if (item.action) {
            assert(item.target == menu.delegate);
            printf("item %s %s %s %lu\n", item.title.UTF8String, sel_getName(item.action),
                   item.keyEquivalent.UTF8String, (unsigned long)item.keyEquivalentModifierMask);
        }
    }
    return menu;
}

int main(int argc, char **argv) {
    assert(argc == 2);
    @autoreleasepool {
        NSString *path = @(argv[1]);
        assert([path isEqual:[NSBundle.mainBundle.resourceURL URLByAppendingPathComponent:@"dm/launcher.json"].path]);
        jobs = [NSMutableArray array];
        g_win = [NSWindow new];
        test_screen(nil);
        front_hdr_layer_apply(nil, 0);
        NSMenu *menu = nil;
        for (unsigned n = 0; n < 320; n++) @autoreleasepool {
            round_id = n;
            printf("scenario %u\n", n);
            if (n % 67 == 0) menu = install();
            assert(menu.delegate);
            settings(path, n);
            requested = (int)(n % 5) - 1;
            native = (n / 5) % 2;
            NSScreen *screen = n % 17 ? [NSScreen new] : nil;
            screen.maximumPotentialExtendedDynamicRangeColorComponentValue =
                (double[]){0.875, 1.0, 1.000000001, 8.0}[(n / 10) % 4];
            screen.maximumExtendedDynamicRangeColorComponentValue = 1.0 + (double)n / 320.0;
            g_win.screen = screen;
            test_screen(screen);
            [menu.delegate menuNeedsUpdate:menu];
            NSMenuItem *pick = menu.items[(n / 3) % 3], *cycle = menu.items.lastObject;
            [pick.target pick:pick];
            [pick.target pick:pick];
            [cycle.target cycle:cycle];
            test_mute(n % 2);
            test_mute(1 - n % 2);

            g_layer = n % 29 ? [CAMetalLayer new] : nil;
            front_hdr_layer_apply(g_layer, n % 2);
            front_layer_hdr(n % 2);
            front_layer_hdr(n % 2);
            front_edr_poll();
            front_edr_poll();
            if (n % 3 == 1) front_layer_hdr(1 - n % 2);
            if (n % 3 == 2) { front_layer_hdr(1); front_layer_hdr(0); }
            if (n % 13 == 1) g_win.screen = nil;
            drain();
            // A request arriving during delivery must queue another poll.
            repoll = n % 8 == 0 && g_win.screen != nil;
            front_edr_poll();
            drain();
            assert(!repoll);
        }
    }
}
