// A recording receiver implements just the sampleCount getter used by GL.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef void buf_t;
#include "frame.inc"
@interface SampleCount : NSObject
@property(nonatomic) NSUInteger sampleCount;
@end
@implementation SampleCount
@end

static struct { GLuint fb, read_fb; GLenum default_draw; uint8_t default_read; } S;
static struct { GLuint fb; int open; } P, g_pend_clear;
static fb_t frame;
static fb_t *fb_of(GLuint id) { return id == 1 ? &frame : NULL; }
static GLenum error;
static uint32_t passes;
static void clears_flush(void) { passes = passes * 3 + 1; }
static void pass_end(void) { passes = passes * 3 + 2; }
#define gl_error(e) do { if (!error) error = e; } while (0)
#define umin(a,b) ((a) < (b) ? (a) : (b))
#define umax(a,b) ((a) > (b) ? (a) : (b))
#define GL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define GLB GL
#include "handlers.inc"

static uint32_t seed = 0x3357cafe;
static uint32_t word(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}
static unsigned complete, missing, unsupported, invalid, mismatch;
static void record(GLenum value) {
    switch (value) {
        case GL_FRAMEBUFFER_COMPLETE: ++complete; break;
        case GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: ++missing; break;
        case GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT: ++invalid; break;
        case GL_FRAMEBUFFER_INCOMPLETE_MULTISAMPLE: ++mismatch; break;
        case GL_FRAMEBUFFER_UNSUPPORTED: ++unsupported; break;
    }
    uint32_t results[] = {value, error, passes, (uint32_t)frame.gen, frame.read, S.default_draw, S.default_read};
    assert(fwrite(results, sizeof results, 1, stdout) == 1);
    assert(fwrite(frame.draw, sizeof frame.draw, 1, stdout) == 1);
    error = 0;
}
static void run(unsigned n, id<MTLTexture> single, id<MTLTexture> multi) {
    GLenum targets[] = {GL_TEXTURE_2D, GL_TEXTURE_3D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_2D_ARRAY, GL_TEXTURE_BUFFER};
    tex_t tex = {.target = targets[n % 5], .fmt = F_RGBA8, .w = 512, .h = 64, .d = 16, .defined = 0x1ff};
    rb_t rb = {.w = 128, .h = 256, .tex = single, .fmt = F_RGBA8};
    att_t image = {.kind = 1, .name = 21, .tex = &tex};
    att_t buffer = {.kind = 2, .name = 33, .rb = &rb};
    unsigned slot = n % NGL_COLORS;
    frame = (fb_t){.bound = 1};
    S.fb = 1; S.read_fb = 1;
    passes = 0;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.col[slot] = image;
    frame.col[slot].level = (int)(word() % 19) - 1;
    frame.col[slot].face = (int)(word() % 20) - 1;
    tex.fmt = (int)(word() % F_N);
    tex.made = n % 2;
    tex.levels = (int)(word() % 17);
    tex.defined = (int)(word() & 0xffff);
    tex.slevels = n % 3 ? (int)(word() % 16) : 0;
    tex.tex = (n % 7) ? single : nil;
    record(h_glCheckNamedFramebufferStatus(1, GL_FRAMEBUFFER));

    // Vary one condition at a time to cover independent attachment failures.
    tex.fmt = F_RGBA8;
    tex.made = 0; tex.tex = nil; tex.slevels = 0;
    frame.col[slot] = image;
    tex.defined = (n & 1) ? 0x1ff : 0;
    tex.pend[0][0].w = n % 3;
    record(h_glCheckFramebufferStatus(GL_DRAW_FRAMEBUFFER));
    frame.col[slot].face = (int)(n % 9);
    frame.col[slot].level = (int)((n / 9) % 17);
    record(h_glCheckFramebufferStatus(GL_READ_FRAMEBUFFER));
    tex.slevels = (int)(n % 16);
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    tex.made = 1; tex.tex = multi; tex.slevels = 0;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.col[slot] = buffer;
    rb.fmt = (int)(n % F_N);
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.col[slot] = (att_t){0};
    frame.depth = buffer;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.stencil = buffer;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.depth = (att_t){0};
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.depth = image;
    tex.target = GL_TEXTURE_2D; tex.levels = 1;
    tex.tex = n % 2 ? single : multi;
    tex.fmt = F_D32FS8; rb.fmt = F_S8;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.stencil = image;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    rb.fmt = F_RGBA8;
    frame.col[slot] = buffer;
    record(h_glCheckFramebufferStatus(GL_FRAMEBUFFER));
    frame.bound = 0;
    record(h_glCheckNamedFramebufferStatus(n % 3, n % 2 ? GL_FRAMEBUFFER : 0));
    S.fb = n % 3;
    S.read_fb = (n / 3) % 3;
    record(h_glCheckFramebufferStatus(GL_READ_FRAMEBUFFER));
    record(h_glCheckFramebufferStatus(GL_DRAW_FRAMEBUFFER));
    P.fb = (n / 5) % 3; P.open = n % 2;
    g_pend_clear.fb = (n / 2) % 3;
    GLenum inputs[NGL_COLORS];
    for (unsigned i = 0; i < NGL_COLORS; ++i)
        inputs[i] = (n % 2) ? GL_COLOR_ATTACHMENT0 + i : (word() % 4 ? GL_COLOR_ATTACHMENT0 + word() % 10 : 0);
    h_glDrawBuffers((int)(n % 11) - 1, inputs); record(0);
    h_glDrawBuffers((int)(n % 11) - 1, inputs); record(0);
    h_glDrawBuffers(0, NULL); record(0);
    const GLenum choices[] = {GL_FRONT, GL_BACK, 0x400, 0x402, 0, GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT0 + 7, UINT32_MAX};
    GLenum choice = choices[n % 8];
    h_glDrawBuffer(choice); h_glReadBuffer(choice); record(0);
    inputs[0] = choice; inputs[1] = choice;
    h_glDrawBuffers(2, inputs); record(0);
}
int main(void) {
    @autoreleasepool {
        SampleCount *single = [SampleCount new], *multi = [SampleCount new];
        single.sampleCount = 1; multi.sampleCount = 4;
        for (unsigned n = 0; n < 8192; ++n) run(n, (id)single, (id)multi);
        assert(complete && missing && unsupported && invalid && mismatch);
    }
    return fflush(stdout) != 0;
}
