#!/bin/sh
# Run the pinned table reader and installed Rust ABI on identical byte streams.
# Stop both loader extracts at the point where the Metal library would open.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-table.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
install=${FEO_INSTALL:-target/release/feo-install}
src=engine/dm/gfx/vk/hle_vk.m
dst="$work/dm/gfx/vk/hle_vk.m"
mkdir -p "$(dirname "$dst")"
cp "$src" "$dst"
"$install" adapt vk "$work"
if "$install" adapt vk "$work" 2>/dev/null; then
    echo 'Accepted an already adapted Vulkan revision' >&2
    exit 1
fi

# Keep fixture glue limited to C varargs, injected stream failure and
# access to the private globals. The data generator and all checks are Rust.
{
    cat <<'C'
#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
extern void capture(const char *);
void dm_log(const char *format, ...) {
    va_list ap; va_start(ap, format); char *s = NULL;
    if (vasprintf(&s, format, ap) < 0) abort();
    va_end(ap); capture(s); free(s);
}
extern int dm_msl_trailer_read(const char *, void **, size_t *);
static int fail_open, loaded;
static const char *directory;
#define fmemopen(p,n,m) (fail_open ? NULL : fmemopen(p,n,m))
#define getenv(name) directory
C
    sed -n '/^#define LOG(/p; /^#define die(/p' engine/dm/host/dm.h
    sed -n '/^static inline FILE \*dm_msl_open_shader_tsv(/,/^}/p' engine/dm/gfx/msl_mount.h
    sed -n '/^typedef struct { char kind; uint8_t set, slot;/,/^} shinfo;/p
        /^static int is_arg(/p; /^static shinfo \*g_sh;/p' "$src"
    sed -n '/^static int sh_cmp(/,/^    NSError \*err = nil;/p' "$src" | sed '$d' > "$work/pinned.inc"
    echo 'loaded = 1; }' >> "$work/pinned.inc"
    sed -n '/^static const shinfo \*sh_find(/p' "$src" >> "$work/pinned.inc"
    sed 's/sh_read_resources/ref_resources/g; s/sh_read_table/ref_read/g; s/sh_load/ref_load/g; s/sh_find/ref_find/g' "$work/pinned.inc"
    awk '/^_Static_assert\(sizeof\(shres\) == 10 && __builtin_offsetof\(shres, count\)/ { emit = 1 }
         emit && /^    NSError \*err = nil;/ { exit }
         emit' "$dst"
    cat <<'C'
    loaded = 1;
}
typedef struct { shinfo *rows; int count; } table;
int test_read(table *t, int ref, FILE *stream, const char *dir, int fail) {
    g_sh = t->rows; g_nsh = t->count; directory = dir; fail_open = fail; loaded = 0;
    if (stream) (ref ? ref_read : sh_read_table)(stream);
    else (ref ? ref_load : sh_load)();
    t->rows = g_sh; t->count = g_nsh; return loaded;
}
const shinfo *test_find(const table *t, int ref, const char *key) {
    g_sh = t->rows; g_nsh = t->count; return (ref ? ref_find : sh_find)(key);
}
int test_resources(shinfo *s, int ref, char *column) {
    return (ref ? ref_resources : sh_read_resources)(s, column);
}
C
} > "$work/fixture.c"

check() {
    san=$1
    shift
    "$cc" -std=c11 -O2 -mcpu="$cpu" -Wall -Wextra -Werror $san -c "$work/fixture.c" -o "$work/fixture.o"
    nm -uj "$work/fixture.o" > "$work/imports"
    for name in feo_vk_table_read feo_vk_table_load feo_vk_table_find sh_read_resources; do
        grep -qx "_$name" "$work/imports"
    done
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/vk_table.rs -Clink-arg="$work/fixture.o" -o "$work/test"
    "$work/test" "$work"
}
case ${FEO_SANITIZER:-} in
    "") check "" ;;
    address)
        if "$cc" --version | grep -q 'Apple clang'; then
            # Rust and Apple clang ship distinct sanitizer runtimes.
            rt=$("$cc" --print-resource-dir)/lib/darwin
            check -fsanitize=address -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
            check "" +nightly -Zsanitizer=address -Coverflow-checks=yes
        else
            check -fsanitize=address +nightly -Zsanitizer=address -Coverflow-checks=yes
        fi ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
