// SPDX-License-Identifier: MIT
// Exercise the AppKit selectors on Foundation objects and supply every CG
// display entry point locally. No display, window or Metal device is opened.
#import <Foundation/Foundation.h>
#import <AppKit/NSWindow.h>
#import <CoreGraphics/CoreGraphics.h>
#import <IOKit/graphics/IOGraphicsTypes.h>
#include <assert.h>
#include <math.h>
#include <stdatomic.h>
#include <stdio.h>

@interface ScreenDouble : NSObject
@property NSDictionary *deviceDescription;
@property NSInteger maximumFramesPerSecond;
@property NSTimeInterval minimumRefreshInterval, maximumRefreshInterval;
@property CGRect frame;
@end
@implementation ScreenDouble
@end

@interface WindowDouble : NSObject
@property ScreenDouble *screen;
@property NSWindowStyleMask styleMask;
@end
@implementation WindowDouble
@end

@interface LayerDouble : NSObject
@property(nonatomic) BOOL opaque;
@end
@implementation LayerDouble
- (void)setOpaque:(BOOL)opaque {
    _opaque = opaque;
    printf("opaque %d\n", opaque);
}
@end

static double clock_s;
static ScreenDouble *notified;
static unsigned trial, link_120, enter, fail, lag, no_modes, no_current, mirrored, builtin;
static void (^jobs[32])(void);
static int64_t due[32];
static int count;
static void run_jobs(void) {
    for (int n = 0; count; ++n) {
        assert(n < 32);
        int i = 0;
        for (int j = 1; j < count; ++j)
            if (due[j] < due[i]) i = j;
        if (due[i] > (int64_t)(clock_s * 1e9)) break;
        void (^job)(void) = jobs[i];
        for (int j = i; j + 1 < count; ++j) {
            jobs[j] = jobs[j + 1];
            due[j] = due[j + 1];
        }
        jobs[--count] = nil;
        job();
    }
}
static void schedule(int64_t when, void (^job)(void)) {
    assert(count < 32);
    printf("queue %lld\n", when);
    due[count] = when;
    jobs[count++] = job;
}

double CACurrentMediaTime(void) { return clock_s; }
dispatch_time_t dispatch_time(dispatch_time_t when, int64_t delta) {
    assert(when == DISPATCH_TIME_NOW);
    return (int64_t)(clock_s * 1e9) + delta;
}
void dispatch_async_f(dispatch_queue_t q, void *ctx, dispatch_function_t fn) {
    assert(q == dispatch_get_main_queue());
    schedule(0, ^{ fn(ctx); });
}
void dispatch_after_f(dispatch_time_t when, dispatch_queue_t q, void *ctx, dispatch_function_t fn) {
    assert(q == dispatch_get_main_queue());
    schedule(when, ^{ fn(ctx); });
}

void dm_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    puts("");
}
int mtl_link_vrr_120_hz(int hz) {
    printf("link %d\n", hz);
    return link_120 && hz >= 120 && hz % 120 == 0;
}
static void hdr_screen(ScreenDouble *s) { printf("hdr %ld\n", (long)s.maximumFramesPerSecond); }
static void hdr_menu_screen(void) { puts("menu"); }

struct CGDisplayMode {
    int32_t io;
    size_t w,h,pw,ph;
    double hz;
    unsigned flags;
    bool usable;
    int refs;
};
enum { NMODES = 12 };
static struct CGDisplayMode modes[NMODES];
static CGDisplayModeRef current[3], selected;
static CGDirectDisplayID active;
static unsigned configuring;
const CGSize CGSizeZero = {0, 0};
const CFStringRef kCGDisplayShowDuplicateLowResolutionModes = CFSTR("mockDuplicate");
CGDirectDisplayID CGMainDisplayID(void) { return 1; }
boolean_t CGDisplayIsBuiltin(CGDirectDisplayID display) { return display == 1 && builtin; }
boolean_t CGDisplayIsInMirrorSet(CGDirectDisplayID display) { return display == 2 || mirrored; }
CGDisplayModeRef CGDisplayModeRetain(CGDisplayModeRef m) { assert(m); m->refs++; return m; }
void CGDisplayModeRelease(CGDisplayModeRef m) { assert(m && m->refs > 0); m->refs--; }
CGDisplayModeRef CGDisplayCopyDisplayMode(CGDirectDisplayID id) {
    assert(id < 3);
    printf("copy %u\n", id);
    return no_current || !current[id] ? NULL : CGDisplayModeRetain(current[id]);
}
CFArrayRef CGDisplayCopyAllDisplayModes(CGDirectDisplayID id, CFDictionaryRef opts) {
    assert(id && id < 3);
    assert(CFDictionaryGetValue(opts, kCGDisplayShowDuplicateLowResolutionModes) == kCFBooleanTrue);
    printf("all %u\n", id);
    if (no_modes) return NULL;
    const void *values[NMODES];
    for (int i = 0; i < NMODES; ++i) values[i] = &modes[i];
    return CFArrayCreate(NULL, values, NMODES, NULL);
}
size_t CGDisplayModeGetWidth(CGDisplayModeRef m) { return m->w; }
size_t CGDisplayModeGetHeight(CGDisplayModeRef m) { return m->h; }
size_t CGDisplayModeGetPixelWidth(CGDisplayModeRef m) { return m->pw; }
size_t CGDisplayModeGetPixelHeight(CGDisplayModeRef m) { return m->ph; }
double CGDisplayModeGetRefreshRate(CGDisplayModeRef m) { return m->hz; }
bool CGDisplayModeIsUsableForDesktopGUI(CGDisplayModeRef m) { return m->usable; }
int32_t CGDisplayModeGetIODisplayModeID(CGDisplayModeRef m) { return m->io; }
uint32_t CGDisplayModeGetIOFlags(CGDisplayModeRef m) { return m->flags; }
CGError CGBeginDisplayConfiguration(CGDisplayConfigRef *config) {
    assert(!configuring);
    puts("begin");
    if (fail == 1) return kCGErrorFailure;
    configuring = 1;
    *config = (CGDisplayConfigRef)&configuring;
    return kCGErrorSuccess;
}
CGError CGConfigureDisplayWithDisplayMode(CGDisplayConfigRef config, CGDirectDisplayID id,
                                          CGDisplayModeRef mode, CFDictionaryRef opts) {
    assert(configuring && config == (CGDisplayConfigRef)&configuring && !opts);
    assert(id > 0 && id < 3);
    printf("set %u %d\n", id, mode->io);
    active = id;
    selected = mode;
    return fail == 2 ? kCGErrorFailure : kCGErrorSuccess;
}
CGError CGCancelDisplayConfiguration(CGDisplayConfigRef config) {
    assert(configuring && config == (CGDisplayConfigRef)&configuring && fail == 2);
    configuring = 0;
    puts("cancel");
    return kCGErrorSuccess;
}

#ifdef REFERENCE
static LayerDouble *g_layer;
#include "front_mac_present.h"
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define NSScreen ScreenDouble
#define NSWindow WindowDouble
#define dispatch_after(when,queue,block) schedule(when, block)
#define dispatch_async(queue,block) schedule(0, block)
#include "display.inc"
#undef dispatch_after
#undef dispatch_async
static void set_window(WindowDouble *w, LayerDouble *l) { g_win = w; g_layer = l; }
static void set_flags(int starting, int full, int covered) {
    if (starting) g_fs_asked = CACurrentMediaTime();
    g_fs_starting = starting;
    g_fullscreen = full;
    g_window_covered = covered;
}
#else
extern int front_screen_max_fps(void), front_screen_capable_fps(void);
extern int front_display_pixels(int *, int *);
extern int front_screen_variable_refresh(void), front_screen_builtin(void);
extern int front_fullscreen(void), front_window_covered(void), front_screen_settling(void);
extern void front_screen_match(int);
extern CGSize screen_native_pixels(ScreenDouble *);
extern void screen_refresh(ScreenDouble *), screen_match_apply(void);
extern void layer_opaque_sync(ScreenDouble *, int);
extern int win_fullscreen(WindowDouble *);
extern void set_window(WindowDouble *, LayerDouble *);
extern void set_flags(int, int, int);
void mock_hdr(ScreenDouble *s) { hdr_screen(s); }
void mock_menu(void) { hdr_menu_screen(); }
#endif

CGError CGCompleteDisplayConfiguration(CGDisplayConfigRef config, CGConfigureOption option) {
    assert(configuring && config == (CGDisplayConfigRef)&configuring);
    assert(option == kCGConfigureForAppOnly);
    puts("complete");
    if (enter) {
        enter = 0;
        // Window callbacks can occur while Core Graphics spins the main loop.
        puts("nested notification");
        screen_refresh(notified);
        screen_match_apply();
        screen_match_apply();
    }
    configuring = 0;
    if (fail == 3) return kCGErrorFailure;
    if (!lag) current[active] = selected;
    return kCGErrorSuccess;
}

static void snapshot(WindowDouble *w) {
    int a = -99, b = -88;
    int ok = front_display_pixels(&a, &b);
    printf("state %d %d %d %d %d %d %d %d %d %d %d %d\n",
           front_screen_max_fps(), front_screen_capable_fps(), front_screen_variable_refresh(),
           front_screen_builtin(), front_screen_settling(), front_window_covered(),
           front_fullscreen(), win_fullscreen(w), ok, a, b, count);
}

static void simulate(WindowDouble *w, LayerDouble *layer, ScreenDouble *s, ScreenDouble *other) {
    static const double rates[] = {144, 120, 240, 59.94, 0, 165, 90, 100, 60, 75, 119.88, 144, 30, -5, 72, 85};
    static const int targets[] = {60, 30, 120, 24, 0, -1, 48, 60};
    const unsigned t = trial;
    const int want = targets[(t / 16) % 8];
    const double rate = rates[t % 16];
    const bool vrr = (t % 4 == 1 || t % 4 == 2 || t >= 128);
    const size_t width = 1280 + 64 * (t % 12), height = 720 + 36 * (t % 12);
    clock_s = 100 + 60 * t;
    printf("trial %u\n", t);
    for (int i = 0; i < NMODES; ++i) {
        modes[i] = (struct CGDisplayMode){
            .io = (int)t * NMODES + i, .w = width, .h = height,
            .pw = width * 2, .ph = height * 2, .hz = 360, .usable = true
        };
    }
    modes[0].hz = rate;
    modes[1].hz = (t & 1) ? 59.94 : 60;
    modes[2].hz = (t & 1) ? 0 : 119.88;
    modes[3].hz = (t & 2) ? 120 : 30;
    modes[4].hz = rate + 0.25;
    modes[5].usable = false;
    modes[6].w++;
    modes[7].h++;
    modes[8].pw++;
    modes[9].ph++;
    modes[10].pw = 1920;
    modes[10].ph = 1080;
    modes[11].pw = (t % 3 == 0) ? 2160 : 3840;
    modes[11].ph = (t % 3 == 0) ? 3840 : 2160;
    modes[10].flags = kDisplayModeNativeFlag;
    modes[11].flags = (t % 5 == 1) ? 0 : kDisplayModeNativeFlag;
    if (t % 53 == 6) modes[0].pw = 0;
    if (t % 53 == 7) modes[0].ph = 0;
    current[1] = current[2] = &modes[0];
    link_120 = t % 7 != 2;
    enter = t % 3 == 0;
    lag = t % 11 == 0;
    fail = t % 11 >= 8 ? 1 + t % 3 : 0;
    no_modes = t % 23 == 7;
    no_current = t % 29 == 8;
    builtin = t % 5 == 0;
    mirrored = t & 1;
    s.deviceDescription = @{@"NSScreenNumber": @(t % 47 == 4 ? 0 : 1)};
    s.maximumFramesPerSecond = rate > 0 ? (NSInteger)round(rate) : 60;
    s.minimumRefreshInterval = t % 13 == 3 ? 0 : 1.0 / s.maximumFramesPerSecond;
    s.maximumRefreshInterval = s.minimumRefreshInterval * (vrr ? 2 : 1);
    s.frame = (t & 1) ? CGRectMake(0,0,height,width) : CGRectMake(0,0,width,height);
    other.deviceDescription = @{@"NSScreenNumber": @2};
    other.maximumFramesPerSecond = 144;
    w.screen = s;
    notified = s;
    set_window(w, layer);
    set_flags(1, 0, t & 1);
    screen_refresh(s);
    layer_opaque_sync(nil, 0);
    CGSize size = screen_native_pixels(s);
    printf("size %.0f %.0f\n", size.width, size.height);
    snapshot(w);
    clock_s += 4.999;
    snapshot(w);
    clock_s = 105 + 60 * t;
    snapshot(w);
    w.styleMask = NSWindowStyleMaskFullScreen | NSWindowStyleMaskTitled;
    layer_opaque_sync(s, 1);
    set_flags(0, 1, 0);
    front_screen_match(want);
    front_screen_match(want);
    snapshot(w);
    run_jobs();
    screen_match_apply();
    screen_refresh(s);
    snapshot(w);
    run_jobs();
    clock_s += 1;
    snapshot(w);
    fail = 0;
    no_current = no_modes = 0;
    // Lagged switches post no notification. Let the queued recheck observe
    // the original mode twice, then change the requested rate to release it.
    clock_s += 4.02;
    run_jobs();
    screen_match_apply();
    snapshot(w);
    clock_s += 5.02;
    run_jobs();
    screen_match_apply();
    snapshot(w);
    lag = 0;
    front_screen_match(want == 30 ? 60 : 30);
    run_jobs();
    snapshot(w);

    if (t % 4 == 0) {
        w.screen = nil;
        screen_refresh(nil);
        screen_match_apply();
        snapshot(w);
    }
    for (int i = 0; i < 3; ++i) {
        clock_s += 0.25;
        w.screen = (i == 1) ? s : other;
        screen_refresh(w.screen);
        layer_opaque_sync(w.screen, 1);
        screen_match_apply();
        run_jobs();
        snapshot(w);
    }
    w.styleMask = NSWindowStyleMaskTitled;
    set_flags(0, 0, 1);
    if (t % 3 == 0) fail = 1 + (t / 3) % 3;
    layer_opaque_sync(w.screen, 0);
    screen_match_apply();
    front_screen_match(0);
    clock_s += 10;
    run_jobs();
    snapshot(w);
    for (int i = 0; i < NMODES; ++i) assert(!modes[i].refs);
    assert(!count && !configuring);
}

int main(void) {
    @autoreleasepool {
        __attribute__((objc_precise_lifetime)) WindowDouble *window = [WindowDouble new];
        __attribute__((objc_precise_lifetime)) LayerDouble *layer = [LayerDouble new];
        ScreenDouble *screen = [ScreenDouble new], *other = [ScreenDouble new];
        snapshot(nil);
        layer_opaque_sync(nil, 0);
        front_screen_match(120);
        assert(!count);
        for (trial = 0; trial < 256; ++trial) @autoreleasepool {
            simulate(window, layer, screen, other);
        }
        set_window(nil, nil);
        notified = nil;
    }
    return 0;
}
