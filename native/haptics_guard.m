// SPDX-License-Identifier: MIT
// Core Haptics can raise NSException when a player outlives a stopped engine.
// Catch it on the Objective-C side of every call, including property setters.
// Results, NSError and exception text are +0 in the rumble queue's current pool.
#import <CoreHaptics/CoreHaptics.h>
#import <GameController/GameController.h>

// Even a thrown object's accessors can raise. Pass Rust only a Foundation
// string, never the thrown object. Also contain non-NSException throws.
static NSString *exceptionText(NSException *x) {
    @try {
        return [NSString stringWithFormat:@"%@: %@", x.name ?: @"exception", x.reason ?: @"no reason"];
    } @catch (...) {
        return @"exception: no reason";
    }
}
#define GUARD(fail, ...) \
    @try { __VA_ARGS__ } \
    @catch (NSException *x) { *exception = exceptionText(x); return fail; } \
    @catch (...) { *exception = @"exception: no reason"; return fail; }
typedef id<CHHapticPatternPlayer> Player;
typedef id<CHHapticAdvancedPatternPlayer> Advanced;
typedef CHHapticEngine Engine;

Engine *feo_ch_create(GCDeviceHaptics *h, GCHapticsLocality locality, NSString **exception) {
    GUARD(nil, return [h createEngineWithLocality:locality];)
}
void feo_ch_config(Engine *engine, NSString **exception) {
    GUARD(, engine.playsHapticsOnly = YES; engine.autoShutdownEnabled = NO;)
}
void feo_ch_handlers(Engine *engine, void (^reset)(void), NSString **exception) {
    GUARD(,
        engine.stoppedHandler = ^(CHHapticEngineStoppedReason reason) { (void)reason; if (reset) reset(); };
        engine.resetHandler = reset ?: ^{};
    )
}
BOOL feo_ch_start(Engine *engine, NSError **error, NSString **exception) {
    GUARD(NO, return [engine startAndReturnError:error];)
}
void feo_ch_stop(Engine *engine, NSString **exception) {
    GUARD(, [engine stopWithCompletionHandler:nil];)
}
double feo_ch_time(Engine *engine, NSString **exception) {
    GUARD(0, return engine.currentTime;)
}
NSArray *feo_ch_controls(float intensity, const float *sharpness, NSString **exception) {
    GUARD(nil,
        id i = [[CHHapticDynamicParameter alloc] initWithParameterID:CHHapticDynamicParameterIDHapticIntensityControl
                                                             value:intensity relativeTime:0];
        if (!sharpness) return @[i];
        id s = [[CHHapticDynamicParameter alloc] initWithParameterID:CHHapticDynamicParameterIDHapticSharpnessControl
                                                             value:*sharpness relativeTime:0];
        return @[i, s];
    )
}
CHHapticEvent *feo_ch_event(double duration, float intensity, float sharpness, NSString **exception) {
    GUARD(nil,
        return [[CHHapticEvent alloc] initWithEventType:CHHapticEventTypeHapticContinuous parameters:@[
            [[CHHapticEventParameter alloc] initWithParameterID:CHHapticEventParameterIDHapticIntensity value:intensity],
            [[CHHapticEventParameter alloc] initWithParameterID:CHHapticEventParameterIDHapticSharpness value:sharpness]
        ] relativeTime:0 duration:duration];
    )
}
CHHapticPattern *feo_ch_pattern(CHHapticEvent *event, NSArray *controls, NSError **error, NSString **exception) {
    GUARD(nil, return [[CHHapticPattern alloc] initWithEvents:@[event] parameters:controls ?: @[] error:error];)
}
Advanced feo_ch_advanced(Engine *engine, CHHapticPattern *pattern, NSError **error, NSString **exception) {
    GUARD(nil, return [engine createAdvancedPlayerWithPattern:pattern error:error];)
}
Player feo_ch_plain(Engine *engine, CHHapticPattern *pattern, NSError **error, NSString **exception) {
    GUARD(nil, return [engine createPlayerWithPattern:pattern error:error];)
}
void feo_ch_loop(Advanced player, NSString **exception) {
    GUARD(, player.loopEnabled = YES; player.isMuted = YES;)
}
void feo_ch_unmute(Advanced player, NSString **exception) {
    GUARD(, player.isMuted = NO;)
}
BOOL feo_ch_play(Player player, double time, NSError **error, NSString **exception) {
    GUARD(NO, return [player startAtTime:time error:error];)
}
void feo_ch_cut(Player player, NSString **exception) {
    GUARD(, [player stopAtTime:CHHapticTimeImmediate error:NULL];)
}
BOOL feo_ch_send(Player player, NSArray *controls, NSError **error, NSString **exception) {
    GUARD(NO, return [player sendParameters:controls atTime:CHHapticTimeImmediate error:error];)
}
