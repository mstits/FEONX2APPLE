// SPDX-License-Identifier: MIT
// Compare guest-side parameters, all output combinations, command pages,
// caller diagnostics and replay lifetime callbacks against hle_nvn.c.
#include <assert.h>
#include <limits.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include "nvn_obj.h"

_Static_assert(OP_DLSS == 54 && OP_AS_BUILD == 60 && OP_AS_COPY == 61 && OP_BIND_AS == 62, "opcodes");
_Static_assert(OP_CLEAR_BUF == 39 && sizeof(tex_t) == 128 && sizeof(p_dlss) == 152, "payload ABI");
static NVNcommandBuffer command;
static unsigned trial;
static int fatal;
static uint64_t serial = 0x100000000ull;
typedef struct {
    uint64_t serial, forgotten, calls;
    uint64_t caller[DLSS_TEXTURES];
    uint32_t used, stale;
    uint8_t data[2048];
    char messages[2048];
    size_t length;
} trace_t;
static trace_t trace, expected;

void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    if (fatal) {
        vprintf(fmt, ap);
        putchar('\n');
        fflush(stdout);
    } else {
        size_t room = sizeof(trace.messages) - trace.length;
        int n = vsnprintf(trace.messages + trace.length, room, fmt, ap);
        assert(n > 0 && (size_t)n < room);
        trace.length += (size_t)n + 1;
    }
    va_end(ap);
}
uint64_t nvn_new_serial(void) { return ++trace.serial; }
void mtl_dlss_forget(uint64_t value) {
    trace.calls++;
    trace.forgotten = value;
}

static void (*allocation_callback)(void);
static uint8_t *cmd_alloc(cmd_t *c, uint32_t size) {
    assert((void *)c == (void *)&command);
    assert(!(size & 7) && size >= 8 && size <= sizeof(trace.data) - trace.used);
    if (allocation_callback) {
        allocation_callback();
        allocation_callback = NULL;
    }
    uint8_t *bytes = trace.data + trace.used;
    trace.used += size;
    return bytes;
}
static void put_hdr(uint8_t *p, uint32_t op, uint32_t size) {
    op_hdr header = {op, size};
    memcpy(p, &header, sizeof(header));
}
uint8_t *feo_nvn_commands_alloc(NVNcommandBuffer *c, uint32_t op, uint32_t size) {
    uint8_t *bytes = cmd_alloc((cmd_t *)c, size);
    put_hdr(bytes, op, size);
    return bytes + 8;
}

// The Rust recording path links the same snapshot helper as the draw
// recorder. Compare caller addresses on the first four stale textures.
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define die(...) do { LOG("FATAL " __VA_ARGS__); abort(); } while (0)
typedef struct { const char *name; uintptr_t base; } module_t;
static unsigned reports;
module_t *module_of(const void *pc) {
    assert(pc && trace.stale < DLSS_TEXTURES);
    trace.caller[trace.stale++] = (uint64_t)pc;
    ++reports;
    return NULL;
}
int feo_nvn_commands_compact(void) { abort(); }
void mtl_tex_gpu_written(const tex_t *t) { (void)t; abort(); }
#include "snap.inc"

#define NVN_NOPROTO(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static __attribute__((noinline)) ret ref_##name(__VA_ARGS__)
#include "reference.inc"

_Static_assert(sizeof(dlss_builder_t) == 24 && sizeof(dlss_net_t) == 32, "network ABI");
_Static_assert(sizeof(dlss_params_t) == 128 && sizeof(dirty_tile_params_t) == 120, "parameter ABI");

static void reset(void) {
    memset(&trace, 0, sizeof(trace));
    memset(trace.data, 0x51 + trial % 100, sizeof(trace.data));
    trace.serial = serial;
}

static void compare(unsigned line) {
    if (memcmp(&expected, &trace, sizeof(trace))) {
        const uint8_t *a = (const uint8_t *)&expected, *b = (const uint8_t *)&trace;
        for (size_t i = 0; i < sizeof(trace); ++i) {
            if (a[i] != b[i]) {
                fprintf(stderr, "round %u line %u byte %zu expected %02x got %02x\n",
                        trial, line, i, a[i], b[i]);
                break;
            }
        }
        exit(1);
    }
    serial = trace.serial;
}

// Reuse one command page so all internal snapshot pointers match exactly.
#define PAIR(left, right) do { \
    reset(); left; memcpy(&expected, &trace, sizeof(trace)); \
    reset(); right; compare(__LINE__); \
} while (0)
#define SET(name, ...) do { \
    PAIR(ref_nvn##name(&ref, ##__VA_ARGS__), h_nvn##name(&host, ##__VA_ARGS__)); \
    assert(!memcmp(&ref, &host, sizeof(ref))); \
} while (0)
#define GET(name) assert(ref_nvn##name(&ref) == h_nvn##name(&host))
#define CMD(name, ...) PAIR(ref_nvnCommandBuffer##name(&command, ##__VA_ARGS__), \
                            h_nvnCommandBuffer##name(&command, ##__VA_ARGS__))
#define OUT(a, bit) ((mask & (1u << (bit))) ? &(a) : NULL)

static uint32_t seed = 0x267daf10;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static uint64_t wide(void) {
    uint64_t high = next();
    return high << 32 | next();
}
static float bits(void) {
    float result;
    uint32_t raw = next();
    memcpy(&result, &raw, sizeof(result));
    return result;
}

static dlss_builder_t builder(void) {
    dlss_builder_t ref, host;
    memset(&ref, 0x61, sizeof(ref));
    memset(&host, 0x72, sizeof(host));
    SET(DlssNetworkBuilderSetDefaults);
    GET(DlssNetworkBuilderGetMaxEvaluationEntries);
    int w = (int)(next() % 8193), h = (int)(next() % 4321);
    if (!(trial % 11)) w = -(int)(trial + 1);
    if (!(trial % 13)) h = 0;
    int method = (int)(trial % 5) - 1, preset = (int)next(), entries = (int)next();
    uint32_t flags = next();
    int ids[] = {1, 3};
    SET(DlssNetworkBuilderSetDevice, NULL);
    SET(DlssNetworkBuilderSetOutputResolution, w, h);
    SET(DlssNetworkBuilderSetMethod, method);
    SET(DlssNetworkBuilderSetPreset, preset);
    SET(DlssNetworkBuilderSetFlags, flags);
    SET(DlssNetworkBuilderSetMaxEvaluationEntries, entries);
    SET(DlssNetworkBuilderSetTextureIDs, &command, ids, 2);
    SET(DlssNetworkBuilderSetStorage, ids, sizeof(ids));
    GET(DlssNetworkBuilderGetMethod);
    GET(DlssNetworkBuilderGetPreset);
    GET(DlssNetworkBuilderGetFlags);
    GET(DlssNetworkBuilderGetMaxEvaluationEntries);
    GET(DlssNetworkBuilderGetStorageSize);

    unsigned mask = trial;
    struct { int width, height, ow, oh, minw, minh, maxw, maxh; float sharp; } x, y;
    memset(&x, 0xce, sizeof(x));
    memcpy(&y, &x, sizeof(x));
    ref_nvnDlssNetworkBuilderGetOutputResolution(&ref, OUT(x.width, 0), OUT(x.height, 1));
    h_nvnDlssNetworkBuilderGetOutputResolution(&host, OUT(y.width, 0), OUT(y.height, 1));
#define SETTINGS(o) OUT(o.ow, 0), OUT(o.oh, 1), OUT(o.minw, 2), OUT(o.minh, 3), \
                    OUT(o.maxw, 4), OUT(o.maxh, 5), OUT(o.sharp, 6)
    assert(ref_nvnDlssNetworkBuilderGetOptimalSettings(&ref, SETTINGS(x)) ==
           h_nvnDlssNetworkBuilderGetOptimalSettings(&host, SETTINGS(y)));
#undef SETTINGS
    assert(!memcmp(&x, &y, sizeof(x)));
    return host;
}

static dlss_params_t parameters(void) {
    dlss_params_t ref, host;
    memset(&ref, 0x44, sizeof(ref));
    memset(&host, 0x99, sizeof(host));
    SET(DlssParametersSetDefaults);
    static tex_t textures[DLSS_TEXTURES];
    const NVNtexture *tex[DLSS_TEXTURES];
    NVNtextureView view = {0};
    for (unsigned k = 0; k < DLSS_TEXTURES; ++k) {
        memset(&textures[k], (int)(next() >> 8), sizeof(tex_t));
        textures[k].magic = (trial + k) % 9 ? MAGIC('T','E','X',0) : 0;
        tex[k] = trial & (1u << k) ? (const NVNtexture *)&textures[k] : NULL;
    }
    SET(DlssParametersSetInputColor, tex[0], NULL);
    SET(DlssParametersSetDepth, tex[1], (trial & 4) ? &view : NULL);
    SET(DlssParametersSetMotionVectors, tex[2], NULL);
    SET(DlssParametersSetOutputColor, tex[3], NULL);
    SET(DlssParametersSetBiasCurrentColorMask, tex[4], NULL);
    SET(DlssParametersSetExposureTexture, tex[5], (trial & 8) ? &view : NULL);
    int x = (int)next(), y = (int)next();
    SET(DlssParametersSetInputSubrectangleSize, x, y);
    SET(DlssParametersSetInputColorSubrectangleBase, x, 1);
    SET(DlssParametersSetDepthSubrectangleBase, y, 2);
    SET(DlssParametersSetMotionVectorSubrectangleBase, x, 3);
    SET(DlssParametersSetOutputSubrectangleBase, y, 4);
    SET(DlssParametersSetBiasCurrentColorSubrectangleBase, x, 5);
    float a = bits(), b = bits(), c = bits(), d = bits(), e = bits();
    SET(DlssParametersSetMotionVectorScale, a, b);
    SET(DlssParametersSetJitterOffset, c, d);
    SET(DlssParametersSetPreExposure, e);
    uint32_t reset_value = (next() & ~255u) | (trial & 255u);
    SET(DlssParametersSetHistoryReset, reset_value);
    SET(DlssParametersSetEvaluationIndex, x);
    return host;
}

// An allocation can yield to a guest callback. Both paths must read the
// network and parameter state after it returns, including the active size.
static dlss_net_t *active;
static dlss_params_t *inputs;
static void resize_on_alloc(void) {
    active->b.w = 2711;
    active->b.h = 1617;
    inputs->ih = 828;
    inputs->base[DLSS_COLOR][0] = 37;
    inputs->tex[DLSS_DEPTH] = NULL;
}
typedef void (*evaluate_fn)(NVNcommandBuffer *, const dlss_net_t *, const dlss_params_t *);
// The indirect call must have the same return address in both trials.
__attribute__((noinline,optnone))
static void invoke(evaluate_fn fn, dlss_net_t *net, dlss_params_t *params) {
    active = net;
    inputs = params;
    if (trial & 64) allocation_callback = resize_on_alloc;
    fn(&command, net, params);
    assert(!allocation_callback);
}

static void network(void) {
    dlss_builder_t b = builder();
    dlss_params_t params = parameters(), other = params;
    dlss_net_t ref = {0}, host = {0};
    int w = trial % 5 ? (int)(next() % 5000) : -1;
    int h = trial % 7 ? (int)(next() % 3000) : 0;
    for (int i = 0; i < 2; ++i) {
        uint64_t prior = serial;
        PAIR(assert(ref_nvnDlssNetworkInitialize(&ref, &b)), assert(h_nvnDlssNetworkInitialize(&host, &b)));
        assert(!memcmp(&ref, &host, sizeof(ref)) && serial == prior + 1 && serial == ref.serial);
        PAIR(assert(ref_nvnDlssNetworkResize(&ref, w, h)), assert(h_nvnDlssNetworkResize(&host, w, h)));
        assert(!memcmp(&ref, &host, sizeof(ref)));
        PAIR(invoke(ref_nvnCommandBufferEvaluateDlss, &ref, &params),
             invoke(h_nvnCommandBufferEvaluateDlss, &host, &other));
        assert(trace.used == 8 + sizeof(p_dlss) + DLSS_TEXTURES * sizeof(tex_t));
        assert(!memcmp(&params, &other, sizeof(params)) && !memcmp(&ref, &host, sizeof(ref)));
        SET(DlssNetworkFinalize);
        assert(trace.calls == 1 && trace.forgotten == serial);
        SET(DlssNetworkFinalize);
        assert(!trace.calls);
    }
    PAIR(ref_nvnDlssNetworkFinalize(NULL), h_nvnDlssNetworkFinalize(NULL));
    PAIR(assert(ref_nvnDlssNetworkResize(NULL, w, h)), assert(h_nvnDlssNetworkResize(NULL, w, h)));
}

typedef struct {
    const NVNtexture *texture;
    uint64_t handle;
    NVNcopyRegion region;
    uint32_t flags, clear, w, h;
    uint64_t address;
    uint32_t row, slice;
    uint64_t stats;
    uint32_t depth, stencil;
    uint8_t expand[4];
    uint64_t table;
    uint32_t size, count;
    uint64_t extra;
} outputs_t;

static void dirty(void) {
    dirty_tile_params_t ref, host;
    memset(&ref, 0x25, sizeof(ref));
    memset(&host, 0x52, sizeof(host));
    SET(DirtyTileMapParametersSetDefaults);
    CMD(ComputeDirtyTileMapEx, NULL);
    PAIR(ref_nvnCommandBufferComputeDirtyTileMapEx(NULL, &ref),
         h_nvnCommandBufferComputeDirtyTileMapEx(NULL, &host));
    static const int bounds[] = {-1, 0, 1, 15, 16, 17, 127, 128, 129, 1973, INT_MAX, INT_MIN};
    static const uint32_t tiles[] = {0, 1, 16, 8, 7, 29, 32768, UINT32_MAX};
    static const int depths[] = {-1, 0, 1, 2, 7, INT_MAX};
    NVNcopyRegion region = {
        (int)next(), (int)next(), (int)next(),
        bounds[trial % 12], bounds[(next() >> 8) % 12], depths[(trial / 8) % 6]
    };
    uint32_t tw = tiles[(next() >> 8) % 8], th = tiles[(next() >> 8) % 8];
    NVNtexture texture = {0};
    uint64_t handle = wide();
    uint32_t flags = (next() & ~1u) | (trial & 1), clear = next();
    uint32_t row = trial & 2 ? next() : 0, slice = trial & 4 ? next() : 0;
    uint64_t dst = trial & 8 ? wide() : 0;
    uint64_t stats = trial & 16 ? (trial % 13 ? wide() : UINT64_MAX - 1) : 0;
    uint64_t address = wide(), extra = wide();
    uint32_t size = next(), count = next(), depth = next(), stencil = next();
    SET(DirtyTileMapParametersSetTexture, &texture, handle, &region);
    SET(DirtyTileMapParametersSetTexture, NULL, ~handle, NULL);
    SET(DirtyTileMapParametersSetInputs, flags, clear, tw, th);
    SET(DirtyTileMapParametersSetOutputs, dst, row, slice, stats);
    SET(DirtyTileMapParametersSetDepthStencilMask, depth, stencil);
    SET(DirtyTileMapParametersSetExpandFootprint, (uint8_t)depth, (uint8_t)stencil, (uint8_t)size, (uint8_t)count);
    SET(DirtyTileMapParametersSetConstantColorTable, address, size, count, extra);
    unsigned mask = trial;
    outputs_t x, y;
    memset(&x, 0x58, sizeof(x));
    memcpy(&y, &x, sizeof(x));
#define READ(prefix, p, o) do { \
    prefix##GetTexture(p, OUT(o.texture,0), OUT(o.handle,1), OUT(o.region,2)); \
    prefix##GetInputs(p, OUT(o.flags,0), OUT(o.clear,1), OUT(o.w,2), OUT(o.h,3)); \
    prefix##GetOutputs(p, OUT(o.address,0), OUT(o.row,1), OUT(o.slice,2), OUT(o.stats,3)); \
    prefix##GetDepthStencilMask(p, OUT(o.depth,0), OUT(o.stencil,1)); \
    prefix##GetExpandFootprint(p, OUT(o.expand[0],0), OUT(o.expand[1],1), OUT(o.expand[2],2), OUT(o.expand[3],3)); \
    prefix##GetConstantColorTable(p, OUT(o.table,0), OUT(o.size,1), OUT(o.count,2), OUT(o.extra,3)); \
} while (0)
    READ(ref_nvnDirtyTileMapParameters, &ref, x);
    READ(h_nvnDirtyTileMapParameters, &host, y);
#undef READ
    assert(!memcmp(&x, &y, sizeof(x)));
    PAIR(ref_nvnCommandBufferComputeDirtyTileMapEx(&command, &ref),
         h_nvnCommandBufferComputeDirtyTileMapEx(&command, &host));
    CMD(ComputeDirtyTileMap, &texture, handle, &region, clear, dst, row, slice);
    CMD(ComputeDirtyTileMap, NULL, handle, NULL, clear, dst, row, slice);
}

static void acceleration(void) {
    nvn_as_build build = {0};
    nvn_as_post post = {0};
    uint64_t a = wide(), b = wide();
    int stage = (int)next(), slot = (int)next();
    CMD(BuildAccelerationStructures, a, &build, b, &post);
    CMD(BuildAccelerationStructures, 0, NULL, 0, NULL);
    CMD(CopyAccelerationStructure, a, b);
    CMD(CompactAccelerationStructure, a, b);
    CMD(RelocateAccelerationStructure, b);
    CMD(BindAccelerationStructure, stage, slot, a);
    uint64_t addresses[32];
    for (unsigned k = 0; k < 32; ++k) addresses[k] = wide();
    int first = (int)(trial % 33);
    int count = trial & 1 ? 32 - first : (int)(next() % (33 - first));
    CMD(BindAccelerationStructures, (int)(trial % 9), first, count, count ? addresses : NULL);
    assert(trace.used == (8 + sizeof(p_bind_as)) * (unsigned)count);
    CMD(SetZCullZF32CompressionEnable, (uint32_t)a);
}

static void expected_abort(int sig) {
    _exit(sig == SIGABRT ? 80 : 81);
}

static int invalid(unsigned index, int port) {
    static const int cases[][3] = {
        {-1, 0, 0}, {9, 0, 0}, {0, INT_MIN, 1}, {0, 33, 0},
        {2, 0, -1}, {8, 31, 2}, {8, 0, 1},
    };
    assert(index < sizeof(cases)/sizeof(cases[0]));
    assert(signal(SIGABRT, expected_abort) != SIG_ERR);
    fatal = 1;
    uint64_t addresses[2] = {0};
    const int *args = cases[index];
    (port ? h_nvnCommandBufferBindAccelerationStructures : ref_nvnCommandBufferBindAccelerationStructures)(
        &command, args[0], args[1], args[2], index == 6 ? NULL : addresses);
    return 1;
}

int main(int argc, char **argv) {
    if (argc == 3) return invalid((unsigned)atoi(argv[1]), !strcmp(argv[2], "port"));
    for (trial = 0; trial < 512; ++trial) {
        network();
        dirty();
        acceleration();
    }
    assert(reports == 8); // Four diagnostic call sites from each implementation.
}
