// SPDX-License-Identifier: MIT
// Synthetic NVN recorder. Both sides see the same guest pointers and use
// distinct guarded command memory filled with the same nonzero sentinel.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include "nvn_protos.h"
#include "nvn_obj.h"

typedef struct {
    cmd_t command;
    uint64_t before;
    uint8_t bytes[32768];
    uint64_t after;
    const prog_t *source;
    uint64_t at_publish;
    unsigned publishes;
    int changing;
    NVNbufferRange ranges[16];
    size_t logged;
    char messages[4096];
} stream;
static stream reference, port, *active;
static prog_t immutable;

void dm_log(const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    size_t left = sizeof(active->messages) - active->logged;
    int len = vsnprintf(active->messages + active->logged, left, format, ap);
    va_end(ap);
    assert(len > 0 && (size_t)len < left);
    active->logged += (size_t)len + 1;
}

const prog_t *own_prog_record(const prog_t *program) {
    active->publishes++;
    active->source = program;
    active->at_publish = active->command.used;
    return &immutable;
}

static uint8_t *cmd_alloc(cmd_t *c, uint32_t size) {
    assert(c == &active->command && size >= 8 && !(size & 7));
    assert((size_t)(c->end - c->cur) >= size);
    // Model a command memory callback that edits the caller's range
    // array during allocation. Distinguish scalar inputs already copied
    // into a call argument from arrays read after allocation.
    if (active->changing) {
        for (unsigned i = 0; i < 16; ++i) {
            active->ranges[i].address ^= UINT64_C(0x1500);
            active->ranges[i].size ^= 1;
        }
    }
    uint8_t *p = c->cur;
    c->cur += size;
    c->used += size;
    return p;
}
static void put_hdr(uint8_t *p, uint32_t op, uint32_t size) {
    op_hdr header = {op, size};
    memcpy(p, &header, sizeof(header));
}

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define NVN_NOPROTO(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static __attribute__((noinline)) ret ref_##name(__VA_ARGS__)
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), "prototype"); \
    static __attribute__((noinline)) ret ref_##name(__VA_ARGS__)
#include "reference.inc"

uint8_t *feo_nvn_commands_alloc(NVNcommandBuffer *c, uint32_t op, uint32_t size) {
    uint8_t *p = cmd_alloc(CB(c), size);
    put_hdr(p, op, size);
    return p + 8;
}
int feo_nvn_commands_compact(void) { return g_rec_compact; }

static void init(stream *s, int sentinel) {
    memset(s, 0, sizeof(*s));
    s->before = s->after = UINT64_C(0xdb27cd215c436e27);
    memset(s->bytes, sentinel, sizeof(s->bytes));
    s->command.cur = s->bytes;
    s->command.end = s->bytes + sizeof(s->bytes);
}

static void compare(unsigned round, const char *name) {
    const stream *a = &reference, *b = &port;
    if (a->command.used != b->command.used || a->before != b->before || a->after != b->after ||
        a->publishes != b->publishes || a->source != b->source || a->at_publish != b->at_publish ||
        a->logged != b->logged || memcmp(a->messages, b->messages, sizeof(a->messages)) ||
        memcmp(a->bytes, b->bytes, sizeof(a->bytes))) {
        fprintf(stderr, "%s round %u compact %d, bytes %llu vs %llu, logs %zu vs %zu, publish %llu vs %llu\n",
                name, round, g_rec_compact, a->command.used, b->command.used, a->logged, b->logged,
                a->at_publish, b->at_publish);
        for (size_t i = 0; i < sizeof(a->bytes); ++i) {
            if (a->bytes[i] == b->bytes[i]) continue;
            fprintf(stderr, "byte %zu is %02x vs %02x\n", i, a->bytes[i], b->bytes[i]);
            break;
        }
        exit(1);
    }
}

#define CALL(name, ...) do { \
    active = &reference; \
    ref_nvnCommandBuffer##name((NVNcommandBuffer *)&active->command, __VA_ARGS__); \
    active = &port; \
    h_nvnCommandBuffer##name((NVNcommandBuffer *)&active->command, __VA_ARGS__); \
    compare(round, #name); \
} while (0)

static uint32_t seed;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static uint64_t wide(void) {
    uint64_t high = next();
    return high << 32 | next();
}

static void states(unsigned round, int mode) {
    static const uint32_t values[] = {0, (1u << 21) - 1, 1u << 21, UINT32_MAX};
    uint32_t words[32];
    for (size_t i = 0; i < 32; ++i) words[i] = next();
    words[0] = round & 4 ? values[round % 4] : words[0];
    static prog_t program;
    const NVNprogram *src = round & 8 ? (const NVNprogram *)&program : NULL;
    CALL(BindProgram, src, mode);
    CALL(BindBlendState, (const NVNblendState *)words);
    CALL(BindColorState, (const NVNcolorState *)words);
    CALL(BindChannelMaskState, (const NVNchannelMaskState *)words);
    CALL(BindMultisampleState, (const NVNmultisampleState *)words);
    CALL(BindPolygonState, (const NVNpolygonState *)words);
    CALL(BindDepthStencilState, (const NVNdepthStencilState *)words);
    int attributes = (int)(round % 35) - 1, streams = (int)(round % 19) - 1;
    CALL(BindVertexAttribState, attributes, (const NVNvertexAttribState *)words);
    CALL(BindVertexStreamState, streams, (const NVNvertexStreamState *)words);
}

static void buffers(unsigned round, NVNshaderStage stage) {
    static const int pairs[][2] = {
        {0,16}, {1,15}, {15,1}, {0,1}, {7,2}, {14,8}, {0,0}, {INT_MAX,0},
        {-1,0}, {-1,1}, {INT_MIN,INT_MIN}, {0,INT_MAX}, {INT_MAX,1}, {0,-1}, {16,1}, {17,7}
    };
    const int *range = pairs[round % 16];
    NVNbufferRange r[16];
    for (int i = 0; i < 16; ++i) {
        r[i].address = wide() & UINT64_C(0xffffffffff00);
        r[i].size = next() & ((1u << 18) - 1);
    }
    // Exercise the exact address and size cutoffs, including one unencodable
    // range among otherwise packable uniforms.
    switch ((round / 16) % 10) {
        case 0: r[0].size = 0; r[0].address = 0; break;
        case 1: r[0].size = (1u << 18) - 1; break;
        case 2: r[0].size = 1u << 18; break;
        case 3: r[0].size = UINT32_MAX; break;
        case 4: r[0].size = UINT64_C(1) << 32; break;
        case 5: r[0].address |= 1; break;
        case 6: r[0].address = UINT64_C(1) << 48; break;
        case 7: r[1].size = UINT64_MAX; break;
        case 8: r[2].address = UINT64_MAX; break;
        case 9: r[7].size = wide(); break;
    }
    int first = range[0], n = range[1];
    CALL(BindVertexBuffers, first, n, r);
    CALL(BindVertexBuffer, first, r[0].address, r[0].size);
    CALL(BindUniformBuffer, stage, first, r[0].address, r[0].size);
    CALL(BindUniformBuffers, stage, first, n, r);
    CALL(BindStorageBuffer, stage, first, r[0].address, r[0].size);
    CALL(BindStorageBuffers, stage, first, n, r);
    // Always exercise the valid fast paths as well as the selected bounds.
    CALL(BindUniformBuffers, NVN_SHADER_STAGE_VERTEX, 0, 16, r);
    CALL(BindStorageBuffers, NVN_SHADER_STAGE_VERTEX, 0, 16, r);
    CALL(BindVertexBuffers, 0, 16, r);
}

static void callbacks(unsigned round) {
    for (unsigned i = 0; i < 16; ++i) {
        NVNbufferRange value = {0x10000 + 256 * i, round * 17 + i};
        if ((round & 1) && i == 5) value.size = UINT64_MAX;
        if (round & 2) value.address |= 1;
        reference.ranges[i] = port.ranges[i] = value;
    }
    reference.changing = port.changing = 1;
    CALL(BindVertexBuffers, 0, 1, active->ranges);
    CALL(BindVertexBuffers, 0, 16, active->ranges);
    CALL(BindStorageBuffers, NVN_SHADER_STAGE_VERTEX, 0, 16, active->ranges);
    CALL(BindUniformBuffers, NVN_SHADER_STAGE_VERTEX, 0, 16, active->ranges);
    reference.changing = port.changing = 0;
}

static void handles(unsigned round, NVNshaderStage stage) {
    static const int firsts[] = {-129, -128, -1, 0, 1, 31, 32, 127, 128, 255, 256, INT_MAX - 128};
    static const int counts[] = {-1, 0, 1, 2, 31, 32, 33, 49, 64, 127, 128, 255, 256, INT_MAX};
    int first = firsts[round % 12], n = counts[(round / 12) % 14];
    uint64_t h[256];
    for (size_t i = 0; i < 256; ++i) h[i] = wide() | UINT64_C(0x100000000);
    const uint64_t *array = round % 17 ? h : NULL;
    NVNseparateSamplerHandle sampler = {h[0]};
    NVNseparateTextureHandle texture = {h[1]};
    CALL(BindSeparateTexture, stage, first, texture);
    CALL(BindSeparateTextures, stage, first, n, (const NVNseparateTextureHandle *)array);
    CALL(BindSeparateSampler, stage, first, sampler);
    CALL(BindSeparateSamplers, stage, first, n, (const NVNseparateSamplerHandle *)array);
    CALL(BindImage, stage, first, h[2]);
    CALL(BindImages, stage, first, n, array);
    CALL(BindTexture, stage, first, h[3]);
    CALL(BindTextures, stage, first, n, array);
    CALL(BindTexturesDeferred, stage, first, n, array);
    CALL(BindTextures, (NVNshaderStage)8, 0, n, h);
    CALL(BindTexturesDeferred, (NVNshaderStage)6, 0, n, h);
    CALL(BindImages, (NVNshaderStage)7, 0, n, h);
}

static void constants(unsigned round, int mode) {
    uint8_t data[256];
    for (size_t i = 0; i < sizeof(data); ++i) data[i] = (uint8_t)(next() >> 24);
    static const uint64_t edges[][2] = {
        {0, 0}, {0, 256}, {1, 255}, {255, 1}, {256, 0}, {256, 1},
        {257, 0}, {UINT64_MAX, 1}, {1, UINT64_MAX}, {128, 129}
    };
    uint64_t block = round % 11, off = edges[round % 10][0], n = edges[round % 10][1];
    const void *src = round % 13 ? data : NULL;
    CALL(PushGraphicsConstants, block, off, n, src);
    CALL(PushComputeConstants, block, off, n, src);
    off = next() % 256;
    n = next() % (257 - off);
    CALL(PushGraphicsConstants, round % 8, off, n, data);
    CALL(PushComputeConstants, round % 8, off, n, data);
    CALL(SetProvokingVertexMode, mode);
    CALL(SetFloatBlendClamp, (uint32_t)mode);
    CALL(SetRecordingMode, mode);
    CALL(SetGeometryProcessingMode, mode);
    CALL(SetComputeWorkloadPriority, mode, (int)round);
    CALL(SetComputeOverlapMode, mode);
    CALL(SetRepresentativeFragmentTest, mode);
}

// Ensure the workload actually visits every record format. A compact
// stream may mix compact and canonical records, including deferred binds.
static unsigned seen[256];
static void scan(void) {
    for (size_t pos = 0; pos < port.command.used;) {
        op_hdr h;
        assert(port.command.used - pos >= sizeof(h));
        memcpy(&h, port.bytes + pos, sizeof(h));
        assert(h.size >= 8 && !(h.size & 7) && h.size <= port.command.used - pos);
        seen[h.op & 255]++;
        pos += h.size;
    }
}

int main(void) {
    for (int packed = 0; packed < 2; ++packed) {
        g_rec_compact = packed;
        seed = 0x63cb7a9;
        for (unsigned round = 0; round < 512; ++round) {
            int sentinel = (int)(next() >> 24) | 1;
            init(&reference, sentinel);
            init(&port, sentinel);
            int mode = round ? (int)next() : 0;
            NVNshaderStage stage = (NVNshaderStage)((int)(next() % 12) - 1);
            states(round, mode);
            buffers(round, stage);
            callbacks(round);
            handles(round, stage);
            constants(round, mode);
            scan();
        }
    }
    static const unsigned formats[] = {
        OP_BIND_PROGRAM, OP_BIND_STATE, OP_BIND_VATTR, OP_BIND_VSTREAM, OP_BIND_VBUF,
        OP_BIND_UBO, OP_BIND_SSBO, OP_BIND_TEX, OP_BIND_SAMP, OP_BIND_IMG, OP_BIND_TEX1,
        OP_BIND_UBO_SMALL, OP_BIND_VBUF1, OP_PUSH_CONST, OPC_HANDLES, OPC_BUFS,
        OPC_VBUFS, OPC_VATTR, OPC_VSTREAM, OPC_UBO, OPC_STATE, OPC_STATE8,
    };
    for (size_t i = 0; i < sizeof(formats) / sizeof(*formats); ++i)
        assert(seen[formats[i]] > 0);
    puts("NVN bindings matched 33 handlers in 512 canonical and 512 compact command streams");
}
