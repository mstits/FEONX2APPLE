// SPDX-License-Identifier: MIT
// Compare a full trace of handler results, object bytes, diagnostics and
// backend calls using only synthetic objects. No GPU or guest is involved.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdatomic.h>
#define DM_LOG_IMPL
#define DM_GAME_PROFILE_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_obj.h"
#include "nvn_timestamp.h"

static unsigned scenario;
static uint32_t seed;
static unsigned next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static uint64_t wide(void) {
    uint64_t high = next();
    return high << 32 | next();
}

// Include the guard words, reserved bytes and padding of the guest objects.
static struct {
    uint64_t before;
    NVNdeviceBuilder builder;
    uint64_t guard;
    NVNdevice device;
    uint64_t gap;
    uint64_t program[9];
    uint64_t after;
} objects;
static NVNshaderData arrays[8];
static struct {
    size_t used;
    unsigned char bytes[512 * 1024];
} traces[2];
static int side;

static void record(const void *p, size_t n) {
    size_t *used = &traces[side].used;
    assert(n <= sizeof(traces[side].bytes) - *used);
    memcpy(traces[side].bytes + *used, p, n);
    *used += n;
}
#define SAVE(expr) do { __auto_type value_ = (expr); record(&value_, sizeof(value_)); } while (0)
#define MARK(tag) record(tag, sizeof(tag))

static int g_log, ounce, major, minor, shader, override_item;
static dm_game_t profile;
static uint64_t now;
void dm_log(const char *fmt, ...) {
    char line[256];
    va_list ap;
    va_start(ap, fmt);
    int len = vsnprintf(line, sizeof(line), fmt, ap);
    va_end(ap);
    assert(len >= 0 && (size_t)len < sizeof(line));
    record(line, (size_t)len + 1);
}
int feo_nvn_logging(void) { return g_log; }
const dm_game_t *dm_game_cur(void) { return &profile; }
int dm_sdk_major(void) { return major; }
int dm_sdk_ounce(void) { return ounce; }
int dm_sdk_nvn1_minor(void) { return minor; }
int dm_sdk_nvn2_item(unsigned item, int *out) {
    MARK("sdk2");
    SAVE(item);
    if (!override_item || (item != 1 && (item + scenario) % 3)) return 0;
    *out = 21 + (int)(scenario + item);
    return 1;
}
int dm_glslc_gpu_code(int *ma, int *mi) {
    static const int versions[][2] = {{5, 5}, {0, 32}, {1, 14}, {1, 16}, {1, 17}, {2, 0}, {1, INT_MAX}, {INT_MAX, 15}};
    MARK("shader");
    *ma = versions[shader][0];
    *mi = versions[shader][1];
    return shader != 0;
}
uint64_t guest_ns(void) { return now; }
static void lookup_result(void) {}
static void *nvn_lookup(const char *name) {
    record(name, strlen(name) + 1);
    return !strcmp(name, "known") ? (void *)lookup_result : NULL;
}
void *feo_nvn_device_lookup(const char *name) { return nvn_lookup(name); }
void mtl_set_origin_lower_left(int on) { MARK("origin"); SAVE(on); }
void mtl_set_depth_zero(int on) { MARK("depth"); SAVE(on); }
void mtl_device_reset_depth(void) { MARK("reset"); }
void mtl_as_sizes(const nvn_as_build *b, uint64_t *storage, uint64_t *scratch, uint64_t *update) {
    MARK("sizes");
    SAVE(b->flags);
    if (storage) *storage = b->destination_size;
    if (scratch) *scratch = b->scratch_size;
    if (update) *update = b->source;
}

#define NVN_NOPROTO(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static ret ref_##name(__VA_ARGS__)
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), "prototype"); \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"
_Static_assert(sizeof(dev_t_) == 32 && sizeof(prog_builder_t) == 48, "object sizes");
_Static_assert(offsetof(dev_t_, origin) == 8 && offsetof(dev_t_, depth_mode) == 12, "atomic fields");
_Static_assert(offsetof(prog_builder_t, flags) == 40, "program flags");

#define CALL(name, ...) (side ? h_nvn##name : ref_nvn##name)(__VA_ARGS__)
#define GET(name, ...) SAVE(CALL(name, __VA_ARGS__))
#define MUTATE(name, ...) do { CALL(name, __VA_ARGS__); record(&objects, sizeof(objects)); } while (0)

static void program(unsigned round) {
    void *b = objects.program;
    NVNdevice *device = round & 1 ? &objects.device : NULL;
    MUTATE(ProgramBuilderSetDevice, b, device);
    MUTATE(ProgramBuilderSetDefaults, b);
    for (int phase = 0; phase < 3; phase++) {
        if (phase == 1) {
            int count = (round & 4) ? (int)next() : (int)(round % 9) - 1;
            int nrt = (int)next();
            MUTATE(ProgramBuilderSetShaders, b, count, round & 2 ? arrays : NULL);
            MUTATE(ProgramBuilderSetRayTracingModules, b, nrt, round & 8 ? &arrays[2] : NULL);
            MUTATE(ProgramBuilderSetMaxTraceRecursionDepth, b, next());
            MUTATE(ProgramBuilderSetMaxCallableRecursionDepth, b, next());
            MUTATE(ProgramBuilderSetProgramRayTracingFlags, b, next());
        }
        if (phase == 2) MUTATE(ProgramBuilderSetDefaults, b);
        GET(ProgramBuilderGetDevice, b);
        GET(ProgramBuilderGetShaders, b);
        GET(ProgramBuilderGetShaderCount, b);
        GET(ProgramBuilderGetRayTracingModuleData, b);
        GET(ProgramBuilderGetRayTracingModuleCount, b);
        GET(ProgramBuilderGetMaxTraceRecursionDepth, b);
        GET(ProgramBuilderGetMaxCallableRecursionDepth, b);
        GET(ProgramBuilderGetProgramRayTracingFlags, b);
    }
}

static void properties(const NVNdevice *d) {
    for (unsigned item = 0; item < 0xad; ++item) {
        int out[] = {111, INT_MIN, 222};
        CALL(DeviceGetInteger, d, (NVNdeviceInfo)item, &out[1]);
        record(out, sizeof(out));
    }
    int out = INT_MIN;
    CALL(DeviceGetInteger, d, (NVNdeviceInfo)UINT_MAX, &out);
    SAVE(out);
    for (shader = 0; shader < 8; ++shader) {
        CALL(DeviceGetInteger, d, (NVNdeviceInfo)0x2e, &out);
        SAVE(out);
        CALL(DeviceGetInteger, d, (NVNdeviceInfo)0x30, &out);
        SAVE(out);
    }
}

static void handles(NVNdevice *d) {
    int texture = (int)next();
    int sampler = (int)next();
    GET(DeviceGetImageHandle, d, texture);
    GET(DeviceGetSeparateTextureHandle, d, texture);
    GET(DeviceGetSeparateSamplerHandle, d, sampler);
    GET(DeviceGetTextureHandle, d, texture, sampler);
    GET(DeviceGetTexelFetchHandle, d, texture);
    size_t sizes[] = {0, 1, 15, 16, 17, (1u << 23) - 16, (1u << 23) - 15, 1u << 23,
                      SIZE_MAX - 15, SIZE_MAX - 14, SIZE_MAX, wide(), next() % (1u << 23)};
    for (size_t i = 0; i < sizeof(sizes) / sizeof(*sizes); ++i) {
        GET(DeviceGetUniformBufferHandle, d, wide(), sizes[i]);
    }
    uint64_t ticks[] = {0, 1, 383, 384, 385, UINT64_MAX, wide()};
    for (size_t i = 0; i < sizeof(ticks) / sizeof(*ticks); ++i) {
        NVNcounterData c = {wide(), ticks[i]};
        GET(DeviceGetTimestampInNanoseconds, d, &c);
    }
    GET(DeviceGetCurrentTimestampInNanoseconds, d);
    for (int mask = 0; mask < 8; ++mask) {
        nvn_as_build build = {0};
        build.flags = next();
        build.destination_size = wide();
        build.scratch_size = wide();
        build.source = wide();
        uint64_t sizes[3] = {11, 22, 33};
        CALL(DeviceCalculateAccelerationStructureMemoryRequirements, d, &build,
            mask & 1 ? &sizes[0] : NULL, mask & 2 ? &sizes[1] : NULL, mask & 4 ? &sizes[2] : NULL);
        record(sizes, sizeof(sizes));
    }
}

static void callback(NVNdebugCallbackSource s, NVNdebugCallbackType t, int id,
                     NVNdebugCallbackSeverity severity, const unsigned char *msg, void *user) {
    (void)s; (void)t; (void)id; (void)severity; (void)msg; (void)user;
    abort(); // Installing a callback must never invoke it.
}

static void clears(NVNdevice *d) {
    NVNformat fmt = (NVNformat)(next() & 127);
    float color[4] = {1.0f, -1.0f, 0.25f, 0.0f};
    int signed_color[4] = {(int)next(), INT_MIN, INT_MAX, -1};
    uint32_t unsigned_color[4] = {next(), UINT_MAX, 1, 0};
    GET(DeviceRegisterFastClearColor, d, color, fmt);
    GET(DeviceRegisterFastClearColorIndex, d, color, fmt);
    GET(DeviceRegisterFastClearColori, d, signed_color, fmt);
    GET(DeviceRegisterFastClearColoriIndex, d, signed_color, fmt);
    GET(DeviceRegisterFastClearColorui, d, unsigned_color, fmt);
    GET(DeviceRegisterFastClearColoruiIndex, d, unsigned_color, fmt);
    GET(DeviceRegisterFastClearDepth, d, (float)next());
    GET(DeviceRegisterFastClearDepthIndex, d, (float)next());
    GET(DeviceRegisterFastClearStencil, d, (int)next());
    GET(DeviceRegisterFastClearStencilIndex, d, (int)next(), fmt);
}

static void exercise(unsigned round) {
    static const int majors[] = {-1, 0, 6, 10, 11, 18, 20, 21};
    static const char *versions[] = {NULL, NULL, NULL, NULL, "56.17", " 61.trailing", "-3.8", "?"};
    const char *version = versions[(scenario / 7) % 8];
    if (version) assert(!setenv("DM_NVN_API", version, 1));
    else assert(!unsetenv("DM_NVN_API"));
    seed = 0x209997u ^ (round * 21345679u);
    traces[side].used = 0;
    memset(&objects, (int)(next() >> 16), sizeof(objects));
    major = majors[(round / 2) % 8];
    minor = round & 16 ? (int)(round + 12) : -1;
    ounce = round & 1;
    override_item = !!(round & 32);
    g_log = !!(round & 64);
    profile.nvn_api_major = (round % 5 == 0) ? 81 : 0;
    profile.nvn_api_minor = (int)round + 1;
    shader = round % 8;
    now = wide();
    nvn_timestamp_ns = !ounce;
    NVNdevice *d = &objects.device;
    NVNdeviceBuilder *b = &objects.builder;
    GET(DeviceGetProcAddress, NULL, "known");
    GET(DeviceGetProcAddress, NULL, "missing");
    MUTATE(DeviceBuilderSetDefaults, b);
    GET(DeviceBuilderGetFlags, b);
    MUTATE(DeviceBuilderSetFlags, b, (int)next());
    GET(DeviceBuilderGetFlags, b);
    GET(DeviceInitialize, d, b);
    SAVE(nvn_timestamp_ns);
    record(&objects, sizeof(objects));
    GET(DeviceGetFlags, d);
    GET(DeviceGetWindowOriginMode, d);
    GET(DeviceGetDepthMode, d);
    MUTATE(DeviceSetWindowOriginMode, d, (NVNwindowOriginMode)(round & 1));
    MUTATE(DeviceSetDepthMode, d, (NVNdepthMode)((round >> 1) & 1));
    GET(DeviceGetWindowOriginMode, d);
    GET(DeviceGetDepthMode, d);
    MUTATE(DeviceInstallDebugCallback, d, callback, arrays, (next() & ~255u) | (round & 255u));
    MUTATE(DeviceInstallDebugCallback, d, callback, &arrays[1], 0xabc00100u);
    GET(DeviceGenerateDebugDomainId, d, "domain");
    GET(DeviceGenerateDebugDomainId, d, NULL);
    MUTATE(DeviceSetDebugLabel, d, "label");
    MUTATE(DeviceFinalizeCommandHandle, d, wide());
    MUTATE(DeviceSetIntermediateShaderCache, d, (int)next());
    properties(d);
    handles(d);
    clears(d);
    program(round);
    MUTATE(DeviceFinalize, d);
}

// In addition to comparing the original naturally aligned objects, verify
// the Rust bindings on a word-aligned device and byte-aligned program.
static void alignment(void) {
    _Alignas(8) unsigned char storage[sizeof(NVNdevice) + 8];
    _Alignas(8) unsigned char bytes[50];
    NVNdevice *device = (void *)(storage + 4);
    void *builder = bytes + 1;
    memset(storage, 0xa5, sizeof storage);
    memset(bytes, 0x5a, sizeof bytes);
    side = 1;
    traces[side].used = 0;
    assert(h_nvnDeviceInitialize(device, &objects.builder));
    h_nvnDeviceSetWindowOriginMode(device, 1);
    assert(h_nvnDeviceGetWindowOriginMode(device) == 1);
    h_nvnDeviceInstallDebugCallback(device, callback, arrays, 1);
    h_nvnProgramBuilderSetDevice(builder, device);
    h_nvnProgramBuilderSetDefaults(builder);
    assert(h_nvnProgramBuilderGetDevice(builder) == device);
    assert(h_nvnProgramBuilderGetMaxTraceRecursionDepth(builder) == 2);
    h_nvnDeviceFinalize(device);
    assert(bytes[0] == 0x5a && bytes[49] == 0x5a && storage[3] == 0xa5 && storage[36] == 0xa5);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    scenario = (unsigned)atoi(argv[1]);
    for (unsigned phase = 0; phase < 2; ++phase) {
        unsigned round = scenario * 2 + ((phase + scenario / 3) & 1);
        for (side = 0; side < 2; ++side) exercise(round);
        assert(traces[0].used == traces[1].used);
        for (size_t i = 0; i < traces[0].used; ++i) {
            if (traces[0].bytes[i] != traces[1].bytes[i]) {
                fprintf(stderr, "NVN device case %u differs at byte %zu (%02x vs %02x)\n",
                        round, i, traces[0].bytes[i], traces[1].bytes[i]);
                return 1;
            }
        }
    }
    alignment();
    return 0;
}
