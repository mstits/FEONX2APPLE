// SPDX-License-Identifier: MIT
// Check every sampler implementation through the signature used by the
// pinned engine. The NVN opaque objects themselves require no alignment.
#include <assert.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "nvn_protos.h"
#include "nvn_obj.h"

#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const NVNT_##name chk_##name __attribute__((unused)) = h_##name; \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"
#undef NVN

_Static_assert(sizeof(samp_builder_t) == 48 && offsetof(samp_builder_t, p) == 8, "builder layout");
_Static_assert(sizeof(samp_t) == 48 && offsetof(samp_t, p) == 8, "sampler layout");
_Static_assert(offsetof(samp_par, lod_min) == 8 && offsetof(samp_par, border) == 24, "parameters");
_Static_assert(_Alignof(NVNsamplerBuilder) == 1 && _Alignof(NVNsampler) == 1, "opaque alignment");

static uint32_t seed = 0x381b5ff0;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static float sample(unsigned index) {
    static const uint32_t bits[] = {
        0, 0x80000000, 1, 0x807fffff, 0x3f800000, 0xbf800000, 0x7f7fffff, 0xff7fffff,
        0x7f800000, 0xff800000, 0x7fc12345, 0xffc12345, 0x7fa00001,
    };
    index %= 32;
    uint32_t word = index < sizeof(bits)/sizeof(*bits) ? bits[index] : next();
    float value;
    memcpy(&value, &word, sizeof(value));
    return value;
}

typedef struct {
    NVNminFilter min;
    NVNmagFilter mag;
    NVNwrapMode wrap[3];
    float clamp[2], bias;
    NVNcompareMode mode;
    NVNcompareFunc func;
    float border[4], aniso;
    NVNsamplerReduction reduction;
    uint32_t guard;
} outputs;

#define READ(api, obj, out) do { \
    memset(&(out), 0xdd, sizeof(out)); \
    api##GetMinMagFilter(obj, &(out).min, &(out).mag); \
    api##GetWrapMode(obj, &(out).wrap[0], &(out).wrap[1], &(out).wrap[2]); \
    api##GetLodClamp(obj, &(out).clamp[0], &(out).clamp[1]); \
    (out).bias = api##GetLodBias(obj); \
    api##GetCompare(obj, &(out).mode, &(out).func); \
    api##GetBorderColor(obj, (out).border); \
    (out).aniso = api##GetMaxAnisotropy(obj); \
    (out).reduction = api##GetReductionFilter(obj); \
} while (0)

typedef struct {
    uint64_t before;
    NVNsamplerBuilder builder;
    uint64_t middle;
    NVNsampler sampler;
    uint64_t after;
} objects;

#define SAME() assert(!memcmp(&ref, host, sizeof(ref)))
#define SET(name, ...) do { \
    ref_nvnSamplerBuilderSet##name(&ref.builder, ##__VA_ARGS__); \
    h_nvnSamplerBuilderSet##name(builder, ##__VA_ARGS__); \
    SAME(); \
} while (0)

static void snapshot(objects *reference, NVNsamplerBuilder *builder, NVNsampler *sampler) {
    outputs expected, actual;
    assert(ref_nvnSamplerBuilderGetDevice(&reference->builder) == h_nvnSamplerBuilderGetDevice(builder));
    READ(ref_nvnSamplerBuilder, &reference->builder, expected);
    READ(h_nvnSamplerBuilder, builder, actual);
    assert(!memcmp(&expected, &actual, sizeof(expected)));

    NVNboolean result = ref_nvnSamplerInitialize(&reference->sampler, &reference->builder);
    assert(result == 1 && h_nvnSamplerInitialize(sampler, builder) == result);
    assert(!memcmp(&reference->sampler, sampler, sizeof(*sampler)));
    READ(ref_nvnSampler, &reference->sampler, expected);
    READ(h_nvnSampler, sampler, actual);
    assert(!memcmp(&expected, &actual, sizeof(expected)));

    // The tag and reserved word are excluded from equality. Mutate one
    // byte at a time so that each of the 40 descriptor bytes is tested.
    _Alignas(8) NVNsampler other;
    for (size_t i = 0; i < sizeof(other); ++i) {
        other = reference->sampler;
        other.reserved[i] ^= 1;
        NVNboolean equal = ref_nvnSamplerCompare(&reference->sampler, &other);
        assert(h_nvnSamplerCompare(sampler, &other) == equal);
        assert(h_nvnSamplerCompare(&other, sampler) == equal);
    }
    assert(ref_nvnSamplerCompare(&reference->sampler, &reference->sampler)
           == h_nvnSamplerCompare(sampler, sampler));
}

static void trial(unsigned round) {
    static NVNdevice devices[2];
    objects ref;
    _Alignas(8) unsigned char bytes[sizeof(objects) + 7];
    unsigned char *host = bytes + (round & 7);
    NVNsamplerBuilder *builder = (void *)(host + offsetof(objects, builder));
    NVNsampler *sampler = (void *)(host + offsetof(objects, sampler));
    memset(&ref, (int)(next() >> 24), sizeof(ref));
    memcpy(host, &ref, sizeof(ref));
    NVNdevice *device = round % 3 ? &devices[round & 1] : NULL;
    SET(Device, device);
    SET(Defaults);
    assert(h_nvnSamplerBuilderGetDevice(builder) == device);
    snapshot(&ref, builder, sampler);
    SAME();

    uint32_t a = next(), b = next(), c = next();
    float lo = sample(round), hi = sample(round + 1), bias = sample(round + 2);
    float aniso = sample(round + 3), snap = sample(round + 4);
    SET(MinMagFilter, a, b);
    SET(WrapMode, b, c, a);
    SET(Compare, c, b);
    SET(LodClamp, lo, hi);
    SET(LodBias, bias);
    SET(MaxAnisotropy, aniso);
    SET(ReductionFilter, a);
    SET(LodSnap, snap);

    float rgba[] = {sample(round + 5), sample(round + 6), sample(round + 7), sample(round + 8)};
    int signed_rgba[] = {INT_MIN, INT_MAX, (int)a, round & 1};
    uint32_t unsigned_rgba[] = {UINT32_MAX, b, 0x01000001, round & 1};
    SET(BorderColor, rgba);
    snapshot(&ref, builder, sampler);
    SAME();
    SET(BorderColori, signed_rgba);
    snapshot(&ref, builder, sampler);
    SAME();
    SET(BorderColorui, unsigned_rgba);
    snapshot(&ref, builder, sampler);
    SAME();

    const char *label = round & 1 ? "test sampler" : NULL;
    ref_nvnSamplerSetDebugLabel(&ref.sampler, label);
    h_nvnSamplerSetDebugLabel(sampler, label);
    SAME();
    SET(Defaults);
    for (int i = 0; i < 2; ++i) {
        ref_nvnSamplerFinalize(&ref.sampler);
        h_nvnSamplerFinalize(sampler);
        SAME();
    }
    snapshot(&ref, builder, sampler);
    SAME();
}

static void float_equality(void) {
    _Alignas(8) NVNsamplerBuilder builder = {0};
    _Alignas(8) NVNsampler a, b;
    ref_nvnSamplerBuilderSetDefaults(&builder);
    ref_nvnSamplerInitialize(&a, &builder);
    ref_nvnSamplerBuilderSetLodBias(&builder, -0.0f);
    ref_nvnSamplerInitialize(&b, &builder);
    assert(ref_nvnSamplerCompare(&a, &b) && h_nvnSamplerCompare(&a, &b));
    float border[] = {-0.0f, 0, 0, 0};
    ref_nvnSamplerBuilderSetBorderColor(&builder, border);
    ref_nvnSamplerInitialize(&b, &builder);
    assert(!ref_nvnSamplerCompare(&a, &b) && !h_nvnSamplerCompare(&a, &b));
    border[1] = sample(10);
    ref_nvnSamplerBuilderSetBorderColor(&builder, border);
    ref_nvnSamplerInitialize(&b, &builder);
    assert(ref_nvnSamplerCompare(&b, &b) && h_nvnSamplerCompare(&b, &b));
    ref_nvnSamplerBuilderSetLodBias(&builder, sample(10));
    ref_nvnSamplerInitialize(&b, &builder);
    assert(!ref_nvnSamplerCompare(&b, &b) && !h_nvnSamplerCompare(&b, &b));
}

int main(void) {
    for (unsigned i = 0; i < 512; ++i) trial(i);
    float_equality();
    puts("NVN sampler matched 34 functions in 512 synthetic rounds, including unaligned storage and float equality");
    return 0;
}
