// Test-only AppKit/WebKit doubles. Foundation supplies strings, URL parsing,
// real main queue dispatch, timer callbacks and file I/O. No window, network,
// browser process or JavaScript execution.
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include "front.h"
#include "dm_input.h"
#include <assert.h>
#include <math.h>
#include <stdarg.h>

int front_web_touch(void);
static int window, muted, index_no, alive;
static uint64_t buttons;
static int32_t axes[4];
void *front_metal_layer(void) { return window ? &window : NULL; }
int dm_audio_muted(void) { return muted; }
void dm_input_peek(uint64_t *b, int32_t a[4]) {
    *b = buttons;
    memcpy(a, axes, sizeof axes);
}
#ifdef WEB_GENERATION
static int signals, held;
int dm_guest_as_contains(uintptr_t address) { (void)address; return 0; }
void dm_input_hold(int on) { assert(held != on); held = on; }
void dm_thread_native_wait(int entering) { (void)entering; abort(); }
void hle_bind_system_event(void *event, int autoclear) { assert(event && !autoclear); }
void hle_clear_system_event(void *event) { assert(event); signals = 0; }
void hle_signal_system_event(void *event) { assert(event); ++signals; }
int dm_teardown_is_parking(void) { return 0; }
void dm_teardown_check_current_thread(void) { abort(); }
#else
void dm_web_message(const char *msg, size_t n) { printf("msg %zu %s\n", n, msg); }
void dm_web_failed(const char *reason) { printf("failed %s\n", reason); }
void dm_web_ended(uint32_t reason, const char *url) {
    printf("end %u %s %d\n", reason, url ?: "-", front_web_touch());
}
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
}

#endif

enum {
    NSViewWidthSizable = 2, NSViewHeightSizable = 16,
    WKAudiovisualMediaTypeNone = 0, WKUserScriptInjectionTimeAtDocumentStart = 0,
    WKNavigationActionPolicyAllow = 1, WKNavigationActionPolicyCancel = 0,
    NSBitmapImageFileTypePNG = 4
};
typedef NSInteger WKNavigationActionPolicy;
typedef NSObject WKNavigation;
@class WKWebView, WKUserContentController;
@protocol WKURLSchemeTask
@property(nonatomic) NSURLRequest *request;
- (void)didReceiveResponse:(NSHTTPURLResponse *)response;
- (void)didReceiveData:(NSData *)data;
- (void)didFinish;
- (void)didFailWithError:(NSError *)error;
@end
@interface WKNavigationAction : NSObject <WKURLSchemeTask>
@end
@implementation WKNavigationAction
@synthesize request;
- (void)didReceiveResponse:(NSHTTPURLResponse *)r {
    printf("response %ld %s %lld\n", (long)r.statusCode, r.MIMEType.UTF8String, r.expectedContentLength);
}
- (void)didReceiveData:(NSData *)data { printf("data %s\n", data.description.UTF8String); }
- (void)didFinish { puts("finish"); }
- (void)didFailWithError:(NSError *)e { printf("scheme fail %s %ld\n", e.domain.UTF8String, (long)e.code); }
@end
@interface WKScriptMessage : NSObject
@property(nonatomic) id body;
@end
@implementation WKScriptMessage
@end
@protocol WKScriptMessageHandler
- (void)userContentController:(WKUserContentController *)uc didReceiveScriptMessage:(WKScriptMessage *)msg;
@end
@protocol WKURLSchemeHandler
- (void)webView:(WKWebView *)wv startURLSchemeTask:(id<WKURLSchemeTask>)task;
- (void)webView:(WKWebView *)wv stopURLSchemeTask:(id<WKURLSchemeTask>)task;
@end
@protocol WKNavigationDelegate
- (void)webView:(WKWebView *)wv decidePolicyForNavigationAction:(WKNavigationAction *)action decisionHandler:(void (^)(WKNavigationActionPolicy))done;
- (void)webView:(WKWebView *)wv didFinishNavigation:(WKNavigation *)nav;
- (void)webView:(WKWebView *)wv didFailProvisionalNavigation:(WKNavigation *)nav withError:(NSError *)e;
- (void)webView:(WKWebView *)wv didFailNavigation:(WKNavigation *)nav withError:(NSError *)e;
- (void)webViewWebContentProcessDidTerminate:(WKWebView *)wv;
@end

@interface NSView : NSObject
@property(nonatomic) NSRect frame;
@property(nonatomic) NSRect bounds;
@property(nonatomic) double alphaValue;
@property(nonatomic) NSUInteger autoresizingMask;
@property(nonatomic) NSView *child;
@property(nonatomic,readonly) NSView *window;
- (instancetype)initWithFrame:(NSRect)r;
- (void)addSubview:(NSView *)v;
- (void)removeFromSuperview;
- (NSView *)hitTest:(NSPoint)p;
- (void)resizeSubviewsWithOldSize:(NSSize)s;
- (BOOL)makeFirstResponder:(NSView *)v;
@end
@implementation NSView
- (instancetype)initWithFrame:(NSRect)r {
    self = [super init];
    self.frame = self.bounds = r;
    alive++;
    return self;
}
- (void)dealloc { alive--; }
- (void)addSubview:(NSView *)v { self.child = v; }
- (void)removeFromSuperview { puts("removed"); }
- (NSView *)hitTest:(NSPoint)p { return p.x < 0 || p.y < 0 ? nil : self.child; }
- (void)resizeSubviewsWithOldSize:(NSSize)s { printf("resize %.3f %.3f\n",s.width,s.height); }
- (NSView *)window { return self; }
- (BOOL)makeFirstResponder:(NSView *)v { assert(v == self.child); puts("focus"); return YES; }
@end
static __weak NSView *box;
void front_web_attach(NSView *v) {
    assert(NSThread.isMainThread);
    assert(v.autoresizingMask == (NSViewWidthSizable | NSViewHeightSizable));
    box = v;
    v.bounds = NSMakeRect(0, 0, index_no * 7, 360 + index_no);
    puts("attach");
}
void front_web_detach(NSView *v) { assert(v == box); box = nil; puts("detach"); }

@interface WKUserScript : NSObject
- (instancetype)initWithSource:(NSString *)src injectionTime:(NSInteger)time forMainFrameOnly:(BOOL)main;
@end
@implementation WKUserScript
- (instancetype)initWithSource:(NSString *)src injectionTime:(NSInteger)time forMainFrameOnly:(BOOL)main {
    self = [super init];
    assert(time == 0 && !main);
    // Compare every script byte without expanding the trace by megabytes.
    uint64_t hash = 0;
    for (const uint8_t *s = (const uint8_t *)src.UTF8String; *s; ++s) hash = hash * 131 + *s;
    printf("script %lu %llu\n", (unsigned long)src.length, hash);
    return self;
}
@end
@interface WKUserContentController : NSObject
@property(nonatomic) id<WKScriptMessageHandler> handler;
- (void)addUserScript:(WKUserScript *)script;
- (void)addScriptMessageHandler:(id<WKScriptMessageHandler>)obj name:(NSString *)name;
- (void)removeScriptMessageHandlerForName:(NSString *)name;
@end
@implementation WKUserContentController
- (void)addUserScript:(WKUserScript *)script { assert(script); }
- (void)addScriptMessageHandler:(id<WKScriptMessageHandler>)obj name:(NSString *)name {
    assert([name isEqualToString:@"dm"]);
    self.handler = obj;
}
- (void)removeScriptMessageHandlerForName:(NSString *)name {
    assert([name isEqualToString:@"dm"]);
    self.handler = nil;
    puts("removeHandler");
}
@end
@interface WKWebViewConfiguration : NSObject
@property(nonatomic) WKUserContentController *userContentController;
@property(nonatomic) id<WKURLSchemeHandler> handler;
@property(nonatomic) NSUInteger mediaTypesRequiringUserActionForPlayback;
- (void)setURLSchemeHandler:(id<WKURLSchemeHandler>)handler forURLScheme:(NSString *)scheme;
@end
@implementation WKWebViewConfiguration
- (instancetype)init {
    self = [super init];
    self.userContentController = [WKUserContentController new];
    self.mediaTypesRequiringUserActionForPlayback = NSUIntegerMax;
    return self;
}
- (void)setURLSchemeHandler:(id<WKURLSchemeHandler>)handler forURLScheme:(NSString *)scheme {
    assert([scheme isEqualToString:@"dmweb"]);
    self.handler = handler;
}
@end

@interface NSImage : NSObject
@property(readonly) NSData *TIFFRepresentation;
@end
@implementation NSImage
- (NSData *)TIFFRepresentation { return [@"mock" dataUsingEncoding:NSUTF8StringEncoding]; }
@end
@interface NSBitmapImageRep : NSObject
- (instancetype)initWithData:(NSData *)data;
- (NSData *)representationUsingType:(NSUInteger)type properties:(NSDictionary *)props;
@end
@implementation NSBitmapImageRep
- (instancetype)initWithData:(NSData *)data { assert(data.length == 4); return [super init]; }
- (NSData *)representationUsingType:(NSUInteger)type properties:(NSDictionary *)props {
    assert(type == NSBitmapImageFileTypePNG && props && !props.count);
    return [@"fakePNG" dataUsingEncoding:NSUTF8StringEncoding];
}
@end

typedef void (^Snapshot)(NSImage *, NSError *);
static Snapshot snapshot;
@interface WKWebView : NSView
@property(nonatomic) WKWebViewConfiguration *configuration;
@property(nonatomic,weak) id<WKNavigationDelegate> navigationDelegate;
@property(nonatomic) BOOL drawsBackground, canGoBack;
@property(nonatomic) double pageZoom;
- (instancetype)initWithFrame:(NSRect)r configuration:(WKWebViewConfiguration *)c;
- (id)loadRequest:(NSURLRequest *)request;
- (id)goBack;
- (void)stopLoading;
- (void)evaluateJavaScript:(NSString *)source completionHandler:(id)completion;
- (void)takeSnapshotWithConfiguration:(id)config completionHandler:(Snapshot)callback;
@end
@implementation WKWebView
- (instancetype)initWithFrame:(NSRect)r configuration:(WKWebViewConfiguration *)c {
    self = [super initWithFrame:r];
    assert(NSEqualRects(r, NSMakeRect(0, 0, 1280, 720)));
    assert(!c.mediaTypesRequiringUserActionForPlayback && c.handler && c.userContentController.handler);
    self.drawsBackground = YES;
    self.configuration = c;
    return self;
}
- (id)loadRequest:(NSURLRequest *)r {
    assert(!self.drawsBackground);
    printf("load %s\n", r.URL.absoluteString.UTF8String);
    return nil;
}
- (id)goBack { puts("back"); return nil; }
- (void)stopLoading { puts("stop"); }
- (void)evaluateJavaScript:(NSString *)source completionHandler:(id)completion {
    assert(!completion);
    printf("js %s\n", source.UTF8String);
}
- (void)takeSnapshotWithConfiguration:(id)config completionHandler:(Snapshot)callback {
    assert(!config && !snapshot);
    snapshot = [callback copy];
}
@end

// Capture the timer for deterministic, manual ticks. All other scheduling is
// real. Never register with a live run loop or wait for wall-clock frames.
static NSTimer *timer;
static id<WKURLSchemeHandler> retired;
@interface NSRunLoop (OfflineCheck)
- (void)captureTimer:(NSTimer *)t forMode:(NSRunLoopMode)mode;
@end
@implementation NSRunLoop (OfflineCheck)
- (void)captureTimer:(NSTimer *)t forMode:(NSRunLoopMode)mode {
    assert(!timer.valid && mode == NSRunLoopCommonModes && t.timeInterval == 1. / 60);
    timer = t;
}
@end
static void flush(void) {
    __block BOOL done = NO;
    dispatch_async(dispatch_get_main_queue(), ^{ done = YES; CFRunLoopStop(CFRunLoopGetCurrent()); });
    while (!done) CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1, false);
}
static void state(WKWebView *web) {
    NSRect r = web.frame;
    printf("frame %.10g %.10g %.10g %.10g %.10g %.1f %d %d %d %d\n", r.origin.x, r.origin.y,
        r.size.width, r.size.height, web.pageZoom, box.alphaValue, front_web_touch(), timer.valid,
        [box hitTest:NSMakePoint(1, 1)] == web, [box hitTest:NSMakePoint(1, -1)] == web);
}
static void emit(WKWebView *web, id body) {
    WKScriptMessage *message = [WKScriptMessage new];
    message.body = body;
    WKUserContentController *uc = web.configuration.userContentController;
    [uc.handler userContentController:uc didReceiveScriptMessage:message];
}
static WKNavigationAction *action(NSString *url) {
    WKNavigationAction *a = [WKNavigationAction new];
    a.request = [NSURLRequest requestWithURL:[NSURL URLWithString:url]];
    return a;
}
static void navigate(WKWebView *web, NSString *url) {
    __block int count = 0;
    [web.navigationDelegate webView:web decidePolicyForNavigationAction:action(url) decisionHandler:^(NSInteger v) {
        ++count;
        printf("nav %s %ld\n", url.UTF8String, (long)v);
    }];
    assert(count == 1);
}
static void resource(WKWebView *web, NSString *path) {
    WKNavigationAction *task = action([@"dmweb://doc/" stringByAppendingString:path]);
    [web.configuration.handler webView:web startURLSchemeTask:task];
    [web.configuration.handler webView:web stopURLSchemeTask:task];
}
static NSError *failure(void) {
    return [NSError errorWithDomain:@"offline" code:1 userInfo:@{NSLocalizedDescriptionKey:@"synthetic error"}];
}

#ifdef REFERENCE
typedef NSView DmView;
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#include "reference.h"
#endif

static void prepare(void) {
    NSFileManager *fm = NSFileManager.defaultManager;
    assert([fm createDirectoryAtPath:@"html/folder" withIntermediateDirectories:YES attributes:nil error:nil]);
    for (NSString *file in @[@"html/folder/page.html", @"html/folder/style.css", @"html/icon.png", @"nintendo_ext.ttf"]) {
        assert([file writeToFile:file atomically:YES encoding:NSUTF8StringEncoding error:nil]);
    }
    method_exchangeImplementations(class_getInstanceMethod(NSRunLoop.class, @selector(addTimer:forMode:)),
        class_getInstanceMethod(NSRunLoop.class, @selector(captureTimer:forMode:)));
}
#ifdef WEB_GENERATION
// Use the actual guest and main queue together. Start the next page without
// draining dispatch so the previous delegate can still call back.
#include "hle.h"
extern const hle_force_ent feo_web_services[14];
static void trial(int i) {
    unsigned (*start)(void *, void **, const uint8_t *) = feo_web_services[5].fn;
    unsigned (*recv)(void *, size_t *, char *, size_t) = feo_web_services[8].fn;
    unsigned (*wait_for_exit)(void *, void *) = feo_web_services[11].fn;
    uint8_t arg[0x2000] = {1, [8] = 6, [10] = sizeof("folder/page.html")};
    strcpy((char *)arg + 16, "folder/page.html");
    assert(!start(NULL, NULL, arg));
    flush();
    WKWebView *old = (WKWebView *)box.child;
    assert(old && held);
    assert(!start(NULL, NULL, arg));
    emit(old, @{@"k":@"msg", @"d":@"stale"});
    switch (i % 4) {
        case 0: emit(old, @{@"k":@"end", @"r":@1}); break;
        case 1: [old.navigationDelegate webView:old didFailNavigation:nil withError:failure()]; break;
        case 2: [old.navigationDelegate webViewWebContentProcessDidTerminate:old]; break;
        default: navigate(old, @"http://localhost/done"); break;
    }
    // A report that had already passed the delegate check can be blocked
    // acquiring the session lock. Exercise its second check directly.
    dm_web_message("late", 4);
    dm_web_failed("late");
    dm_web_ended(4, NULL);
    assert(!signals && held && !recv(NULL, NULL, NULL, 0));
    flush();
    WKWebView *web = (WKWebView *)box.child;
    assert(web && old != web);
    emit(web, @{@"k":@"msg", @"d":@"new"});
    char message[16];
    assert(recv(NULL, NULL, message, sizeof message) && !strcmp(message, "new"));
    emit(web, @{@"k":@"end", @"r":@(i)});
    assert(signals == 1 && !held);
    uint64_t result[514] = {};
    assert(!wait_for_exit(NULL, result) && result[0] == (unsigned)i);
    flush();
    assert(!box && !timer.valid);
    timer = nil;
}
#else
static void trial(int i) {
    printf("trial %d\n", i);
    int hidden = i % 2;
    muted = (i / 3) % 2;
    setenv("DM_AUDIO", i % 3 ? "-2" : "0", 1);
    setenv("DM_WEB_LOG", i % 4 ? "0" : "1", 1);
    unsetenv("DM_SHARED_FONT_EXT");
    unsetenv("DM_FONT_DIR");
    if (i % 3 == 1) setenv("DM_FONT_DIR", ".", 1);
    if (i % 3 == 2) setenv("DM_SHARED_FONT_EXT", "nintendo_ext.ttf", 1);
    memset(axes, 0, sizeof axes);
    buttons = (1ULL << (i % 64)) | 1;
    dm_web_opts opts = {(uint32_t)i * 1037, UINT32_MAX - i};
    NSString *path = [NSString stringWithFormat:@"folder/page %d.html?ü=%d#here",i,i];
    const char *callback = i % 7 ? "https://example.invalid/exit" : "";
    assert(!front_web_open("html", path.UTF8String, callback, hidden, i % 11 ? &opts : NULL));
    opts = (dm_web_opts){0, 0};
    char msg[] = "say \"hello\" / 🌎\n\0end";
    front_web_send(msg, sizeof msg - 1);
    memset(msg, 'x', sizeof msg);
    front_web_send("\xff", 1);
    front_web_send(NULL, 0);
    flush();
    WKWebView *web = (WKWebView *)box.child;
    assert(web && front_web_touch() == !hidden);
    if (retired) {
        // Scheme handlers may outlive their page. Never serve the new
        // page's document to a callback retained from its predecessor.
        [retired webView:nil startURLSchemeTask:action(@"dmweb://doc/icon.png")];
    }
    retired = web.configuration.handler;
    state(web);
    box.bounds = NSMakeRect(0, 0, 1600 + i * 2, 300 + i * 6);
    [box resizeSubviewsWithOldSize:NSMakeSize(123.45, i)];
    state(web);
    front_web_show();
    front_web_show();
    flush();
    state(web);
    assert(timer.valid && front_web_touch());
    [timer fire];
    buttons = 0;
    [timer fire];
    buttons = (1ULL << (i % 64)) | i;
    axes[0] = 4094;
    axes[1] = -4095;
    axes[2] = 32767 - i;
    axes[3] = -32767 + i;
    [timer fire];
    [timer fire];
    buttons = 0;
    memset(axes, 0, sizeof axes);
    [timer fire];
    NSArray *ext = @[@"HTmL", @"htm", @"CSS", @"js", @"json", @"PNG", @"jpg", @"jpeg", @"gif", @"webp", @"svg", @"wav", @"mp3",
        @"ogg", @"m4a", @"mp4", @"webm", @"woff", @"woff2", @"ttf", @"otf", @"txt", @"xml", @"unknown"];
    resource(web, [NSString stringWithFormat:@"missing.%@", ext[i % ext.count]]);
    resource(web, @"folder/page.html?test=1#here");
    resource(web, @"style.css");
    resource(web, @"__dm_font/nintendo_ext.ttf");
    resource(web, @"folder/../icon.png");
    resource(web, @"a..b");
    resource(web, @"");
    for (NSString *url in @[@"DMWEB://doc/page", @"about:blank", @"data:text/plain,test", @"blob:x",
             @"https://example.invalid/blocked", @"file:///invalid"]) navigate(web, url);
    emit(web, @"ignored");
    emit(web, @{@"k":@"noop"});
    emit(web, @{@"k":@"log", @"d":@(i)});
    emit(web, @{@"k":@"msg", @"d":path});
    emit(web, @{@"k":@"msg"});
    web.canGoBack = YES;
    emit(web, @{@"k":@"back"});
    web.canGoBack = NO;
    id<WKNavigationDelegate> delegate = web.navigationDelegate;
    if (i % 8 == 0) {
        [delegate webView:web didFailProvisionalNavigation:nil withError:failure()];
        [delegate webView:web didFailNavigation:nil withError:failure()];
    } else if (i % 8 == 1) {
        [delegate webView:web didFailNavigation:nil withError:failure()];
    } else {
        [delegate webView:web didFinishNavigation:nil];
        [delegate webView:web didFinishNavigation:nil];
        [delegate webView:web didFailNavigation:nil withError:failure()];
        front_web_send("after", 5);
        flush();
        switch (i % 8) {
            case 2: [delegate webViewWebContentProcessDidTerminate:web]; break;
            case 3: emit(web, @{@"k":@"back"}); break;
            case 4: emit(web, @{@"k":@"end", @"r":@(-i)}); break;
            case 5: emit(web, @{@"k":@"end"}); break;
            case 6: navigate(web, @"https://example.invalid/exit?id=1"); break;
            default: break;
        }
    }
    emit(web, @{@"k":@"msg", @"d":@"last"});
    state(web);
    front_web_show();
    front_web_send("late", 4);
    const char *name = "snapshot-with-long-name.png";
    front_web_shot(name);
    if (i % 9 == 0) front_web_open("html", "index.html", "", 1, NULL);
    front_web_close();
    front_web_close();
    flush();
    assert(!front_web_touch() && !timer.valid && !box && !web.navigationDelegate);
    timer = nil;
    assert(snapshot);
    // The retained block outlives its original view and dispatch pool.
    snapshot(i % 3 ? [NSImage new] : nil, i % 3 ? nil : failure());
    snapshot = nil;
    if (i % 3) {
        NSData *data = [NSData dataWithContentsOfFile:@(name)];
        assert([data isEqualToData:[@"fakePNG" dataUsingEncoding:NSUTF8StringEncoding]]);
        assert(remove(name) == 0);
    }
}
#endif
int main(void) {
    @autoreleasepool {
        prepare();
        setenv("DM_HTML", "html", 1);
        assert(front_web_open("", "", "", 0, NULL) == -1);
        front_web_show();
        front_web_shot("absent");
        front_web_close();
        flush();
        window = 1;
        for (index_no = 0; index_no < 256; ++index_no) {
            @autoreleasepool { trial(index_no); }
            assert(alive == 0);
        }
    }
}
