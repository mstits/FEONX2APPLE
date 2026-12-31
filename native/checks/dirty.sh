#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
source=engine/dm/gfx/nvn/nvn_dirty.c
staged="$work/dm/gfx/nvn/nvn_dirty.c"
mkdir -p "$(dirname "$staged")"
cp "$source" "$staged"
"${FEO_INSTALL:-target/release/feo-install}" adapt dirty "$work"

# Extract only the queue and generation readers. The fixture pins synthetic
# arrays in process and never changes page protections or installs handlers.
sed -n '/^enum { DLOG_N =/p; /^typedef struct .* dlog_ent;$/p;
    /^static void dlog_record_into(/,/^}/p' "$source" >"$work/log.inc"
readers() {
    sed -n '/^static int dlog_take_from(/,/^}/p;
        /^static int range_dirty(/,/^}/p;
        /^size_t nvn_dirty_since_except(/,/^}/p' "$1"
}
readers "$source" >"$work/original.inc"
sed -n '/^_Static_assert(DLOG_N/,/^ *const uintptr_t (\*)\[2\], int, uintptr_t \*);/p' "$staged" >"$work/ported.inc"
readers "$staged" >>"$work/ported.inc"

# Expose the two implementations with identical pinned array inputs and
# a minimal descriptor. The actual queue producer is the upstream function.
cat >"$work/compare.c" <<'C'
#include <assert.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stddef.h>
#include "log.inc"
typedef struct {
    uintptr_t base;
    size_t cap;
    _Atomic uint64_t born, max_gen;
    const _Atomic uint64_t *gen;
} range_t;
static uintptr_t g_pg, g_shift;
static uintptr_t rb(range_t *r) { return r->base; }
static int pinned;
static range_t *pin_span(range_t *r, uintptr_t a, size_t n) {
    if (!r || a < rb(r) || a + n > rb(r) + r->cap * g_pg) return NULL;
    assert(!pinned);
    pinned = 1;
    return r;
}
static void unpin(range_t *r) {
    assert(r && pinned);
    pinned = 0;
}
#define dlog_take_from ref_take
#define range_dirty ref_any
#define nvn_dirty_since_except ref_count
#include "original.inc"
#undef dlog_take_from
#undef range_dirty
#undef nvn_dirty_since_except
#include "ported.inc"

static range_t pool;
static dlog_ent ring[DLOG_N];
static _Atomic uint64_t head;
const void *prepare(const _Atomic uint64_t *gen, size_t cap, uintptr_t base, unsigned shift, uint64_t born) {
    pool.gen = gen; pool.cap = cap; pool.base = base; pool.born = born; pool.max_gen = 255;
    g_shift = shift; g_pg = 1ul << shift;
    return &pool;
}
int any(int ref, uintptr_t lo, uintptr_t hi, uint64_t stamp) {
    return ref ? ref_any(&pool, lo, hi, stamp) : range_dirty(&pool, lo, hi, stamp);
}
void reset(uint64_t value) {
    head = value;
    for (size_t i = 0; i < DLOG_N; ++i) ring[i].seq = 0;
}
void publish(uintptr_t page) { dlog_record_into(ring, &head, page); }
void change(uint64_t index, uint64_t seq) { ring[index & DLOG_MASK].seq = seq; }
int take(int ref, uint64_t *cur, uintptr_t *pages, size_t max) {
    return ref ? ref_take(ring, &head, cur, pages, max) : dlog_take_from(ring, &head, cur, pages, max);
}
C
clang -Wall -Wextra -Werror -O2 -mcpu="$cpu" -c "$work/compare.c" -o "$work/compare.o"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-type=staticlib native/dirty.rs -o "$work/dirty.a"
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings native/checks/dirty.rs \
    -Clink-arg="$work/compare.o" -Clink-arg="$work/dirty.a" -o "$work/check"
"$work/check"
