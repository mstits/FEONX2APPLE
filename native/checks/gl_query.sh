#!/bin/sh
# Use CPU-backed receivers for the only Metal operations made by query
# handlers. Feed both dispatch surfaces the same Rust command stream.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-query.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
gl=$PWD/engine/dm/gfx/gl
original=$gl/hle_gl.m
staged=$work/dm/gfx/gl/hle_gl.m
mkdir -p "$(dirname "$staged")"
cp "$original" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt gl_state "$work"
grep -q '^extern GLenum feo_gl_query_get(' "$staged"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# The table allocator is exercised separately by gl_names.sh.
sed -n '/^typedef uint32_t GLenum,/p
    /^\/\/ ---------- GL enums/,/^#define NUNITS/p
    /^#define NAMES(/,/^}/p
    /^\/\/ One visibility result per render pass/,/^static gl_query_t \*g_active_query/p
    /^    int major, minor;$/i\
typedef struct {
    /^    int major, minor;$/,/^static const gl_es_version \*g_ctx_es;/p' "$original" >"$work/query.inc"
cat >"$work/fixture.m" <<'EOF'
#import <Foundation/Foundation.h>
#include <assert.h>
#include <stdatomic.h>
#define GL(name, ret, ...) ret h_##name(__VA_ARGS__)
#define GLB GL
#define RED1(...) do { if (0) fprintf(stderr, __VA_ARGS__); } while(0)
static void *zalloc(size_t n) { void *p = calloc(1,n); assert(p); return p; }
@protocol MTLBuffer
@property(readonly) void *contents;
@end
@protocol MTLCommandBuffer
@property(readonly) double GPUEndTime;
- (void)waitUntilCompleted;
@end
#include "query.inc"
static uint64_t g_serial = 1, passes, drains, waits, clears, releases;
static _Atomic uint64_t g_done;
static GLenum error;
static int busy;
static struct { int bits; } g_pend_clear;
static void gl_error_at(GLenum e, const char *fn) { assert(fn); if (!error) error = e; }
#define gl_error(e) gl_error_at(e, __func__)
static void pass_end(void) { passes++; }
static void clears_flush(void) { clears++; g_pend_clear.bits = 0; }
static void dm_gl_drain(void) { drains++; atomic_store(&g_done, g_serial - 1); }
static void dm_gfx_enter(void) { assert(!busy); busy++; }
static void dm_gfx_leave(void) { assert(busy); busy--; }
static uint64_t cb_commit(void) { assert(busy); pass_end(); return g_serial++; }
@interface Record : NSObject <MTLBuffer, MTLCommandBuffer> { @public uint64_t value; }
@end
@implementation Record
- (void *)contents { return &value; }
- (double)GPUEndTime { return (double)value * 0.02125; }
- (void)waitUntilCompleted { waits++; }
- (void)dealloc { releases++; }
@end
static id<MTLCommandBuffer> cb_get(void) {
    Record *b = [Record new];
    b->value = g_serial;
    return b;
}
#include "handlers.inc"
void visibility(uint64_t count) {
    Record *b = [Record new];
    b->value = count;
    for (int i = 0; i < 3; i++) {
        gl_query_t *q = g_active_query[i];
        if (q) { [q->passes addObject:b]; q->serial = g_serial; }
    }
}
void configure(int version, int clear, int complete) {
    g_ctx_es = version ? &g_es_versions[version-1] : NULL;
    g_pend_clear.bits = clear;
    if (complete) atomic_store(&g_done, g_serial - 1);
}
size_t snapshot(uint64_t *out, size_t cap) {
    assert(!busy);
    size_t n = 0;
#define PUSH(x) do { assert(n < cap); out[n++] = (x); } while(0)
    PUSH(error); error = 0; PUSH(NEXTS); PUSH(passes); PUSH(waits); PUSH(drains); PUSH(clears);
    PUSH(g_serial); PUSH(atomic_load(&g_done)); PUSH(g_pend_clear.bits); PUSH(g_nqueries);
    for (int i = 0; i < 3; i++) {
        gl_query_t *q = g_active_query[i];
        PUSH(q ? q->target : 0); PUSH(q ? q->deleted : 0);
    }
    for (uint32_t i = 1; i < g_nqueries; i++) {
        gl_query_t *q = g_queries[i];
        PUSH(q != NULL);
        if (q) {
            PUSH(q->target); PUSH(q->serial); PUSH(q->result);
            PUSH(q->passes.count); PUSH(q->timestamp != nil);
        }
    }
    return n;
}
extern void exercise(uint32_t);
int main(void) {
    for (int i = 0; i < 1024; i++) {
        @autoreleasepool { exercise(i); }
        for (int k = 0; k < 3; k++) assert(!g_active_query[k]);
        for (uint32_t k = 1; k < g_nqueries; k++) assert(!g_queries[k]);
        fwrite(&releases, sizeof releases, 1, stdout);
        fflush(stdout);
    }
    free(g_queries);
}
EOF
build() {
    src=$1
    out=$2
    shift 2
    sed -n '/^static void query_free(/,/^\/\/ Debug output and labels/p
        /^static int query_target(/,/^static void query_free(/ {
            /^static void query_free(/!p
        }
        /^\/\/ ---------- Queries ----------/,/^GL(glMaxShaderCompilerThreadsARB,/ {
            /^GL(glMaxShaderCompilerThreadsARB,/!p
        }' "$src" >"$work/handlers.inc"
    rustc "$@" --edition 2024 -O -Dwarnings -Cpanic=abort -Ctarget-cpu="$cpu" \
        --crate-type=staticlib native/checks/gl_query.rs -o "$work/$out.a"
    "$cc" -Wall -Wextra -Werror -fobjc-arc -framework Foundation -O2 -mcpu="$cpu" $san \
        "$work/fixture.m" "$work/$out.a" -Wl,-dead_strip -o "$work/$out"
    "$work/$out" >"$work/$out.bin"
}
build "$original" reference "$@"
build "$staged" adapted "$@" --cfg adapted
cmp "$work/reference.bin" "$work/adapted.bin"
echo 'GL queries matched 1,024 occlusion, timestamp, deletion, polling and extension sequences'
