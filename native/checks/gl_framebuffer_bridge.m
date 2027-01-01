// Objective-C ownership and callback fixture for the Rust sequence driver.
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void *zalloc(size_t size) { void *p = calloc(1, size); assert(p); return p; }
typedef void buf_t;
static void tex_release(void *);
#include "layout.inc"
static tex_t images[6];
static tex_t *tex_of(GLuint name) { return name && name < 6 ? &images[name] : NULL; }
static void tex_release(void *ptr) {
    tex_t *t = ptr;
    assert(t && t->refs > 1);
    t->refs--;
}

static struct { GLuint fb, read_fb; rb_bind_t rb; GLenum default_draw; uint8_t default_read; } S;
static struct { int bits; GLuint fb; } g_pend_clear;
static struct { int open; GLuint fb; } P;
static struct { int made, cur; id<MTLTexture> col[1]; } g_win;
static const void *g_ctx_es;
static uint64_t g_n_draw;
void emit(uint32_t value) { assert(fwrite(&value, sizeof value, 1, stdout) == 1); }
static void gl_error_at(GLenum error, const char *fn) { printf("error %x %s\n", error, fn); }
#define gl_error(e) gl_error_at(e, __func__)
#define RED1(...) do { static int once; if (!once) { once = 1; printf(__VA_ARGS__); } } while (0)
#define GLOG(...) printf(__VA_ARGS__)
#define GL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define GLB GL

static void clears_flush(void) {
    emit(0xc1); emit(S.fb); emit(g_pend_clear.fb);
    g_pend_clear.bits = 0;
    if (g_n_draw & 1) P.open = 0;
}
static void pass_end(void) { emit(0xc2); emit(P.fb); P.open = 0; }
static void fb_size(GLuint f, uint32_t *w, uint32_t *h) { *w = f; *h = f + 1; }
static void dm_vi_layer_size(int *w, int *h) { *w = *h = 0; }
static void win_make(uint32_t w, uint32_t h) { emit(w); emit(h); g_win.made = 1; }
static id<MTLTexture> att_tex(const att_t *a, uint64_t *g) {
    assert(!*g); emit(a->kind); emit(a->name); return nil;
}

#include "host.inc"
#include "functions.inc"

void prepare(unsigned n, unsigned fmt) {
    g_n_draw = n;
    g_ctx_es = n & 1 ? &S : NULL;
    S.default_draw = n & 2 ? GL_BACK : 0; S.default_read = n & 1;
    for (unsigned i = 1; i < 6; ++i) {
        tex_t *t = tex_of(i);
        assert(t->refs <= 1);
        t->target = i == 1 ? 0 : i == 2 ? GL_TEXTURE_BUFFER : GL_TEXTURE_2D;
        t->fmt = i == 5 ? -1 : (int)fmt;
        t->w = n % 3 ? 32 : 0; t->made = n % 5 == 0; t->refs = 1;
    }
}
void pending(unsigned fb) { g_pend_clear.fb = P.fb = fb; g_pend_clear.bits = P.open = 1; }
void storage(unsigned fmt, int internal, unsigned w, unsigned h) {
    rb_t *r = S.rb.obj;
    assert(r);
    r->fmt = fmt; r->ifmt = internal; r->w = w; r->h = h;
}
void detach_texture(unsigned fb, unsigned tex) { fb_detach_obj(fb, 1, tex_of(tex)); }
void set_output(unsigned fb, unsigned output, unsigned index) {
    if (fb) { fb_of(fb)->draw[output] = index; fb_of(fb)->read = index; }
}
void snapshot(unsigned name) {
    emit(S.fb); emit(S.read_fb); emit(S.rb.name); emit(S.rb.obj ? S.rb.obj->refs : 0);
    emit(P.open); emit(g_pend_clear.bits); emit(draw_colors());
    for (unsigned i = 0; i < 6; ++i) emit(framebuffer_component_bits(i));
    for (unsigned i = 1; i < 6; ++i) {
        emit(images[i].refs); emit(images[i].target); emit(images[i].fmt);
    }
    for (int i = -1; i < NGL_COLORS; i++) {
        int level, slice;
        fb_color(name, i, &level, &slice);
        emit(level); emit(slice);
    }
    fb_t *f = fb_of(name);
    if (!f) return;
    emit(f->bound); emit((uint32_t)f->gen);
    for (int i = 0; i < NGL_COLORS + 2; ++i) {
        att_t a = i < NGL_COLORS ? f->col[i] : i == NGL_COLORS ? f->depth : f->stencil;
        emit(a.kind); emit(a.name); emit(a.face); emit(a.level);
        emit(a.rb ? a.rb->refs : 0); emit(a.rb ? a.rb->fmt : 0);
    }
}

extern void run_cases(void);
int main(void) {
    @autoreleasepool {
        run_cases();
        for (GLuint i = 1; i < g_nfbs; ++i) assert(!g_fbs[i]);
        for (GLuint i = 1; i < g_nrbs; ++i) assert(!g_rbs[i]);
        for (unsigned i = 1; i < 6; ++i) assert(images[i].refs == 1);
        free(g_rbs); free(g_fbs);
    }
    return fflush(stdout) != 0;
}
