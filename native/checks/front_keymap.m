// Foundation-only preference and bundle doubles. Never read live preferences.
#import <Foundation/Foundation.h>
#include <assert.h>
#define DM_GAME_PROFILE_IMPL
#include "game_profile.h"

static unsigned trial, reads;
static id saved;
static __weak NSString *copied;

const dm_game_t *dm_game_cur(void) {
    static dm_game_t game = {.id = "SYNTHETIC"};
    return &game;
}

@interface TestBundle : NSObject
+ (instancetype)mainBundle;
@property(readonly) NSString *bundleIdentifier;
@end
@implementation TestBundle
+ (instancetype)mainBundle { return [self new]; }
- (NSString *)bundleIdentifier {
    if (trial % 3 == 0) return nil;
    return trial % 7 ? @"org.example.Keyboard" : @"";
}
@end

CFPropertyListRef CFPreferencesCopyAppValue(CFStringRef key, CFStringRef domain) {
    ++reads;
    assert(reads == 1 && domain && CFEqual(key, CFSTR("launcher.DM_KEYMAP")));
    printf("read <%s>\n", ((__bridge NSString *)domain).UTF8String);
    if ([saved isKindOfClass:NSString.class]) {
        // Ensure the caller receives a live +0 string and the pool releases it.
        NSMutableString *value = [saved mutableCopy];
        copied = value;
        return CFBridgingRetain(value);
    }
    return saved ? CFBridgingRetain(saved) : NULL;
}

#ifdef REFERENCE
#define NSBundle TestBundle
#include "input_preferences_mac.h"
static NSString *feo_front_keymap(void) {
    (void)input_preference_write; // The pinned header also defines this unused static helper.
    return input_preference_map(input_preferences_domain(), "DM_KEYMAP", 0);
}
#else
NSString *feo_front_keymap(void);
#endif

static void variable(const char *key, const char *value) {
    int rc = value ? setenv(key, value, 1) : unsetenv(key);
    assert(rc == 0);
}

static NSString *long_map(NSUInteger size) {
    return [@"" stringByPaddingToLength:size withString:@"A=1," startingAtIndex:0];
}

static id sample(unsigned n) {
    if (n < 128) return [NSString stringWithFormat:@"A=%u,B=none", n];
    switch (n % 16) {
        case 0: return nil;
        case 1: return @42;
        case 2: return @[@"Left=5"];
        case 3: return @"";
        case 4: return @"sHaKe=126,SL=9,Rup=60,";
        case 5: return @"A=1,,B=5";
        case 6: return @"Plus=9,NoKey=3";
        case 7: return @"B=127,RRight=128";
        case 8: return @"Ä=1";
        case 9: return @"A=🌱";
        case 10: return @"GL=A";
        case 11: return @"Minus=002,Down=0,Up=NONE";
        case 12:
        case 13: {
            // Both parse successfully. Only one fits the saved byte limit.
            return long_map(1023 + n % 2);
        }
        default: {
            // Validation sees the C string prefix. The length check counts
            // the entire NSString, including the multibyte tail after NUL.
            NSString *suffix = [@"" stringByPaddingToLength:509 withString:@"é" startingAtIndex:0];
            NSString *s = [NSString stringWithFormat:@"A=1%C%@%@", (unichar)0, suffix, n % 2 ? @"!!" : @"!"];
            assert([s lengthOfBytesUsingEncoding:NSUTF8StringEncoding] == 1023 + n % 2);
            return s;
        }
    }
}

static void configure(unsigned n) {
    if (n < 256) {
        variable("DM_KEYMAP", NULL);
        variable("DM_ENV_LAUNCH_KEYS", n % 2 ? "DM_KEYMAP" : NULL);
        variable("DM_ENV_FILE_KEYS", "DM_KEYMAP");
        variable("DM_SAVED_CHOICES", NULL);
        saved = sample(n);
        return;
    }
    // All combinations of value presence, launch provenance and env.txt.
    unsigned i = n - 256;
    const char *lists[] = {NULL, "", "DM_KEYMAP", "FOO   DM_KEYMAP  BAR",
        "DM_KEYMAP_EXTRA XDM_KEYMAP", "FOO\tDM_KEYMAP", "dm_keymap", " DM_KEYMAP DM_KEYMAP "};
    const char *values[] = {NULL, "", "bad,Shake=8", "A=55", "é=1", "A=1,\xff", "B=4",
                            long_map(1024).UTF8String};
    const char *enabled[] = {NULL, "0", "00", "1", "false"};
    variable("DM_ENV_LAUNCH_KEYS", lists[i % 8]);
    variable("DM_ENV_FILE_KEYS", lists[(i / 8) % 8]);
    variable("DM_KEYMAP", values[i / 64]);
    variable("DM_SAVED_CHOICES", enabled[i % 5]);
    saved = i % 7 == 0 ? @"invalid" : @"Right=36,A=7";
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    for (trial = 0; trial < 768; ++trial) {
        @autoreleasepool {
            printf("trial %u\n", trial);
            configure(trial);
            reads = 0;
            NSString *map = feo_front_keymap();
            if (reads && map) assert(map == copied);
            NSData *bytes = [map dataUsingEncoding:NSUTF8StringEncoding];
            printf("map %s\n", map ? [bytes base64EncodedStringWithOptions:0].UTF8String : "<nil>");
            saved = nil;
        }
        assert(copied == nil);
    }
}
