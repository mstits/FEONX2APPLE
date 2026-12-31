// Exercise GL dispatch entries with the same changing state on both sides.
// Emit the exact state bytes, diagnostics and canary-guarded query results.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
typedef void buf_t, rb_t, tex_t, so_t;
#include "layout.inc"

static gl_state S = GL_STATE_DEFAULT;
static struct { uint32_t tex2d; uint8_t atest; } F;
static struct { buf_bind_t ebo; } vao;
typedef struct { uint8_t draw[NGL_COLORS]; } fb_t;
static fb_t fb;
static struct version { int major, minor; } es = {3, 1}, *g_ctx_es;
static int g_ctx_profile;
#define NEXTS 27
static const fb_t *fb_of(GLuint id) { return id == 1 ? &fb : NULL; }
#define cur_vao() (&vao)
static unsigned texture_buffer_limit(void) { return 0x70000000; }
static GLint framebuffer_component_bits(unsigned component) { return component < 6 && S.fb != 2 ? 8 : 0; }

static uint32_t error, count, boundaries;
static void record(const void *data, size_t bytes) {
    if (fwrite(data, 1, bytes, stdout) != bytes) abort();
}
#define SAVE(x) record(&(x), sizeof(x))
static void gl_error_at(GLenum value, const char *name) {
    if (!error) error = value;
    count++;
    SAVE(value);
    record(name, strlen(name) + 1);
}
#define gl_error(e) gl_error_at(e, __func__)
#define GLOG(...) do { if (printf(__VA_ARGS__) < 0) abort(); } while (0)
#define RED1(...) do { static int once; if (!once) { once = 1; GLOG(__VA_ARGS__); } } while (0)
static void clears_flush(void) { assert(!(boundaries & 1)); ++boundaries; SAVE(S.srgb); }
static void pass_end(void) { assert(boundaries & 1); ++boundaries; SAVE(S.srgb); }
#define GL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define GLB GL
#include "entries.inc"

static uint32_t seed = 0x742939b5;
static uint32_t word(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static float scalar(void) {
    static const float limits[] = {-100.0f, -0.0f, 0, 1, 1.1f, __builtin_inff(), -__builtin_inff(), __builtin_nanf("")};
    uint32_t x = word();
    return x & 0x100 ? limits[x % 8] : (float)(int32_t)x / 0x1p30f;
}
static void snapshot(void) {
    // The range includes history, masks, both stencil faces and viewport.
    const unsigned char *base = (const unsigned char *)&S;
    size_t start = __builtin_offsetof(gl_state, clear_c);
    record(base + start, __builtin_offsetof(gl_state, va) - start);
    SAVE(F.tex2d); SAVE(F.atest);
#ifdef ADAPTED
    SAVE(S.transfer.color_table);
#else
    SAVE(S.color_table);
#endif
    SAVE(error); SAVE(count); SAVE(boundaries);
    assert(!(boundaries & 1));
    error = 0;
}

static void query(GLenum token) {
    struct {
        GLint i[6];
        GLfloat f[6];
        uint8_t b[6];
    } output;
    memset(&output, 0xcd, sizeof output);
    h_glGetIntegerv(token, output.i + 1);
    h_glGetFloatv(token, output.f + 1);
    h_glGetBooleanv(token, output.b + 1);
    SAVE(output);
}

#define LEN(x) (sizeof(x) / sizeof *(x))
static const GLenum caps[] = {
    GL_DEPTH_TEST, GL_BLEND, GL_CULL_FACE, GL_SCISSOR_TEST, GL_STENCIL_TEST, GL_SAMPLE_MASK,
    0x8f9d, 0x8d69, GL_POLYGON_OFFSET_FILL, 0x2a02, GL_COLOR_TABLE, GL_TEXTURE_2D, GL_ALPHA_TEST,
    GL_LIGHTING, GL_FOG, 0x4000, 0x4007, 0xc60, 0xc63, 0xb57, 0xba1, 0x809e, GL_FRAMEBUFFER_SRGB,
    0x809d, 0x8642, 0x884f, 0x864f, 0xb20, 0xbd0, 0x92e0, 0x8242, 0x2fff, 0x3000, 0x3001, 0x3002,
    0x3003, 0x3004, 0x3005, 0x3006, 0x3007, 0x3008, 0, UINT32_MAX
};
static const GLenum selectors[] = {
    0x8f9e, 0xb45, 0xb46, 0x80c9, 0xbe1, 0xbe0, 0x80c8, 0x80cb, 0x80ca, 0x8009, 0x883d, 0xb74,
    0xb92, 0x8800, 0xb93, 0x8ca4, 0xb94, 0x8801, 0xb95, 0x8802, 0xb96, 0x8803, 0xb97, 0x8ca3,
    0xb98, 0x8ca5, 0xb72, 0xc23, 0xb70, 0x8894, 0x8895, 0x8a28, 0x85b5, 0x8069, 0x84e0, 0xc01,
    0x8825, GL_CLIP_ORIGIN, GL_CLIP_DEPTH_MODE, GL_VIEWPORT, GL_SCISSOR_BOX, GL_BLEND_COLOR,
    GL_POINT_SIZE, GL_MAJOR_VERSION, GL_MINOR_VERSION, GL_CONTEXT_PROFILE_MASK, GL_CURRENT_PROGRAM,
    GL_FRAMEBUFFER_BINDING, GL_READ_FRAMEBUFFER_BINDING, GL_RENDERBUFFER_BINDING,
    GL_TEXTURE_BINDING_BUFFER, GL_TEXTURE_BINDING_2D_ARRAY, GL_TEXTURE_BINDING_CUBE_MAP,
    GL_TEXTURE_BINDING_3D, GL_PIXEL_PACK_BUFFER_BINDING, GL_PIXEL_UNPACK_BUFFER_BINDING,
    GL_PACK_ALIGNMENT, GL_UNPACK_ALIGNMENT, GL_UNPACK_SKIP_PIXELS, GL_UNPACK_SKIP_ROWS, GL_UNPACK_ROW_LENGTH
};

static void run(unsigned n) {
    if (n % 13 == 0) {
        memset(&S, 0, sizeof S);
        S = (gl_state)GL_STATE_DEFAULT;
        memset(&F, 0, sizeof F);
    }
    S.unit = (int)(n % NUNITS);
    S.fb = n % 3;
    S.read_fb = word(); S.prog = word(); S.vao = word(); S.rb.name = word();
    S.array_buf.name = word(); S.uniform_buf.name = word(); S.pack_buf.name = word(); S.unpack_buf.name = word();
    S.units[S.unit].t2d.name = word(); S.units[S.unit].tcube.name = word(); S.units[S.unit].tbuf.name = word();
    S.units[S.unit].t3d.name = word(); S.units[S.unit].t2da.name = word();
    vao.ebo.name = word(); fb.draw[0] = n % 9; g_ctx_es = n % 2 ? &es : NULL; g_ctx_profile = n % 4;
#ifdef ADAPTED
#define TRANSFER S.transfer
#else
#define TRANSFER S
#endif
    TRANSFER.unpack_row = (int)word(); TRANSFER.unpack_skip_rows = (int)word();
    TRANSFER.unpack_skip_pixels = (int)word(); TRANSFER.pack_align = 1 << (n % 4);
    TRANSFER.unpack_align = 1 << ((n + 1) % 4);

    for (unsigned k = 0; k < LEN(caps); ++k) {
        GLenum cap = caps[(k + n) % LEN(caps)];
        if ((n + k / 3) & 1) h_glEnable(cap); else h_glDisable(cap);
        uint32_t enabled = h_glIsEnabled(cap); SAVE(enabled);
        uint8_t active[4] = {0}; h_glGetBooleanv(cap, active); SAVE(active);
    }
    snapshot();
    float r = scalar(), g = scalar(), b = scalar(), a = scalar();
    uint32_t x = word(), y = word(), w = word(), h = word();
    h_glClearColor(r, g, b, a); h_glClearStencil((GLint)x);
    h_glClearDepth((double)g + 0x1p-40); h_glDepthRange(a, r); snapshot();
    h_glClearDepthf(a); h_glDepthRangef(r, b);
    h_glPrimitiveRestartIndex(y);
    h_glColorMask(n << 8, y, w & 0xffffff00, h); h_glDepthMask((n & 1) ? n << 8 : y);
    h_glColorMaski(n % 11 == 0 ? UINT32_MAX : n % 9, x, y << 8, n << 8, w);
    h_glDepthFunc(0x1ff + n % 10); h_glSampleMaski(n % 2, h);
    h_glBlendFunc(x, y); h_glBlendEquation(w); snapshot();
    h_glBlendFuncSeparate(x, y, w, h); h_glBlendEquationSeparate(y, h); h_glBlendColor(r, g, b, a);
    h_glCullFace(w); h_glFrontFace(0x900 + n % 3);
    h_glClipControl(GL_LOWER_LEFT + n % 3, GL_NEGATIVE_ONE_TO_ONE + (n / 3) % 3);
    h_glPointSize(a); h_glPolygonMode(n % 2 ? GL_FRONT : GL_FRONT_AND_BACK, 0x1b00 + n % 3);
    h_glPolygonOffset(r, b); h_glViewport(x, y, w, h); h_glScissor(h, w, x, y); snapshot();

    const GLenum faces[] = {GL_FRONT, GL_BACK, GL_FRONT_AND_BACK, UINT32_MAX};
    GLenum face = faces[n % LEN(faces)], func = 0x1ff + (n / 4) % 10;
    GLint ref = n % 3 ? (GLint)x : (GLint)(n % 256);
    h_glStencilFunc(func, ref, w); h_glStencilMask(y); h_glStencilOp(w, x, h); snapshot();
    h_glStencilFuncSeparate(face, func, -33, x); h_glStencilMaskSeparate(face, w);
    h_glStencilOpSeparate(face, y, h, x); snapshot();
    h_glStencilOpSeparateATI(face, x, y, w);
    h_glStencilFuncSeparateATI(func, 0x200 + n % 9, ref, h); snapshot();

    for (unsigned i = 0; i < LEN(selectors); ++i) query(selectors[i]);
    const GLuint indices[] = {n % NUBO, 0, NUBO - 1, NUBO, UINT32_MAX};
    for (unsigned i = 0; i < LEN(indices); ++i) {
        GLuint index = indices[i];
        if (index < NUBO) {
            S.ubo[index].buf.name = y;
            S.ubo[index].off = (GLintptr)((uint64_t)x << 32 | h);
            S.ubo[index].size = (GLsizeiptr)((uint64_t)w << 32 | x);
        }
        for (GLenum p = 0x8a27; p <= 0x8a2b; ++p) {
            GLint result[3] = {3, 4, 5};
            h_glGetIntegeri_v(p, index, result + 1);
            SAVE(result); SAVE(error); error = 0;
        }
    }
}

int main(void) {
    for (unsigned n = 0; n < 512; ++n) run(n);
    for (GLenum p = 0; p <= UINT16_MAX; ++p) query(p);
    assert(count > 0 && boundaries > 0);
    h_glGetIntegerv(GL_SHADER_BINARY_FORMATS, NULL);
    h_glGetBooleanv(GL_SHADER_BINARY_FORMATS, NULL);
    h_glGetFloatv(GL_SHADER_BINARY_FORMATS, NULL);
    return fflush(stdout) != 0;
}
