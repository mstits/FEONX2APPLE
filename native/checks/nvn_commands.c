// SPDX-License-Identifier: MIT
// Differential tests for the NVN command recording ABI on Apple silicon.
#include <assert.h>
#include <limits.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include "nvn_protos.h"
#include "nvn_obj.h"

typedef struct {
    cmd_t cmd;
    uint64_t leading;
    uint8_t bytes[4096];
    uint64_t trailing;
    char messages[2048];
    size_t length;
} stream;

static stream *logging;
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    if (logging) {
        size_t left = sizeof(logging->messages) - logging->length;
        int n = vsnprintf(logging->messages + logging->length, left, fmt, ap);
        assert(n > 0 && (size_t)n < left);
        logging->length += (size_t)n + 1;
    } else {
        vprintf(fmt, ap);
        putchar('\n');
        fflush(stdout);
    }
    va_end(ap);
}

static uint8_t *cmd_alloc(cmd_t *c, uint32_t size) {
    assert(size >= 8 && !(size % 8));
    assert((size_t)(c->end - c->cur) >= size);
    uint8_t *dst = c->cur;
    c->cur += size;
    c->used += size;
    return dst;
}
static void put_hdr(uint8_t *p, uint32_t op, uint32_t size) {
    op_hdr record = {op, size};
    memcpy(p, &record, sizeof(record));
}

// Use the pinned signatures for both implementations, including the NVN2
// extensions without a typedef in the SDK.
#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define die(...) do { LOG("FATAL " __VA_ARGS__); abort(); } while (0)
#define NVN_NOPROTO(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static __attribute__((noinline)) ret ref_##name(__VA_ARGS__)
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static const NVNT_##name check_##name __attribute__((unused)) = h_##name; \
    static __attribute__((noinline)) ret ref_##name(__VA_ARGS__)
#include "reference.inc"

uint8_t *feo_nvn_commands_alloc(NVNcommandBuffer *c, uint32_t op, uint32_t size) {
    uint8_t *p = cmd_alloc(CB(c), size);
    put_hdr(p, op, size);
    return p + 8;
}
int feo_nvn_commands_origin(NVNcommandBuffer *c) { return ((dev_t_ *)CB(c)->dev)->origin; }
int feo_nvn_commands_compact(void) { return g_rec_compact; }

static uint32_t seed = 0x4219451;
static uint32_t random32(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static uint64_t random64(void) {
    uint64_t high = random32();
    return high << 32 | random32();
}
static float as_float(uint32_t bits) {
    float f;
    memcpy(&f, &bits, sizeof f);
    return f;
}
static void init(stream *s, dev_t_ *dev, int sentinel) {
    memset(s, 0, sizeof *s);
    s->cmd.dev = (NVNdevice *)dev;
    s->cmd.cur = s->bytes;
    s->cmd.end = s->bytes + sizeof s->bytes;
    s->leading = s->trailing = UINT64_C(0xBADBEEF123456789);
    memset(s->bytes, sentinel, sizeof(s->bytes));
}

static void compare(const stream *a, const stream *b, unsigned round, const char *name) {
    if (a->cmd.used != b->cmd.used || a->leading != b->leading || a->trailing != b->trailing ||
        memcmp(a->bytes, b->bytes, sizeof a->bytes) ||
        a->length != b->length || memcmp(a->messages, b->messages, sizeof a->messages)) {
        fprintf(stderr, "%s mismatch in round %u (compact %d, bytes %llu / %llu)\n",
                name, round, g_rec_compact, a->cmd.used, b->cmd.used);
        for (size_t i = 0; i < sizeof a->bytes; ++i) {
            if (a->bytes[i] == b->bytes[i]) continue;
            fprintf(stderr, "byte %zu is %02x / %02x\n", i, a->bytes[i], b->bytes[i]);
            break;
        }
        exit(1);
    }
}

// Route both implementations through the same call instruction. This also
// compares the recorded caller address, which the thunk forwards in LR.
__attribute__((noinline)) void direct(NVNT_nvnCommandBufferDispatchCompute fn,
                                     NVNcommandBuffer *c, int x, int y, int z) {
    fn(c, x, y, z);
    __asm__ volatile("" ::: "memory");
}
__attribute__((noinline)) void indirect(NVNT_nvnCommandBufferDispatchComputeIndirect fn,
                                       NVNcommandBuffer *c, uint64_t address) {
    fn(c, address);
    __asm__ volatile("" ::: "memory");
}

#define CALL(name, ...) do { \
    logging = &ref; ref_nvnCommandBuffer##name(a, ##__VA_ARGS__); \
    logging = &port; h_nvnCommandBuffer##name(b, ##__VA_ARGS__); \
    compare(&ref, &port, round, #name); \
} while (0)

static void test_stream(unsigned round) {
    dev_t_ dev = {0};
    dev.origin = (round >> 1) & 1;
    stream ref, port;
    int fill = (int)(random32() >> 24) | 1;
    init(&ref, &dev, fill);
    init(&port, &dev, fill);
    NVNcommandBuffer *a = (NVNcommandBuffer *)&ref.cmd, *b = (NVNcommandBuffer *)&port.cmd;
    static const int edge[] = {
        0, 1, -1, -2, INT_MIN, INT_MAX, 65535, 65536, (1 << 20) - 1, 1 << 20,
        (1 << 22) - 1, 1 << 22, (1 << 24) - 1, 1 << 24, 0x100, 0xff
    };
    int mask = (round & 16) ? (int)random32() : edge[round % 16];
    uint32_t enable = (random32() & ~255u) | (round % 3 ? (round & 255) : 0);
    uint64_t addr = (round % 13) ? random64() : UINT64_MAX - round % 16;
    int x = (int)random32(), y = (int)random32(), z = (int)random32();
    float f = as_float(random32()), g = as_float(random32()), j = as_float(random32());
    uint32_t rgba[] = {random32(), 0x7fffffff, 0xffffffff, (uint32_t)mask};
    int signed_rgba[] = {x, y, INT_MIN, INT_MAX};
    float vertices[64];
    NVNviewportSwizzle swizzles[64];
    for (int i = 0; i < 64; ++i) {
        vertices[i] = as_float(random32());
        swizzles[i] = (NVNviewportSwizzle)(random32() >> 25);
    }

    CALL(ClearColor, x, vertices, mask);
    CALL(ClearColori, x, signed_rgba, mask);
    CALL(ClearColorui, x, rgba, mask);
    CALL(ClearDepthStencil, f, enable, x, mask);
    CALL(SetBlendColor, vertices);
    CALL(ClearBuffer, addr, (size_t)y, enable);
    CALL(ReportValue, enable, addr);

    static const int ranges[][2] = {
        {0,16}, {1,15}, {15,1}, {3,6}, {0,0}, {-1,0}, {16,0}, {INT_MAX,0},
        {16,1}, {-1,1}, {0,-1}, {0,17}, {2,15}, {3,INT_MAX}, {INT_MAX,1}, {0,1}
    };
    int first = ranges[round % 16][0], n = ranges[round % 16][1];
    CALL(SetViewports, first, n, vertices);
    CALL(SetViewportSwizzles, first, n, swizzles);
    CALL(SetViewport, x, y, z, mask);
    int rect[] = {x & 65535, y & 65535, z & 65535, mask};
    CALL(SetScissor, rect[0], rect[1], rect[2], rect[3]);
    CALL(SetScissor, 0, 1, 65535, 65535);
    CALL(SetDepthRange, f, g);
    int nth = round % 3;
    CALL(SetScissors, nth, (int)(round % 5), nth ? NULL : rect);
    CALL(SetDepthRanges, nth, (int)(round % 5), nth ? NULL : vertices);

    NVNface face = (NVNface)((round / 4) % 6);
    CALL(SetStencilValueMask, face, mask);
    CALL(SetStencilMask, face, y & 0xfffff);
    CALL(SetStencilRef, face, mask);
    CALL(SetPolygonOffsetClamp, f, g, j);
    CALL(Barrier, mask);
    CALL(SetPrimitiveRestart, enable, mask);
    CALL(SetRenderEnable, enable);
    CALL(SetRenderEnableConditional, (NVNconditionalRenderMode)x, addr);
    CALL(SetPatchSize, mask);
    CALL(SetDepthClamp, enable);
    CALL(SetDepthBounds, enable, g, j);
    CALL(SetRasterizerDiscard, enable);
    CALL(SetAlphaRef, f);
    CALL(SetLineWidth, g);
    NVNtexturePool tex;
    NVNsamplerPool sampler;
    CALL(SetTexturePool, (round & 1) ? &tex : NULL);
    CALL(SetSamplerPool, (round & 1) ? NULL : &sampler);

    NVNbufferRange buffers[4];
    for (int i = 0; i < 4; ++i) buffers[i] = (NVNbufferRange){random64(), random64()};
    CALL(BindTransformFeedbackBuffer, x, addr, (size_t)y);
    CALL(BindTransformFeedbackBuffers, nth, (int)(round % 6) - 1, buffers);
    CALL(BeginTransformFeedback, addr);
    CALL(PauseTransformFeedback, addr);
    CALL(ResumeTransformFeedback, addr);
    CALL(EndTransformFeedback, addr);
    CALL(DrawTransformFeedback, (NVNdrawPrimitive)x, addr);

    direct(ref_nvnCommandBufferDispatchCompute, a, x, y, z);
    direct(h_nvnCommandBufferDispatchCompute, b, x, y, z);
    compare(&ref, &port, round, "DispatchCompute");
    indirect(ref_nvnCommandBufferDispatchComputeIndirect, a, addr);
    indirect(h_nvnCommandBufferDispatchComputeIndirect, b, addr);
    compare(&ref, &port, round, "DispatchComputeIndirect");
    nvn_rt_table t[3];
    for (int i = 0; i < 3; ++i) t[i] = (nvn_rt_table){random64(), random64(), random64()};
    CALL(DispatchRays, addr, t, t + 1, t + 2, x & 1023, y & 1023, z & 1023);
    CALL(DispatchRays, addr, t, t + 1, t + 2, UINT32_MAX, 0, UINT32_MAX);
    CALL(DispatchRays, addr, t, t + 1, t + 2, 1024, 1024, 1024);

    CALL(SetComputeEnable, enable);
    CALL(SetPointSize, f);
    CALL(SetSampleMask, mask);
    CALL(SetConservativeRasterEnable, enable);
    CALL(SetConservativeRasterDilate, round ? f : 0);
    CALL(SetSubpixelPrecisionBias, round ? x : 0, round ? y : 0);
    CALL(SetTiledCacheAction, (NVNtiledCacheAction)mask);
    CALL(SetTiledCacheTileSize, x, y);
    CALL(SetColorReductionEnable, enable);
    CALL(SetColorReductionThresholds, x, signed_rgba);
    CALL(DiscardColor, x);
    CALL(DiscardDepthStencil);
    CALL(ResolveDepthBuffer);
    logging = NULL;
}

static void expected_abort(int sig) {
    _exit(sig == SIGABRT ? 80 : 81);
}

static int fatal_case(const char *kind, int port) {
    assert(signal(SIGABRT, expected_abort) != SIG_ERR);
    nvn_rt_table t = {0};
    if (!strcmp(kind, "indirect")) {
        NVNT_nvnCommandBufferDispatchRaysIndirect fn =
            port ? h_nvnCommandBufferDispatchRaysIndirect : ref_nvnCommandBufferDispatchRaysIndirect;
        fn(NULL, 0, &t, &t, &t, 0);
    } else {
        NVNT_nvnCommandBufferDispatchRays fn =
            port ? h_nvnCommandBufferDispatchRays : ref_nvnCommandBufferDispatchRays;
        uint32_t w = 1, h = 1, d = 1;
        if (!strcmp(kind, "dimensions")) w = UINT32_MAX;
        if (!strcmp(kind, "product")) w = h = d = 1 << 30;
        if (!strcmp(kind, "bits")) w = h = d = 1025;
        fn(NULL, 0, strcmp(kind, "miss") ? &t : NULL, strcmp(kind, "hit") ? &t : NULL,
           strcmp(kind, "callable") ? &t : NULL, w, h, d);
    }
    return 1;
}

int main(int argc, char **argv) {
    if (argc == 3) return fatal_case(argv[1], !strcmp(argv[2], "port"));
    for (g_rec_compact = 0; g_rec_compact <= 1; ++g_rec_compact)
        for (unsigned round = 0; round < 256; ++round)
            test_stream(round);
}
