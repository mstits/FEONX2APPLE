#!/bin/sh
# Run the same Rust lifecycle fixture against the pinned and staged GL
# registrations. Only the object table and binding calls are linked here.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-names.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
gl=$PWD/engine/dm/gfx/gl
original=$gl/hle_gl.m
staged=$work/dm/gfx/gl/hle_gl.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
install=${FEO_INSTALL:-target/release/feo-install}
"$install" adapt gl_state "$work"
grep -q '^extern uint32_t feo_gl_names_new(' "$staged"
grep -q '^extern void feo_gl_names_delete(' "$staged"
"$cc" -fsyntax-only -mcpu="$cpu" -Wall -Werror -fobjc-arc \
    -isystem engine/dm/host -isystem "$gl" "$staged"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/checks/gl_names.rs -o "$work/trials.a"

# Keep the real ABI, including the Metal fields and texture unit stride. The
# existing GL buffer comparison covers storage and mapping separately.
cat >"$work/fixture.m" <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define die(...) abort()
#define GL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define RED1(...) do { if (0) printf(__VA_ARGS__); } while (0)
#define gl_error(e) gl_error_at(e, __func__)
extern void gl_error_at(uint32_t, const char *);
extern void gl_names_trials(void);
#include "objects.inc"
gl_state S;
#include "handlers.inc"
void attach(unsigned unit, uint32_t id) {
    static tex_t texture;
    S.units[unit].tbuf.obj = &texture;
    texture_buffer_attach(&texture, buf_of(id));
}
uint32_t current_array(void) { return S.vao; }
#ifdef ADAPTED
static int buf_run(buf_t *b, uint32_t op, GLintptr off, GLsizeiptr n, GLbitfield f, const void *data, const char *fn, GLenum tag) {
    abort(); // No storage calls in the name and binding fixture.
}
#endif
int main(void) {
    gl_names_trials();
    free(g_bufs);
    free(g_vaos);
}
OBJC

build() {
    sed -n '/^typedef uint32_t GLenum,/p
        /^\/\/ ---------- GL enums/,/^#define NUNITS/p
        /^#define NUBO/p
        /^static void \*zalloc(/p
        /^#define NAMES(/,/^\/\/ The sampling parameters/p
        /^typedef struct { GLint minf, magf,/p
        /^#define MAXLV/,/^typedef struct { GLuint name; tex_t \*obj; } tex_bind_t;/p
        /^typedef struct { samp_p sp; unsigned refs;/,/} so_bind_t;/p
        /^typedef struct { int fmt; GLint ifmt;.*rb_t;/,/} rb_bind_t;/p
        /^typedef struct { uint8_t on, size, norm, bind;/,/^static vao_t g_vao0;/p
        /^typedef struct { GLenum func, fail,/,/^} gl_state;/p' "$1" |
        sed -E '/^static (uint32_t name_new|void \*name_at|buf_t \*buf_of|void buf_bind_set|void vao_release_buffers)/s/^static //' >"$work/objects.inc"
    sed -n '/^static vao_t \*cur_vao(/p
        /^static void texture_buffer_attach(/,/^}/p
        /^\/\/ ---------- Buffers and vertex arrays/,/^GL(glGetBufferPointerv,/p
        /^GL(glGetBufferPointerv,.*{$/,/^}/ { /^GL(glGetBufferPointerv,/!p; }
        /^GL(glGenVertexArrays,/,/^GL(glEnableVertexArrayAttrib,/p' "$1" |
        sed 's/^static vao_t \*cur_vao/vao_t *cur_vao/' >"$work/handlers.inc"
    out=$2
    shift 2
    "$cc" -O2 -Wall -Werror -Wno-unused-function -mcpu="$cpu" -fobjc-arc $san -I"$work" \
        "$work/fixture.m" "$work/trials.a" "$@" -Wl,-dead_strip -framework Foundation -o "$work/$out"
    "$work/$out" >"$work/$out.bin"
}
build "$original" reference
build "$staged" adapted -DADAPTED
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL names matched 512 sparse-table and 512 buffer and vertex array lifetime trials'
