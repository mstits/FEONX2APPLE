// SPDX-License-Identifier: MIT
// Verify guest bytes, write preparation spans, movie ownership transitions,
// staging requests and diagnostics against the pinned CPU implementation.
#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "nvn_protos.h"
#include "nvn_obj.h"
#include "../tex/nvn_deswizzle.h"

static struct {
    tex_t tex;
    char events[4096];
    size_t used;
} runs[2];
static int side, movie, staged;
static const uint8_t *source;
static unsigned reads, direct, linear, tiled, prepared;
static void event(const char *format, ...) {
    size_t left = sizeof(runs[side].events) - runs[side].used;
    va_list ap;
    va_start(ap, format);
    int n = vsnprintf(runs[side].events + runs[side].used, left, format, ap);
    va_end(ap);
    assert(n >= 0 && (size_t)n + 1 < left);
    runs[side].used += n;
    runs[side].events[runs[side].used++] = '\n';
}
void dm_log(const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    char line[512];
    int n = vsnprintf(line, sizeof(line), format, ap);
    va_end(ap);
    assert(n >= 0 && (size_t)n < sizeof(line));
    event("%s", line);
}
void dm_guest_write_prepare(void *p, size_t n) {
    tex_t *t = &runs[side].tex;
    size_t offset = (uint8_t *)p - t->mem;
    assert(offset <= t->L.size && n <= t->L.size - offset);
    event("prepare %zu %zu", offset, n);
    prepared++;
}
#define CHECK(t) assert((t) == &runs[side].tex)
int mtl_tex_movie_active(const tex_t *t) { CHECK(t); event("active"); return movie; }
void mtl_tex_movie_drop(const tex_t *t) { CHECK(t); event("drop"); }
void mtl_tex_storage_cpu_written(const tex_t *t) { CHECK(t); event("storage"); }
void mtl_tex_cpu_written(const tex_t *t) { CHECK(t); event("tiled"); tiled++; }
void mtl_tex_linear_cpu_written(const tex_t *t) { CHECK(t); event("linear"); linear++; }
void mtl_read_texels(const tex_t *t, unsigned level, unsigned layer, const NVNcopyRegion *r,
                     uint8_t *dst, size_t row, size_t img) {
    CHECK(t);
    assert(movie && !level && !layer && !r->xoffset && !r->yoffset && !r->zoffset);
    assert(r->width == (int)t->d.width && r->height == (int)t->d.height && r->depth == 1);
    assert(img == row * t->d.height);
    event("read %zu %zu", row, img);
    for (size_t i = 0; i < img; ++i) dst[i] = (uint8_t)(3 * i + 37);
    reads++;
}
int mtl_tex_write_subregion(const tex_t *t, unsigned level, unsigned layer, const NVNcopyRegion *r,
                            const uint8_t *src, size_t row, size_t img, int bw, int bh, int bpb) {
    CHECK(t);
    assert(src == source);
    event("subregion %u %u %d %d %d %d %d %d %zu %zu %d %d %d", level, layer, r->xoffset,
          r->yoffset, r->zoffset, r->width, r->height, r->depth, row, img, bw, bh, bpb);
    direct += staged;
    return staged;
}

#define LOG(...) dm_log("[dm] " __VA_ARGS__)
#define die(...) do { LOG("FATAL " __VA_ARGS__); abort(); } while (0)
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), "prototype"); \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"

extern void feo_nvn_write_texels(const tex_t *, const view_t *, const NVNcopyRegion *,
                                 const uint8_t *, size_t, size_t);

static uint32_t seed = 0xab4937a5;
static uint32_t random32(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static int pick(int limit) {
    assert(limit > 0);
    return (int)((random32() >> 8) % (unsigned)limit);
}
static int mip(unsigned value, unsigned level) {
    return value >> level ? (int)(value >> level) : 1;
}

static void test(unsigned round, unsigned method) {
    unsigned kind = round % 16;
    unsigned group = round / 16;
    static const int targets[] = {1,1,1,4,4,2,2,0,3,3,1,1,5,10,1,1};
    static const int formats[] = {1, 5, 0x25, 0x19, 0x1d, 0x22, 0x2e, 0x41, 0x49, 0x4f, 0x79, 0x82};
    nvn_texdesc d = {0};
    d.target = targets[kind];
    d.format = formats[pick(12)];
    d.width = 1 + pick(94);
    d.height = 1 + pick(45);
    d.depth = 1;
    d.levels = 1 + pick(4);
    d.gob_order = group & 1;
    if (kind < 3) {
        d.flags = kind == 0 ? 0x10 : 0x40;
        d.stride = 2048;
        d.levels = 1;
        d.format = kind == 2 ? 0x41 : formats[pick(7)];
    }
    if (d.target == 2 || d.target == 4) d.depth = 2 + pick(5);
    if (d.target == 0 || d.target == 10) d.height = 1;
    if (d.target == 3) d.height = 2 + pick(5);
    if (kind == 10) d.format = 0x79 + pick(14);
    if (kind == 11) d.flags = 0x20;
    if (kind == 12) d.samples = 4;
    if (kind == 14) d.pkg_layout = 1 + pick(4);
    if (kind == 15) d.format = 0x25;
    nvn_texlayout layout;
    nvn_tex_layout(&d, &layout);
    assert(layout.size && layout.size <= (4u << 20));

    view_t v = {0};
    v.set_levels = group % 3 != 0;
    v.set_layers = group % 4 != 0;
    v.base_level = (uint8_t)pick((int)d.levels);
    v.min_layer = (uint16_t)(d.target == 2 ? 3 : pick((int)layout.layers));
    unsigned level = v.set_levels ? v.base_level : 0;
    unsigned layer = v.set_layers ? v.min_layer : 0;
    int w = mip(d.width, level);
    int h = d.target == 0 || d.target == 3 ? 1 : mip(d.height, level);
    int z = d.target == 2 ? mip(d.depth, level) : (int)(layout.layers - layer);
    NVNcopyRegion r = {0,0,0,w,h,1};
    if (group % 5 != 0) {
        r.xoffset = pick(w);
        r.yoffset = pick(h);
        r.zoffset = pick(z);
        r.width = 1 + pick(w - r.xoffset);
        r.height = 1 + pick(h - r.yoffset);
        r.depth = 1 + pick(z - r.zoffset);
        if (r.depth == 1 && group % 3 == 1) r.depth = 0;
    }
    int bw, bh;
    int bpb = nvn_fmt_bpb(d.format, &bw, &bh);
    size_t row = (size_t)((r.width + bw - 1) / bw) * bpb + (method && (group & 1) ? 19 : 0);
    size_t image = row * ((r.height + bh - 1) / bh) + (method && (group & 2) ? 23 : 0);
    size_t total = image * (r.depth ? r.depth : 1);
    uint8_t *input = malloc(total);
    assert(input);
    for (size_t i = 0; i < total; ++i) input[i] = (uint8_t)(random32() >> 24);
    source = input;
    movie = (kind == 0 || kind == 1 || kind == 15) && group % 3 == 1;
    staged = kind == 14 && group % 2 == 0;
    int missing = 0;
    if (group >= 48) {
        switch (group % 12) {
            case 0: r.width = 0; break;
            case 1: r.height = -1; break;
            case 2: r.depth = -1; break;
            case 3: r.xoffset = -1; break;
            case 4: r.zoffset = z; break;
            case 5: r.width = INT32_MAX; break;
            case 6: d.format = -1; break;
            case 7: missing = 1; break;
            case 8: v.set_levels = 1; v.base_level = 44; break;
            case 9: v.set_layers = 1; v.min_layer = 65535; break;
            case 10: r.height = 0; break;
            case 11: r.yoffset = h; break;
        }
    }
    uint8_t *storage[2];
    const view_t *view = v.set_levels || v.set_layers ? &v : NULL;
    for (side = 0; side < 2; ++side) {
        memset(&runs[side], 0, sizeof(runs[side]));
        storage[side] = malloc(layout.size + 64);
        assert(storage[side]);
        memset(storage[side], 0xcd, layout.size + 64);
        tex_t *t = &runs[side].tex;
        t->d = d;
        t->L = layout;
        t->mem = missing ? NULL : storage[side] + 32;
        const NVNtexture *tex = (const NVNtexture *)t;
        const NVNtextureView *nv = (const NVNtextureView *)view;
        if (method == 0) {
            (side ? h_nvnTextureWriteTexels : ref_nvnTextureWriteTexels)(tex, nv, &r, input);
        } else if (method == 1) {
            (side ? h_nvnTextureWriteTexelsStrided : ref_nvnTextureWriteTexelsStrided)(tex, nv, &r, input,
                group & 1 ? (ptrdiff_t)row : 0, group & 2 ? (ptrdiff_t)image : 0);
        } else {
            (side ? feo_nvn_write_texels : write_texels)(t, view, &r, input, row, image);
        }
    }
    if (memcmp(storage[0], storage[1], layout.size + 64) || strcmp(runs[0].events, runs[1].events)) {
        fprintf(stderr, "WriteTexels mismatch round %u method %u format %#x target %d\n%s---\n%s",
                round, method, d.format, d.target, runs[0].events, runs[1].events);
        exit(1);
    }
    free(storage[0]); free(storage[1]); free(input);
}

int main(void) {
    for (unsigned method = 0; method < 3; ++method)
        for (unsigned round = 0; round < 1024; ++round) test(round, method);
    assert(reads && direct && linear && tiled && prepared);
    puts("NVN texture writes matched 3,072 synthetic storage and callback traces");
}
