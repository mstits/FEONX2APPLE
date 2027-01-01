// SPDX-License-Identifier: MIT
// Compare complete command records and GPU-write notifications. Reuse the
// same segment for each side so all snapshot pointers must match exactly.
#include <assert.h>
#include <limits.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include "nvn_protos.h"
#include "nvn_obj.h"

_Static_assert(sizeof(tex_t) == 128 && sizeof(view_t) == 16, "texture storage");
_Static_assert(offsetof(tex_t, d.width) == 20 && offsetof(tex_t, d.height) == 24, "texture dimensions");
_Static_assert(offsetof(cmd_t, copy_row) == 72 && offsetof(cmd_t, copy_image) == 80, "copy strides");
_Static_assert(sizeof(p_draw) == 48 && offsetof(p_draw, ind) == 24, "draw layout");
_Static_assert(sizeof(p_draw_idx) == 56 && offsetof(p_draw_idx, ind) == 32, "indexed layout");
_Static_assert(sizeof(p_multi_draw) == 48 && sizeof(p_draw_tex) == 40, "range and rectangle");
_Static_assert(sizeof(p_set_rt) == 240 && offsetof(p_set_rt, depth) == 208, "render targets");
_Static_assert(sizeof(p_clear_tex) == 72 && sizeof(p_copy_t2t) == 104, "clear and texture copy");
_Static_assert(sizeof(p_copy_b2t) == 64 && COPY_STRIDES_OFF == 192, "buffer copy");

typedef struct {
    char name[16];
    const char *dir;
    uint8_t *base;
} module_t;

typedef struct {
    cmd_t cmd;
    uint64_t start;
    uint8_t words[16384];
    uint64_t stop;
    size_t writes;
    const tex_t *written[32];
    tex_t snapshots[32];
    unsigned sites;
    uintptr_t callers[4];
    char messages[4096];
    size_t logged;
    unsigned stride_callbacks;
} stream;
static stream current, expected;
static int change_stride;

module_t *module_of(const void *pc) {
    static module_t mod = {"mock", NULL, (uint8_t *)0x1234};
    assert(current.sites < 4 && pc);
    current.callers[current.sites++] = (uintptr_t)pc;
    return (current.sites & 1) ? &mod : NULL;
}
void dm_log(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    size_t space = sizeof(current.messages) - current.logged;
    int n = vsnprintf(current.messages + current.logged, space, fmt, ap);
    va_end(ap);
    assert(n > 0 && (size_t)n < space);
    current.logged += (size_t)n + 1;
}

void mtl_tex_gpu_written(const tex_t *tex) {
    assert(tex && current.writes < 32);
    current.written[current.writes] = tex;
    memcpy(&current.snapshots[current.writes++], tex, sizeof(*tex));
}
static uint8_t *cmd_alloc(cmd_t *c, uint32_t size) {
    assert(c == &current.cmd && size >= 8 && !(size % 8));
    assert((size_t)(c->end - c->cur) >= size);
    if (change_stride && size == 8 + COPY_STRIDES_OFF + sizeof(p_copy_strides)) {
        c->copy_row ^= 0x33221100;
        c->copy_image ^= 0x55667788;
        ++current.stride_callbacks;
    }
    uint8_t *p = c->cur;
    c->cur += size;
    c->used += size;
    return p;
}
static void put_hdr(uint8_t *p, uint32_t op, uint32_t size) {
    op_hdr h = {op, size};
    memcpy(p, &h, sizeof h);
}

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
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
    return p + sizeof(op_hdr);
}
int feo_nvn_commands_compact(void) { return g_rec_compact; }

static uint32_t seed = 0x762fa91;
static uint32_t next32(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static void fill(void *out, size_t n) {
    uint8_t *bytes = out;
    for (size_t i = 0; i < n; ++i) bytes[i] = next32() >> 24;
}
typedef struct {
    tex_t tex[10];
    view_t views[10];
    NVNcopyRegion regions[2];
    NVNdrawTextureRegion rects[2];
    uint32_t rgba[4];
    float color[4];
    int x, y, z;
    uint64_t buffer, indirect, count;
    ptrdiff_t row, image, stride;
} inputs;

static void generate(inputs *in, unsigned round) {
    fill(in, sizeof *in);
    for (unsigned i = 0; i < 10; ++i) {
        int invalid = round == 0 ? i == 0 : ((i + round) % 5 == 0);
        in->tex[i].magic = invalid ? 0 : MAGIC('T','E','X',0);
    }
    if (round % 11 == 0) in->indirect = 0;
    if (round % 11 == 1) in->indirect = UINT64_MAX - round;
    if (round % 6 == 0) in->count = 0;
    if (!(round & 1)) in->row = 0;
    if (!(round & 2)) in->image = 0;
    static const ptrdiff_t strides[] = {0, 8, 12, 20, -4, PTRDIFF_MAX, PTRDIFF_MIN, 1};
    in->stride = strides[round % 8];
}

#define FN(name) (port ? h_nvnCommandBuffer##name : ref_nvnCommandBuffer##name)
#define CALL(name, ...) FN(name)(c, __VA_ARGS__)
static void draws(int port, NVNcommandBuffer *c, unsigned round, const inputs *in) {
    static const unsigned types[] = {0, 1, 255, 256, UINT_MAX, 2, 64, 14};
    NVNdrawPrimitive pr = (NVNdrawPrimitive)types[round % 8];
    NVNindexType it = (NVNindexType)types[(round / 8) % 8];
    int x = in->x, y = in->y, z = in->z;
    int base = (round & 1) ? 0 : z;
    int instances = (round & 2) ? 1 : y;
    uint64_t ib = in->buffer, address = in->indirect;
    CALL(DrawArrays, pr, x, y);
    CALL(DrawArraysInstanced, pr, x, y, base, instances);
    CALL(DrawArraysIndirect, pr, address);
    CALL(DrawElements, pr, it, x, ib);
    CALL(DrawElementsBaseVertex, pr, it, x, ib, y);
    CALL(DrawElementsInstanced, pr, it, x, ib, z, base, instances);
    CALL(DrawElementsIndirect, pr, it, ib, address);
    static const int limits[] = {-1, 0, 1, 2, 5, 7, 8, 9, INT_MAX};
    int limit = limits[round % 9];
    CALL(MultiDrawArraysIndirectCount, pr, address, in->count, limit, in->stride);
    CALL(MultiDrawElementsIndirectCount, pr, it, ib, address, in->count, limit, in->stride);

    CALL(DrawMeshTasks, x, y);
    CALL(DrawMeshTasksIndirect, address);
    CALL(DrawMeshTasks3D, (x & 1023) + 1, (y & 1023) + 2, (z & 1023) + 1);
    CALL(DrawMeshTasks3D, 1, 1, 1);
    CALL(DrawMeshTasks3D, x, 0, -1);
    CALL(DrawMeshTasks3DIndirect, address);
    CALL(MultiDrawMeshTasksIndirect, address, (int)(round % 11) - 1, in->stride);
    CALL(MultiDrawMeshTasks3DIndirect, address, (int)(round % 13) - 2, in->stride);
    CALL(DrawTexture, ib, in->rects, in->rects + 1);
    CALL(BindShadingRateImage, in->views, in->tex);
    CALL(ShadingRateImagePalette, x, y, in->rgba);
    CALL(SetShadingRatePaletteMode, z);
}

// Keep the call instructions identical between runs. Diagnostics on invalid
// objects include the actual return PC, including the eight-argument copy.
__attribute__((noinline,optnone))
static void textures(int port, NVNcommandBuffer *c, unsigned round, const inputs *in) {
    const NVNtexture *src = (const NVNtexture *)in->tex;
    const NVNtexture *dst = (const NVNtexture *)(in->tex + 1);
    const NVNtextureView *sv = (const NVNtextureView *)in->views;
    const NVNtextureView *dv = (const NVNtextureView *)(in->views + 1);
    if (round & 1) sv = NULL;
    if (round & 2) dv = NULL;
    if (round % 7 == 1) src = NULL;
    if (round % 9 == 1) dst = NULL;
    int flags = in->x;

    CALL(CopyTextureToTexture, src, sv, in->regions, dst, dv, in->regions + 1, flags);
    CALL(Downsample, src, dst);
    CALL(TiledDownsample, src, dst);
    CALL(DownsampleTextureView, src, sv, dst, dv);
    CALL(TiledDownsampleTextureView, src, sv, dst, dv);
    CALL(ClearTexture, dst, dv, in->regions, in->color, flags);
    CALL(ClearTextureui, dst, dv, in->regions + 1, in->rgba, flags);

    const NVNtexture *colors[8];
    const NVNtextureView *views[8];
    for (int i = 0; i < 8; ++i) {
        colors[i] = (round >> i) & 1 ? NULL : (const NVNtexture *)(in->tex + i + 2);
        views[i] = (round >> ((i + 3) & 7)) & 1 ? (const NVNtextureView *)(in->views + i + 2) : NULL;
    }
    static const int counts[] = {8, 1, 0, -1, INT_MIN, INT_MAX, 9, 3, 5, 6, 7};
    CALL(SetRenderTargets, counts[round % 11], round % 5 == 1 ? NULL : colors,
         round % 3 == 1 ? NULL : views, dst, dv);

    CALL(SetCopyRowStride, in->row);
    CALL(SetCopyImageStride, in->image);
    assert(FN(GetCopyRowStride)(c) == in->row);
    assert(FN(GetCopyImageStride)(c) == in->image);
    CALL(CopyBufferToTexture, in->buffer, dst, dv, in->regions, flags);
    CALL(CopyTextureToBuffer, src, sv, in->regions + 1, in->buffer, flags);
    CALL(SetCopyRowStride, (ptrdiff_t)0);
    CALL(SetCopyImageStride, (ptrdiff_t)0);
    CALL(CopyTextureToBuffer, dst, dv, in->regions, in->buffer, ~flags);
}

// The scaler calls the same snapshot implementation with a different
// payload prefix. Verify the exported ABI and original-pointer fallback.
extern const void *feo_nvn_tex_snap(void *, size_t, int, const void *, uint64_t);
static void scaler_snapshots(int port, NVNcommandBuffer *c, unsigned round, const inputs *in) {
    p_dlss *p = REC_SNAP(c, OP_DLSS, p_dlss, DLSS_TEXTURES);
    for (int i = 0; i < DLSS_TEXTURES; ++i) {
        const NVNtexture *t = (round >> i) & 1 ? NULL : (const NVNtexture *)&in->tex[i];
        if (port) p->tex[i] = feo_nvn_tex_snap(p, SNAP_OFF(p_dlss), i, t, 0xabc);
        else p->tex[i] = tex_snap(p, SNAP_OFF(p_dlss), i, t, 0xabc);
    }
}

// Exercise all byte values of NVNboolean and verify that the location
// setter preserves both the guest state and its input array.
static void optional_hints(int port, unsigned round, const inputs *in) {
    struct {
        uint64_t before;
        NVNmultisampleState state;
        float coords[32];
        uint64_t after;
    } args, saved;
    memset(&args, (int)round, sizeof args);
    memcpy(&args.state, &in->tex[0], sizeof args.state);
    for (unsigned i = 0; i < 32; i += 4) memcpy(args.coords + i, in->color, sizeof in->color);
    memcpy(&saved, &args, sizeof args);
    int start = round % 5 == 0 ? in->x : (int)(round % 16);
    int n = round % 7 == 0 ? in->y : 16 - (int)(round % 16);
    NVNT_nvnMultisampleStateSetSampleLocations volatile locations =
        port ? h_nvnMultisampleStateSetSampleLocations : ref_nvnMultisampleStateSetSampleLocations;
    void (*volatile debugger)(NVNboolean) =
        port ? h_nvnSetExternalDebuggerEnabledNVX : ref_nvnSetExternalDebuggerEnabledNVX;
    debugger((NVNboolean)round);
    locations(round % 11 ? &args.state : NULL, start, n, round % 13 ? args.coords : NULL);
    assert(!memcmp(&args, &saved, sizeof args));
}

static void record(int port, unsigned round, const inputs *in) {
    memset(&current, 0, sizeof current);
    memset(current.words, (uint8_t)(round | 1), sizeof current.words);
    current.start = current.stop = UINT64_C(0xafe8b1c295013701);
    current.cmd.cur = current.words;
    current.cmd.end = current.words + sizeof current.words;
    NVNcommandBuffer *c = (NVNcommandBuffer *)&current.cmd;
    change_stride = (round & 8) != 0;
    optional_hints(port, round, in);
    draws(port, c, round, in);
    textures(port, c, round, in);
    scaler_snapshots(port, c, round, in);
    if (change_stride && (in->row || in->image)) assert(current.stride_callbacks == 2);
    if (!g_rec_compact && round == 0) assert(current.sites == 4);
    else assert(current.sites == 0);
}

int main(void) {
    for (g_rec_compact = 0; g_rec_compact <= 1; ++g_rec_compact) {
        for (unsigned round = 0; round < 256; ++round) {
            inputs in;
            generate(&in, round);
            record(0, round, &in);
            memcpy(&expected, &current, sizeof current);
            record(1, round, &in);
            if (memcmp(&expected, &current, sizeof current)) {
                const uint8_t *a = (const uint8_t *)&expected, *b = (const uint8_t *)&current;
                size_t i = 0;
                while (i < sizeof current && a[i] == b[i]) ++i;
                fprintf(stderr, "NVN draw mismatch compact %d round %u at byte %zu (%02x / %02x), words at %zu\n",
                        g_rec_compact, round, i, a[i], b[i], offsetof(stream, words));
                return 1;
            }
        }
    }
    puts("NVN draws, copies, resolves and hints matched 35 handlers across 512 synthetic streams");
}
