// Synthetic wired Xbox transport. Compare every callback, control packet,
// diagnostic, timer and decoded state against the pinned macOS header.
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <IOUSBHost/IOUSBHost.h>

static int fault;
static dispatch_time_t timer_now_for_abort(void);
CFDictionaryRef test_id_matching(uint64_t entry) {
    return CFBridgingRetain(@{@kIORegistryEntryIDKey: @(entry)});
}
#include "fakes.h"

static dispatch_time_t timer_now_for_abort(void) {
    return timer_now + (fault == 11 ? 2 * NSEC_PER_SEC : 0);
}

#ifdef REFERENCE
static const char *gippad_name(gip_pad *d) { return d->name; }
static void gippad_state(gip_pad *d, uint64_t *buttons, int32_t *sticks, int *guide) {
    *buttons = d->st.buttons;
    memcpy(sticks, d->st.s, sizeof d->st.s);
    *guide = d->st.guide;
}
#else
typedef void gip_pad;
extern const char *gippad_name(gip_pad *);
extern void gippad_state(gip_pad *, uint64_t *, int32_t *, int *);
extern void gippad_start(void);
void test_dispatch_async_f(dispatch_queue_t q, void *data, void (*job)(void *)) {
    test_dispatch_async(q, ^{ job(data); });
}
void test_dispatch_after_f(dispatch_time_t when, dispatch_queue_t q, void *data, void (*job)(void *)) {
    test_dispatch_after(when, q, ^{ job(data); });
}
#endif

static gip_pad *current, *second;
static unsigned attached, detached, reads;
void gippad_attach(gip_pad *p) {
    assert(p && (!current || !second));
    if (current) second = p;
    else current = p;
    attached++;
    printf("attach %s %llu\n", gippad_name(p), timer_now);
}
void gippad_detach(gip_pad *p) {
    assert(p && (p == current || p == second));
    printf("detach %s %llu\n", gippad_name(p), timer_now);
    if (p == current) current = NULL;
    else second = NULL;
    detached++;
}
void gippad_read(gip_pad *p) {
    assert(p && (p == current || p == second));
    uint64_t buttons = UINT64_MAX;
    int32_t sticks[4] = {0};
    int guide = -1;
    gippad_state(p, &buttons, sticks, &guide);
    reads++;
    printf("read %s %llx %d %d %d %d %d\n", gippad_name(p), buttons, guide, sticks[0], sticks[1], sticks[2], sticks[3]);
}

static void drain(TestUSBPipe *out, int status) {
    while (out.pendingHandlers.count) {
        NSData *packet = out.pendingBufs.firstObject;
        printf("write");
        for (NSUInteger i = 0; i < packet.length; i++) printf(" %02x", ((const uint8_t *)packet.bytes)[i]);
        putchar('\n');
        [out completeNext:status bytes:NULL length:0];
    }
}

static uint32_t rng = 17493;
static uint8_t byte(void) {
    rng = rng * 1664525u + 1013904223u;
    return rng >> 24;
}

static void drive(TestUSBDevice *device, TestUSBInterface *interface, int round, BOOL xusb) {
    TestUSBPipe *in = nil, *out = nil;
    for (TestUSBPipe *pipe in interface.pipes) {
        if (pipe.isIn) in = pipe;
        else out = pipe;
    }
    assert(device && in && in.pendingHandlers.count == 1);
    printf("capacity %lu\n", (unsigned long)[in.pendingBufs.firstObject length]);
    drain(out, round % 7 == 0 ? kIOReturnError : kIOReturnSuccess);
    for (int frame = 0; frame < 48; frame++) {
        uint8_t b[64] = {0};
        size_t n = xusb ? 20 : 18;
        if (frame >= 8) for (size_t i = 0; i < sizeof b; i++) b[i] = byte();
        if (xusb) {
            b[0] = 0; b[1] = 20;
            if (frame < 8) { b[4] = frame < 4 ? 63 : 64; b[5] = frame < 4 ? 64 : 63; }
        } else {
            b[0] = 0x20; b[3] = 14;
            if (frame < 8) { b[6] = frame < 4 ? 255 : 0; b[7] = frame < 4 ? 0 : 1; }
        }
        if (frame == 2) b[xusb ? 6 : 10] = 10;
        if (frame == 6) { b[xusb ? 7 : 11] = 0x80; b[xusb ? 9 : 13] = 0x7f; }
        if (frame == 7) { b[xusb ? 3 : 4] = 0xf0; b[xusb ? 2 : 5] = 0xff; }
        if (frame >= 30 && frame <= 37) n = (round + frame) % 21;
        if (frame == 38) b[xusb ? 1 : 3] = 255;
        if (frame == 39) b[xusb ? 1 : 3] = 13;
        if (frame == 40) { b[0] = 1; n = 3; }
        if (frame >= 41 && frame <= 45) {
            b[0] = 7; b[1] = frame == 43 ? 0x10 : 0x30;
            b[4] = frame < 44 ? 2 : 0; n = frame == 41 ? 4 : 5;
        }
        if (frame == 46) { b[0] = 2; n = 4; }
        if (frame == 47) { n = 44; if (!xusb) b[3] = 40; }
        assert(in.pendingHandlers.count == 1);
        [in completeNext:0 bytes:b length:n];
        drain(out, frame == 42 ? kIOReturnAborted : 0);
    }
    const uint8_t announce[] = {2, 0, 0, 0};
    if (!xusb && round % 64 == 50) {
        for (int i = 0; i < 260; i++) {
            [in completeNext:0 bytes:announce length:sizeof announce];
            drain(out, 0);
        }
    }
    // Leave OUT requests queued while a read fails or termination fires.
    [in completeNext:0 bytes:announce length:sizeof announce];
    device.interestHandler(device, 0, NULL);
    device.interestHandler(device, kIOMessageServiceIsTerminated, NULL);
    switch (round % 4) {
    case 0: [in completeNext:kIOReturnAborted bytes:NULL length:0]; break;
    case 1: device.interestHandler(device, kIOMessageServiceIsTerminated, NULL); break;
    case 2:
        in.failNext = YES;
        [in completeNext:0 bytes:NULL length:0];
        break;
    }
    flush_async();
    assert(!current && device.destroyed && interface.destroyed);
    assert(!in.pendingHandlers.count && !out.pendingHandlers.count);
}

static void setting(const char *key, BOOL on) {
    assert(setenv(key, on ? "1" : "0", 1) == 0);
}

static void finish(void) {
    assert(!ntimers && detached == attached && !current && !second);
    assert(g_handles.count == g_watches.count);
#ifdef REFERENCE
    if (g_gip_iter) test_obj_release(g_gip_iter);
    if (g_ff_iter) test_obj_release(g_ff_iter);
    g_gip_iter = g_ff_iter = 0;
#endif
    for (NSString *s in g_logs) puts(s.UTF8String);
    [g_logs removeAllObjects];
    [g_watches removeAllObjects];
    [g_registry removeAllObjects];
}

static void trial(int round) {
    int scenario = round % 64;
    fault = scenario <= 10 ? scenario : 0;
    BOOL xusb = ((round + round / 64) & 1) && scenario != 50;
    BOOL vendor = xusb || (round / 3) % 2;
    int ds = vendor ? 0xff : 0x47, dp = vendor ? 0xff : 0xd0;
    int sub = xusb ? 0x5d : 0x47, pro = xusb ? 1 : 0xd0;
    static const int ids[][2] = {{0x045e,0x02ea}, {0x045e,0x0b00}, {0x0e6f,0x02a8},
        {0x24c6,0x541a}, {0x24c6,0x542a}, {0x24c6,0x543a}, {0x24c6,0x543b}, {0x9876,0x0123}};
    const int *id = ids[(round + round / 64) % 8];
    NSUInteger off = 0;
    NSMutableData *cfg = [make_config(1 + round % 7, 0xff, sub, scenario == 11 ? 0x81 : pro,
        scenario == 12 ? 0 : 0x81, (scenario == 13 || (xusb && round % 3)) ? 0 : 1, &off) mutableCopy];
    uint8_t *data = cfg.mutableBytes;
    if (scenario != 12) {
        if (scenario == 14) data[21] = 2;
        data[22] = round & 255;
        data[23] = round % 4;
    }
    const char *name = round % 9 ? "Synthetic wired pad" :
        "Synthetic controller with a deliberately long product name for checking truncation";
    TestUSBNode *node = make_usb_node(name, id[0], id[1], 0xff, ds, dp, cfg, off,
                                     0xff, sub, scenario == 15 ? 0x81 : pro, YES);
    TestUSBNode *child = node.children.firstObject;
    if (round % 5 == 0) [node.props removeObjectForKey:@"USB Product Name"];
    if (scenario == 16 || scenario == 17 || scenario == 18) {
        TestUSBNode *driver = [TestUSBNode new];
        driver.serviceClass = scenario == 18 ? @"IOUserClient" : @"XboxUSBDevice";
        [(scenario == 16 ? node : child).children addObject:driver];
    }
    if (scenario == 4 || (scenario >= 19 && scenario <= 23)) {
        [node.children removeAllObjects];
        if (scenario == 20) node.configDesc = nil;
        if (scenario == 21) data[16] = 0x81;
        if (scenario >= 22) {
            node.onConfigure = ^(TestUSBNode *d) {
                if (scenario == 22) [d.children addObject:child];
                else test_dispatch_after(timer_now + 50000000, dispatch_get_main_queue(), ^{
                    [d.children addObject:child];
                });
            };
        }
    }
    setting("DM_GIP_PADS", scenario != 24 && scenario != 26);
    setting("DM_XUSB", scenario != 25 && scenario != 26);
    setting("DM_XUSB_LOG", round % 3 == 0);
    setting("DM_GIP_LOG", round % 3 != 0);
    unsigned previous = attached;
    if (round % 3 != 1) [g_registry addObject:node];
    gippad_start();
    if (round % 3 == 1 || scenario == 28) fire_hotplug(node, 0xff, ds, dp);
    if (scenario == 27) [g_registry removeAllObjects];
    advance_timers(1499999999);
    assert(!current && attached == previous);
    advance_timers(1000000001);
    printf("round %d %lu %d %d %u\n", round, (unsigned long)g_watches.count,
           node.openCount, node.configureCount, attached);
    if (scenario > 28) assert(current && attached == previous + 1);
    if (scenario == 19) assert(node.configureCount == 1 && node.openCount == 10);
    if (current) drive(node.hostDevice, child.hostDevice, round, xusb);
    finish();
}

static TestUSBPipe *input_pipe(TestUSBNode *node) {
    TestUSBInterface *interface = node.children.firstObject.hostDevice;
    TestUSBPipe *pipe = interface.pipes.firstObject;
    assert(pipe.isIn && pipe.pendingHandlers.count == 1);
    return pipe;
}

static void unplug(TestUSBNode *node) {
    TestUSBDevice *device = node.hostDevice;
    device.interestHandler(device, kIOMessageServiceIsTerminated, NULL);
    flush_async();
    assert(device.destroyed);
}

static void paired(int round) {
    setting("DM_GIP_PADS", YES);
    setting("DM_XUSB", YES);
    fault = 11;
    NSUInteger goff = 0, xoff = 0;
    NSData *gcfg = make_config(3, 255, 0x47, 0xd0, 0x81, 1, &goff);
    NSData *xcfg = make_config(1, 255, 0x5d, 1, 0x82, 0, &xoff);
    TestUSBNode *one = make_usb_node("One", 0x0e6f, round, 255, 0x47, 0xd0, gcfg, goff, 255, 0x47, 0xd0, YES);
    TestUSBNode *two = make_usb_node("360", 0xabcd, round, 255, 255, 255, xcfg, xoff, 255, 0x5d, 1, YES);
    [g_registry addObjectsFromArray:@[one, two]];
    gippad_start();
    advance_timers(1500000000);
    assert(current && second && current != second);
    uint8_t g[18] = {0x20, 0, 0, 14, byte(), byte()};
    uint8_t x[20] = {0, 20, byte(), byte()};
    [input_pipe(one) completeNext:0 bytes:g length:sizeof g];
    [input_pipe(two) completeNext:0 bytes:x length:sizeof x];
    TestUSBNode *reconnect = round % 2 ? one : two;
    unplug(reconnect);
    assert(!!current != !!second);
    [g_registry removeObject:reconnect];
    fire_hotplug(reconnect, 255, round % 2 ? 0x47 : 255, round % 2 ? 0xd0 : 255);
    advance_timers(1500000000);
    assert(current && second);
    // Canceled transfers arrive on the old connection after the new
    // connection has already queued its first read for the same entry ID.
    advance_timers(500000000);
    assert(current && second);
    g[4] ^= 0x80;
    x[2] ^= 0x80;
    [input_pipe(two) completeNext:0 bytes:x length:sizeof x];
    [input_pipe(one) completeNext:0 bytes:g length:sizeof g];
    fault = 0;
    unplug(two);
    unplug(one);
    finish();
}

int main(void) {
    @autoreleasepool {
        g_registry = [NSMutableArray new];
        g_watches = [NSMutableArray new];
        g_logs = [NSMutableArray new];
        for (int round = 0; round < 640; round++) @autoreleasepool { trial(round); }
        assert(attached > 350 && reads > 8000);
        for (int round = 0; round < 128; round++) @autoreleasepool { paired(round); }
        printf("total %u %u %u\n", attached, detached, reads);
    }
}
