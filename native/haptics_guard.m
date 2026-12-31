// SPDX-License-Identifier: MIT
// Core Haptics can raise NSException when a player outlives a stopped engine.
// Catch it on the Objective-C side of every call, including property setters.
// Results, NSError and NSException are +0 in the rumble queue's current pool.
#import <CoreHaptics/CoreHaptics.h>
#import <GameController/GameController.h>

#define GUARD(fail, ...) @try { __VA_ARGS__ } @catch (NSException *x) { *exception = x; return fail; }
typedef id<CHHapticPatternPlayer> Player;
typedef id<CHHapticAdvancedPatternPlayer> Advanced;
typedef CHHapticEngine Engine;

Engine *feo_ch_create(GCDeviceHaptics *h, GCHapticsLocality locality, NSException **exception) {
    GUARD(nil, return [h createEngineWithLocality:locality];)
}
void feo_ch_config(Engine *engine, NSException **exception) {
    GUARD(, engine.playsHapticsOnly = YES; engine.autoShutdownEnabled = NO;)
}
void feo_ch_handlers(Engine *engine, void (^reset)(void), NSException **exception) {
    GUARD(,
        engine.stoppedHandler = ^(CHHapticEngineStoppedReason reason) { (void)reason; if (reset) reset(); };
        engine.resetHandler = reset ?: ^{};
    )
}
BOOL feo_ch_start(Engine *engine, NSError **error, NSException **exception) {
    GUARD(NO, return [engine startAndReturnError:error];)
}
void feo_ch_stop(Engine *engine, NSException **exception) {
    GUARD(, [engine stopWithCompletionHandler:nil];)
}
double feo_ch_time(Engine *engine, NSException **exception) {
    GUARD(0, return engine.currentTime;)
}
NSArray *feo_ch_controls(float intensity, const float *sharpness, NSException **exception) {
    GUARD(nil,
        id i = [[CHHapticDynamicParameter alloc] initWithParameterID:CHHapticDynamicParameterIDHapticIntensityControl
                                                             value:intensity relativeTime:0];
        if (!sharpness) return @[i];
        id s = [[CHHapticDynamicParameter alloc] initWithParameterID:CHHapticDynamicParameterIDHapticSharpnessControl
                                                             value:*sharpness relativeTime:0];
        return @[i, s];
    )
}
CHHapticPattern *feo_ch_pattern(double duration, NSArray *controls, NSError **error, NSException **exception) {
    GUARD(nil,
        id event = [[CHHapticEvent alloc] initWithEventType:CHHapticEventTypeHapticContinuous parameters:@[
            [[CHHapticEventParameter alloc] initWithParameterID:CHHapticEventParameterIDHapticIntensity value:1],
            [[CHHapticEventParameter alloc] initWithParameterID:CHHapticEventParameterIDHapticSharpness value:0.5]
        ] relativeTime:0 duration:duration];
        return [[CHHapticPattern alloc] initWithEvents:@[event] parameters:controls ?: @[] error:error];
    )
}
Advanced feo_ch_advanced(Engine *engine, CHHapticPattern *pattern, NSError **error, NSException **exception) {
    GUARD(nil, return [engine createAdvancedPlayerWithPattern:pattern error:error];)
}
Player feo_ch_plain(Engine *engine, CHHapticPattern *pattern, NSError **error, NSException **exception) {
    GUARD(nil, return [engine createPlayerWithPattern:pattern error:error];)
}
void feo_ch_loop(Advanced player, NSException **exception) {
    GUARD(, player.loopEnabled = YES; player.isMuted = YES;)
}
void feo_ch_unmute(Advanced player, NSException **exception) {
    GUARD(, player.isMuted = NO;)
}
BOOL feo_ch_play(Player player, double time, NSError **error, NSException **exception) {
    GUARD(NO, return [player startAtTime:time error:error];)
}
void feo_ch_cut(Player player, NSException **exception) {
    GUARD(, [player stopAtTime:CHHapticTimeImmediate error:NULL];)
}
BOOL feo_ch_send(Player player, NSArray *controls, NSError **error, NSException **exception) {
    GUARD(NO, return [player sendParameters:controls atTime:CHHapticTimeImmediate error:error];)
}
