#!/bin/sh
# Look up every pinned alias against a synthetic host section, with and
# without diagnostics. Stub addresses are compared as offsets, never called.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-lookup.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
gl=$PWD/engine/dm/gfx/gl
original=$gl/hle_gl.m
staged=$work/dm/gfx/gl/hle_gl.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt gl_state "$work"
grep -q '^extern void \*feo_gl_lookup(' "$staged"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

sed -n '/^typedef struct .* } hle_ent;/p' engine/dm/host/hle.h >"$work/entry.inc"
cat >"$work/fixture.c" <<'EOF'
#include <assert.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "entry.inc"
#include "gl_aliases.h"
#define GLOG(...) do { printf(__VA_ARGS__); puts(""); } while(0)
#define EGL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define COUNT (sizeof gl_aliases / sizeof *gl_aliases)
static int g_log;
static hle_ent entries[2*COUNT+3];
static size_t length;
static hle_ent *section(unsigned long *size) { *size = length * sizeof *entries; return entries; }
#define getsectiondata(a,b,c,d) section(d)
const char gl_stubs[4096*8] = {0};
#include "handlers.inc"
static void probe(const char *name) {
    uintptr_t p = (uintptr_t)h_eglGetProcAddress(name);
    if (p >= (uintptr_t)gl_stubs && p < (uintptr_t)(gl_stubs+sizeof gl_stubs)) {
        p -= (uintptr_t)gl_stubs;
        assert(p % 8 == 0);
        printf("stub %zu\n", (size_t)p);
        gl_stub_c(p/8, 1, 2, 3);
        gl_stub_c(p/8, 4, 5, 6);
    } else printf("entry %zu\n", (size_t)p);
}
int main(void) {
    entries[length++] = (hle_ent){"eglGetCurrentContext", (void *)1};
    entries[length++] = (hle_ent){"eglGetCurrentContext", (void *)2};
    entries[length++] = (hle_ent){"foreign", (void *)3};
    for (size_t i = 0; i < COUNT; i++) {
        if (i%4) entries[length++] = (hle_ent){gl_aliases[i].same, (void *)(i+100)};
        if (i%5 == 0) entries[length++] = (hle_ent){gl_aliases[i].name, (void *)(i+2000)};
    }
    probe(NULL); probe("foreign"); probe("eglGetCurrentContext"); probe("glVertexAttribPointerNV");
    char name[512];
    for (size_t i = 0; i < COUNT; i++) {
        g_log = i%7 == 0;
        probe(gl_aliases[i].name);
        probe(gl_aliases[i].same);
        snprintf(name, sizeof name, "%sFake", gl_aliases[i].name);
        probe(name); probe(name);
    }
    for (int i = 0; i < 4200; i++) {
        snprintf(name, sizeof name, "glMissing%d", i);
        probe(name);
    }
    if (getenv("DM_GL_STUBS")) {
        for (int i = 0; i < 256; i++) gl_stub_c(0, 7, 8, 9);
        gl_stub_c(4096, 1, 2, 3);
    }
}
EOF
build() {
    src=$1
    out=$2
    shift 2
    sed -n '/^static void \*gl_entry(/,/^\/\/ DM_GL_STUBS=/p
        /^\/\/ DM_GL_STUBS=/,/^__asm__(/ {
            /^__asm__(/!p
        }
        /^extern const char gl_stubs/,/^#include "hle_gl_teardown.inc"/ {
            /^#include/!p
        }' "$src" >"$work/handlers.inc"
    "$cc" -Wall -Wextra -Werror -O2 -mcpu="$cpu" $san -I"$gl" "$work/fixture.c" "$@" \
        -Wl,-dead_strip -o "$work/$out"
    unset DM_GL_STUBS DM_GL_MISSES
    "$work/$out" >"$work/$out.bin"
    DM_GL_STUBS=1 DM_GL_MISSES=1 "$work/$out" >>"$work/$out.bin"
}
rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
    --crate-type=staticlib native/gl_lookup.rs -o "$work/gl_lookup.a"
build "$original" reference
build "$staged" adapted "$work/gl_lookup.a"
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL lookup matched every pinned alias, direct precedence, diagnostics and 4,096 stub slots'
