#!/bin/sh
# Compare actual EGL handlers across two simulated client threads. Keep the
# pinned linked lists, handle generation, and thread destructor. Stub only the
# Metal context storage, the window and the thread identities.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-egl.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
gl=$PWD/engine/dm/gfx/gl
original=$gl/hle_gl.m
staged=$work/dm/gfx/gl/hle_gl.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt gl_state "$work"
grep -q '^extern EGLBoolean feo_gl_egl_make(' "$staged"
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -Wno-unused-function -fobjc-arc \
    -Iengine/dm/host -I"$gl" "$staged"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

cat >"$work/fixture.c" <<'EOF'
#include <assert.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#define EGL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define RED1(...) ((void)0)
#define GLOG(...) do { if (0) fprintf(stderr, __VA_ARGS__); } while(0)
#define GL_LOCAL_TABLES(X) void *g_fbs;
#define GL_SHARED_TABLES(X)
#define GL_STATE_DEFAULT { .vp = {0} }
typedef struct { int vp[4], sc[4], swap_interval; } gl_state;
typedef int GLint, gl_query_t, vao_t;
typedef unsigned GLenum;
static gl_state S;
extern int F;
static void ff_init(int *f) { *f = 27; }
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
static int dm_teardown_is_parking(void) { return 0; }
static struct { int open; } P;
static struct { int surface; } g_egl;
static struct { int made; uint32_t w, h; } g_win;
static int width, height, flushes, slot, fail_set;
static void dev_init(void) {}
static void pass_end(void) { P.open = 0; }
static void dm_vi_layer_size(int *w, int *h) { *w = width; *h = height; }
static void win_make(int w, int h) { g_win = (__typeof__(g_win)){1,w,h}; }
#define pthread_self() ((pthread_t)(uintptr_t)(slot + 1))
#define pthread_setspecific(k,c) ((void)(k), (void)(c), fail_set)
#include "types.inc"
static void context_flush(void) { flushes++; }
static void context_activate(gl_context *c) {
    if (g_loaded_context == c) return;
    context_flush();
    g_loaded_context->state = S;
    S = c->state;
    g_loaded_context = c;
}
static void context_free(gl_context *c) {
    gl_context *keep = g_loaded_context == c ? &g_default_context : g_loaded_context;
    context_activate(c);
    gl_share *share = c->share;
    int last = --share->users == 0;
#include "handlers.inc"
static __typeof__(t_cur) slots[2];
static EGLenum apis[2];
static EGLint errors[2] = {0x3000, 0x3000};
void select_slot(int id) {
    slots[slot] = t_cur; errors[slot] = t_egl_error; apis[slot] = t_egl_api;
    slot = id;
    t_cur = slots[slot]; t_egl_error = errors[slot]; t_egl_api = apis[slot];
    context_activate(t_cur.ctx ? t_cur.ctx : &g_default_context);
}
void exit_slot(void) {
    cur_release(t_cur.ctx);
    t_cur = (__typeof__(t_cur)){0}; t_egl_error = 0x3000; t_egl_api = 0;
}
void fixture(int w, int h, int made, int fail) {
    width = w; height = h; g_win.made = made;
    g_win.w = w; g_win.h = h; fail_set = fail;
}
size_t snapshot(uint64_t *out, size_t cap) {
    size_t n = 0;
#define PUSH(value) do { assert(n < cap); out[n++] = (uintptr_t)(value); } while(0)
    PUSH(flushes); PUSH(S.vp[2]); PUSH(S.vp[3]); PUSH(S.sc[2]); PUSH(S.sc[3]);
    PUSH(g_loaded_context->handle); PUSH(t_egl_error);
    for (gl_context *c = g_contexts; c; c = c->next) {
        PUSH(c->handle); PUSH(c->destroyed); PUSH(c->sized); PUSH(c->owner); PUSH(c->share->users);
        PUSH(c->es ? c->es - g_es_versions + 1 : 0);
        PUSH(c->fixed); PUSH(c->use_fixed); PUSH(c->profile);
        PUSH(c->draw ? c->draw->handle : NULL); PUSH(c->read ? c->read->handle : NULL);
    }
    PUSH(0);
    for (egl_surface *s = g_surfaces; s; s = s->next) {
        PUSH(s->handle); PUSH(s->destroyed); PUSH(s->kind); PUSH(s->config_id); PUSH(s->w); PUSH(s->h);
    }
    return n;
}
extern void exercise(void);
int main(void) { exercise(); }
EOF
build() {
    src=$1
    out=$2
    shift 2
    sed -n '/^typedef void \*EGLDisplay/p
        /^#define EGL_TRUE/p
        /^#define EGL_FALSE/p
        /^enum { WIN_COLOR_BITS/p
        /^    int major, minor;$/i\
typedef struct {
        /^    int major, minor;$/,/^};$/p
        /^EGL(eglTerminate,/,/^EGL(eglWaitGL,/p
        /^enum { EGL_SURF_WINDOW/,/^static uintptr_t g_next_handle/p
        /^static gl_context \*context_find(/,/^static void context_free(/ {
            /^static void context_free(/!p
        }' "$src" >"$work/types.inc"
    sed -n '/^    context_activate(keep);$/,/^EGL(eglGetCurrentSurface,/p' "$src" >"$work/handlers.inc"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --crate-type=staticlib native/checks/gl_egl.rs -o "$work/$out.a"
    "$cc" -Wall -Wextra -Werror -O2 -mcpu="$cpu" $san "$work/fixture.c" "$work/$out.a" \
        -Wl,-dead_strip -o "$work/$out"
    "$work/$out" >"$work/$out.bin"
}
build "$original" reference "$@"
build "$staged" adapted "$@" --cfg adapted
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL EGL matched 1,024 config, context, surface and two-thread binding sequences'
