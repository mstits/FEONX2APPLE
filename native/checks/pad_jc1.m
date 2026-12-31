// Two copies of this harness run the pinned header and the Rust transport.
// Fake IOHID objects supply reports. Main-queue work, serial output and
// timers advance only when the test pumps their queues.
#import <Foundation/Foundation.h>
#import <IOKit/hid/IOHIDManager.h>
#import <GameController/GameController.h>
#import <GameController/GCSyntheticDeviceKeys.h>
#include <assert.h>
#include "hle_haptics.h"

static int trial, mode, blocked, merge, schedule, swap;
static uint64_t tick;
uint64_t now_ns(void) { return tick; }
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    putchar('\n');
}
#define LOG(...) dm_log("[dm] " __VA_ARGS__)

typedef void (^Block)(void);
static NSMutableArray<Block> *delayed, *writes, *changes;
static void drain(NSMutableArray<Block> *q) {
    NSArray *old = q.copy;
    [q removeAllObjects];
    for (Block b in old)
        b();
}
static void flush(void) {
    drain(writes);
    drain(changes);
}
static void handshake(void) {
    flush();
    for (int i = 0; i < 7; i++) {
        tick += 60000000;
        drain(delayed);
        flush();
    }
    assert(delayed.count == 0);
}

@interface Timer : NSObject
@property(copy) Block action;
@property uint64_t interval;
@property BOOL active;
@end
@implementation Timer
@end
static NSMutableArray<Timer *> *timers;
static void fire(uint64_t interval) {
    for (Timer *t in timers)
        if (t.active && t.interval == interval)
            t.action();
}
static void running(Timer *t, BOOL on) {
    assert(t.active != on && t.action && (t.interval == 15000000 || t.interval == NSEC_PER_SEC));
    printf("timer %llu %d\n", t.interval, on);
    t.active = on;
    if (on)
        [timers addObject:t];
    else
        [timers removeObject:t];
}

@interface Device : NSObject
@property int pid, opened, fail, synthetic;
@property uint8_t *buffer;
@property IOHIDReportCallback callback;
@property void *ctx;
@end
@implementation Device
@end
@interface Controller : NSObject
@property(copy) NSString *productCategory;
@end
@implementation Controller
@end

static IOHIDDeviceCallback add, drop;
IOHIDManagerRef IOHIDManagerCreate(CFAllocatorRef a, IOOptionBits flags) {
    assert(!a && !flags);
    return (IOHIDManagerRef)CFBridgingRetain([NSObject new]);
}
void IOHIDManagerSetDeviceMatchingMultiple(IOHIDManagerRef m, CFArrayRef matches) {
    NSArray *expected = @[
        @{@"VendorID" : @0x057e,
          @"ProductID" : @0x2006},
        @{@"VendorID" : @0x057e,
          @"ProductID" : @0x2007}
    ];
    assert(m && [expected isEqual:(__bridge NSArray *)matches]);
}
void IOHIDManagerRegisterDeviceMatchingCallback(IOHIDManagerRef m, IOHIDDeviceCallback f, void *ctx) {
    assert(m && f && !ctx);
    add = f;
}
void IOHIDManagerRegisterDeviceRemovalCallback(IOHIDManagerRef m, IOHIDDeviceCallback f, void *ctx) {
    assert(m && f && !ctx);
    drop = f;
}
void IOHIDManagerScheduleWithRunLoop(IOHIDManagerRef m, CFRunLoopRef run, CFStringRef key) {
    assert(m && run == CFRunLoopGetMain() && key == kCFRunLoopCommonModes);
    schedule++;
}
void IOHIDManagerUnscheduleFromRunLoop(IOHIDManagerRef m, CFRunLoopRef run, CFStringRef key) {
    assert(m && run == CFRunLoopGetMain() && key == kCFRunLoopCommonModes);
    schedule--;
}
IOReturn IOHIDManagerOpen(IOHIDManagerRef m, IOOptionBits flags) {
    assert(m && !flags && add && drop && schedule == 1);
    return mode < 0 ? kIOReturnError : 0;
}
CFTypeRef IOHIDDeviceGetProperty(IOHIDDeviceRef device, CFStringRef key) {
    Device *d = (__bridge Device *)device;
    if (CFEqual(key, CFSTR(kIOHIDGCSyntheticDeviceKey)))
        return d.synthetic ? kCFBooleanTrue : NULL;
    assert(CFEqual(key, CFSTR(kIOHIDProductIDKey)));
    return (__bridge CFTypeRef) @(d.pid);
}
void IOHIDDeviceRegisterInputReportCallback(IOHIDDeviceRef device, uint8_t *buf, CFIndex len,
                                            IOHIDReportCallback f, void *ctx) {
    Device *d = (__bridge Device *)device;
    assert(buf && len == 512 && !!f == !!ctx);
    if (!f)
        assert(d.callback && buf == d.buffer);
    d.buffer = buf;
    d.callback = f;
    d.ctx = ctx;
}
IOReturn IOHIDDeviceOpen(IOHIDDeviceRef device, IOOptionBits flags) {
    Device *d = (__bridge Device *)device;
    assert(!d.opened && !flags && d.callback);
    if (d.fail)
        return kIOReturnNotOpen;
    d.opened++;
    return 0;
}
IOReturn IOHIDDeviceClose(IOHIDDeviceRef device, IOOptionBits flags) {
    Device *d = (__bridge Device *)device;
    assert(d.opened == 1 && !flags && !d.callback && !writes.count);
    d.opened--;
    return 0;
}
IOReturn IOHIDDeviceSetReport(IOHIDDeviceRef device, IOHIDReportType type, CFIndex rid, const uint8_t *bytes,
                              CFIndex n) {
    Device *d = (__bridge Device *)device;
    assert(d.opened == 1 && type == kIOHIDReportTypeOutput && n == 49 && rid == bytes[0]);
    printf("out %x ", d.pid);
    for (int i = 0; i < n; i++)
        printf("%02x", bytes[i]);
    putchar('\n');
    return trial % 17 == 0 && bytes[1] == 2 ? kIOReturnError : 0;
}

#ifdef REFERENCE
typedef Timer *MockSource;
#define dispatch_source_t MockSource
#define dispatch_source_create(kind, h, m, q) [Timer new]
#define dispatch_time(base, delta) (delta)
#define dispatch_source_set_timer(t, start, s, slack) ((t).interval = (s))
#define dispatch_source_set_event_handler(t, b) ((t).action = (b))
#define dispatch_resume(t) running(t, YES)
#define dispatch_suspend(t) running(t, NO)
#define dispatch_after(when, q, ...)                                                                         \
    do {                                                                                                     \
        assert((when) == 60000000);                                                                          \
        [delayed addObject:[(__VA_ARGS__) copy]];                                                            \
    } while (0)
#define dispatch_async(q, ...)                                                                               \
    [(q == dispatch_get_main_queue() ? changes : writes) addObject:[(__VA_ARGS__) copy]]
#define dispatch_sync(q, ...) drain(writes)
#include "pad_jc1_mac.h"
static int jc1_manager_active(void) { return g_jc1_manager != NULL; }
static void jc1_sync_all(void) {
    for (jc1_pad *p = g_jc1_pads; p; p = p->next)
        jc1_pad_sync(p);
}
static const char *jc1pad_name(jc1_pad *p) { return p->name; }
static void jc1pad_buttons(jc1_pad *p, int *home, int *a, int *b, int *can) {
    *home = jc1_pad_home(p);
    *a = *b = 0;
    jc1_pad_ab(p, a, b);
    *can = p->side[1] && p->side[1]->have;
}
#else
// Only executable-local calls use these stand-ins. Foundation's internal
// dispatch calls stay bound to the system library.
typedef void (*Task)(void *);
#define MOCK(name) __asm__("_dispatch_" #name)
void *new_timer(void *, uintptr_t, unsigned long, void *) MOCK(source_create);
void *new_timer(void *kind, uintptr_t handle, unsigned long mask, void *q) {
    assert(kind && !handle && !mask && q);
    return (__bridge_retained void *)[Timer new];
}
void set_timer(Timer *, uint64_t, uint64_t, uint64_t) MOCK(source_set_timer);
void set_timer(Timer *t, uint64_t when, uint64_t s, uint64_t slack) {
    assert(when == s && slack == (s == 15000000 ? 1000000 : 100000000));
    t.interval = s;
}
void set_handler(Timer *, Task) MOCK(source_set_event_handler_f);
void set_handler(Timer *t, Task f) {
    t.action = ^{
      f(NULL);
    };
}
void resume_timer(Timer *) MOCK(resume);
void resume_timer(Timer *t) { running(t, YES); }
void suspend_timer(Timer *) MOCK(suspend);
void suspend_timer(Timer *t) { running(t, NO); }
uint64_t when_timer(uint64_t, int64_t) MOCK(time);
uint64_t when_timer(uint64_t base, int64_t offset) { return base + offset; }
void after_f(uint64_t, void *, void *, Task) MOCK(after_f);
void after_f(uint64_t when, void *q, void *ctx, Task f) {
    assert(when == 60000000 && q);
    [delayed addObject:[^{
               f(ctx);
             } copy]];
}
void async_f(void *, void *, Task) MOCK(async_f);
void async_f(void *q, void *ctx, Task f) {
    assert(q);
    [(q == (__bridge void *)dispatch_get_main_queue() ? changes : writes) addObject:[^{
                                                                            f(ctx);
                                                                          } copy]];
}
void sync_f(void *, void *, Task) MOCK(sync_f);
void sync_f(void *q, void *ctx, Task f) {
    assert(q);
    drain(writes);
    f(ctx);
}
typedef void jc1_pad;
extern int jc1_manager_active(void);
extern void dm_jc1_start(int);
extern void dm_jc1_active(int);
extern void dm_jc1_rumble(const dm_haptic_state *);
extern void jc1_rumble_clear_all(void);
extern int jc1_gc_unread(GCController *);
extern void jc1_sync_all(void);
extern int jc1_pad_state(jc1_pad *, uint64_t *, int32_t *);
extern const char *jc1pad_name(jc1_pad *);
extern void jc1pad_buttons(jc1_pad *, int *, int *, int *, int *);
#endif

void dm_motion_clear_hid(int pl) { printf("clear %d\n", pl); }
void dm_motion_clear_joy(int pl, int side) { printf("clear joy %d %d\n", pl, side); }
void dm_motion_set_hid(int pl, const float *a, const float *r, uint64_t ns) {
    printf("motion %d %llu %a %a %a %a %a %a\n", pl, ns, a[0], a[1], a[2], r[0], r[1], r[2]);
}
void dm_motion_set_joy(int pl, int side, const float *a, const float *r, uint64_t ns) {
    printf("side %d ", side);
    dm_motion_set_hid(pl, a, r, ns);
}
void dm_joy_attach(int pl, uint32_t sides) { printf("npad %d %u\n", pl, sides); }
void dm_joy_set(int pl, int side, uint64_t b, int x, int y) {
    printf("joy %d %d %llu %d %d\n", pl, side, b, x, y);
}
uint32_t dm_joy_npad(int pl, int side) { return (pl + trial + side * 2 + swap) % 10; }

static jc1_pad *pads[8];
static int players[8];
static int index_of(jc1_pad *p) {
    for (int i = 0; i < 8; i++)
        if (pads[i] == p)
            return i;
    abort();
}
int jc1pad_player(jc1_pad *p) { return merge ? 0 : players[index_of(p)]; }
int jc1pad_blocked(void) { return blocked; }
void jc1pad_read(jc1_pad *p) {
    int i = index_of(p), home = -1, a = -1, b = -1, can = -1;
    uint64_t m;
    int st[4];
    int have = jc1_pad_state(p, &m, st);
    jc1pad_buttons(p, &home, &a, &b, &can);
    if (have && m && players[i] < 0)
        players[i] = (trial + i) % 8;
    printf("read %d %s %d %llu %d %d %d %d %d %d %d %d\n", i, jc1pad_name(p), have, m, st[0], st[1], st[2],
           st[3], home, a, b, can);
}
void jc1pad_attach(jc1_pad *p) {
    int i = index_of(NULL);
    pads[i] = p;
    players[i] = -1;
    printf("attach %d %s\n", i, jc1pad_name(p));
    jc1pad_read(p);
}
void jc1pad_detach(jc1_pad *p) {
    int i = index_of(p);
    printf("detach %d\n", i);
    pads[i] = NULL;
}
void jc1_models_changed(void) {
    Controller *c = [Controller new];
    printf("gc");
    for (NSString *k in @[
             @"Nintendo Switch Joy-Con (L)", @"Nintendo Switch Joy-Con (R)", @"Nintendo Switch Joy-Con (L/R)",
             @"Other (R)"
         ]) {
        c.productCategory = k;
        printf(" %d", jc1_gc_unread((GCController *)(id)c));
    }
    puts("");
}

static void connect_device(Device *d) { add(NULL, 0, NULL, (__bridge IOHIDDeviceRef)d); }
static void disconnect_device(Device *d) {
    drop(NULL, 0, NULL, (__bridge IOHIDDeviceRef)d);
    assert(!d.opened && !d.callback);
}
static void emit(Device *d, uint32_t rid, int n) {
    assert(d.opened && d.callback);
    d.callback(d.ctx, 0, (__bridge void *)d, kIOHIDReportTypeInput, rid, d.buffer, n);
}
static void put16(uint8_t *p, int x) {
    p[0] = x;
    p[1] = x >> 8;
}
static void stick_pair(uint8_t *p, int x, int y) {
    p[0] = x;
    p[1] = (x >> 8) | (y << 4);
    p[2] = y >> 4;
}
static void calibrate(Device *d, int kind) {
    uint8_t *r = d.buffer;
    memset(r, 0, 49);
    r[0] = 0x21;
    r[13] = 0x90;
    r[14] = 0x10;
    if (!kind) {
        put16(r + 15, 0x6020);
        r[19] = 24;
        for (int i = 0; i < 3; i++) {
            put16(r + 20 + 2 * i, i + trial);
            put16(r + 26 + 2 * i, 16000 + trial - i);
            put16(r + 32 + 2 * i, 5 * i + trial % 3);
            put16(r + 38 + 2 * i, (trial & 1 ? 15335 : 13371) + i);
        }
    } else {
        put16(r + 15, kind == 1 ? 0x603d : 0x8010);
        r[19] = kind == 1 ? 18 : 22;
        for (int i = 0; i < 2; i++) {
            uint8_t *p = r + 20 + i * r[19] / 2;
            if (kind == 2) {
                p[0] = 0xb2;
                p[1] = 0xa1;
                p += 2;
            }
            for (int j = 0; j < 3; j++) {
                int v = j == 1 - i ? 2048 + trial : 1200 + 30 * j + 70 * kind;
                stick_pair(p + j * 3, v, v + 16);
            }
        }
    }
    emit(d, 0x21, 19 + r[19]);
    emit(d, 0x21, 20 + r[19]);
}
static void input(Device *d, int counter, int code, int stationary) {
    uint8_t *r = d.buffer;
    memset(r, 0, 49);
    r[0] = 0x30;
    r[1] = counter;
    r[3] = code;
    r[4] = trial + counter;
    r[5] = code;
    stick_pair(r + 6, (trial * 83 + counter * 23) & 4095, 2048 + trial * 3);
    stick_pair(r + 9, (trial * 53 + counter * 31) & 4095, 2096 - trial * 5);
    if (stationary >= 0)
        for (int j = 0; j < 18; j++) {
            int v = stationary ? (j % 6 == 1 ? 4096 : 17 + counter % 3)
                               : (trial * 153 + counter * 201 + j * 3917);
            put16(r + 13 + j * 2, v);
        }
    emit(d, 0x30, 49);
}

static void motors(int pulse) {
    for (int p = -1; p < 9; p++) {
        dm_haptic_state v = {.player = p};
        for (int i = 0; i < 2; i++) {
            float a = ((trial + 3 * p + i * 23) % 103) / 100.f;
            v.motor[i] = (dm_vibration){pulse ? a : 0, 30.f + trial * 4 + i * 20, pulse ? 1 - a : 0,
                                        81.f + trial * 8 + i * 100};
        }
        dm_jc1_rumble(&v);
    }
}
static void session(void) {
    printf("trial %d\n", trial);
    tick += 9000000000ull;
    Device *l = [Device new], *r = [Device new], *bad = [Device new];
    l.pid = 0x2006;
    r.pid = 0x2007;
    bad.pid = 0x2009;
    connect_device(bad);
    bad.pid = 0x2006;
    bad.synthetic = 1;
    connect_device(bad);
    bad.synthetic = 0;
    bad.fail = 1;
    connect_device(bad);
    assert(!bad.opened && !bad.callback);
    add(NULL, kIOReturnError, NULL, (__bridge IOHIDDeviceRef)l);
    assert(!l.opened);
    Device *first = trial % 2 ? l : r, *second = trial % 2 ? r : l;
    connect_device(first);
    connect_device(first);
    jc1_models_changed();
    if (trial % 3 == 0) {
        disconnect_device(first);
        connect_device(first);
    }
    memset(first.buffer, 0, 512);
    first.buffer[0] = 0x30;
    emit(first, 0x30, 48);
    emit(first, 0x20, 49);
    first.callback(first.ctx, kIOReturnError, NULL, 0, 0x30, first.buffer, 49);
    first.callback(first.ctx, 0, NULL, 1, 0x30, first.buffer, 49);
    first.buffer[0] = 0x21;
    emit(first, 0x30, 49);
    jc1_models_changed();
    input(first, 1, 1, -1);
    if (trial % 4 == 0)
        handshake();
    input(first, 2, trial, 0);
    connect_device(second);
    fire(15000000);
    handshake();
    for (Device *d in @[ l, r ]) {
        if (trial % 5 != 0)
            calibrate(d, 0);
        if (trial % 2)
            calibrate(d, 1);
        if (trial % 3)
            calibrate(d, 2);
        if (trial % 7 == 0)
            calibrate(d, 1);
    }
    for (int j = 0; j < 10; j++) {
        tick += j == 4 ? 2000000 : 15000000;
        input(j % 2 ? l : r, 3 + j, trial * 9 + j * 61, 0);
        if (j == 2)
            input(r, 3 + j, 0, 0);
        if (j == 3)
            dm_jc1_active(0);
        if (j == 5)
            dm_jc1_active(1);
        blocked = j == 6;
        flush();
    }
    if (trial % 16 == 0) {
        for (int i = 0; i < 140; i++) {
            tick += 15000000;
            input(l, 15 + i, 0, 1);
            if (i == 70)
                calibrate(l, 0);
        }
    }
    motors(1);
    motors(0);
    fire(15000000);
    flush();
    motors(1);
    fire(15000000);
    jc1_rumble_clear_all();
    for (int i = 0; i < 5; i++)
        fire(15000000);
    flush();

    swap = (trial + 1) % 7;
    if (pads[0])
        players[0] = (trial + 3) % 8;
    jc1_sync_all();
    tick += NSEC_PER_SEC;
    input(first, 160, 0x30, 0);
    fire(NSEC_PER_SEC);
    handshake();
    tick += 3000000000ull;
    input(first, 161, 0x30, 0);
    if (!merge)
        assert(pads[1]);
    input(l, 162, 0x40, 0);
    input(r, 163, 0x40, 0);
    tick += 3000000000ull;
    input(second, 164, 0x40, 0);
    if (!merge)
        assert(!!pads[0] != !!pads[1]);
    for (int i = 0; i < 4; i++) {
        tick += NSEC_PER_SEC << i;
        fire(NSEC_PER_SEC);
        handshake();
    }
    disconnect_device(first);
    input(second, 166, trial * 19, 0);
    motors(1);
    fire(15000000);
    disconnect_device(second);
    disconnect_device(second);
    jc1_rumble_clear_all();
    flush();
    assert(timers.count == 1 && !delayed.count);
    for (int i = 0; i < 8; i++)
        assert(!pads[i]);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        mode = atoi(argv[1]);
        merge = mode == 3;
        timers = [NSMutableArray array];
        delayed = [NSMutableArray array];
        writes = [NSMutableArray array];
        changes = [NSMutableArray array];
        dm_jc1_start(merge);
        if (mode < 0 || !mode) {
            assert(!schedule && !jc1_manager_active() && timers.count == 0);
            if (mode == 0)
                assert(!add && !drop);
            return 0;
        }
        assert(jc1_manager_active() && schedule == 1 && timers.count == 1);
        for (int i = 0; i < 64; i++)
            @autoreleasepool {
                trial = (mode - 1) * 64 + i;
                session();
            }
    }
}
