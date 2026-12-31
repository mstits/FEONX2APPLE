// SPDX-License-Identifier: MIT
// Exercise the installed NVN registration ABI with no guest or Metal device.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdio.h>
#include "registration.h"
#include "nvn_protos.h"
#include "nvn_obj.h"

static unsigned warnings;
static ptrdiff_t reported[2];
void dm_log(const char *fmt, ...) {
    assert(!strcmp(fmt, "[dm] [RED] vertex attribute offset %td exceeds the packed range"));
    assert(warnings < 2);
    va_list ap;
    va_start(ap, fmt);
    reported[warnings++] = va_arg(ap, ptrdiff_t);
    va_end(ap);
}

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define NVN(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#include "reference.inc"
#undef NVN
#include "installed.inc"

static void registrations(void) {
    unsigned long bytes = 0;
    const nvn_impl *table = (const nvn_impl *)getsectiondata(DM_HOST_IMAGE, "__DATA", "swnvn", &bytes);
    static const nvn_impl expected[] = {
#define ENTRY(name) { #name, (void *)h_##name },
#include "names.inc"
#undef ENTRY
    };
    assert(table && bytes == sizeof(expected) && bytes == 79 * sizeof(nvn_impl));
    for (size_t i = 0; i < 79; ++i) {
        size_t found = 0;
        for (size_t k = 0; k < 79; ++k) {
            if (strcmp(table[k].name, expected[i].name)) continue;
            assert(table[k].fn == expected[i].fn);
            ++found;
        }
        assert(found == 1);
    }
}

static uint32_t seed = 0x41392da;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

// Exercise all combinations of optional outputs, keeping sentinel bytes in
// each omitted field. Compare untouched storage after every setter too.
#define STATE(type) \
    struct { uint64_t before; type state; uint64_t after; } ref, host; \
    memset(&ref, (int)(next() >> 8), sizeof(ref)); \
    memcpy(&host, &ref, sizeof(ref))
#define SAME() assert(!memcmp(&ref, &host, sizeof(ref)))
#define SET(name, ...) do { \
    ref_nvn##name(&ref.state, ##__VA_ARGS__); \
    h_nvn##name(&host.state, ##__VA_ARGS__); \
    SAME(); \
} while (0)
#define GET(name, ...) do { \
    assert(ref_nvn##name(&ref.state, ##__VA_ARGS__) == h_nvn##name(&host.state, ##__VA_ARGS__)); \
    SAME(); \
} while (0)
#define OUT(array, i) ((round & (1u << (i))) ? &(array)[i] : NULL)
#define OUTPUTS(type) type left[4] = {91,92,93,94}, right[4] = {91,92,93,94}
#define CHECK_OUTPUTS() assert(!memcmp(left, right, sizeof(left)))

static void blend(unsigned round, uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    STATE(NVNblendState);
    SET(BlendStateSetDefaults);
    for (int step = 0; step < 3; ++step) {
        if (step == 1) {
            SET(BlendStateSetBlendTarget, (int)a);
            SET(BlendStateSetBlendFunc, a, b, c, d);
            SET(BlendStateSetBlendEquation, c, d);
            SET(BlendStateSetAdvancedMode, round % 64);
            SET(BlendStateSetAdvancedPremultipliedSrc, a);
            SET(BlendStateSetAdvancedNormalizedDst, b);
            SET(BlendStateSetAdvancedOverlap, c);
        } else if (step == 2) {
            SET(BlendStateSetAdvancedMode, d);
            SET(BlendStateSetBlendEquation, a, b);
            SET(BlendStateSetBlendFunc, d, c, b, a);
            SET(BlendStateSetBlendTarget, (int)c);
        }
        GET(BlendStateGetBlendTarget);
        GET(BlendStateGetAdvancedMode);
        GET(BlendStateGetAdvancedPremultipliedSrc);
        GET(BlendStateGetAdvancedNormalizedDst);
        GET(BlendStateGetAdvancedOverlap);
        {
            OUTPUTS(NVNblendFunc);
            ref_nvnBlendStateGetBlendFunc(&ref.state, OUT(left,0), OUT(left,1), OUT(left,2), OUT(left,3));
            h_nvnBlendStateGetBlendFunc(&host.state, OUT(right,0), OUT(right,1), OUT(right,2), OUT(right,3));
            CHECK_OUTPUTS();
        }
        {
            OUTPUTS(NVNblendEquation);
            ref_nvnBlendStateGetBlendEquation(&ref.state, OUT(left,0), OUT(left,1));
            h_nvnBlendStateGetBlendEquation(&host.state, OUT(right,0), OUT(right,1));
            CHECK_OUTPUTS();
        }
    }
}

static void targets(unsigned round, uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    const int indices[] = {INT_MIN, -1, 0, 1, 2, 3, 4, 5, 6, 7, 8, INT_MAX};
    {
        STATE(NVNcolorState);
        SET(ColorStateSetDefaults);
        GET(ColorStateGetAlphaTest);
        GET(ColorStateGetLogicOp);
        SET(ColorStateSetAlphaTest, c);
        SET(ColorStateSetLogicOp, d);
        for (size_t j = 0; j < sizeof(indices)/sizeof(indices[0]); ++j) {
            int i = indices[j];
            SET(ColorStateSetBlendEnable, i, j & 1 ? a : b);
            GET(ColorStateGetBlendEnable, i);
            SET(ColorStateSetBlendEnable, i, (c >> j) & 1);
            GET(ColorStateGetBlendEnable, i);
        }
        GET(ColorStateGetAlphaTest);
        GET(ColorStateGetLogicOp);
    }
    {
        STATE(NVNchannelMaskState);
        SET(ChannelMaskStateSetDefaults);
        for (size_t j = 0; j < sizeof(indices)/sizeof(indices[0]); ++j) {
            int i = indices[j];
            SET(ChannelMaskStateSetChannelMask, i, a, b, c, d);
            OUTPUTS(NVNboolean);
            ref_nvnChannelMaskStateGetChannelMask(&ref.state, i, OUT(left,0), OUT(left,1), OUT(left,2), OUT(left,3));
            h_nvnChannelMaskStateGetChannelMask(&host.state, i, OUT(right,0), OUT(right,1), OUT(right,2), OUT(right,3));
            CHECK_OUTPUTS();
        }
    }
}

static void depth(unsigned round, uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    STATE(NVNdepthStencilState);
    SET(DepthStencilStateSetDefaults);
    SET(DepthStencilStateSetDepthTestEnable, a);
    SET(DepthStencilStateSetDepthWriteEnable, b);
    SET(DepthStencilStateSetDepthFunc, d);
    SET(DepthStencilStateSetStencilTestEnable, c);
    for (unsigned face = 0; face < 8; ++face) {
        uint32_t f = (face + round) & 7;
        SET(DepthStencilStateSetStencilFunc, f, d + face);
        SET(DepthStencilStateSetStencilOp, f, a + face, b + face, c + face);
        for (unsigned read = 0; read < 5; ++read) {
            GET(DepthStencilStateGetStencilFunc, read);
            OUTPUTS(NVNstencilOp);
            ref_nvnDepthStencilStateGetStencilOp(&ref.state, read, OUT(left,0), OUT(left,1), OUT(left,2));
            h_nvnDepthStencilStateGetStencilOp(&host.state, read, OUT(right,0), OUT(right,1), OUT(right,2));
            CHECK_OUTPUTS();
        }
        GET(DepthStencilStateGetDepthTestEnable);
        GET(DepthStencilStateGetDepthWriteEnable);
        GET(DepthStencilStateGetDepthFunc);
        GET(DepthStencilStateGetStencilTestEnable);
    }
}

static void raster(uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    {
        STATE(NVNpolygonState);
        SET(PolygonStateSetDefaults);
        SET(PolygonStateSetCullFace, a);
        SET(PolygonStateSetFrontFace, b);
        SET(PolygonStateSetPolygonMode, c);
        SET(PolygonStateSetPolygonOffsetEnables, (int)d);
        GET(PolygonStateGetCullFace);
        GET(PolygonStateGetFrontFace);
        GET(PolygonStateGetPolygonMode);
        GET(PolygonStateGetPolygonOffsetEnables);
    }
    {
        STATE(NVNmultisampleState);
        SET(MultisampleStateSetDefaults);
        SET(MultisampleStateSetMultisampleEnable, a);
        SET(MultisampleStateSetSamples, (int)b);
        SET(MultisampleStateSetAlphaToCoverageEnable, b);
        SET(MultisampleStateSetAlphaToCoverageDither, c);
        SET(MultisampleStateSetRasterSamples, (int)d);
        SET(MultisampleStateSetCoverageModulationMode, c);
        SET(MultisampleStateSetCoverageToColorEnable, d);
        SET(MultisampleStateSetCoverageToColorOutput, (int)a);
        SET(MultisampleStateSetSampleLocationsEnable, b);
        SET(MultisampleStateSetSampleLocationsGridEnable, a);
        SET(MultisampleStateSetSampleLocations, 0, 0, NULL);
        GET(MultisampleStateGetMultisampleEnable);
        GET(MultisampleStateGetSamples);
        GET(MultisampleStateGetAlphaToCoverageEnable);
        GET(MultisampleStateGetAlphaToCoverageDither);
        GET(MultisampleStateGetRasterSamples);
        GET(MultisampleStateGetCoverageModulationMode);
        GET(MultisampleStateGetCoverageToColorEnable);
        GET(MultisampleStateGetCoverageToColorOutput);
        GET(MultisampleStateGetSampleLocationsEnable);
        GET(MultisampleStateGetSampleLocationsGridEnable);
    }
}

static void vertex(unsigned round, uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
    const ptrdiff_t offsets[] = {PTRDIFF_MIN, -1, 0, 1, 524287, 524288, PTRDIFF_MAX,
        (ptrdiff_t)(((uint64_t)a << 32) | b), c & 0x7ffff};
    ptrdiff_t offset = offsets[round % (sizeof(offsets)/sizeof(offsets[0]))];
    {
        STATE(NVNvertexAttribState);
        SET(VertexAttribStateSetDefaults);
        SET(VertexAttribStateSetStreamIndex, (int)c);
        warnings = 0;
        SET(VertexAttribStateSetFormat, d, offset);
        assert(warnings == (offset < 0 || offset >= 524288 ? 2u : 0u));
        if (warnings) assert(reported[0] == offset && reported[1] == offset);
        GET(VertexAttribStateGetStreamIndex);
        NVNformat lf = 0, rf = 0;
        ptrdiff_t lo = -1, ro = -1;
        ref_nvnVertexAttribStateGetFormat(&ref.state, round & 1 ? &lf : NULL, round & 2 ? &lo : NULL);
        h_nvnVertexAttribStateGetFormat(&host.state, round & 1 ? &rf : NULL, round & 2 ? &ro : NULL);
        assert(lf == rf && lo == ro);
    }
    {
        STATE(NVNvertexStreamState);
        SET(VertexStreamStateSetDefaults);
        SET(VertexStreamStateSetStride, offset);
        SET(VertexStreamStateSetDivisor, (int)b);
        GET(VertexStreamStateGetStride);
        GET(VertexStreamStateGetDivisor);
    }
}

int main(void) {
    registrations();
    for (unsigned round = 0; round < 1024; ++round) {
        uint32_t words[4];
        for (unsigned i = 0; i < 4; ++i) {
            uint32_t value = next();
            switch ((round >> i) & 7) {
            case 0: value = 0; break;
            case 1: value = 1; break;
            case 2: value &= ~255u; break;
            case 3: value = UINT32_MAX; break;
            case 4: value = 0x80; break;
            }
            words[i] = value;
        }
        uint32_t a = words[0], b = words[1], c = words[2], d = words[3];
        blend(round, a, b, c, d);
        targets(round, a, b, c, d);
        depth(round, a, b, c, d);
        raster(a, b, c, d);
        vertex(round, a, b, c, d);
    }
    puts("NVN state: 78 Rust methods, 79 registrations and 1024 differential rounds passed");
    return 0;
}
