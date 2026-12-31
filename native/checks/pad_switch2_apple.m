// A Foundation-only CoreBluetooth double. No actual scanner, defaults
// database, host address or Bluetooth device is accessed by this process.
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#include "pad_switch2_apple.h"
#include <assert.h>
#include <stdarg.h>

static unsigned trial;
static BOOL usage, wanted, blocked;
static uint64_t tick;
uint64_t now_ns(void) { return tick; }
__attribute__((format(printf, 1, 2))) void dm_log(const char *fmt, ...) { (void)fmt; }
#define DM_LOG_IMPL
static void bytes(const void *data, size_t n) {
    const uint8_t *p = data;
    for (size_t i = 0; i < n; i++)
        printf("%02x", p[i]);
    puts("");
}
void dm_motion_clear_hid(int p) { printf("clear %d\n", p); }
void dm_motion_clear_joy(int p, int side) { printf("clearJoy %d %d\n", p, side); }
void dm_motion_set_hid(int p, const float *a, const float *r, uint64_t t) {
    printf("motion %d %llu ", p, t);
    bytes(a, 12);
    bytes(r, 12);
}
void dm_motion_set_joy(int p, int side, const float *a, const float *r, uint64_t t) {
    printf("motionJoy %d ", side);
    dm_motion_set_hid(p, a, r, t);
}
void dm_joy_attach(int p, uint32_t sides) { printf("attachJoy %d %u\n", p, sides); }
void dm_joy_set(int p, int side, uint64_t b, int x, int y) {
    printf("joy %d %d %llu %d %d\n", p, side, b, x, y);
}
void dm_joy_colors(int p, int side, const uint8_t *rgb) {
    printf("color %d %d ", p, side);
    bytes(rgb, rgb ? 9 : 0);
}
void dm_joy_mouse(int p, int side, int dx, int dy, uint32_t state) {
    printf("mouse %d %d %d %d %u\n", p, side, dx, dy, state);
}
int dm_joy_mouse_wanted(void) { return wanted; }
uint32_t dm_player_npad(int p) { return (trial + p) % 10; }
uint32_t dm_joy_npad(int p, int side) { return dm_player_npad(p + 2 * side); }

static id info(id obj, SEL sel, NSString *key) {
    (void)obj;
    (void)sel;
    return usage && [key isEqual:@"NSBluetoothAlwaysUsageDescription"] ? @"test" : nil;
}
static NSMutableDictionary *storage;
@interface MockDefaults : NSObject
@end
@implementation MockDefaults
- (NSArray *)arrayForKey:(NSString *)key {
    return storage[key];
}
- (void)setObject:(id)v forKey:(NSString *)key {
    storage[key] = v;
}
@end
static id defaults(id obj, SEL sel) {
    (void)obj;
    (void)sel;
    return [MockDefaults new];
}

typedef void (^Block)(void);
static NSMutableArray<Block> *delayed, *commands;
@interface ClockTimer : NSObject
@property (copy) Block action;
@property uint64_t period;
@property void *context;
@end
@implementation ClockTimer
@end
static NSMutableArray<ClockTimer *> *timers;
static void fire(uint64_t period) {
    for (ClockTimer *t in timers.copy)
        if (t.period == period)
            t.action();
}
static void expire(void) {
    NSArray *old = delayed.copy;
    [delayed removeAllObjects];
    for (Block f in old)
        f();
}
#ifdef REFERENCE
#define dispatch_source_t ClockTimer *
#define dispatch_source_create(kind, handle, mask, q) [ClockTimer new]
#define dispatch_source_set_timer(t, start, s, slack)                                                          \
    do {                                                                                                       \
        (t).period = (s);                                                                                      \
        (void)(slack);                                                                                         \
    } while (0)
#define dispatch_source_set_event_handler(t, b) ((t).action = (b))
#define dispatch_resume(t) [timers addObject:(t)]
#define dispatch_source_cancel(t) [timers removeObject:(t)]
#define dispatch_time(base, delta) (delta)
#define dispatch_after(when, q, ...)                                                                           \
    [(when == 2 * NSEC_PER_SEC ? commands : delayed) addObject:[(__VA_ARGS__) copy]]
#define dispatch_async(q, ...) (__VA_ARGS__)()
#else
// Interpose only this executable's timer functions, leaving libdispatch
// intact inside system frameworks. Source contexts are opaque integers.
typedef void (*Handler)(void *);
#define MOCK(fn) __asm__("_dispatch_" #fn)
void *make_timer(void *, uintptr_t, unsigned long, void *) MOCK(source_create);
void *make_timer(void *k, uintptr_t h, unsigned long m, void *q) {
    assert(k && !h && !m && q);
    return (__bridge_retained void *)[ClockTimer new];
}
void set_timer(ClockTimer *, uint64_t, uint64_t, uint64_t) MOCK(source_set_timer);
void set_timer(ClockTimer *t, uint64_t start, uint64_t interval, uint64_t leeway) {
    assert(start && leeway);
    t.period = interval;
}
void set_context(ClockTimer *, void *) MOCK(set_context);
void set_context(ClockTimer *t, void *ctx) { t.context = ctx; }
void set_handler(ClockTimer *, Handler) MOCK(source_set_event_handler_f);
void set_handler(ClockTimer *t, Handler f) {
    void *ctx = t.context;
    t.action = ^{
      f(ctx);
    };
}
void resume_timer(ClockTimer *) MOCK(resume);
void resume_timer(ClockTimer *t) { [timers addObject:t]; }
void cancel_timer(ClockTimer *) MOCK(source_cancel);
void cancel_timer(ClockTimer *t) { [timers removeObject:t]; }
void release_timer(void *) MOCK(release);
void release_timer(void *t) { (void)CFBridgingRelease(t); }
uint64_t when_time(uint64_t, int64_t) MOCK(time);
uint64_t when_time(uint64_t start, int64_t delta) { return start + delta; }
void after(uint64_t, void *, void *, Handler) MOCK(after_f);
void after(uint64_t when, void *q, void *ctx, Handler f) {
    assert(when && q);
    [(when == 2 * NSEC_PER_SEC ? commands : delayed) addObject:[^{
                                                       f(ctx);
                                                     } copy]];
}
void async_now(void *, void *, Handler) MOCK(async_f);
void async_now(void *q, void *ctx, Handler f) {
    assert(q);
    [delayed addObject:[^{
               f(ctx);
             } copy]];
}
#endif

NSString *const CBCentralManagerScanOptionAllowDuplicatesKey = @"duplicates";
NSString *const CBAdvertisementDataManufacturerDataKey = @"data";
enum {
    CBManagerStatePoweredOn = 5,
    CBManagerStateUnauthorized = 3,
    CBManagerStatePoweredOff = 4,
    CBPeripheralStateConnected = 2,
    CBCharacteristicWriteWithoutResponse = 1
};
@interface IOBluetoothHostController : NSObject
+ (instancetype)defaultController;
@property (readonly) NSString *addressAsString;
@end
@implementation IOBluetoothHostController
+ (instancetype)defaultController {
    return [self new];
}
- (NSString *)addressAsString {
    return trial % 2 ? @"01-02-03-04-05-06" : @"00-00-00-00-00-00";
}
@end
@interface CBUUID : NSObject
+ (instancetype)UUIDWithString:(NSString *)s;
@property (copy) NSString *UUIDString;
@end
@implementation CBUUID
+ (instancetype)UUIDWithString:(NSString *)s {
    CBUUID *u = [self new];
    u.UUIDString = s;
    return u;
}
- (BOOL)isEqual:(CBUUID *)other {
    return [self.UUIDString isEqual:other.UUIDString];
}
@end
@interface CBCharacteristic : NSObject
@property (strong) CBUUID *UUID;
@property (strong) NSData *value;
@property NSInteger index;
@end
@implementation CBCharacteristic
@end
@interface CBService : NSObject
@property (copy) NSArray *characteristics;
@end
@implementation CBService
@end
@class CBPeripheral, CBCentralManager;
@protocol CBPeripheralDelegate
- (void)peripheral:(CBPeripheral *)p didDiscoverServices:(NSError *)e;
- (void)peripheral:(CBPeripheral *)p didDiscoverCharacteristicsForService:(CBService *)s error:(NSError *)e;
- (void)peripheral:(CBPeripheral *)p
    didUpdateNotificationStateForCharacteristic:(CBCharacteristic *)c
                                          error:(NSError *)e;
- (void)peripheral:(CBPeripheral *)p didUpdateValueForCharacteristic:(CBCharacteristic *)c error:(NSError *)e;
- (void)peripheral:(CBPeripheral *)p didModifyServices:(NSArray *)invalidated;
@end
@protocol CBCentralManagerDelegate
- (void)centralManagerDidUpdateState:(CBCentralManager *)c;
- (void)centralManager:(CBCentralManager *)c
    didDiscoverPeripheral:(CBPeripheral *)p
        advertisementData:(NSDictionary *)ad
                     RSSI:(NSNumber *)rssi;
- (void)centralManager:(CBCentralManager *)c didConnectPeripheral:(CBPeripheral *)p;
- (void)centralManager:(CBCentralManager *)c didFailToConnectPeripheral:(CBPeripheral *)p error:(NSError *)e;
- (void)centralManager:(CBCentralManager *)c didDisconnectPeripheral:(CBPeripheral *)p error:(NSError *)e;
@end
@interface CBPeripheral : NSObject
@property (weak) id<CBPeripheralDelegate> delegate;
@property (strong) NSUUID *identifier;
@property (copy) NSArray<CBService *> *services;
@property NSInteger state;
@property BOOL canSendWriteWithoutResponse;
@property (strong) NSData *sent;
@property int pid;
@property BOOL alternate;
@end
@implementation CBPeripheral
- (void)discoverServices:(id)s {
    assert(!s);
    puts("services");
}
- (void)discoverCharacteristics:(id)c forService:(CBService *)s {
    assert(!c && s);
    puts("characteristics");
}
- (void)setNotifyValue:(BOOL)v forCharacteristic:(CBCharacteristic *)ch {
    assert(v);
    printf("notify %ld\n", ch.index);
}
- (void)writeValue:(NSData *)v forCharacteristic:(CBCharacteristic *)ch type:(NSInteger)t {
    assert(t == 1);
    printf("write %ld ", ch.index);
    if (ch.index == 3) {
        bytes(v.bytes, v.length);
        return;
    }
    self.alternate = ch.index == 4;
    NSUInteger offset = self.alternate ? 17 : 0;
    self.sent = [v subdataWithRange:NSMakeRange(offset, v.length - offset)];
    const uint8_t *b = self.sent.bytes;
    if (b[0] == S2_CMD_PAIR && b[5] == 17) {
        assert(!b[8]);
        bytes(v.bytes, offset + 9);
    } else
        bytes(v.bytes, v.length);
}
@end
static __weak CBCentralManager *manager;
@interface CBCentralManager : NSObject
@property (weak) id<CBCentralManagerDelegate> delegate;
@property NSInteger state;
@end
@implementation CBCentralManager
- (instancetype)initWithDelegate:(id)d queue:(id)q options:(id)o {
    assert(!q && !o);
    self = [super init];
    self.delegate = d;
    manager = self;
    return self;
}
- (void)scanForPeripheralsWithServices:(id)s options:(NSDictionary *)o {
    assert(!s && [o[@"duplicates"] boolValue]);
    puts("scan");
}
- (void)connectPeripheral:(CBPeripheral *)p options:(NSDictionary *)o {
    assert(p && [o[@"kCBConnectOptionRequiresLowLatency"] boolValue]);
    puts("connect");
}
- (void)cancelPeripheralConnection:(CBPeripheral *)p {
    assert(p);
    puts("cancel");
}
- (void)stopScan {
    puts("stop");
}
@end
#ifdef REFERENCE
#include "reference.h"
#endif

static s2_pad *players[2];
static int player(s2_pad *p) { return players[0] == p ? 0 : players[1] == p ? 1 : -1; }
static int attach(s2_pad *p) {
    assert(dm_switch2_pads() == p);
    printf("attach %s\n", p->name);
    if (trial % 37 == 0 || (p->alone && trial % 7 == 0))
        return 0;
    if (trial % 7 != 2)
        players[players[0] != NULL] = p;
    return 1;
}
static void detach(s2_pad *p) {
    for (s2_pad *q = dm_switch2_pads(); q; q = q->next)
        assert(q != p);
    int n = player(p);
    printf("detach %d\n", n);
    if (n >= 0)
        players[n] = NULL;
}
static void read_pad(s2_pad *p) {
    uint64_t b = 0;
    int32_t stick[4];
    assert(s2_pad_input(&p->st, &b, stick));
    if (player(p) < 0 && b)
        players[players[0] != NULL] = p;
    printf("read %d %d %llu ", player(p), p->alone, b);
    bytes(stick, sizeof stick);
}
static int is_blocked(void) { return blocked; }
static void command_timeout(void) {
    NSArray *old = commands.copy;
    [commands removeAllObjects];
    for (Block f in old)
        f();
}
static void value(CBPeripheral *p, int channel, const void *data, size_t n) {
    CBCharacteristic *ch = p.services[0].characteristics[channel];
    ch.value = [NSData dataWithBytes:data length:n];
    [p.delegate peripheral:p didUpdateValueForCharacteristic:ch error:nil];
}
static void advertise(CBPeripheral *p, uint8_t *data, size_t n) {
    [manager.delegate
               centralManager:manager
        didDiscoverPeripheral:p
            advertisementData:@{CBAdvertisementDataManufacturerDataKey : [NSData dataWithBytes:data length:n]}
                         RSSI:@(-42)];
}
static CBPeripheral *connect_pad(uint16_t pid, int fault) {
    CBPeripheral *p = [CBPeripheral new];
    p.identifier = [NSUUID UUID];
    p.pid = pid;
    p.canSendWriteWithoutResponse = trial % 2;
    uint8_t ad[18] = {0x53, 5, 0, 0, 0, 0x7e, 5, pid, pid >> 8};
    advertise(p, ad, 17);
    ad[12] = 0xff;
    advertise(p, ad, 18);
    assert(!p.delegate);
    const uint8_t address[] = {6, 5, 4, 3, 2, 1};
    ad[12] = 0;
    if (trial % 3 == 1 && trial % 11)
        memcpy(ad + 12, address, 6);
    advertise(p, ad, 18);
    advertise(p, ad, 18);
    assert(p.delegate);
    NSError *err = [NSError errorWithDomain:@"mock" code:1 userInfo:nil];
    if (fault == 1) {
        [manager.delegate centralManager:manager didFailToConnectPeripheral:p error:err];
        advertise(p, ad, 18); // Another advertisement in the retry window.
        return p;
    }
    if (fault == 2) {
        expire();
        return p;
    }
    p.state = CBPeripheralStateConnected;
    [manager.delegate centralManager:manager didConnectPeripheral:p];
    if (fault == 3) {
        expire();
        return p;
    }
    NSArray *uuids = @[
        @S2_UUID_CMD_WR, @S2_UUID_CMD_RSP, @S2_UUID_INPUT,
        pid == S2_PID_PRO        ? @S2_UUID_VIB_PRO
        : pid == S2_PID_JOYCON_R ? @S2_UUID_VIB_JOYCON_R
                                 : @S2_UUID_VIB_JOYCON_L,
        pid == S2_PID_JOYCON_R ? @S2_UUID_VC_JOYCON_R : @S2_UUID_VC_JOYCON_L,
        pid == S2_PID_JOYCON_R ? @S2_UUID_SIDE_JOYCON_R : @S2_UUID_SIDE_JOYCON_L
    ];
    NSMutableArray *channels = [NSMutableArray array];
    for (NSString *u in uuids) {
        CBCharacteristic *ch = [CBCharacteristic new];
        ch.UUID = [CBUUID UUIDWithString:u];
        ch.index = channels.count;
        [channels addObject:ch];
    }
    CBService *service = [CBService new];
    service.characteristics = channels;
    p.services = @[ service ];
    [p.delegate peripheral:p didDiscoverServices:fault == 4 ? err : nil];
    if (fault == 4)
        return p;
    [p.delegate peripheral:p didDiscoverCharacteristicsForService:service error:fault == 5 ? err : nil];
    if (fault == 5)
        return p;
    [p.delegate peripheral:p
        didUpdateNotificationStateForCharacteristic:channels[1]
                                              error:fault == 6 ? err : nil];
    if (fault == 6)
        return p;
    if (trial % 8 == 1 && pid != S2_PID_PRO) {
        command_timeout();
        assert(p.alternate);
    }
    unsigned shipment = 0;
    for (int step = 0; p.sent && step < 24; step++) {
        NSData *sent = p.sent;
        p.sent = nil;
        const uint8_t *cmd = sent.bytes;
        uint8_t rsp[80] = {cmd[0], 1};
        unsigned len = 8;
        if (cmd[0] == S2_CMD_MEMORY) {
            memcpy(rsp + 8, cmd + 8, 8);
            len = 16 + cmd[8];
            uint8_t *out = rsp + 16;
            uint32_t addr = s2_u32(cmd + 12);
            if (addr == S2_ADDR_INFO) {
                memcpy(out + 2, "SYNTHETIC00000", 14);
                out[18] = fault == 7 ? 0 : 0x7e;
                out[19] = 5;
                out[20] = pid;
                out[21] = pid >> 8;
                if (trial % 4)
                    for (int j = 0; j < 9; j++)
                        out[25 + j] = trial + 3 * j;
                if (fault == 8)
                    len = 17;
            } else if (addr == S2_ADDR_SHIPMENT) {
                memset(out, 0xff, 64);
                if (shipment++ < trial % 4)
                    memset(out, 0, 4);
            } else if (addr == S2_ADDR_GYRO_CAL) {
                float v[4] = {22, 0.001f, -0.002f, 0.003f};
                memcpy(out, v, 16);
            } else {
                for (int j = 0; j < cmd[8]; j++)
                    out[j] = (trial + 17 * j) & 255;
                if (cmd[8] == 11 && trial % 2)
                    memset(out, 0xff, 11);
            }
        }
        if ((cmd[0] == S2_CMD_PAIR && cmd[3] == S2_SUB_PAIR_KEY1 && trial % 9 == 0) ||
            (fault == 9 && cmd[0] == S2_CMD_FEATURE && cmd[3] == S2_SUB_FEATURE_ENABLE)) {
            command_timeout();
            continue;
        }
        value(p, 1, rsp, 7);
        value(p, 1, rsp, len);
    }
    return p;
}
static void sample(CBPeripheral *p, uint32_t mask, int i) {
    uint8_t data[81];
    for (int j = 0; j < 81; j++)
        data[j] = trial + j * 13 + i * 3;
    uint32_t ms = 15 * i;
    memcpy(data, &ms, 4);
    memcpy(data + 4, &mask, 4);
    data[23] = i % 5 == 0 ? 7 : 0;
    if (p.alternate) {
        data[2] = i % 16;
        data[3] = 4;
        data[p.pid == S2_PID_JOYCON_R ? 15 : 14] = 30;
    }
    value(p, p.alternate ? 5 : 2, data, 63);
}
static void run_trial(void) {
    printf("trial %u\n", trial);
    int fault = trial % 23;
    tick = 40000000000ull;
    wanted = trial % 2;
    blocked = NO;
    storage = [NSMutableDictionary dictionary];
    if (trial % 5 == 0)
        storage[@"sw2.gyroOffset.SYNTHETIC00000"] = @[ @1, @2, @3 ];
    if (trial % 11)
        setenv("DM_SW2_HOST", "01:02:03:04:05:06", 1);
    else
        unsetenv("DM_SW2_HOST");
    setenv("DM_SW2_GYRO_DPS", trial % 4 ? "0.061" : "-1", 1);
    setenv("DM_SW2_MAP", trial % 3 ? "bad" : "2,-1,-3,-5,4,6", 1);
    setenv("DM_SW2_MOTION", trial % 6 ? "1" : "0", 1);
    setenv("DM_SW2_MOTION_SIDE", trial % 4 ? "L" : "R", 1);
    setenv("DM_PAD_MERGE", trial % 8 ? "0" : "1", 1);
    setenv("DM_SW2_VERBOSE", trial % 16 ? "0" : "1", 1);
    pad_map map;
    memset(&map, -1, sizeof map);
    map.to[IM_PAD_GL] = 0;
    map.to[IM_PAD_GR] = 1;
    dm_switch2_front front = {attach, detach, read_pad, player, is_blocked, trial % 3 ? &map : NULL};
    assert(dm_switch2_start(&front));
    for (int i = 3; i <= 5; i++) {
        manager.state = i;
        [manager.delegate centralManagerDidUpdateState:manager];
    }
    expire();
    expire();
    uint16_t pid = trial % 4 == 0 ? S2_PID_PRO : trial % 4 == 1 ? S2_PID_JOYCON_R : S2_PID_JOYCON_L;
    CBPeripheral *p = connect_pad(pid, fault);
    if ((!fault || fault > 9) && trial % 37) {
        s2_pad *pad = dm_switch2_pads();
        assert(pad);
        CBPeripheral *other = trial % 4 == 3 ? connect_pad(S2_PID_JOYCON_R, 0) : nil;
        uint8_t bad[81] = {0};
        value(p, 2, bad, 59);
        value(p, 2, bad, 81);
        for (int i = 0; i < 12; i++) {
            tick += 15000000;
            blocked = i == 3;
            if (i == 4)
                dm_switch2_active(0);
            if (i == 5) {
                dm_switch2_active(1);
                wanted = YES;
                fire(NSEC_PER_SEC);
            }
            sample(p, 0x3000000u | ((trial * 31 + i) & 0xfff), i);
            if (other)
                sample(other, 0x200 | i, i);
            if (!other) {
                dm_haptic_state st = {
                    .player = 0,
                    .motor = {{i < 6 ? i / 5.f : 0, 100 + trial, 0, 320}, {0, 200, i < 6 ? 0.8f : 0, 500}}};
                dm_switch2_rumble(&st);
                fire(15000000);
            }
        }
        if (other) {
            sample(p, S2_SL_L | S2_SR_L, 20);
            tick += 3100000000ull;
            sample(p, S2_SL_L | S2_SR_L, 21);
            sample(p, S2_L, 22);
            sample(other, S2_R, 22);
            tick += 3100000000ull;
            sample(other, S2_R, 23);
            [manager.delegate centralManager:manager didDisconnectPeripheral:other error:nil];
        }
        if (trial % 3 == 0)
            [p.delegate peripheral:p didModifyServices:@[]];
        if (trial % 5)
            [manager.delegate centralManager:manager didDisconnectPeripheral:p error:nil];
    }
    dm_switch2_teardown();
    dm_switch2_teardown();
    assert(!dm_switch2_pads() && !timers.count && !players[0] && !players[1]);
    // A delayed event from a previous host session must not affect the next one.
    if (trial % 13 == 0)
        assert(dm_switch2_start(&front));
    command_timeout();
    expire();
    if (trial % 13 == 0)
        dm_switch2_teardown();
}
int main(void) {
    @autoreleasepool {
        method_setImplementation(
            class_getInstanceMethod(NSBundle.class, @selector(objectForInfoDictionaryKey:)), (IMP)info);
        method_setImplementation(class_getClassMethod(NSUserDefaults.class, @selector(standardUserDefaults)),
                                 (IMP)defaults);
        delayed = [NSMutableArray array];
        commands = [NSMutableArray array];
        timers = [NSMutableArray array];
        dm_switch2_front f = {0};
        assert(!dm_switch2_start(&f) && !manager);
        setenv("DM_SW2", "1", 1);
        assert(!dm_switch2_start(&f) && !manager);
        usage = YES;
        for (trial = 0; trial < 256; trial++)
            @autoreleasepool {
                run_trial();
            }
    }
}
