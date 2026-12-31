// SPDX-License-Identifier: MIT
// Inject one exception at each step of a normal session. Compare the exact
// selector/argument sequence, guest state and recovery with the pinned host.
#import <CoreHaptics/CoreHaptics.h>
#import <GameController/GameController.h>
#include <assert.h>
#include <stdatomic.h>

@interface ThrowingReason : NSException
@end
@implementation ThrowingReason
- (NSString *)reason { @throw @"unreadable reason"; }
@end

static NSMutableArray *calls;
static NSUInteger faultIndex, throwKind;
static BOOL fired;
static void step(NSString *name, id arguments) {
    [calls addObject:@[name, arguments]];
    if (faultIndex != calls.count) return;
    fired = YES;
    if (throwKind == 1) @throw @"unexpected object";
    if (throwKind == 2) @throw [[ThrowingReason alloc] initWithName:@"fault" reason:nil userInfo:nil];
    [NSException raise:@"fault" format:@"at %@", name];
}
#define STEP(args) step(NSStringFromSelector(_cmd), (args))

// Mock the value constructors in both adapters. Include exceptions partway
// through an array, when ARC must release earlier parameters.
static _Atomic int live;
@interface TestHapticValue : NSObject
@property NSString *parameterID;
@property float value;
@end
@implementation TestHapticValue
- (instancetype)init {
    if ((self = [super init])) atomic_fetch_add(&live, 1);
    return self;
}
- (void)dealloc { atomic_fetch_sub(&live, 1); }
- (instancetype)initWithParameterID:(NSString *)key value:(float)v relativeTime:(double)t {
    if ((self = [self init])) {
        _parameterID = key;
        _value = v;
        STEP((@[key, @(v), @(t)]));
    }
    return self;
}
- (instancetype)initWithParameterID:(NSString *)key value:(float)v {
    if ((self = [self init])) {
        _parameterID = key;
        _value = v;
        STEP((@[key, @(v)]));
    }
    return self;
}
- (instancetype)initWithEventType:(NSString *)type parameters:(NSArray *)p
                     relativeTime:(double)t duration:(double)d {
    if ((self = [self init])) STEP((@[type, @(p.count), @(t), @(d)]));
    return self;
}
- (instancetype)initWithEvents:(NSArray *)events parameters:(NSArray *)p error:(NSError **)e {
    if ((self = [self init])) STEP((@[@(events.count), @(p.count), @(e != NULL)]));
    return self;
}
@end
// Keep all the SDK's signatures while dispatching value construction to
// the same counted fake. Neither adapter reaches a real initializer.
#define VALUE(name, base) \
    @interface name : base @end \
    @implementation name \
    + (instancetype)alloc { return (id)[TestHapticValue alloc]; } \
    @end
VALUE(FaultEventParameter, CHHapticEventParameter)
VALUE(FaultDynamicParameter, CHHapticDynamicParameter)
VALUE(FaultEvent, CHHapticEvent)
VALUE(FaultPattern, CHHapticPattern)
#define CHHapticEventParameter FaultEventParameter
#define CHHapticDynamicParameter FaultDynamicParameter
#define CHHapticEvent FaultEvent
#define CHHapticPattern FaultPattern
#define run_check unused_core_suite
#include "haptics_core.m"
#undef run_check
#include "../haptics_guard.m"

@interface FaultPlayer : TestPlayer
@end
@implementation FaultPlayer
- (instancetype)init {
    if ((self = [super init])) atomic_fetch_add(&live, 1);
    return self;
}
- (void)dealloc { atomic_fetch_sub(&live, 1); }
- (void)setLoopEnabled:(BOOL)x { STEP(@(x)); [super setLoopEnabled:x]; }
- (void)setIsMuted:(BOOL)x { STEP(@(x)); [super setIsMuted:x]; }
- (BOOL)startAtTime:(double)t error:(NSError **)e {
    STEP(@(t)); return [super startAtTime:t error:e];
}
- (BOOL)stopAtTime:(double)t error:(NSError **)e {
    STEP(@(t)); return [super stopAtTime:t error:e];
}
- (BOOL)sendParameters:(NSArray *)p atTime:(double)t error:(NSError **)e {
    STEP((@[@(p.count), @(t), @(e != NULL)]));
    return [super sendParameters:p atTime:t error:e];
}
@end

@interface FaultEngine : TestEngine
@end
@implementation FaultEngine
- (instancetype)init {
    if ((self = [super init])) atomic_fetch_add(&live, 1);
    return self;
}
- (void)dealloc { atomic_fetch_sub(&live, 1); }
- (void)setPlaysHapticsOnly:(BOOL)x { STEP(@(x)); [super setPlaysHapticsOnly:x]; }
- (void)setAutoShutdownEnabled:(BOOL)x { STEP(@(x)); [super setAutoShutdownEnabled:x]; }
- (void)setStoppedHandler:(void (^)(CHHapticEngineStoppedReason))x {
    STEP(@(x != nil)); [super setStoppedHandler:x];
}
- (void)setResetHandler:(void (^)(void))x { STEP(@(x != nil)); [super setResetHandler:x]; }
- (BOOL)startAndReturnError:(NSError **)e {
    STEP(@(e != NULL)); return [super startAndReturnError:e];
}
- (void)stopWithCompletionHandler:(CHHapticCompletionHandler)h {
    STEP(@(h != nil)); [super stopWithCompletionHandler:h];
}
- (double)currentTime { STEP(@0); return [super currentTime]; }
- (id<CHHapticAdvancedPatternPlayer>)createAdvancedPlayerWithPattern:(FaultPattern *)p error:(NSError **)e {
    STEP(@(p != nil));
    if (![super createAdvancedPlayerWithPattern:p error:e]) return nil;
    self.testPlayer = [FaultPlayer new];
    return (id)self.testPlayer;
}
- (id<CHHapticPatternPlayer>)createPlayerWithPattern:(FaultPattern *)p error:(NSError **)e {
    STEP(@(p != nil));
    if (![super createPlayerWithPattern:p error:e]) return nil;
    self.testPlayer = [FaultPlayer new];
    return (id)self.testPlayer;
}
@end

@interface FaultHaptics : TestHaptics
@end
@implementation FaultHaptics
- (CHHapticEngine *)createEngineWithLocality:(GCHapticsLocality)key {
    STEP(key);
    [self.requestedLocalities addObject:key];
    FaultEngine *engine = [FaultEngine new];
    engine.noAdvanced = self.noAdvanced;
    [self.engines addObject:engine];
    return (id)engine;
}
@end

static NSArray *session(BOOL rust, BOOL plain, int variant, NSUInteger index, NSUInteger *length) {
    atomic_store(&testTime, 100 * NSEC_PER_SEC);
    TestController *pad = [TestController new];
    TestHaptics *h = [FaultHaptics new];
    h.noAdvanced = plain;
    pad.haptics = h;
    gain = 1.f + 0.125f * variant;
    rumble_min = variant * 0.015f;
    calls = [NSMutableArray new];
    faultIndex = index;
    // Upstream catches NSException. Rust also has to contain other throws
    // and exceptions raised by diagnostic accessors.
    throwKind = rust && variant >= 4 ? 1 + variant % 2 : 0;
    fired = NO;
    dm_haptics_init(rust ? submit : apply, 1);
    drain();
    uint64_t start = dm_haptics_epoch(0);
    dispatch_sync(queue, ^{
        if (rust) check_configure((__bridge void *)pad, gain, rumble_min);
        else configure(0, (id)pad);
    });
    NSMutableArray *trace = [NSMutableArray new];
    send_pair(0.25f + variant * 0.03f, 0.15f);
    record(trace, h, start);
    void (^oldReset)(void) = h.engines.firstObject.startingReset;
    advance(0.37 + variant * 0.02);
    send_pair(0, 0);
    advance(1.1);
    record(trace, h, start);
    assert(fired == (index != 0));
    *length = calls.count;
    advance(1.3);
    send_pair(0.42f, 0.15f + variant * 0.025f);
    if (oldReset) oldReset();
    record(trace, h, start);
    dispatch_sync(queue, ^{
        if (rust) check_configure(NULL, 1, 0);
        else configure(0, nil);
    });
    advance(2);
    record(trace, h, start);
    assert(!timers.count);
    dm_haptics_init(NULL, 0);
    [trace addObject:calls];
    calls = nil;
    return trace;
}

void run_check(void) { @autoreleasepool {
    queue = dispatch_queue_create("test.haptics.faults",
        dispatch_queue_attr_make_with_autorelease_frequency(DISPATCH_QUEUE_SERIAL, DISPATCH_AUTORELEASE_FREQUENCY_WORK_ITEM));
    dispatch_queue_set_specific(queue, &queue, &queue, NULL);
    timers = [NSMutableArray new];
    unsigned cases = 0;
    for (int plain = 0; plain <= 1; plain++) for (int variant = 0; variant < 8; variant++) {
        NSUInteger count = 0;
        for (NSUInteger index = 0; index <= count; index++) {
            @autoreleasepool {
                NSUInteger length;
                NSArray *expected = session(NO, plain, variant, index, &length);
                if (!index) count = length;
                NSArray *actual = session(YES, plain, variant, index, &length);
                if (![expected isEqual:actual]) {
                    NSLog(@"plain %d variant %d fault %lu expected %@ actual %@",
                          plain, variant, (unsigned long)index, expected, actual);
                    abort();
                }
                if (index) cases++;
            }
            assert(atomic_load(&live) == 0);
        }
    }
    assert(cases >= 200);
    printf("Core Haptics matched %u throwing mock sessions including ARC cleanup and recovery\n", cases);
} }
