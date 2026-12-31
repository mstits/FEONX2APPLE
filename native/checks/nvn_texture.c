// SPDX-License-Identifier: MIT
// All objects and callbacks are synthetic. Keep the pinned C layout routines
// independent from the Rust implementations used by the port.
#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include "nvn_protos.h"
#define nvn_tex_layout ref_layout
#define nvn_tex_data_size ref_data_size
#define nvn_tex_level_offset ref_level_offset
#define nvn_tex_level_gobs ref_level_gobs
#define nvn_tex_level_tiles ref_level_tiles
#define nvn_tex_sparse_tiles ref_sparse_tiles
#define nvn_tex_storage_class ref_storage_class
#define nvn_tbuf_rows ref_tbuf_rows
#define g_nvn_fmt_lut ref_fmt_lut
#include "nvn_obj.h"
#include "nvn_tex.c"

_Static_assert(sizeof(tex_builder_t) == 96 && sizeof(tex_t) == 128, "texture ABI");
_Static_assert(sizeof(view_t) == 16 && sizeof(NVNtextureSparseTileLayout) == 32, "view ABI");
_Static_assert(offsetof(pool_t, asked) == 36, "pool ABI");

static int ounce;
int dm_sdk_ounce(void) { return ounce; }

static char lines[2][64][384];
static unsigned nlog[2];
static void capture(int host, const char *fmt, va_list args) {
    unsigned i = nlog[host]++;
    assert(i < 64);
    int n = vsnprintf(lines[host][i], sizeof(lines[host][i]), fmt, args);
    assert(n >= 0 && n < (int)sizeof(lines[host][i]));
}
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    capture(1, fmt, args);
    va_end(args);
}
static void ref_log(const char *fmt, ...) {
    va_list args;
    va_start(args, fmt);
    capture(0, fmt, args);
    va_end(args);
}

typedef struct {
    const pool_t *pool;
    const void *mem;
    uint64_t size;
    int steps;
} trace_t;
static trace_t trace;
void feo_nvn_vpool_taken(const void *p) {
    assert(p && trace.steps == 0);
    trace.pool = p;
    trace.steps = 1;
}
void mtl_pool_addressed(const void *mem, uint64_t size) {
    assert(trace.steps == 1 && trace.pool->asked == 1);
    trace.mem = mem;
    trace.size = size;
    trace.steps = 2;
}
void mtl_vtouch_add(const void *mem, uint64_t size) {
    assert(trace.steps == 2 && mem == trace.mem && size == trace.size);
    trace.steps = 3;
}

#define LOG(...) ref_log("[dm] " __VA_ARGS__)
#define vpool_taken feo_nvn_vpool_taken
#define NVN_NOPROTO(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    static ret ref_##name(__VA_ARGS__)
#define NVN(name, ret, ...) \
    extern ret h_##name(__VA_ARGS__); \
    _Static_assert(__builtin_types_compatible_p(__typeof__(&h_##name), NVNT_##name), #name); \
    static ret ref_##name(__VA_ARGS__)
#include "reference.inc"

static uint32_t seed = 0x871a36c4;
static uint32_t next(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

#define SET(name, ...) do { \
    ref_nvnTexture##name(&ref, ##__VA_ARGS__); \
    h_nvnTexture##name(&host, ##__VA_ARGS__); \
    assert(!memcmp(&ref, &host, sizeof(ref))); \
} while (0)
#define GET(name, ...) \
    assert(ref_nvnTexture##name(&ref, ##__VA_ARGS__) == h_nvnTexture##name(&host, ##__VA_ARGS__))
#define OUT(a, i) ((mask & (1u << (i))) ? &(a)[i] : NULL)
#define CHANNELS(a) OUT(a,0), OUT(a,1), OUT(a,2), OUT(a,3)
#define SWIZZLE(name) do { \
    NVNtextureSwizzle x[4] = {61,62,63,64}, y[4] = {61,62,63,64}; \
    ref_nvnTexture##name(&ref, CHANNELS(x)); \
    h_nvnTexture##name(&host, CHANNELS(y)); \
    assert(!memcmp(x, y, sizeof(x))); \
} while (0)
#define SPARSE(name) do { \
    NVNtextureSparseTileLayout x, y; \
    memset(&x, 0xcd, sizeof(x)); memset(&y, 0xab, sizeof(y)); \
    ref_nvnTexture##name(&ref, &x); \
    h_nvnTexture##name(&host, &y); \
    assert(!memcmp(&x, &y, sizeof(x))); \
} while (0)

static NVNtextureView view(unsigned i) {
    unsigned mask = i >> 6;
    _Alignas(8) NVNtextureView ref, host;
    memset(&ref, 0xd9, sizeof(ref));
    host = ref;
    SET(ViewSetDefaults);
    int selector = (int)next(), n = (int)next();
    int base = (int)(next() & 15) | 0x100;
    if (i & 1) SET(ViewSetLevels, base, n);
    if (i & 2) SET(ViewSetLayers, selector, n);
    if (i & 4) SET(ViewSetFormat, selector);
    if (i & 8) SET(ViewSetTarget, n);
    if (i & 16) SET(ViewSetSwizzle, selector, n, -1, base);
    if (i & 32) {
        SET(ViewSetDepthStencilMode, 3);
        SET(ViewSetDepthStencilMode, selector);
    }
    int left[4] = {-1,-1,-1,-1}, right[4] = {-1,-1,-1,-1};
    assert(ref_nvnTextureViewGetLevels(&ref, left, left+1) == h_nvnTextureViewGetLevels(&host, right, right+1));
    assert(ref_nvnTextureViewGetLayers(&ref, left+2, left+3) == h_nvnTextureViewGetLayers(&host, right+2, right+3));
    assert(!memcmp(left, right, sizeof(left)));
    NVNtextureTarget tx = 18, ty = 18;
    NVNformat fx = 8, fy = 8;
    NVNtextureDepthStencilMode dx = 6, dy = 6;
    assert(ref_nvnTextureViewGetTarget(&ref, &tx) == h_nvnTextureViewGetTarget(&host, &ty));
    assert(ref_nvnTextureViewGetFormat(&ref, mask & 1 ? &fx : NULL) ==
           h_nvnTextureViewGetFormat(&host, mask & 1 ? &fy : NULL));
    assert(ref_nvnTextureViewGetDepthStencilMode(&ref, mask & 2 ? &dx : NULL) ==
           h_nvnTextureViewGetDepthStencilMode(&host, mask & 2 ? &dy : NULL));
    assert(tx == ty && fx == fy && dx == dy);
    NVNtextureSwizzle x[4] = {61,62,63,64}, y[4] = {61,62,63,64};
    assert(ref_nvnTextureViewGetSwizzle(&ref, CHANNELS(x)) ==
           h_nvnTextureViewGetSwizzle(&host, CHANNELS(y)));
    assert(!memcmp(x, y, sizeof(x)));
    GET(ViewCompare, &ref);
    // Every presence flag, overridden field, unset value and reserved bit.
    for (unsigned bit = 0; bit < 8*sizeof(view_t); ++bit) {
        _Alignas(8) NVNtextureView other = ref;
        other.reserved[bit/8] ^= 1u << (bit%8);
        GET(ViewCompare, &other);
    }
    assert(!memcmp(&ref, &host, sizeof(ref)));
    return host;
}

static void address(NVNtexture *tex, pool_t *pool) {
    pool_t before = *pool;
    trace = (trace_t){0};
    uint64_t want = ref_nvnTextureGetTextureAddress(tex);
    trace_t expect = trace;
    uint8_t asked = pool->asked;
    *pool = before;
    trace = (trace_t){0};
    assert(h_nvnTextureGetTextureAddress(tex) == want);
    assert(trace.pool == expect.pool && trace.mem == expect.mem);
    assert(trace.size == expect.size && trace.steps == expect.steps);
    assert(asked == pool->asked);
}

static void texture(unsigned i, const tex_builder_t *builder, const NVNtextureView *v, pool_t *pool) {
    unsigned mask = i >> 6;
    _Alignas(8) NVNtexture ref = {0}, host;
    tex_t *t = TX(&ref);
    t->d = builder->d;
    t->d.gob_order = ounce;
    t->pool = builder->pool;
    t->off = builder->off;
    t->mem = pool->mem;
    t->swz = builder->swz;
    t->set_swz = builder->set_swz;
    t->stencil = builder->stencil;
    nvn_tex_layout(&t->d, &t->L);
    if (!(i % 7)) t->L.size = 0;
    if (!(i % 19)) t->L.layer_size = UINT64_MAX - i;
    host = ref;
    SET(SetDebugLabel, "synthetic");
    GET(GetFlags); GET(GetTarget); GET(GetFormat); GET(GetDepthStencilMode);
    GET(GetWidth); GET(GetHeight); GET(GetDepth); GET(GetLevels); GET(GetSamples);
    GET(GetStride); GET(GetMemoryOffset); GET(GetMemoryPool); GET(GetZCullStorageSize);
    GET(GetStorageSize); GET(GetRawStorageClass); GET(GetStorageClass);
    GET(GetViewOffset, v); GET(GetViewOffset, NULL);
    SPARSE(GetSparseTileLayout);
    SWIZZLE(GetSwizzle);
    GET(Compare, &ref);
    _Alignas(8) NVNtexture other = ref;
    tex_t *y = TX(&other);
    ++y->serial;
    y->stencil ^= 1;
    GET(Compare, &other);
    y->set_swz = 1;
    y->swz = 2 | 3 << 3 | 4 << 6 | 5 << 9;
    GET(Compare, &other);
    y->swz ^= 8;
    GET(Compare, &other);
    other = ref;
    y->mem++;
    GET(Compare, &other);
    for (unsigned k = 0; k < sizeof(nvn_texdesc); ++k) {
        other = ref;
        ((unsigned char *)&y->d)[k] ^= 1;
        GET(Compare, &other);
    }
    assert(!memcmp(&host, &ref, sizeof(host)));
    t->off = i % 32;
    address(&ref, pool);
}

static void builder(unsigned i, const NVNtextureView *v) {
    static NVNdevice dev;
    _Alignas(8) NVNtextureBuilder ref, host;
    _Alignas(8) NVNmemoryPool memory = {0};
    uint8_t bytes[64] = {0};
    pool_t *pool = (pool_t *)&memory;
    pool->flags = 1u << (next() % 3);
    pool->mem = bytes;
    pool->size = sizeof(bytes);
    pool->asked = (i % 13 == 0);
    memset(&ref, 0x5b, sizeof(ref));
    host = ref;
    SET(BuilderSetDevice, i & 1 ? NULL : &dev);
    SET(BuilderSetDefaults);
    GET(BuilderGetDevice);
    unsigned mask = i >> 6;
    SWIZZLE(BuilderGetSwizzle);
    int a = (int)next(), b = (int)next(), c = (int)next(), d = (int)next();
    SET(BuilderSetSize3D, a,b,c);
    SET(BuilderSetSize1D, d);
    SET(BuilderSetSize2D, c,a);
    SET(BuilderSetWidth, a);
    SET(BuilderSetHeight, b);
    SET(BuilderSetDepth, c);
    GET(BuilderGetWidth); GET(BuilderGetHeight); GET(BuilderGetDepth);
    SET(BuilderSetFormat, NVN_FORMAT_DEPTH24);
    GET(BuilderGetZCullStorageSize);
    SET(BuilderSetGLTextureName, (uint32_t)a);
    GET(BuilderGetGLTextureName);
    SET(BuilderSetStride, (ptrdiff_t)a * 100000);
    GET(BuilderGetStride);
    SET(BuilderSetStorage, i % 17 ? &memory : NULL, (ptrdiff_t)b * 793);
    GET(BuilderGetMemoryPool); GET(BuilderGetMemoryOffset);
    SET(BuilderSetPackagedTextureData, i & 1 ? bytes : NULL);
    GET(BuilderGetPackagedTextureData);
    NVNpackagedTextureLayout packed = {0};
    for (unsigned k = 0; k < sizeof(packed); ++k) packed.layout[k] = next() >> 16;
    SET(BuilderSetPackagedTextureLayout, &packed);
    packed.layout[0] &= 0x33;
    packed.layout[1] &= 0xf3;
    SET(BuilderSetPackagedTextureLayout, (i % 3) ? NULL : &packed);
    static const int flags[] = {0, 4, 8, 0x10, 0x20, 0x40, 0x44, 0x200, 0x400, 0x2000, 0x2200, 0x428};
    static const int samples[] = {0,1,2,4,8};
    int f = flags[next() % 12], s = samples[next() % 5];
    int target = (int)(next() % 11);
    int format = i % 163;
    if (format >= 0x9d && format < 0xa2) format = 0x31 + (i % 6);
    if (i % 79 == 0) format = NVN_FORMAT_STENCIL8;
    if (i % 97 == 0) format = -1;
    int levels = (int)(next() % 13);
    int w = (int)(next() % 4097), h = (int)(next() % 2065), depth = (int)(next() % 65);
    SET(BuilderSetFlags, f);
    SET(BuilderSetTarget, target);
    SET(BuilderSetFormat, format);
    SET(BuilderSetSize3D, w,h,depth);
    SET(BuilderSetSamples, s);
    SET(BuilderSetLevels, levels);
    SET(BuilderSetStride, i & 1 ? 0 : i*128);
    SET(BuilderSetDepthStencilMode, 1);
    if (i % 3) SET(BuilderSetDepthStencilMode, a);
    if (i % 4 == 1) SET(BuilderSetSwizzle, 2,3,4,5);
    if (i % 4 >= 2) SET(BuilderSetSwizzle, a,b,c,d);
    GET(BuilderGetFlags); GET(BuilderGetTarget); GET(BuilderGetFormat);
    GET(BuilderGetDepthStencilMode); GET(BuilderGetSamples); GET(BuilderGetLevels);
    GET(BuilderGetStride); GET(BuilderGetStorageSize); GET(BuilderGetStorageAlignment);
    GET(BuilderGetStorageClass); GET(BuilderGetRawStorageClass);
    GET(BuilderGetZCullStorageSize); GET(BuilderGetViewOffset, v); GET(BuilderGetViewOffset, NULL);
    SPARSE(BuilderGetSparseTileLayout);
    SWIZZLE(BuilderGetSwizzle);
    assert(!memcmp(&ref, &host, sizeof(ref)));
    texture(i, TB(&host), v, pool);
    SET(BuilderSetDefaults);
    GET(BuilderGetDevice);
}

// Newer SDKs supply only the live view/texture prefix. Exercise exact-size,
// byte-aligned objects with each offset into an eight-byte word. The C
// reference receives ordinary aligned storage.
static void compact_objects(unsigned i) {
    _Alignas(8) NVNtextureBuilder ref = {0};
    _Alignas(8) unsigned char bytes[8 + sizeof(tex_builder_t) + 8];
    unsigned skip = 1 + (i % 8);
    memset(bytes, 0x6c, sizeof(bytes));
    NVNtextureBuilder *b = (NVNtextureBuilder *)(bytes + skip);
    h_nvnTextureBuilderSetDevice(b, NULL);
    h_nvnTextureBuilderSetDefaults(b);
    ref_nvnTextureBuilderSetDefaults(&ref);
    int w = (int)(i % 96), h = 96 - w, z = (int)(i % 9);
    int fmt = NVN_FORMAT_STENCIL8 + (i % 6);
    int flags = i % 5 ? 0 : NVN_TEXTURE_FLAGS_ZCULL_SUPPORT_STENCIL;
    ref_nvnTextureBuilderSetFlags(&ref, flags);
    h_nvnTextureBuilderSetFlags(b, flags);
    ref_nvnTextureBuilderSetFormat(&ref, fmt);
    h_nvnTextureBuilderSetFormat(b, fmt);
    ref_nvnTextureBuilderSetSize3D(&ref, w,h,z);
    h_nvnTextureBuilderSetSize3D(b, w,h,z);
    assert(!memcmp(&ref, b, sizeof(tex_builder_t)));
    size_t expect = ref_nvnTextureBuilderGetZCullStorageSize(&ref);
    assert(h_nvnTextureBuilderGetZCullStorageSize(b) == expect);
    for (unsigned k = 0; k < sizeof(bytes); ++k) {
        if (k < skip || k >= skip + sizeof(tex_builder_t)) assert(bytes[k] == 0x6c);
    }

    _Alignas(8) unsigned char views[8 + sizeof(view_t) + 8];
    memset(views, 0xca, sizeof(views));
    NVNtextureView *v = (NVNtextureView *)(views + skip);
    h_nvnTextureViewSetDefaults(v);
    h_nvnTextureViewSetLevels(v, w, h);
    h_nvnTextureViewSetLayers(v, z, w);
    h_nvnTextureViewSetFormat(v, fmt);
    h_nvnTextureViewSetSwizzle(v, 2,3,4,5);
    assert(h_nvnTextureViewCompare(v, v));
    for (unsigned k = 0; k < sizeof(views); ++k) {
        if (k < skip || k >= skip + sizeof(view_t)) assert(views[k] == 0xca);
    }
    _Alignas(8) unsigned char textures[8 + sizeof(tex_t)];
    tex_t texture = {.d = TB(&ref)->d};
    memcpy(textures + skip, &texture, sizeof(texture));
    NVNtexture *t = (NVNtexture *)(textures + skip);
    assert(h_nvnTextureGetZCullStorageSize(t) == expect);
    assert(h_nvnTextureCompare(t, t));
}

int main(void) {
    for (unsigned i = 0; i < 1024; ++i) {
        ounce = (i / 11) & 1;
        _Alignas(8) NVNtextureView v = view(i);
        builder(i, &v);
        compact_objects(i);
        assert(nlog[0] == nlog[1]);
    }
    assert(nlog[0] > 18 && !memcmp(lines[0], lines[1], sizeof(lines[0])));
    puts("NVN texture builders, views and textures matched 1024 rounds across 79 entry points");
    return 0;
}
