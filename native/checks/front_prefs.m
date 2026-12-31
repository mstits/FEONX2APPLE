// Foundation-only synthetic settings inputs and in-memory preference writes.
#import <Foundation/Foundation.h>
#include <assert.h>
#define DM_GAME_PROFILE_IMPL
#include "game_profile.h"

const dm_game_t *dm_game_cur(void) {
    static dm_game_t game = {.id = "SYNTHETIC"};
    return &game;
}

static int round_id;
static int writes, syncs;
static const char *text(NSString *s) { return s ? s.UTF8String : "<nil>"; }
void CFPreferencesSetAppValue(CFStringRef key, CFPropertyListRef value, CFStringRef domain) {
    assert(++writes == 1);
    printf("write %s %s %s\n", text((__bridge NSString *)domain),
           text((__bridge NSString *)key), text((__bridge NSString *)value));
}
Boolean CFPreferencesAppSynchronize(CFStringRef domain) {
    assert(++syncs == writes);
    printf("sync %s\n", text((__bridge NSString *)domain));
    return round_id % 7 != 0;
}

@interface TestBundle : NSObject
+ (instancetype)mainBundle;
@property(readonly) NSString *bundleIdentifier;
@property(readonly) NSURL *resourceURL;
@end
@implementation TestBundle
+ (instancetype)mainBundle { return [self new]; }
- (NSString *)bundleIdentifier {
    return round_id % 11 == 0 ? @"" : round_id % 3 ? @"org.example.Bundle" : nil;
}
- (NSURL *)resourceURL {
    return round_id % 13 ? [NSURL fileURLWithPath:NSFileManager.defaultManager.currentDirectoryPath] : nil;
}
@end

@interface TestItem : NSObject
@property(copy) NSString *subtitle, *toolTip;
@property BOOL modern;
@end
@implementation TestItem
- (BOOL)respondsToSelector:(SEL)sel {
    if (sel == @selector(setSubtitle:)) return _modern;
    return [super respondsToSelector:sel];
}
@end

#ifdef REFERENCE
#include "pref_strings.h"
#define NSBundle TestBundle
#define NSMenuItem TestItem
#include "reference.h"
#define test_lock dm_mac_setting_lock
#define test_label dm_mac_setting_lock_subtitle
#define test_subtitle dm_mac_menu_item_set_subtitle
#define test_default dm_mac_setting_default_in
#define feo_dm_mac_launcher_json_rows dm_mac_launcher_json_rows
#define feo_dm_mac_setting_persist_choice dm_mac_setting_persist_choice
#else
void dm_mac_menu_reset_cache(void);
int test_lock(const char *);
NSString *test_label(int, NSString *);
void test_subtitle(TestItem *, NSString *);
NSString *test_default(const char *, NSString *, NSString *);
NSArray *feo_dm_mac_launcher_json_rows(NSString *);
BOOL feo_dm_mac_setting_persist_choice(NSString *, const char *, NSString *, NSString *);
#endif

static void variable(const char *name, const char *s) {
    int result = s ? setenv(name, s, 1) : unsetenv(name);
    assert(result == 0);
}

static void locks(int i, const char *env) {
    const char *keys[] = {NULL, "", "DM_FOO", " DM_FOO_MORE DM_FO ", "DM_HDR  DM_FOO  ",
                          "DM_FOO\tDM_HDR", "dm_foo", "  DM_HDR", "DM_FOO DM_FOO", "DM_FÖÖ"};
    variable("DM_ENV_FILE_KEYS", keys[i % 10]);
    variable("DM_ENV_LAUNCH_KEYS", keys[(i / 10) % 10]);
    const char *overrides[] = {NULL,
        "{\"settings.currentSetInEnvFile\":\"File (%@)\",\"settings.setInEnvFile\":\"File\"}",
        "{\"settings.currentSetAtLaunch\":\"%1$@ on launch\",\"settings.setAtLaunch\":\"Launch\"}",
        "{\"settings.currentSetInEnvFile\":\"%d\",\"settings.currentSetAtLaunch\":\"broken\"}"};
    variable("DM_MAC_MENU_TEXT", overrides[i % 4]);
    dm_mac_menu_reset_cache();
    int lock = test_lock(env);
    printf("lock %d %d %d %d %d\n", lock, test_lock(""), test_lock("DM_FOO"),
           test_lock("DM_HDR"), test_lock("DM_FÖÖ"));
    NSString *label = i % 3 == 0 ? nil : i % 3 == 1 ? @"" : @"High 100% ⚡";
    for (int k = 0; k <= 3; ++k) {
        NSString *title = test_label(k, label);
        printf("title %d %s\n", k, text(title));
        test_subtitle(nil, title);
        for (int modern = 0; modern < 2; ++modern) {
            TestItem *item = [TestItem new];
            item.modern = modern;
            item.subtitle = item.toolTip = @"initial";
            test_subtitle(item, i % 17 ? title : @"");
            printf("item %s %s\n", text(item.subtitle), text(item.toolTip));
        }
    }
}

static NSString *launcher(int i) {
    NSString *value = [NSString stringWithFormat:@"choice-%d", i];
    NSArray *rows = @[@"wrong", NSNull.null, @12, @[], @{}, @{@"env": @1, @"default": @"x"},
                      @{@"env": @"DM_FOO", @"default": @0}, @{@"env": @"DM_FOO", @"default": NSNull.null},
                      @{@"env": @"DM_FOO", @"default": value}, @{@"env": @"DM_FOO", @"default": @"later"},
                      @{@"env": @"DM_HDR", @"default": @""}, @{@"env": @"DM_FÖÖ", @"default": @"🌐"}];
    NSArray *documents = @[@[], @{}, @{@"settings": NSNull.null}, @{@"settings": @{}},
                           @{@"settings": @[]}, @{@"settings": rows}, @{@"settings": @[rows.lastObject]}];
    NSData *data = [NSJSONSerialization dataWithJSONObject:documents[i % 7] options:0 error:NULL];
    if (i % 11 == 1) data = [@"{oops" dataUsingEncoding:NSUTF8StringEncoding];
    if (i % 13 == 1) data = NSData.data;
    NSString *file = i % 2 ? @"explicit path.json" : @"dm/launcher.json";
    assert([data writeToFile:file atomically:YES]);
    if (i % 19 == 1) return @"no-file";
    if (i % 2) return file;
    return i % 4 ? nil : @"";
}

static void scenario(int i) {
    const char *names[] = {"DM_FOO", "DM_HDR", "DM_FÖÖ", "DM_MISSING", ""};
    const char *env = names[i % 5];
    printf("round %d\n", i);
    locks(i, env);
    NSString *path = launcher(i);
    NSArray *rows = feo_dm_mac_launcher_json_rows(path);
    if (rows) {
        NSData *json = [NSJSONSerialization dataWithJSONObject:rows options:NSJSONWritingSortedKeys error:NULL];
        puts(text([[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding]));
    } else puts("nil rows");
    for (int j = 0; j < 5; ++j) {
        NSString *choice = test_default(names[j], i % 3 ? @"fallback" : nil, path);
        printf("default %s %s\n", names[j], text(choice));
    }
    const char *saved[] = {NULL, "0", "1", "", "00", "off"};
    variable("DM_SAVED_CHOICES", saved[(i / 5) % 6]);
    NSString *domain = i % 4 == 1 ? @"" : i % 4 == 2 ? @"org.example.Explicit" : nil;
    NSString *value = i % 17 == 0 ? nil : i % 3 ? @"choice" : @"";
    NSString *def = i % 13 == 1 ? nil : i % 2 ? value : @"other";
    writes = syncs = 0;
    BOOL ok = feo_dm_mac_setting_persist_choice(domain, i % 23 ? env : NULL, value, def);
    assert(writes == syncs);
    printf("persist %d %d\n", ok, writes);
}

int main(void) {
    for (round_id = 0; round_id < 320; ++round_id) {
        @autoreleasepool { scenario(round_id); }
    }
    return 0;
}
