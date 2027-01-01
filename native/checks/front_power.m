// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
// Capture both observers without querying power, thermal state or uptime.
#import <Foundation/Foundation.h>
#include <assert.h>
#include <limits.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <time.h>

static uint64_t now_ns;
static NSInteger thermal;
static BOOL low_power;
static unsigned registrations, records, clocks, queries, thermal_reads, mode_reads;
typedef void (^Callback)(NSNotification *);
static Callback callbacks[2];

uint64_t clock_gettime_nsec_np(clockid_t clock) {
    assert(clock == CLOCK_UPTIME_RAW);
    clocks++;
    return now_ns;
}

void dm_log(const char *format, ...) {
    records++;
    va_list args;
    va_start(args, format);
    vprintf(format, args);
    va_end(args);
    putchar('\n');
}

@interface TestProcessInfo : NSObject
+ (instancetype)processInfo;
@property(readonly) NSProcessInfoThermalState thermalState;
@property(readonly, getter=isLowPowerModeEnabled) BOOL lowPowerModeEnabled;
@end
@implementation TestProcessInfo
+ (instancetype)processInfo {
    queries++;
    return [self new];
}
- (NSProcessInfoThermalState)thermalState {
    thermal_reads++;
    return (NSProcessInfoThermalState)thermal;
}
- (BOOL)isLowPowerModeEnabled {
    mode_reads++;
    return low_power;
}
@end

@interface TestNotificationCenter : NSObject
+ (instancetype)defaultCenter;
- (id)addObserverForName:(NSNotificationName)name object:(id)object
                   queue:(NSOperationQueue *)queue usingBlock:(Callback)callback;
@end
@implementation TestNotificationCenter
+ (instancetype)defaultCenter { return [self new]; }
- (id)addObserverForName:(NSNotificationName)name object:(id)object
                   queue:(NSOperationQueue *)queue usingBlock:(Callback)callback {
    assert(!object && !queue && callback && registrations < 2);
    assert(name == (registrations ? NSProcessInfoPowerStateDidChangeNotification
                                  : NSProcessInfoThermalStateDidChangeNotification));
    callbacks[registrations++] = [callback copy];
    return [NSObject new];
}
@end

#ifdef REFERENCE
#define NSProcessInfo TestProcessInfo
#define NSNotificationCenter TestNotificationCenter
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#include "reference.h"
#else
extern void feo_front_power_observe(void);
#define mac_power_observe feo_front_power_observe
#endif

static void *install(void *context) {
    (void)context;
    @autoreleasepool { mac_power_observe(); }
    return NULL;
}

static void deliver(unsigned kind) {
    @autoreleasepool {
        // A second startup must preserve both registrations and the time origin.
        mac_power_observe();
        unsigned previous = records, t = thermal_reads, p = mode_reads;
        NSNotificationName name = kind ? NSProcessInfoPowerStateDidChangeNotification
                                      : NSProcessInfoThermalStateDidChangeNotification;
        callbacks[kind]([NSNotification notificationWithName:name object:nil]);
        assert(thermal_reads == t + (kind == 0) && mode_reads == p + (kind == 1));
        assert(records == previous + 1 && clocks == records && queries == records);
    }
}

int main(int argc, const char **argv) {
    assert(argc == 2);
    unsigned run = (unsigned)atoi(argv[1]);
    const uint64_t origins[] = {
        0, 1, 499999999, 500000000, 9876543210123456, 1ULL << 62, UINT64_MAX - 10, UINT64_MAX
    };
    assert(run < 8);
    now_ns = origins[run];
    thermal = run >> 1;
    low_power = run & 1;
    if (run & 1) {
        // Register on a separate thread, sometimes racing a second startup.
        // Notifications below arrive after that thread has exited.
        pthread_t thread;
        int result = pthread_create(&thread, NULL, install, NULL);
        assert(result == 0);
        if (run & 2) install(NULL);
        result = pthread_join(thread, NULL);
        assert(result == 0);
    } else {
        install(NULL);
    }
    assert(registrations == 2 && records == 1 && clocks == 1 && queries == 1);
    assert(thermal_reads == 1 && mode_reads == 1);

    // Invoke the copied callbacks after the registration stack and pool are gone.
    // Exercise integer truncation, near-half seconds, long intervals and wraparound.
    const NSInteger states[] = {0, 1, 2, 3, -1, (NSInteger)INT_MAX + 1, NSIntegerMax, NSIntegerMin};
    const uint64_t edges[] = {0, 1, 499999999, 500000000, 500000001, 999999999, 1500000000, 2500000000};
    for (unsigned i = 0; i < 64; i++) {
        uint64_t offset = i < 8 ? edges[i] : (uint64_t)i * (1234567890123ULL + run) + edges[i % 8];
        now_ns = origins[run] + offset;
        thermal = states[(run + i) % 8];
        low_power = ((i / 3 + run) & 1) != 0;
        unsigned first = (i + run) % 2;
        deliver(first);
        deliver(1 - first);
    }
    assert(registrations == 2 && records == 129);
    callbacks[0] = callbacks[1] = nil;
    return 0;
}
