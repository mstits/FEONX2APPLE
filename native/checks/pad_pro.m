// Synthetic passive sensor and stick sessions. No HID framework is linked.
#import <Foundation/Foundation.h>
#import <IOKit/hid/IOHIDManager.h>
#include <assert.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static uint64_t tick, due;
static void (^timer)(void);
static int counts[3], slots[3], axes[4], present;
static uint32_t seed = 0x5196;
static uint32_t next(void) { return seed = seed * 1664525u + 1013904223u; }
uint64_t now_ns(void) { return tick; }
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    vprintf(fmt, args);
    va_end(args);
    puts("");
}
static void bytes(const void *data, size_t n) {
    const uint8_t *b = data;
    for (size_t i = 0; i < n; i++)
        printf("%02x", b[i]);
    puts("");
}
void dm_motion_clear_hid(int p) { printf("clear %d\n", p); }
void dm_motion_set_hid(int p, const float *acc, const float *rot, uint64_t ns) {
    printf("motion %d %llu ", p, ns);
    bytes(acc, 12);
    bytes(rot, 12);
}
static void schedule(uint64_t when, void (^block)(void)) {
    assert(!timer && when > 0 && when <= 300000000);
    printf("timer %llu\n", when);
    due = tick + when;
    timer = block;
}
static void advance(uint64_t delta) {
    tick += delta;
    if (timer && due <= tick) {
        void (^work)(void) = timer;
        timer = nil;
        work();
    }
}
#ifdef REFERENCE
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define dispatch_time(base, delta) (delta)
#define dispatch_after(when, q, ...) schedule((when), (__VA_ARGS__))
#include "motion_pro_mac.h"
static int pro_sticks_enabled(void) { return g_pro_sticks; }
static uint64_t trial_calibration(uint8_t counter, uint8_t replies[3][42], size_t lengths[3], uint8_t data[49],
                                  uint8_t cmds[2][16], int out[21]) {
    pad_pro pad = {0};
    pad_pro_spi_read(cmds[0], counter, PAD_PRO_SPI_FACTORY, PAD_PRO_SPI_FACTORY_LEN);
    pad_pro_spi_read(cmds[1], counter, PAD_PRO_SPI_USER, PAD_PRO_SPI_USER_LEN);
    for (int i = 0; i < 3; i++)
        out[i] = pad_pro_spi_reply(&pad, replies[i], lengths[i]);
    uint64_t buttons = 0;
    assert(pad_pro_decode(&pad, data, 49, &buttons, out + 17));
    memcpy(out + 3, pad.cal, sizeof pad.cal);
    memcpy(out + 5, pad.rest, sizeof pad.rest);
    memcpy(out + 9, pad.reach, sizeof pad.reach);
    return buttons;
}
#else
uint64_t fake_time(uint64_t, int64_t) __asm__("_dispatch_time");
uint64_t fake_time(uint64_t base, int64_t delay) { return base + delay; }
void fake_after(uint64_t, void *, void *, void (*)(void *)) __asm__("_dispatch_after_f");
void fake_after(uint64_t when, void *q, void *ctx, void (*work)(void *)) {
    assert(q);
    schedule(when, ^{
      work(ctx);
    });
}
extern void dm_motion_pro_start(void (*)(void), int (*)(int, int *), void (*)(int));
extern void dm_motion_pro_active(int);
extern void dm_motion_pro_players(const int *, const int *);
extern int pro_model_of_controller(const char *, const char *);
extern int dm_pro_sticks(int, const int *, int *);
extern int pro_sticks_enabled(void);
extern uint64_t trial_calibration(uint8_t, uint8_t[3][42], size_t[3], uint8_t[49], uint8_t[2][16], int[21]);
#endif

static IOHIDDeviceCallback connect_device, remove_device;
static int failure, scheduled;
IOHIDManagerRef mock_create(CFAllocatorRef, IOOptionBits) __asm__("_IOHIDManagerCreate");
IOHIDManagerRef mock_create(CFAllocatorRef a, IOOptionBits options) {
    assert(!a && !options);
    puts("create");
    if (failure == 1)
        return NULL;
    return (__bridge_retained IOHIDManagerRef)[NSObject new];
}
void IOHIDManagerSetDeviceMatchingMultiple(IOHIDManagerRef m, CFArrayRef list) {
    assert(m);
    for (NSDictionary *row in (__bridge NSArray *)list) {
        printf("match %u %u %u %u\n", [row[@"VendorID"] unsignedIntValue], [row[@"ProductID"] unsignedIntValue],
               [row[@"DeviceUsagePage"] unsignedIntValue], [row[@"DeviceUsage"] unsignedIntValue]);
    }
}
void IOHIDManagerRegisterDeviceMatchingCallback(IOHIDManagerRef m, IOHIDDeviceCallback f, void *ctx) {
    assert(m && f && !ctx);
    connect_device = f;
}
void IOHIDManagerRegisterDeviceRemovalCallback(IOHIDManagerRef m, IOHIDDeviceCallback f, void *ctx) {
    assert(m && f && !ctx);
    remove_device = f;
}
void IOHIDManagerScheduleWithRunLoop(IOHIDManagerRef m, CFRunLoopRef r, CFStringRef mode) {
    assert(m && r == CFRunLoopGetMain() && mode == kCFRunLoopCommonModes && !scheduled);
    scheduled = 1;
}
void IOHIDManagerUnscheduleFromRunLoop(IOHIDManagerRef m, CFRunLoopRef r, CFStringRef mode) {
    assert(m && r == CFRunLoopGetMain() && mode == kCFRunLoopCommonModes && scheduled);
    scheduled = 0;
}
IOReturn IOHIDManagerOpen(IOHIDManagerRef m, IOOptionBits options) {
    assert(scheduled && m && connect_device && remove_device && !options);
    return failure == 2 ? -7 : 0;
}

static int devices_alive;
@interface Device : NSObject {
  @public
    IOHIDReportCallback callback;
    void *ctx;
    uint8_t *buffer;
    NSDictionary *props;
}
@end
@implementation Device
- (void)dealloc {
    assert(!callback);
    devices_alive--;
}
@end
CFTypeRef IOHIDDeviceGetProperty(IOHIDDeviceRef hid, CFStringRef key) {
    return (__bridge CFTypeRef)((__bridge Device *)hid)->props[(__bridge NSString *)key];
}
void IOHIDDeviceRegisterInputReportCallback(IOHIDDeviceRef hid, uint8_t *buf, CFIndex length,
                                            IOHIDReportCallback cb, void *ctx) {
    Device *d = (__bridge Device *)hid;
    assert(buf && length == 512);
    if (cb) {
        assert(!d->callback && ctx);
    } else {
        assert(d->callback && buf == d->buffer && !ctx);
        memset(buf, 0xff, 512);
    }
    puts(cb ? "register" : "unregister");
    d->buffer = buf;
    d->callback = cb;
    d->ctx = ctx;
}
static Device *attach(int vendor, int product, int page, int usage, BOOL synthetic) {
    Device *d = [Device new];
    devices_alive++;
    d->props = @{
        @"VendorID" : @(vendor),
        @"ProductID" : @(product),
        @"PrimaryUsagePage" : @(page),
        @"PrimaryUsage" : @(usage),
        @"GCSyntheticDevice" : @(synthetic)
    };
    IOHIDDeviceRef hid = (__bridge IOHIDDeviceRef)d;
    connect_device(NULL, -1, NULL, hid);
    assert(!d->callback);
    connect_device(NULL, 0, NULL, hid);
    connect_device(NULL, 0, NULL, hid);
    return d;
}
static void detach(Device *d) {
    remove_device(NULL, 0, NULL, (__bridge IOHIDDeviceRef)d);
    remove_device(NULL, 0, NULL, (__bridge IOHIDDeviceRef)d);
    assert(!d->callback);
}
static void changed(void) {
    puts("changed");
    dm_motion_pro_players(counts, slots);
}
static int gc(int player, int *out) {
    printf("gc %d %d\n", player, present);
    memcpy(out, axes, sizeof axes);
    return present;
}
static void read_sticks(int player, const int *live) {
    int st[] = {-1, -2, -3, -4};
    int mask = dm_pro_sticks(player, live, st);
    printf("sticks %d %d %d %d %d %d\n", player, mask, st[0], st[1], st[2], st[3]);
}
static void notify(int player) {
    printf("notify %d\n", player);
    read_sticks(player, axes);
}
static void pack(uint8_t *p, int x, int y) {
    p[0] = x;
    p[1] = (x >> 8) | (y << 4);
    p[2] = y >> 4;
}
static void calibration(unsigned i) {
    uint8_t replies[3][42] = {0}, data[49] = {0x30}, cmds[2][16];
    size_t lengths[] = {38, 42, 38};
    int out[21] = {0};
    for (int j = 0; j < 3; j++) {
        uint8_t *r = replies[j];
        r[0] = 0x21;
        r[13] = 128;
        r[14] = 16;
        r[15] = j == 1 ? 0x10 : 0x3d;
        r[16] = j == 1 ? 0x80 : 0x60;
        r[19] = lengths[j] - 20;
        for (int side = 0; side < 2; side++) {
            uint8_t *p = r + 20 + (j == 1 ? 11 : 9) * side;
            if (j == 1) {
                p[0] = 0xb2;
                p[1] = ((i >> side) & 1) ? 0xa1 : 0;
                p += 2;
            }
            for (int k = 0; k < 3; k++) {
                int center = k == 1 - side;
                int base = center ? 1550 : 400;
                int span = center ? 970 : 1649;
                int x = base + next() % span;
                int y = base + next() % span;
                if (i % 7 == 0 && j != 1 && side == 0)
                    x = 0;
                pack(p + 3 * k, x, y);
            }
        }
        if (i % 9 == 1 && j == 1)
            lengths[j]--;
        if (i % 13 == 0)
            r[13] = 0;
        if (i % 11 == 0)
            r[14]++;
        if (i % 17 == 0)
            r[15]++;
    }
    for (size_t k = 1; k < sizeof data; k++)
        data[k] = next() >> 24;
    uint64_t b = trial_calibration(i, replies, lengths, data, cmds, out);
    printf("cal %llu ", b);
    bytes(cmds, sizeof cmds);
    bytes(out, sizeof out);
}
static void send_report(Device *d, int id, int len, int result, int type, int report, int counter, int x, int y,
                        int u, int v, int sensor) {
    if (!d->callback)
        return;
    uint8_t *r = d->buffer;
    memset(r, 0, 512);
    r[0] = report;
    r[1] = counter;
    pack(r + 6, x, y);
    pack(r + 9, u, v);
    if (sensor == 1) {
        for (int i = 13; i < 78; i++)
            r[i] = next() >> 24;
    } else if (sensor == 2) {
        for (int k = 0; k < (id == 0x30 ? 3 : 1); k++) {
            int16_t raw[6] = {1, 2, 3, -8, 9, 10};
            memcpy(r + (id == 0x30 ? 13 : 15) + 12 * k, raw, sizeof raw);
        }
    }
    d->callback(d->ctx, result, (__bridge void *)d, type, id, r, len);
}
static void fire(Device *d, int id, int len, int counter, int sensor) {
    send_report(d, id, len, 0, 0, id, counter, 2048, 2048, 2048, 2048, sensor);
}
static void pro(Device *d, int counter, int x, int y, int u, int v) {
    send_report(d, 0x30, 49, 0, 0, 0x30, counter, x, y, u, v, 1);
}
static void session(unsigned i) {
    printf("session %u\n", i);
    int player = i % 8;
    present = 1;
    memset(axes, 0, sizeof axes);
    for (int m = 0; m < 3; m++) {
        counts[m] = 1;
        slots[m] = (i % 2) ? player : (player + m) % 8;
    }
    changed();
    Device *d = attach(0x57e, 0x2009, 0, 0, NO);
    Device *ds4 = attach(0x54c, i % 2 ? 0x05c4 : 0x09cc, 1, 5, NO);
    Device *u2w = attach(0x2dc8, 0x6012, 1, i % 2 ? 4 : 5, NO);
    assert(d->callback);
    assert(!attach(0x57e, 0x2009, 1, 5, YES)->callback);
    assert(!attach(0x2dc8, 0x6012, 1, 6, NO)->callback);
    assert(!attach(0x2dc8, 0x6012, 2, 5, NO)->callback);
    assert(!attach(0x57e, 0, 0, 0, NO)->callback);
    send_report(d, 0x30, 49, -1, 0, 0x30, 1, 0, 0, 0, 0, 0);
    send_report(d, 0x30, 49, 0, 1, 0x30, 1, 0, 0, 0, 0, 0);
    send_report(d, 0x30, 49, 0, 0, 0x11, 1, 0, 0, 0, 0, 0);
    fire(d, 0x30, 0, 0, 0);
    fire(d, 0x30, 48, 0, 0);
    fire(ds4, 1, 78, 0, 1);
    fire(ds4, 0x11, 77, 0, 1);
    fire(u2w, 1, 12, 0, 0);
    fire(u2w, 1, 33, 0, 0);
    fire(u2w, 1, 34, 1, 1);
    fire(ds4, 0x11, 78, 1, 1);
    fire(d, 0x30, 49, 1, 1);
    advance(15000000);
    int x = i % 4 ? 4095 : 0, y = i % 3 ? 2048 : 0, u = i % 5 ? 0 : 2048, v = next() % 4096;
    pro(d, 2, x, y, u, v);
    read_sticks(player, axes);
    advance(149999999);
    pro(d, 2, x, y, u, v);
    present = i % 7 != 0;
    axes[1] = (i % 3) == 1;
    advance(1);
    pro(d, 3, x, y, u, v);
    present = 1;
    advance(1);
    pro(d, 4, x, y, u, v);
    read_sticks(player, NULL);
    read_sticks((player + 1) % 8, axes);
    axes[0] = axes[1] = 1;
    if (i % 2)
        read_sticks(player, axes);
    else
        pro(d, 5, x, y, u, v);
    memset(axes, 0, sizeof axes);
    read_sticks(player, axes);
    pro(d, 6, x, y, u, v);
    advance(150000000);
    pro(d, 7, x, y, u, v);
    advance(150000000);
    pro(d, 8, 0, 4095, 2048, 0);
    advance(299999999);
    read_sticks(player, NULL);
    advance(1);
    read_sticks(player, axes);
    dm_motion_pro_active(0);
    fire(d, 0x30, 49, 9, 0);
    read_sticks(player, axes);
    dm_motion_pro_active(1);
    fire(d, 0x30, 49, 9, 1);
    counts[0] = 2;
    changed();
    counts[0] = 1;
    changed();
    Device *other = attach(0x57e, 0x2009, 0, 0, NO);
    fire(other, 0x30, 49, 10, 1);
    advance(999999999);
    fire(ds4, 0x11, 78, 11, 1);
    advance(1);
    fire(u2w, 1, 34, 12, 1);
    detach(other);
    slots[0] = (player + 1) % 8;
    changed();
    for (unsigned j = 0; j < 20; j++) {
        unsigned choice = next() >> 24;
        advance((choice % 8) * 15000000ull);
        if (j % 6 == 0) {
            for (int a = 0; a < 4; a++)
                axes[a] = (next() >> 31);
            read_sticks(slots[0], axes);
        }
        int counter = choice % 5 ? j : 0;
        int a = next() % 4096, b = next() % 4096, c = next() % 4096, e = next() % 4096;
        pro(d, counter, a, b, c, e);
        if (choice % 4 == 1)
            fire(ds4, 0x11, 78, j, 1);
        if (choice % 3 == 1)
            fire(u2w, 1, 34, j, 1);
    }
    if (i == 0) {
        slots[0] = 0;
        slots[1] = 1;
        slots[2] = 2;
        changed();
        advance(1000000000);
        for (int j = 0; j < 230; j++) {
            advance(15000000);
            fire(d, 0x30, 49, j, 2);
            fire(ds4, 0x11, 78, j, 2);
            fire(u2w, 1, 34, j, 2);
        }
        fire(ds4, 0x11, 78, 230, 0);
        fire(u2w, 1, 34, 230, 0);
        fire(d, 0x30, 49, 231, 0);
        advance(100000001);
        fire(d, 0x30, 49, 230, 2);
        advance(300000001);
        fire(d, 0x30, 49, 230, 2);
    }
    detach(d);
    detach(ds4);
    detach(u2w);
    advance(1000000000);
    assert(!timer);
}
int main(int argc, char **argv) {
    @autoreleasepool {
        failure = argc > 1 ? atoi(argv[1]) : 0;
        tick = 2000000000;
        const char *names[] = {NULL, "Switch Pro Controller", "DualShock 4", "8BitDo Ultimate 2 Wireless",
                               "Other"};
        for (int i = 0; i < 5; i++)
            for (int j = 0; j < 5; j++)
                printf("model %d %d %d\n", i, j, pro_model_of_controller(names[i], names[j]));
        dm_motion_pro_start(changed, gc, notify);
        printf("start %d %d\n", scheduled, pro_sticks_enabled());
        if (failure)
            assert(!scheduled);
        if (!scheduled)
            return 0;
        for (unsigned i = 0; i < 256; i++) {
            @autoreleasepool {
                calibration(i);
                session(i);
            }
            assert(!devices_alive);
        }
    }
    return 0;
}
