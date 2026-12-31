// Run the pinned GL transfer functions and the adapted wrappers side by side.
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint32_t GLenum;
typedef int32_t GLint, GLsizei;
#include "formats.inc"
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
#define die(...) abort()
#define gl_error(e) do { if (!g_gl_error) g_gl_error = e; } while (0)
#define RED1(...) do { static int once; if (!once++) ++diagnostics; if (0) fprintf(stderr, __VA_ARGS__); } while (0)

static GLenum error_original, error_staged;
static int logs_original, logs_staged;
static struct {
#include "fields.inc"
} original;
#define S original
#define diagnostics logs_original
#define g_gl_error error_original
#define GL(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define fmt_pitch ref_pitch
#define fmt_rows ref_rows
#define convert_pixel ref_pixel
#define pixels_convert ref_pixels
#define unpack_layout ref_layout
#include "original.inc"
#undef unpack_layout
#undef pixels_convert
#undef convert_pixel
#undef fmt_rows
#undef fmt_pitch
#undef GL
#undef g_gl_error
#undef diagnostics
#undef S

#include "store.inc"
static struct { feo_gl_store transfer; } S;
#define diagnostics logs_staged
#define g_gl_error error_staged
#define GL(name, ret, ...) static ret h_##name(__VA_ARGS__)
#include "staged.inc"
_Static_assert(sizeof original == sizeof S, "Store layout changed");

#define LENGTH(x) (sizeof(x) / sizeof *(x))
#define EACH(x, a) for (size_t x = 0; x < LENGTH(a); ++x)
static const GLenum formats[] = {
    0, GL_COLOR_INDEX, GL_RED, GL_GREEN, GL_BLUE, GL_ALPHA, GL_RG, GL_RGB, GL_RGBA, 0x80e0,
    GL_BGRA, GL_LUMINANCE, GL_LUMINANCE_ALPHA, GL_RED_INTEGER, GL_RG_INTEGER, GL_RGBA_INTEGER,
    GL_DEPTH_COMPONENT, GL_STENCIL_INDEX, GL_DEPTH_STENCIL, UINT32_MAX
};
static const GLenum types[] = {
    0, GL_BYTE, GL_UNSIGNED_BYTE, GL_SHORT, GL_UNSIGNED_SHORT, GL_INT, GL_UNSIGNED_INT, GL_FLOAT,
    GL_HALF_FLOAT, GL_UNSIGNED_INT_24_8, 0x8dad, GL_UNSIGNED_INT_10F_11F_11F_REV, 0x8c3e,
    0x8032, 0x8362, 0x8363, 0x8364, 0x8033, 0x8365, 0x8034, 0x8366, 0x8035, 0x8367, 0x8036, 0x8368, UINT32_MAX
};
static uint32_t seed = 0x301948ab;
static uint32_t next(void) { seed = seed * 1664525u + 1013904223u; return seed; }
static void generate(uint8_t *p, size_t len) {
    for (size_t i = 0; i < len; ++i) p[i] = next() >> 24;
}

static unsigned choices, clears, transfers;
static int choose(GLint internal, GLenum fmt, GLenum ty) {
    int a, b;
    int x = fmt_pick(internal, fmt, ty, &a), y = feo_gl_format(internal, fmt, ty, &b);
    if (x != y || a != b) {
        fprintf(stderr, "internal=%#x fmt=%#x type=%#x expected %d/%d received %d/%d\n",
                internal, fmt, ty, x, a, y, b);
        abort();
    }
    ++choices;
    return x;
}

static void clear(int f, GLenum fmt, GLenum ty, const void *src) {
    uint8_t a[20], b[20];
    memset(a, 0xa5, sizeof a);
    memset(b, 0xa5, sizeof b);
    GLenum x = ref_pixel(f, fmt, ty, src, a + 1), y = convert_pixel(f, fmt, ty, src, b + 1);
    if (x != y || memcmp(a, b, sizeof a)) {
        fprintf(stderr, "clear #%u f=%d fmt=%#x type=%#x src=%d errors %#x/%#x\n",
                clears, f, fmt, ty, !!src, x, y);
        for (int i = 0; i < 16; ++i) fprintf(stderr, " %02x/%02x", a[i+1], b[i+1]);
        abort();
    }
    ++clears;
}

static void state(void) {
    assert(logs_original == logs_staged);
    assert(ref_glGetError() == h_glGetError());
    assert(!ref_glGetError() && !h_glGetError());
    assert(!memcmp(&original, &S, sizeof S));
}
static void store(GLenum p, GLint v) {
    ref_glPixelStorei(p, v);
    h_glPixelStorei(p, v);
    state();
}
static void transfer(GLenum p, GLint v) {
    ref_glPixelTransferi(p, v);
    h_glPixelTransferi(p, v);
    state();
}
static void palette(GLenum target, GLsizei w, GLenum fmt, GLenum ty, const uint8_t *data) {
    ref_glColorTable(target, GL_RGBA, w, fmt, ty, data);
    h_glColorTable(target, GL_RGBA, w, fmt, ty, data);
    state();
}

static void upload(unsigned w, unsigned h, int f, GLenum fmt, GLenum ty, int cv, int empty) {
    size_t len = ref_layout(w, h, fmt, ty, f, cv, NULL, NULL, NULL, NULL);
    assert(len == unpack_layout(w, h, fmt, ty, f, cv));
    uint8_t *allocation = malloc(len + 1);
    assert(allocation);
    generate(allocation, len + 1);
    const void *src = empty || !len ? NULL : allocation + 1;
    size_t p, q;
    void *a = ref_pixels(src, w, h, fmt, ty, f, cv, &p);
    void *b = pixels_convert(src, w, h, fmt, ty, f, cv, &q);
    if (p != q || memcmp(a, b, p * fmt_rows(f, h) + 1)) {
        fprintf(stderr, "upload #%u %ux%u f=%d fmt=%#x type=%#x cv=%d\n",
                transfers, w, h, f, fmt, ty, cv);
        abort();
    }
    ++transfers;
    free(a);
    free(b);
    free(allocation);
    state();
}

static void test_formats(void) {
    for (int k = -1; k <= 65535; ++k) {
        if (choose(k, 0, 0) < 0) continue;
        EACH(i, formats) EACH(j, types) choose(k, formats[i], types[j]);
    }
    for (int f = 0; f < F_N; ++f) EACH(i, formats) EACH(j, types) {
        GLenum fmt = formats[i], ty = types[j];
        int cv = sub_cv(f, fmt, ty);
        assert(cv == feo_gl_sub_format(f, fmt, ty));
        assert(ref_layout(37, 11, fmt, ty, f, cv, NULL, NULL, NULL, NULL) ==
               unpack_layout(37, 11, fmt, ty, f, cv));
        uint8_t bytes[17];
        generate(bytes, sizeof bytes);
        clear(f, fmt, ty, NULL);
        clear(f, fmt, ty, bytes + 1);
    }
    // Every half bit pattern, including subnormals, infinities and NaNs.
    for (unsigned i = 0; i <= UINT16_MAX; ++i) {
        uint16_t bits = (uint16_t)i;
        clear(F_R32F, GL_RED, GL_HALF_FLOAT, &bits);
        clear(F_R16F, GL_RED, GL_HALF_FLOAT, &bits);
    }
    uint32_t special[] = {0, 0x80000000, 0x7f800000, 0xff800000, 0x7fc00000, 0x7f800001,
                          0x3f000000, 0x3f800000, 0x00800000, 0x33800000, 0x47800000};
    EACH(i, special) {
        uint32_t words[4] = {special[i], special[i], special[i], special[i]};
        clear(F_D32F, GL_DEPTH_COMPONENT, GL_FLOAT, words);
        clear(F_RG11B10F, GL_RGB, GL_FLOAT, words);
        clear(F_RGBA8, GL_RGBA, GL_FLOAT, words);
    }
    for (int i = 0; i < 4096; ++i) {
        uint8_t src[17];
        generate(src, sizeof src);
        clear(F_RG11B10F, GL_RGB, GL_FLOAT, src + 1);
        clear(F_RGB10A2, GL_BGRA, GL_FLOAT, src + 1);
        clear(F_D32FS8, GL_DEPTH_STENCIL, i & 1 ? 0x8dad : GL_UNSIGNED_INT_24_8, src + 1);
        clear(F_RGBA16F, GL_RGBA, GL_UNSIGNED_INT, src + 1);
        clear(F_RGBA32F, GL_RGB, i & 1 ? GL_UNSIGNED_INT_10F_11F_11F_REV : 0x8c3e, src + 1);
    }
}

int main(void) {
    store(GL_UNPACK_ALIGNMENT, 4);
    store(GL_PACK_ALIGNMENT, 4);
    test_formats();
    upload(17, 5, F_RGBA8, GL_COLOR_INDEX, GL_UNSIGNED_BYTE, CV_INDEX, 0);
    for (unsigned i = 0; i < 512; ++i) {
        uint8_t table[1025];
        generate(table, sizeof table);
        unsigned w = next() % 81, h = next() % 12;
        int empty = i % 37 == 0;
        store(GL_UNPACK_ALIGNMENT, 1 << (i & 3));
        store(GL_PACK_ALIGNMENT, 1 << (i >> 2 & 3));
        store(GL_UNPACK_ROW_LENGTH, i & 4 ? 0 : (int)(w + 3));
        store(GL_UNPACK_SKIP_ROWS, i >> 3 & 3);
        store(GL_UNPACK_SKIP_PIXELS, i >> 5 & 3);
        store(0xcf0, i >> 7 & 1);
        store(GL_UNPACK_SKIP_ROWS + i % 2, -1);
        store(GL_UNPACK_ROW_LENGTH, -1);
        store(GL_UNPACK_ALIGNMENT, 7);
        store(0xcf1, i & 1);
        transfer(GL_INDEX_SHIFT, i % 7);
        transfer(GL_INDEX_OFFSET, (int)(i % 172) - 86);
        transfer(0xffff, -1);
        palette(GL_COLOR_TABLE, (int)(i % 331), i & 1 ? GL_RGB : GL_RGBA, GL_UNSIGNED_BYTE, table + 1);
        palette(GL_COLOR_TABLE, 8, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
        palette(GL_COLOR_TABLE, 8, GL_RG, GL_UNSIGNED_BYTE, table);
        palette(0, 8, GL_RGBA, GL_UNSIGNED_BYTE, table);
        upload(w, h, F_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, CV_COPY, empty);
        upload(w, h, F_RGBA8, GL_RGB, GL_UNSIGNED_BYTE, CV_RGB8, empty);
        upload(w, h, F_RGBA8, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, CV_565, empty);
        upload(w, h, F_RGBA8, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, CV_4444, empty);
        upload(w, h, F_RGBA8, GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1, CV_5551, empty);
        upload(w, h, F_RGBA8, GL_COLOR_INDEX, GL_UNSIGNED_BYTE, CV_INDEX, empty);
        upload(w, h, F_SRGBA8, GL_BGRA, GL_UNSIGNED_BYTE, CV_SWAP_RB, empty);
        upload(w, h, F_RGBA8, i & 1 ? GL_RED : GL_RG, GL_UNSIGNED_BYTE, CV_COPY, empty);
        upload(w, h, F_RGBA16F, GL_RG, GL_INT, CV_COPY, empty);
        upload(w, h, F_RGBA32F, GL_RED, GL_HALF_FLOAT, CV_COPY, empty);
        upload(w, h, F_RGBA16, GL_RG, GL_FLOAT, CV_COPY, empty);
        upload(w, h, F_RG16, formats[i % LENGTH(formats)], types[i % LENGTH(types)], CV_COPY, empty);
        upload(w, h, F_RG16, GL_RGB, types[i % LENGTH(types)], CV_COPY, empty);
        upload(w, h, F_RG16, GL_BGRA, types[i % LENGTH(types)], CV_COPY, empty);
        upload(w, h, F_RG16, GL_RG, GL_UNSIGNED_SHORT, CV_COPY, empty);
        upload(w, h, F_BC1_RGB + i % (F_R16UI - F_BC1_RGB), 0, 0, CV_COPY, empty);
    }
    // An unrepresentable skip/stride must not become a short PBO read.
    store(GL_UNPACK_ROW_LENGTH, INT32_MAX);
    store(GL_UNPACK_SKIP_ROWS, INT32_MAX);
    assert(unpack_layout(4, 4, GL_RGBA, GL_FLOAT, F_RGBA32F, CV_COPY) == SIZE_MAX);
    printf("GL transfers matched %u format choices, %u clears, %u uploads over 512 pixel-store rounds\n",
           choices, clears, transfers);
}
